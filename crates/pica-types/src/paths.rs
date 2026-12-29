use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use rand::rngs::OsRng;
use rand::RngCore;

use crate::error::{CoreError, Result};

/// Resolves the current OS user home directory (for local agent sessions and credentials).
pub fn user_home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// Resolves all on-disk paths for `pica` under `PICA_HOME` (default `~/.config/pica`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    root: PathBuf,
}

impl AppPaths {
    /// Resolves paths from `PICA_HOME` environment variable if set and non-empty,
    /// otherwise defaults to `~/.config/pica`.
    pub fn resolve() -> Result<Self> {
        if let Some(custom) = std::env::var_os("PICA_HOME") {
            if !custom.is_empty() {
                return Ok(Self {
                    root: PathBuf::from(custom),
                });
            }
        }
        let home = dirs::home_dir().ok_or_else(|| {
            CoreError::Config("unable to resolve home directory; set PICA_HOME".to_string())
        })?;
        Ok(Self {
            root: home.join(".config").join("pica"),
        })
    }

    /// Creates an `AppPaths` rooted at an explicit directory (useful for tests and CLI overrides).
    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.json")
    }

    pub fn usage_db(&self) -> PathBuf {
        self.root.join("usage.db")
    }

    pub fn vault_file(&self) -> PathBuf {
        self.root.join("vault.enc")
    }

    pub fn vault_key_file(&self) -> PathBuf {
        self.root.join("vault.key")
    }

    pub fn keychain_index_file(&self) -> PathBuf {
        self.root.join("keychain-index.json")
    }

    pub fn local_key_file(&self) -> PathBuf {
        self.root.join("local-key")
    }

    pub fn agents_dir(&self) -> PathBuf {
        self.root.join("agents")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }

    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join("plugins")
    }

    pub fn icons_dir(&self) -> PathBuf {
        self.root.join("icons")
    }

    pub fn affinity_file(&self) -> PathBuf {
        self.root.join("affinity.json")
    }

    /// Creates the root and all standard subdirectories with `0700` permissions on Unix.
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            self.root.clone(),
            self.agents_dir(),
            self.backups_dir(),
            self.plugins_dir(),
            self.icons_dir(),
        ] {
            ensure_dir_0700(&dir)?;
        }
        Ok(())
    }
}

/// Ensures `dir` exists and sets `0700` permissions on Unix.
pub fn ensure_dir_0700(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    set_dir_perms_0700(dir)?;
    Ok(())
}

/// Sets `0700` permissions on a directory on Unix (no-op on non-Unix).
pub fn set_dir_perms_0700(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// Sets `0600` permissions on a file on Unix (no-op on non-Unix).
pub fn set_file_perms_0600(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// RAII guard holding an exclusive advisory OS file lock.
///
/// Dropping this guard releases the OS lock and closes the lockfile handle.
#[derive(Debug)]
pub struct FileLockGuard {
    file: fs::File,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Returns the sibling `.lock` path for `path` (e.g. `vault.enc` -> `vault.enc.lock`).
pub fn lock_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// Acquires an exclusive cross-process advisory OS lock on `lock_path`, creating parent
/// directories (`0700`) and the lockfile (`0600` on Unix) if needed.
pub fn lock_file_exclusive(lock_path: &Path) -> Result<FileLockGuard> {
    if let Some(parent) = lock_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            ensure_dir_0700(parent)?;
        }
    }

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(lock_path)?;
    loop {
        match file.lock() {
            Ok(()) => break,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    let _ = set_file_perms_0600(lock_path);
    Ok(FileLockGuard { file })
}

/// Atomically writes `bytes` to `path` via a sibling temporary file created with `0600`
/// permissions on Unix, synced to disk, and renamed into place.
pub fn write_atomic_secure(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        CoreError::InvalidArgument(format!("path has no parent directory: {}", path.display()))
    })?;
    if !parent.as_os_str().is_empty() && !parent.exists() {
        ensure_dir_0700(parent)?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("pica");

    let mut suffix = [0u8; 8];
    OsRng.fill_bytes(&mut suffix);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", hex::encode(suffix)));

    let write_result = (|| -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        set_file_perms_0600(&tmp_path)?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }

    write_result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn paths_layout_and_dir_permissions() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("pica-home");
        let paths = AppPaths::from_root(&root);

        assert_eq!(paths.root(), root.as_path());
        assert_eq!(paths.config_file(), root.join("config.json"));
        assert_eq!(paths.usage_db(), root.join("usage.db"));
        assert_eq!(paths.vault_file(), root.join("vault.enc"));
        assert_eq!(paths.vault_key_file(), root.join("vault.key"));
        assert_eq!(paths.local_key_file(), root.join("local-key"));
        assert_eq!(paths.agents_dir(), root.join("agents"));
        assert_eq!(paths.backups_dir(), root.join("backups"));
        assert_eq!(paths.plugins_dir(), root.join("plugins"));
        assert_eq!(paths.icons_dir(), root.join("icons"));
        assert_eq!(paths.affinity_file(), root.join("affinity.json"));

        paths.ensure_dirs().expect("ensure_dirs");
        assert!(paths.root().is_dir());
        assert!(paths.agents_dir().is_dir());
        assert!(paths.backups_dir().is_dir());
        assert!(paths.plugins_dir().is_dir());
        assert!(paths.icons_dir().is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [
                paths.root().to_path_buf(),
                paths.agents_dir(),
                paths.backups_dir(),
                paths.plugins_dir(),
                paths.icons_dir(),
            ] {
                let mode = fs::metadata(&dir).expect("meta").permissions().mode() & 0o777;
                assert_eq!(mode, 0o700, "dir {} should be 0700", dir.display());
            }
        }
    }

    #[test]
    fn atomic_write_sets_0600_and_replaces_cleanly() {
        let tmp = TempDir::new().expect("tempdir");
        let target = tmp.path().join("state.json");
        write_atomic_secure(&target, b"first").expect("write 1");
        assert_eq!(fs::read(&target).expect("read 1"), b"first");

        write_atomic_secure(&target, b"second").expect("write 2");
        assert_eq!(fs::read(&target).expect("read 2"), b"second");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn atomic_write_allows_bare_relative_filename() {
        struct RemoveOnDrop(PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }

        let mut suffix = [0u8; 8];
        OsRng.fill_bytes(&mut suffix);
        let rel = PathBuf::from(format!(".pica-types-reltest-{}.json", hex::encode(suffix)));
        let _guard = RemoveOnDrop(rel.clone());

        write_atomic_secure(&rel, b"ok").expect("write bare relative file");
        assert_eq!(fs::read(&rel).expect("read bare relative file"), b"ok");
    }
}
