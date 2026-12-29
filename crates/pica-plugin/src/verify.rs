use std::collections::HashSet;
use std::fs::File;
use std::io::{ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use pica_types::PluginEntry;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::{PluginError, Result};

const READ_CHUNK_SIZE: usize = 64 * 1024;
const MAX_SHA256SUMS_BYTES: usize = 4 * 1024 * 1024;
const SHA256SUMS_FILENAME: &str = "SHA256SUMS";

/// Safely opens a regular, non-symlink file on disk and verifies its opened file descriptor
/// matches the initially inspected inode (`dev`/`ino` on Unix) to prevent stat-to-open TOCTOU.
fn open_verified_regular_file(path: &Path, label: &str) -> Result<File> {
    if path.as_os_str().is_empty() {
        return Err(PluginError::NotFound(format!("empty {label} path")));
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => PluginError::NotFound(path.display().to_string()),
        _ => PluginError::ProtocolError(format!(
            "unable to stat {label} '{}': {e}",
            path.display()
        )),
    })?;
    if meta.file_type().is_symlink() {
        return Err(PluginError::ProtocolError(format!(
            "{label} must not be a symlink: {}",
            path.display()
        )));
    }
    if !meta.is_file() {
        return Err(PluginError::NotFound(format!(
            "{label} path is not a regular file: {}",
            path.display()
        )));
    }

    let file = File::open(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => PluginError::NotFound(path.display().to_string()),
        _ => PluginError::ProtocolError(format!(
            "unable to open {label} '{}': {e}",
            path.display()
        )),
    })?;

    let fd_meta = file.metadata().map_err(|e| {
        PluginError::ProtocolError(format!(
            "unable to inspect opened {label} '{}': {e}",
            path.display()
        ))
    })?;
    if !fd_meta.is_file() {
        return Err(PluginError::ProtocolError(format!(
            "{label} changed type during verification: {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    if (meta.dev(), meta.ino()) != (fd_meta.dev(), fd_meta.ino()) {
        return Err(PluginError::ProtocolError(format!(
            "{label} changed during verification (TOCTOU detected): {}",
            path.display()
        )));
    }

    Ok(file)
}

/// Computes the lowercase hex SHA-256 digest of a regular file on disk.
///
/// Fail-closed invariants:
/// - Rejects missing paths with `PluginError::NotFound`.
/// - Rejects symlinks and non-regular files with `PluginError::ProtocolError` / `NotFound`.
/// - Verifies the opened file descriptor matches the initially inspected inode (`dev`/`ino`
///   on Unix) to prevent stat-to-open TOCTOU substitution.
pub fn compute_file_sha256(path: &Path) -> Result<String> {
    let mut file = open_verified_regular_file(path, "plugin executable")?;

    let mut hasher = Sha256::new();
    let mut buf = [0u8; READ_CHUNK_SIZE];
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            PluginError::ProtocolError(format!(
                "unable to read plugin binary '{}': {e}",
                path.display()
            ))
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }

    Ok(hex::encode(hasher.finalize()))
}

fn decode_sha256_bytes(hex_str: &str) -> Option<[u8; 32]> {
    if hex_str.len() != 64 {
        return None;
    }
    let decoded = hex::decode(hex_str).ok()?;
    let bytes: [u8; 32] = decoded.try_into().ok()?;
    Some(bytes)
}

/// Validates and normalizes a relative path entry from a `SHA256SUMS` manifest.
///
/// Strictly rejects empty paths, NUL bytes, backslashes, absolute paths, Windows prefixes,
/// and parent-directory (`..`) traversal components.
fn parse_safe_relative_path(raw: &str) -> Result<PathBuf> {
    if raw.is_empty() {
        return Err(PluginError::ProtocolError(
            "empty path in SHA256SUMS".to_string(),
        ));
    }
    if raw.contains('\0') {
        return Err(PluginError::ProtocolError(
            "NUL byte in SHA256SUMS path".to_string(),
        ));
    }
    if raw.contains('\\') {
        return Err(PluginError::ProtocolError(format!(
            "backslash not allowed in SHA256SUMS path: {raw}"
        )));
    }
    if raw.starts_with('/') {
        return Err(PluginError::ProtocolError(format!(
            "absolute path not allowed in SHA256SUMS: {raw}"
        )));
    }

    let mut normalized = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => normalized.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PluginError::ProtocolError(format!(
                    "disallowed path component in SHA256SUMS: {raw}"
                )));
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        return Err(PluginError::ProtocolError(format!(
            "invalid relative path in SHA256SUMS: {raw}"
        )));
    }

    Ok(normalized)
}

