use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use pica_types::{ensure_dir_0700, lock_file_exclusive, write_atomic_secure, AppPaths, FileLockGuard};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::types::validate_agent_id;

/// Original existence (and optional raw snapshot) of an agent configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashedFile {
    pub path: PathBuf,
    pub existed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_content: Option<String>,
}

/// Original existence and serialized value of a single configuration field or section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StashedField {
    pub existed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

impl StashedField {
    pub fn absent() -> Self {
        Self {
            existed: false,
            value: None,
        }
    }

    pub fn present(value: serde_json::Value) -> Self {
        Self {
            existed: true,
            value: Some(value),
        }
    }

    pub fn from_option(opt: Option<serde_json::Value>) -> Self {
        match opt {
            Some(v) => Self::present(v),
            None => Self::absent(),
        }
    }
}

/// Lossless backup payload persisted before first mutation of an agent's configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackupRecord {
    pub agent_id: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub files: Vec<StashedFile>,
    #[serde(default)]
    pub fields: BTreeMap<String, StashedField>,
}

impl BackupRecord {
    pub fn new(agent_id: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            created_at: Utc::now(),
            files: Vec::new(),
            fields: BTreeMap::new(),
        }
    }

    pub fn stash_file(&mut self, path: impl Into<PathBuf>, existed: bool) {
        self.files.push(StashedFile {
            path: path.into(),
            existed,
            raw_content: None,
        });
    }

    pub fn stash_field(&mut self, key: impl Into<String>, value: Option<serde_json::Value>) {
        self.fields
            .insert(key.into(), StashedField::from_option(value));
    }

    pub fn stash_bool(&mut self, key: impl Into<String>, value: bool) {
        self.stash_field(key, Some(serde_json::Value::Bool(value)));
    }

    pub fn file_existed(&self, path: &Path) -> Option<bool> {
        self.files
            .iter()
            .find(|f| f.path == path)
            .map(|f| f.existed)
    }

    pub fn field(&self, key: &str) -> Option<&StashedField> {
        self.fields.get(key)
    }

    /// Returns `true` when a stashed boolean field is explicitly `false`.
    pub fn field_is_false(&self, key: &str) -> bool {
        self.field(key)
            .and_then(|f| f.value.as_ref())
            .and_then(serde_json::Value::as_bool)
            == Some(false)
    }
}

/// Manages atomic `0600` per-agent backup records under `paths.backups_dir()`.
///
/// Guarantees that once an agent is wired, subsequent model switches NEVER overwrite
/// the original stashed user configuration.
#[derive(Debug, Clone)]
pub struct BackupStore {
    backups_dir: PathBuf,
}

impl BackupStore {
    pub fn new(paths: &AppPaths) -> Self {
        Self {
            backups_dir: paths.backups_dir(),
        }
    }

    pub fn backups_dir(&self) -> &Path {
        &self.backups_dir
    }

    pub fn backup_path(&self, agent_id: &str) -> Result<PathBuf> {
        validate_agent_id(agent_id)?;
        Ok(self.backups_dir.join(format!("{agent_id}.json")))
    }

    /// Acquires an exclusive advisory OS lock scoped to `agent_id`.
    ///
    /// Serializes concurrent backup/wire/disconnect/sync mutations across CLI and Web/daemon
    /// processes. The directory is ensured with `0700` permissions on Unix.
    pub fn lock_agent(&self, agent_id: &str) -> Result<FileLockGuard> {
        validate_agent_id(agent_id)?;
        ensure_dir_0700(&self.backups_dir)?;
        let lock_path = self.backups_dir.join(format!("{agent_id}.lock"));
        Ok(lock_file_exclusive(&lock_path)?)
    }

    pub fn exists(&self, agent_id: &str) -> Result<bool> {
        Ok(self.backup_path(agent_id)?.exists())
    }

    pub fn load(&self, agent_id: &str) -> Result<Option<BackupRecord>> {
        let path = self.backup_path(agent_id)?;
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        let record: BackupRecord = serde_json::from_str(&raw)?;
        Ok(Some(record))
    }

    /// Atomically writes (or replaces) the backup record with `0600` permissions.
    pub fn save(&self, record: &BackupRecord) -> Result<()> {
        let path = self.backup_path(&record.agent_id)?;
        ensure_dir_0700(&self.backups_dir)?;
        let bytes = serde_json::to_vec_pretty(record)?;
        write_atomic_secure(&path, &bytes)?;
        Ok(())
    }

    /// Saves `record` ONLY if no backup file currently exists for `record.agent_id`.
    ///
    /// Returns `Ok(true)` if a new backup was written, or `Ok(false)` if an existing
    /// backup was preserved intact.
    pub fn save_if_absent(&self, record: &BackupRecord) -> Result<bool> {
        let path = self.backup_path(&record.agent_id)?;
        if path.exists() {
            return Ok(false);
        }
        self.save(record)?;
        Ok(true)
    }

    /// Deletes the backup file for `agent_id` if present.
    pub fn remove(&self, agent_id: &str) -> Result<()> {
        let path = self.backup_path(agent_id)?;
        if path.exists() {
            fs::remove_file(&path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn backup_store_preserves_first_snapshot_across_rewires_and_sets_0600() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica"));
        let store = BackupStore::new(&paths);

        let mut first = BackupRecord::new("claude-code");
        first.stash_field("model", Some(json!("claude-3-5-sonnet")));
        assert!(store.save_if_absent(&first).expect("save first"));

        let mut second = BackupRecord::new("claude-code");
        second.stash_field("model", Some(json!("pica-switched-model")));
        assert!(!store.save_if_absent(&second).expect("preserve first"));

        let loaded = store
            .load("claude-code")
            .expect("load")
            .expect("record exists");
        assert_eq!(
            loaded.field("model").and_then(|f| f.value.as_ref()),
            Some(&json!("claude-3-5-sonnet"))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = store.backup_path("claude-code").expect("path");
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        store.remove("claude-code").expect("remove");
        assert!(!store.exists("claude-code").expect("exists"));
    }

    #[test]
    fn backup_store_rejects_path_traversal_agent_ids() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());
        let store = BackupStore::new(&paths);
        assert!(store.backup_path("../escape").is_err());
        assert!(store.backup_path("a/b").is_err());
        assert!(store.backup_path("").is_err());
    }
}