/// Parses a single non-empty, non-comment `SHA256SUMS` line of the form
/// `<64-hex-sha256>  <relative-path>` (or `<64-hex-sha256> *<relative-path>`).
fn parse_sha256sums_line(line: &str, line_no: usize) -> Result<(String, [u8; 32], PathBuf)> {
    if line.len() < 67 || !line.is_char_boundary(64) || !line.is_char_boundary(66) {
        return Err(PluginError::ProtocolError(format!(
            "malformed SHA256SUMS entry on line {line_no}"
        )));
    }

    let (digest_raw, rest) = line.split_at(64);
    let sep = &rest[..2];
    if sep != "  " && sep != " *" {
        return Err(PluginError::ProtocolError(format!(
            "malformed SHA256SUMS separator on line {line_no}"
        )));
    }

    let digest_lower = digest_raw.to_ascii_lowercase();
    let digest_bytes = decode_sha256_bytes(&digest_lower).ok_or_else(|| {
        PluginError::ProtocolError(format!(
            "invalid SHA-256 hex digest in SHA256SUMS on line {line_no}"
        ))
    })?;

    let rel_path = parse_safe_relative_path(&rest[2..])?;
    Ok((digest_lower, digest_bytes, rel_path))
}

/// Ensures no intermediate directory along `rel_path` under `base_dir` is a symlink.
fn verify_no_symlink_ancestors(base_dir: &Path, rel_path: &Path) -> Result<PathBuf> {
    let mut current = base_dir.to_path_buf();
    let components: Vec<_> = rel_path.components().collect();
    let last_idx = components.len().saturating_sub(1);

    for (idx, comp) in components.into_iter().enumerate() {
        let Component::Normal(seg) = comp else {
            return Err(PluginError::ProtocolError(format!(
                "disallowed path component in SHA256SUMS: {}",
                rel_path.display()
            )));
        };
        current.push(seg);
        let meta = std::fs::symlink_metadata(&current).map_err(|e| match e.kind() {
            ErrorKind::NotFound => PluginError::NotFound(current.display().to_string()),
            _ => PluginError::ProtocolError(format!(
                "unable to stat SHA256SUMS target '{}': {e}",
                current.display()
            )),
        })?;
        if meta.file_type().is_symlink() {
            return Err(PluginError::ProtocolError(format!(
                "SHA256SUMS target path must not traverse or point to a symlink: {}",
                current.display()
            )));
        }
        if idx < last_idx && !meta.is_dir() {
            return Err(PluginError::ProtocolError(format!(
                "SHA256SUMS parent component is not a directory: {}",
                current.display()
            )));
        }
    }

    Ok(current)
}

/// Verifies a sibling `SHA256SUMS` manifest in `exe_path.parent()` if one exists.
///
/// When `SHA256SUMS` is absent, returns `Ok(())` so standalone single-file plugins continue
/// to verify solely against `entry.sha256`. When present, every listed file is verified
/// fail-closed (no symlinks, no path traversal, safe `(dev, ino)` open, constant-time SHA-256)
/// and `entry.executable`'s filename MUST appear in `SHA256SUMS` with a digest matching
/// `entry.sha256`.
fn verify_sibling_sha256sums(
    entry: &PluginEntry,
    exe_path: &Path,
    expected_exe_hex: &str,
    expected_exe_bytes: &[u8; 32],
) -> Result<()> {
    let Some(parent_dir) = exe_path.parent() else {
        return Ok(());
    };
    let sums_path = parent_dir.join(SHA256SUMS_FILENAME);
    match std::fs::symlink_metadata(&sums_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(PluginError::ProtocolError(format!(
                    "plugin SHA256SUMS must not be a symlink: {}",
                    sums_path.display()
                )));
            }
            if !meta.is_file() {
                return Err(PluginError::ProtocolError(format!(
                    "plugin SHA256SUMS is not a regular file: {}",
                    sums_path.display()
                )));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(PluginError::ProtocolError(format!(
                "unable to stat plugin SHA256SUMS '{}': {e}",
                sums_path.display()
            )));
        }
    }

    let file = open_verified_regular_file(&sums_path, "plugin SHA256SUMS")?;
    let mut raw_bytes = Vec::new();
    file.take((MAX_SHA256SUMS_BYTES + 1) as u64)
        .read_to_end(&mut raw_bytes)
        .map_err(|e| {
            PluginError::ProtocolError(format!(
                "unable to read plugin SHA256SUMS '{}': {e}",
                sums_path.display()
            ))
        })?;
    if raw_bytes.len() > MAX_SHA256SUMS_BYTES {
        return Err(PluginError::ProtocolError(format!(
            "plugin SHA256SUMS exceeded maximum size of {MAX_SHA256SUMS_BYTES} bytes: {}",
            sums_path.display()
        )));
    }

    let content = String::from_utf8(raw_bytes).map_err(|e| {
        PluginError::ProtocolError(format!(
            "plugin SHA256SUMS '{}' is not valid UTF-8: {e}",
            sums_path.display()
        ))
    })?;

    let exe_filename = exe_path.file_name().ok_or_else(|| {
        PluginError::ProtocolError(format!(
            "unable to determine filename for plugin executable: {}",
            exe_path.display()
        ))
    })?;
    let exe_rel = Path::new(exe_filename);

    let mut seen_paths = HashSet::new();
    let mut exe_sums_digest: Option<(String, [u8; 32])> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed_start = line.trim_start();
        if trimmed_start.is_empty() || trimmed_start.starts_with('#') {
            continue;
        }

        let (expected_hex, expected_bytes, rel_path) = parse_sha256sums_line(line, idx + 1)?;
        if !seen_paths.insert(rel_path.clone()) {
            return Err(PluginError::ProtocolError(format!(
                "duplicate path '{}' in plugin SHA256SUMS",
                rel_path.display()
            )));
        }

        let target_path = verify_no_symlink_ancestors(parent_dir, &rel_path)?;
        let actual_hex = compute_file_sha256(&target_path)?;
        let actual_bytes = decode_sha256_bytes(&actual_hex).ok_or_else(|| {
            PluginError::ProtocolError("internal sha256 hex decode failure".to_string())
        })?;

        if !bool::from(expected_bytes.as_slice().ct_eq(actual_bytes.as_slice())) {
            return Err(PluginError::ChecksumMismatch {
                plugin_id: format!("{} ({})", entry.id, rel_path.display()),
                expected: expected_hex,
                actual: actual_hex,
            });
        }

        if rel_path.as_path() == exe_rel {
            exe_sums_digest = Some((expected_hex, expected_bytes));
        }
    }

    let Some((sums_exe_hex, sums_exe_bytes)) = exe_sums_digest else {
        return Err(PluginError::ChecksumMismatch {
            plugin_id: entry.id.clone(),
            expected: expected_exe_hex.to_string(),
            actual: format!(
                "<executable '{}' missing from SHA256SUMS>",
                exe_rel.display()
            ),
        });
    };

    if !bool::from(expected_exe_bytes.as_slice().ct_eq(sums_exe_bytes.as_slice())) {
        return Err(PluginError::ChecksumMismatch {
            plugin_id: entry.id.clone(),
            expected: expected_exe_hex.to_string(),
            actual: sums_exe_hex,
        });
    }

    Ok(())
}

/// Verifies a registered `PluginEntry`'s executable against its pinned SHA-256 digest,
/// and if a sibling `SHA256SUMS` file exists in the executable's directory, verifies the
/// entire listed plugin tree fail-closed.
///
/// Fail-closed invariants:
/// - Rejects missing or non-file executables (`PluginError::NotFound`).
/// - Rejects empty or malformed `sha256` hex strings (`PluginError::ChecksumMismatch`).
/// - Compares decoded 32-byte digests in constant time (`subtle::ConstantTimeEq`).
/// - When sibling `SHA256SUMS` exists, rejects path traversal, symlinks, missing/tampered
///   files, or executables omitted from / mismatched with `SHA256SUMS`.
pub fn verify_plugin_binary(entry: &PluginEntry) -> Result<()> {
    let exe_path = Path::new(&entry.executable);
    let actual_hex = compute_file_sha256(exe_path)?;

    let expected_trimmed = entry.sha256.trim().to_ascii_lowercase();
    if expected_trimmed.is_empty() {
        return Err(PluginError::ChecksumMismatch {
            plugin_id: entry.id.clone(),
            expected: "<empty>".to_string(),
            actual: actual_hex,
        });
    }

    let Some(expected_bytes) = decode_sha256_bytes(&expected_trimmed) else {
        return Err(PluginError::ChecksumMismatch {
            plugin_id: entry.id.clone(),
            expected: expected_trimmed,
            actual: actual_hex,
        });
    };

    let actual_bytes = decode_sha256_bytes(&actual_hex).ok_or_else(|| {
        PluginError::ProtocolError("internal sha256 hex decode failure".to_string())
    })?;

    if !bool::from(expected_bytes.as_slice().ct_eq(actual_bytes.as_slice())) {
        return Err(PluginError::ChecksumMismatch {
            plugin_id: entry.id.clone(),
            expected: expected_trimmed,
            actual: actual_hex,
        });
    }

    verify_sibling_sha256sums(entry, exe_path, &expected_trimmed, &expected_bytes)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn verify_rejects_missing_empty_and_tampered_binaries() {
        let tmp = TempDir::new().expect("tempdir");
        let bin = tmp.path().join("plugin.sh");
        fs::write(&bin, b"#!/bin/sh\necho ok\n").expect("write");

        let digest = compute_file_sha256(&bin).expect("sha256");
        assert_eq!(digest.len(), 64);

        let mut entry = PluginEntry {
            id: "test-plugin".to_string(),
            name: "Test".to_string(),
            executable: bin.to_string_lossy().to_string(),
            sha256: digest.clone(),
            enabled: true,
            providers: vec![],
            args: vec![],
        };
        assert!(verify_plugin_binary(&entry).is_ok());

        // Uppercase hex is normalized and accepted.
        entry.sha256 = digest.to_ascii_uppercase();
        assert!(verify_plugin_binary(&entry).is_ok());

        // Empty sha256 fails closed.
        entry.sha256 = String::new();
        assert!(matches!(
            verify_plugin_binary(&entry),
            Err(PluginError::ChecksumMismatch { .. })
        ));

        // Tampered binary fails closed.
        entry.sha256 = digest;
        fs::write(&bin, b"#!/bin/sh\necho tampered\n").expect("tamper");
        assert!(matches!(
            verify_plugin_binary(&entry),
            Err(PluginError::ChecksumMismatch { .. })
        ));

        // Missing executable fails closed.
        entry.executable = tmp.path().join("missing.sh").to_string_lossy().to_string();
        assert!(matches!(
            verify_plugin_binary(&entry),
            Err(PluginError::NotFound(_))
        ));
    }
}
