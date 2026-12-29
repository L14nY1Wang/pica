use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::SystemTime;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{CoreError, Result};
use crate::paths::{
    ensure_dir_0700, lock_file_exclusive, lock_path_for, set_file_perms_0600, write_atomic_secure,
    AppPaths,
};

/// Keychain service identifier strictly owned by `pica`.
/// `pica` NEVER reads keychain items belonging to any other service or application.
pub const KEYCHAIN_SERVICE: &str = "ai.pica.secrets";

const VAULT_VERSION: u32 = 1;
const KDF_RAW: &str = "raw";
const KDF_ARGON2ID: &str = "argon2id";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

type SecretMap = BTreeMap<String, Zeroizing<String>>;

/// Abstraction over local secret storage backends (OS Keychain, encrypted file vault, or memory).
pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<Zeroizing<String>>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn delete(&self, key: &str) -> Result<()>;
    fn list_keys(&self) -> Result<Vec<String>>;
    fn backend_name(&self) -> &'static str;

    /// Fast-path lookup served directly from an up-to-date in-memory cache without
    /// slow decryption or OS keychain IPC. Returns `None` when callers should fall back
    /// to [`Self::get`] on a blocking thread pool.
    fn get_fast(&self, _key: &str) -> Option<Result<Option<Zeroizing<String>>>> {
        None
    }
}

fn validate_secret_key(key: &str) -> Result<()> {
    if key.is_empty() || key.len() > 256 {
        return Err(CoreError::InvalidArgument(
            "secret key name must be between 1 and 256 bytes".to_string(),
        ));
    }
    if key.bytes().any(|b| b == 0 || b < 0x20) {
        return Err(CoreError::InvalidArgument(
            "secret key name contains invalid control characters".to_string(),
        ));
    }
    Ok(())
}

fn env_truthy(var: &str) -> bool {
    std::env::var(var)
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

#[derive(Debug, Serialize, Deserialize)]
struct VaultEnvelope {
    version: u32,
    kdf: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    salt_b64: Option<String>,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VaultKdf {
    RawKeyfile,
    Argon2id,
}

impl VaultKdf {
    fn as_str(&self) -> &'static str {
        match self {
            Self::RawKeyfile => KDF_RAW,
            Self::Argon2id => KDF_ARGON2ID,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    ino: u64,
}

struct VaultCache {
    stamp: Option<FileStamp>,
    entries: SecretMap,
    #[cfg(test)]
    decrypt_count: usize,
}

impl VaultCache {
    fn empty() -> Self {
        Self {
            stamp: None,
            entries: BTreeMap::new(),
            #[cfg(test)]
            decrypt_count: 0,
        }
    }
}

/// AES-256-GCM encrypted file vault (`vault.enc` with `0600` permissions).
///
/// Supports two key modes:
/// 1. Passphrase mode via `PICA_VAULT_PASSPHRASE` (Argon2id KDF with persisted random salt).
/// 2. Keyfile mode via auto-generated 32-byte random key in `vault.key` (`0600` permissions).
pub struct EncryptedFileVault {
    vault_path: PathBuf,
    lock_path: PathBuf,
    kdf: VaultKdf,
    salt: Option<[u8; SALT_LEN]>,
    master_key: Zeroizing<[u8; KEY_LEN]>,
    cache: RwLock<VaultCache>,
}

impl fmt::Debug for EncryptedFileVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncryptedFileVault")
            .field("vault_path", &self.vault_path)
            .field("kdf", &self.kdf.as_str())
            .finish_non_exhaustive()
    }
}

impl EncryptedFileVault {
    /// Opens the vault using `AppPaths`. Uses `PICA_VAULT_PASSPHRASE` if set and non-empty;
    /// otherwise uses the keyfile at `paths.vault_key_file()`.
    pub fn open(paths: &AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        if let Ok(pass) = std::env::var("PICA_VAULT_PASSPHRASE") {
            let pass = Zeroizing::new(pass);
            if !pass.is_empty() {
                return Self::open_with_passphrase(paths.vault_file(), &pass);
            }
        }
        Self::open_with_keyfile(paths.vault_file(), paths.vault_key_file())
    }

    /// Opens (or initializes) a keyfile-backed vault using a 32-byte key stored at `key_path`.
    pub fn open_with_keyfile(vault_path: PathBuf, key_path: PathBuf) -> Result<Self> {
        let lock_path = lock_path_for(&vault_path);
        let _file_lock = lock_file_exclusive(&lock_path)?;

        if let Some(parent) = key_path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                ensure_dir_0700(parent)?;
            }
        }

        let master_key = if key_path.exists() {
            load_keyfile(&key_path)?
        } else {
            if vault_path.exists() {
                return Err(CoreError::Crypto(
                    "vault file exists but vault.key is missing; refusing to overwrite".to_string(),
                ));
            }
            create_or_load_keyfile(&key_path)?
        };

        let vault = Self {
            vault_path,
            lock_path,
            kdf: VaultKdf::RawKeyfile,
            salt: None,
            master_key,
            cache: RwLock::new(VaultCache::empty()),
        };

        // Fail-closed: verify existing vault decrypts cleanly on open and prime cache.
        if vault.vault_path.exists() {
            let (stamp, entries) = vault.read_map_under_file_lock()?;
            let mut cache = vault.write_cache()?;
            cache.stamp = stamp;
            cache.entries = entries;
            #[cfg(test)]
            {
                cache.decrypt_count += 1;
            }
        }

        Ok(vault)
    }

    /// Opens (or initializes) a passphrase-backed vault using Argon2id key derivation.
    pub fn open_with_passphrase(vault_path: PathBuf, passphrase: &str) -> Result<Self> {
        if passphrase.is_empty() {
            return Err(CoreError::InvalidArgument(
                "vault passphrase must not be empty".to_string(),
            ));
        }

        let lock_path = lock_path_for(&vault_path);
        let _file_lock = lock_file_exclusive(&lock_path)?;

        let existed = vault_path.exists();
        let salt = if existed {
            set_file_perms_0600(&vault_path)?;
            let env = read_envelope(&vault_path)?;
            if env.version != VAULT_VERSION {
                return Err(CoreError::Crypto(format!(
                    "unsupported vault version: {}",
                    env.version
                )));
            }
            if env.kdf != KDF_ARGON2ID {
                return Err(CoreError::Crypto(format!(
                    "vault uses kdf '{}', not passphrase-based '{KDF_ARGON2ID}'",
                    env.kdf
                )));
            }
            decode_salt(env.salt_b64.as_deref())?
        } else {
            let mut s = [0u8; SALT_LEN];
            OsRng.fill_bytes(&mut s);
            s
        };

        let master_key = derive_argon2id_key(passphrase.as_bytes(), &salt)?;
        let vault = Self {
            vault_path,
            lock_path,
            kdf: VaultKdf::Argon2id,
            salt: Some(salt),
            master_key,
            cache: RwLock::new(VaultCache::empty()),
        };

        if existed {
            // Fail-closed: verify passphrase actually decrypts existing vault and prime cache.
            let (stamp, entries) = vault.read_map_under_file_lock()?;
            let mut cache = vault.write_cache()?;
            cache.stamp = stamp;
            cache.entries = entries;
            #[cfg(test)]
            {
                cache.decrypt_count += 1;
            }
        } else {
            // Persist an empty encrypted vault under the cross-process lock so concurrent
            // initializers converge on the same KDF salt instead of generating conflicting salts.
            let empty = BTreeMap::new();
            let stamp = vault.write_map_under_file_lock(&empty)?;
            let mut cache = vault.write_cache()?;
            cache.stamp = Some(stamp);
            cache.entries = empty;
        }

        Ok(vault)
    }

    fn read_cache(&self) -> Result<RwLockReadGuard<'_, VaultCache>> {
        self.cache
            .read()
            .map_err(|_| CoreError::SecretStore("vault rwlock poisoned".to_string()))
    }

    fn write_cache(&self) -> Result<RwLockWriteGuard<'_, VaultCache>> {
        self.cache
            .write()
            .map_err(|_| CoreError::SecretStore("vault rwlock poisoned".to_string()))
    }

    #[cfg(test)]
    fn lock_cache(&self) -> Result<RwLockReadGuard<'_, VaultCache>> {
        self.read_cache()
    }

    fn ensure_fresh_cache(&self, cache: &mut VaultCache) -> Result<()> {
        let disk_stamp = stat_file_stamp(&self.vault_path)?;
        if cache.stamp == disk_stamp {
            return Ok(());
        }
        let _file_lock = lock_file_exclusive(&self.lock_path)?;
        self.refresh_cache_under_file_lock(cache)
    }

    fn refresh_cache_under_file_lock(&self, cache: &mut VaultCache) -> Result<()> {
        let disk_stamp = stat_file_stamp(&self.vault_path)?;
        if cache.stamp == disk_stamp {
            return Ok(());
        }
        let (fresh_stamp, fresh_entries) = self.read_map_under_file_lock()?;
        #[cfg(test)]
        if fresh_stamp.is_some() {
            cache.decrypt_count += 1;
        }
        cache.stamp = fresh_stamp;
        cache.entries = fresh_entries;
        Ok(())
    }

    fn read_map_under_file_lock(&self) -> Result<(Option<FileStamp>, SecretMap)> {
        if !self.vault_path.exists() {
            return Ok((None, BTreeMap::new()));
        }

        set_file_perms_0600(&self.vault_path)?;
        let mut file = fs::File::open(&self.vault_path)?;
        let stamp = stamp_from_metadata(&file.metadata()?);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;

        let env: VaultEnvelope = serde_json::from_slice(&bytes)
            .map_err(|e| CoreError::Crypto(format!("invalid vault envelope: {e}")))?;
        if env.version != VAULT_VERSION {
            return Err(CoreError::Crypto(format!(
                "unsupported vault version: {}",
                env.version
            )));
        }
        if env.kdf != self.kdf.as_str() {
            return Err(CoreError::Crypto(format!(
                "vault kdf mismatch: file uses '{}', opened with '{}'",
                env.kdf,
                self.kdf.as_str()
            )));
        }

        let nonce_bytes = B64
            .decode(env.nonce_b64.as_bytes())
            .map_err(|e| CoreError::Crypto(format!("invalid vault nonce encoding: {e}")))?;
        if nonce_bytes.len() != NONCE_LEN {
            return Err(CoreError::Crypto("invalid vault nonce length".to_string()));
        }

        let ciphertext = B64
            .decode(env.ciphertext_b64.as_bytes())
            .map_err(|e| CoreError::Crypto(format!("invalid vault ciphertext encoding: {e}")))?;

        let cipher = Aes256Gcm::new_from_slice(&self.master_key[..])
            .map_err(|e| CoreError::Crypto(format!("invalid vault cipher key: {e}")))?;
        let nonce = Nonce::from_slice(&nonce_bytes);

        let plaintext = Zeroizing::new(
            cipher
                .decrypt(nonce, ciphertext.as_ref())
                .map_err(|_| {
                    CoreError::Crypto(
                        "failed to decrypt vault (wrong key or tampered data)".to_string(),
                    )
                })?,
        );

        let raw_map: BTreeMap<String, String> = serde_json::from_slice(&plaintext)
            .map_err(|e| CoreError::Crypto(format!("corrupted vault payload: {e}")))?;

        let mut secure_map = BTreeMap::new();
        for (k, v) in raw_map {
            secure_map.insert(k, Zeroizing::new(v));
        }
        Ok((Some(stamp), secure_map))
    }

    fn write_map_under_file_lock(&self, map: &SecretMap) -> Result<FileStamp> {
        let borrowed: BTreeMap<&str, &str> = map
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let plaintext = Zeroizing::new(serde_json::to_vec(&borrowed)?);

        let mut nonce_bytes = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce_bytes);

        let cipher = Aes256Gcm::new_from_slice(&self.master_key[..])
            .map_err(|e| CoreError::Crypto(format!("invalid vault cipher key: {e}")))?;
        let nonce = Nonce::from_slice(&nonce_bytes);

        let ciphertext = cipher
            .encrypt(nonce, plaintext.as_ref())
            .map_err(|_| CoreError::Crypto("failed to encrypt vault payload".to_string()))?;

        let env = VaultEnvelope {
            version: VAULT_VERSION,
            kdf: self.kdf.as_str().to_string(),
            salt_b64: self.salt.map(|s| B64.encode(s)),
            nonce_b64: B64.encode(nonce_bytes),
            ciphertext_b64: B64.encode(ciphertext),
        };

        let encoded = serde_json::to_vec_pretty(&env)?;
        write_atomic_secure(&self.vault_path, &encoded)?;
        let meta = fs::metadata(&self.vault_path)?;
        Ok(stamp_from_metadata(&meta))
    }
}

impl SecretStore for EncryptedFileVault {
    fn get_fast(&self, key: &str) -> Option<Result<Option<Zeroizing<String>>>> {
        if let Err(err) = validate_secret_key(key) {
            return Some(Err(err));
        }
        let Ok(disk_stamp) = stat_file_stamp(&self.vault_path) else {
            return None;
        };
        let Ok(cache) = self.cache.try_read() else {
            return None;
        };
        if cache.stamp == disk_stamp {
            Some(Ok(cache.entries.get(key).cloned()))
        } else {
            None
        }
    }

    fn get(&self, key: &str) -> Result<Option<Zeroizing<String>>> {
        validate_secret_key(key)?;
        let disk_stamp = stat_file_stamp(&self.vault_path)?;
        {
            let cache = self.read_cache()?;
            if cache.stamp == disk_stamp {
                return Ok(cache.entries.get(key).cloned());
            }
        }
        let mut cache = self.write_cache()?;
        self.ensure_fresh_cache(&mut cache)?;
        Ok(cache.entries.get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        validate_secret_key(key)?;
        let mut cache = self.write_cache()?;
        let _file_lock = lock_file_exclusive(&self.lock_path)?;
        self.refresh_cache_under_file_lock(&mut cache)?;
        let mut next = cache.entries.clone();
        next.insert(key.to_string(), Zeroizing::new(value.to_string()));
        let new_stamp = self.write_map_under_file_lock(&next)?;
        cache.entries = next;
        cache.stamp = Some(new_stamp);
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        validate_secret_key(key)?;
        let mut cache = self.write_cache()?;
        let _file_lock = lock_file_exclusive(&self.lock_path)?;
        self.refresh_cache_under_file_lock(&mut cache)?;
        if cache.entries.contains_key(key) {
            let mut next = cache.entries.clone();
            next.remove(key);
            let new_stamp = self.write_map_under_file_lock(&next)?;
            cache.entries = next;
            cache.stamp = Some(new_stamp);
        }
        Ok(())
    }

    fn list_keys(&self) -> Result<Vec<String>> {
        let disk_stamp = stat_file_stamp(&self.vault_path)?;
        {
            let cache = self.read_cache()?;
            if cache.stamp == disk_stamp {
                return Ok(cache.entries.keys().cloned().collect());
            }
        }
        let mut cache = self.write_cache()?;
        self.ensure_fresh_cache(&mut cache)?;
        Ok(cache.entries.keys().cloned().collect())
    }

    fn backend_name(&self) -> &'static str {
        "encrypted-file-vault"
    }
}

fn stamp_from_metadata(meta: &fs::Metadata) -> FileStamp {
    FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
        #[cfg(unix)]
        ino: {
            use std::os::unix::fs::MetadataExt;
            meta.ino()
        },
    }
}

fn stat_file_stamp(path: &Path) -> Result<Option<FileStamp>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(stamp_from_metadata(&meta))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn read_envelope(path: &Path) -> Result<VaultEnvelope> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes)
        .map_err(|e| CoreError::Crypto(format!("invalid vault envelope: {e}")))
}

fn create_or_load_keyfile(key_path: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    if key_path.exists() {
        return load_keyfile(key_path);
    }
    let mut raw = Zeroizing::new([0u8; KEY_LEN]);
    OsRng.fill_bytes(&mut raw[..]);
    let encoded = Zeroizing::new(hex::encode(&raw[..]));
    write_atomic_secure(key_path, encoded.as_bytes())?;
    Ok(raw)
}

fn load_keyfile(path: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    set_file_perms_0600(path)?;
    let text = Zeroizing::new(fs::read_to_string(path)?);
    let trimmed = text.trim();
    let decoded = Zeroizing::new(
        hex::decode(trimmed)
            .map_err(|e| CoreError::Crypto(format!("invalid vault.key encoding: {e}")))?,
    );
    if decoded.len() != KEY_LEN {
        return Err(CoreError::Crypto(format!(
            "invalid vault.key length: expected {KEY_LEN} bytes, got {}",
            decoded.len()
        )));
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&decoded);
    Ok(key)
}

fn decode_salt(salt_b64: Option<&str>) -> Result<[u8; SALT_LEN]> {
    let raw_b64 = salt_b64.ok_or_else(|| {
        CoreError::Crypto("passphrase-encrypted vault is missing KDF salt".to_string())
    })?;
    let bytes = B64
        .decode(raw_b64.as_bytes())
        .map_err(|e| CoreError::Crypto(format!("invalid vault salt encoding: {e}")))?;
    if bytes.len() != SALT_LEN {
        return Err(CoreError::Crypto("invalid vault salt length".to_string()));
    }
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&bytes);
    Ok(salt)
}

fn derive_argon2id_key(passphrase: &[u8], salt: &[u8; SALT_LEN]) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::default());
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    argon2
        .hash_password_into(passphrase, salt, &mut key[..])
        .map_err(|e| CoreError::Crypto(format!("argon2id key derivation failed: {e}")))?;
    Ok(key)
}

struct KeychainCache {
    stamp: Option<FileStamp>,
    entries: BTreeMap<String, Zeroizing<String>>,
}

impl KeychainCache {
    fn new(stamp: Option<FileStamp>) -> Self {
        Self {
            stamp,
            entries: BTreeMap::new(),
        }
    }

    fn get_if_fresh(&self, key: &str, disk_stamp: Option<FileStamp>) -> Option<Zeroizing<String>> {
        if self.stamp == disk_stamp {
            self.entries.get(key).cloned()
        } else {
            None
        }
    }

    fn reconcile_stamp(&mut self, disk_stamp: Option<FileStamp>) {
        if self.stamp != disk_stamp {
            self.entries.clear();
            self.stamp = disk_stamp;
        }
    }
}

/// OS Keychain secret store strictly scoped to service `"ai.pica.secrets"`.
///
/// Maintains a non-sensitive key-name index (`keychain-index.json`, `0600`) to support `list_keys()`
/// without ever storing secret values on disk or scanning other applications' keychain entries.
pub struct KeychainSecretStore {
    index_path: PathBuf,
    lock_path: PathBuf,
    lock: Mutex<()>,
    cache: RwLock<KeychainCache>,
}

impl fmt::Debug for KeychainSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeychainSecretStore")
            .field("service", &KEYCHAIN_SERVICE)
            .field("index_path", &self.index_path)
            .finish()
    }
}

impl KeychainSecretStore {
    /// Opens the OS Keychain store and probes availability under `"ai.pica.secrets"`.
    pub fn open(paths: &AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        let index_path = paths.keychain_index_file();
        if let Some(parent) = index_path.parent() {
            ensure_dir_0700(parent)?;
        }

        // Probe keychain accessibility without writing any item or touching other apps' entries.
        let probe = keyring::Entry::new(KEYCHAIN_SERVICE, "__pica_availability_probe__")
            .map_err(|e| CoreError::SecretStore(format!("keychain init failed: {e}")))?;
        match probe.get_password() {
            Ok(_) | Err(keyring::Error::NoEntry) => {}
            Err(e) => {
                return Err(CoreError::SecretStore(format!(
                    "keychain unavailable: {e}"
                )));
            }
        }

        let initial_stamp = stat_file_stamp(&index_path)?;
        let lock_path = lock_path_for(&index_path);
        Ok(Self {
            index_path,
            lock_path,
            lock: Mutex::new(()),
            cache: RwLock::new(KeychainCache::new(initial_stamp)),
        })
    }

    fn read_index_locked(&self) -> Result<BTreeSet<String>> {
        if !self.index_path.exists() {
            return Ok(BTreeSet::new());
        }
        let raw = fs::read_to_string(&self.index_path)?;
        let keys: BTreeSet<String> = serde_json::from_str(&raw)?;
        Ok(keys)
    }

    fn write_index_locked(&self, keys: &BTreeSet<String>) -> Result<FileStamp> {
        let encoded = serde_json::to_vec_pretty(keys)?;
        write_atomic_secure(&self.index_path, &encoded)?;
        let meta = fs::metadata(&self.index_path)?;
        Ok(stamp_from_metadata(&meta))
    }
}

impl SecretStore for KeychainSecretStore {
    fn get_fast(&self, key: &str) -> Option<Result<Option<Zeroizing<String>>>> {
        if let Err(err) = validate_secret_key(key) {
            return Some(Err(err));
        }
        let Ok(pre_stamp) = stat_file_stamp(&self.index_path) else {
            return None;
        };
        let Ok(guard) = self.cache.try_read() else {
            return None;
        };
        guard.get_if_fresh(key, pre_stamp).map(|v| Ok(Some(v)))
    }

    fn get(&self, key: &str) -> Result<Option<Zeroizing<String>>> {
        validate_secret_key(key)?;
        let pre_stamp = stat_file_stamp(&self.index_path)?;
        if let Ok(guard) = self.cache.read() {
            if let Some(cached) = guard.get_if_fresh(key, pre_stamp) {
                return Ok(Some(cached));
            }
        }

        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, key)
            .map_err(|e| CoreError::SecretStore(format!("keychain entry error: {e}")))?;
        let result = match entry.get_password() {
            Ok(secret) => Some(Zeroizing::new(secret)),
            Err(keyring::Error::NoEntry) => None,
            Err(e) => {
                return Err(CoreError::SecretStore(format!(
                    "keychain get failed: {e}"
                )));
            }
        };

        let post_stamp = stat_file_stamp(&self.index_path)?;
        if let Ok(mut guard) = self.cache.write() {
            guard.reconcile_stamp(post_stamp);
            if pre_stamp == post_stamp {
                match &result {
                    Some(z) => {
                        guard.entries.insert(key.to_string(), z.clone());
                    }
                    None => {
                        guard.entries.remove(key);
                    }
                }
            }
        }
        Ok(result)
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        validate_secret_key(key)?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| CoreError::SecretStore("keychain index mutex poisoned".to_string()))?;
        let _file_lock = lock_file_exclusive(&self.lock_path)?;
        let pre_stamp = stat_file_stamp(&self.index_path)?;

        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, key)
            .map_err(|e| CoreError::SecretStore(format!("keychain entry error: {e}")))?;
        entry
            .set_password(value)
            .map_err(|e| CoreError::SecretStore(format!("keychain set failed: {e}")))?;

        let mut index = self.read_index_locked()?;
        index.insert(key.to_string());
        let new_stamp = self.write_index_locked(&index)?;

        if let Ok(mut guard) = self.cache.write() {
            guard.reconcile_stamp(pre_stamp);
            guard
                .entries
                .insert(key.to_string(), Zeroizing::new(value.to_string()));
            guard.stamp = Some(new_stamp);
        }
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        validate_secret_key(key)?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| CoreError::SecretStore("keychain index mutex poisoned".to_string()))?;
        let _file_lock = lock_file_exclusive(&self.lock_path)?;
        let pre_stamp = stat_file_stamp(&self.index_path)?;

        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, key)
            .map_err(|e| CoreError::SecretStore(format!("keychain entry error: {e}")))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => {
                return Err(CoreError::SecretStore(format!(
                    "keychain delete failed: {e}"
                )));
            }
        }

        let mut index = self.read_index_locked()?;
        let final_stamp = if index.remove(key) {
            Some(self.write_index_locked(&index)?)
        } else {
            pre_stamp
        };

        if let Ok(mut guard) = self.cache.write() {
            guard.reconcile_stamp(pre_stamp);
            guard.entries.remove(key);
            guard.stamp = final_stamp;
        }
        Ok(())
    }

    fn list_keys(&self) -> Result<Vec<String>> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| CoreError::SecretStore("keychain index mutex poisoned".to_string()))?;
        let _file_lock = lock_file_exclusive(&self.lock_path)?;
        let index = self.read_index_locked()?;
        Ok(index.into_iter().collect())
    }

    fn backend_name(&self) -> &'static str {
        "keychain"
    }
}

/// Deterministic in-memory secret store for tests.
#[derive(Default)]
pub struct MemorySecretStore {
    entries: RwLock<BTreeMap<String, Zeroizing<String>>>,
}

impl fmt::Debug for MemorySecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.entries.read().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("MemorySecretStore")
            .field("entry_count", &count)
            .finish()
    }
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemorySecretStore {
    fn get_fast(&self, key: &str) -> Option<Result<Option<Zeroizing<String>>>> {
        Some(self.get(key))
    }

    fn get(&self, key: &str) -> Result<Option<Zeroizing<String>>> {
        validate_secret_key(key)?;
        let guard = self
            .entries
            .read()
            .map_err(|_| CoreError::SecretStore("memory store lock poisoned".to_string()))?;
        Ok(guard.get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        validate_secret_key(key)?;
        let mut guard = self
            .entries
            .write()
            .map_err(|_| CoreError::SecretStore("memory store lock poisoned".to_string()))?;
        guard.insert(key.to_string(), Zeroizing::new(value.to_string()));
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        validate_secret_key(key)?;
        let mut guard = self
            .entries
            .write()
            .map_err(|_| CoreError::SecretStore("memory store lock poisoned".to_string()))?;
        guard.remove(key);
        Ok(())
    }

    fn list_keys(&self) -> Result<Vec<String>> {
        let guard = self
            .entries
            .read()
            .map_err(|_| CoreError::SecretStore("memory store lock poisoned".to_string()))?;
        Ok(guard.keys().cloned().collect())
    }

    fn backend_name(&self) -> &'static str {
        "memory"
    }
}

/// Returns `true` when the current host and environment select `EncryptedFileVault`
/// rather than OS `KeychainSecretStore`.
pub fn uses_encrypted_vault_backend() -> bool {
    if cfg!(not(target_os = "macos")) {
        return true;
    }
    let force_vault = env_truthy("PICA_NO_KEYCHAIN")
        || env_truthy("PICA_VAULT_ONLY")
        || std::env::var("PICA_VAULT_PASSPHRASE")
            .map(|v| !v.is_empty())
            .unwrap_or(false);
    !env_truthy("PICA_USE_KEYCHAIN") || force_vault
}

/// Opens the appropriate `SecretStore` backend for this host and environment.
///
/// Defaults to `EncryptedFileVault` (AES-256-GCM with `0600` keyfile or `PICA_VAULT_PASSPHRASE`)
/// so unsigned / locally compiled macOS binaries never trigger repetitive Login Keychain password
/// prompts. Set `PICA_USE_KEYCHAIN=1` on macOS to opt in to `KeychainSecretStore` (unless
/// `PICA_NO_KEYCHAIN=1`, `PICA_VAULT_ONLY=1`, or `PICA_VAULT_PASSPHRASE` is set).
///
/// If Keychain was requested and fails while `keychain-index.json` already exists without a
/// `vault.enc`, returns the error instead of silently creating an empty file vault (preventing
/// split-brain secret storage).
pub fn open_secret_store(paths: &AppPaths) -> Result<Arc<dyn SecretStore>> {
    open_secret_store_inner(paths, !uses_encrypted_vault_backend(), KeychainSecretStore::open)
}

fn open_secret_store_inner<F>(
    paths: &AppPaths,
    use_keychain: bool,
    open_keychain: F,
) -> Result<Arc<dyn SecretStore>>
where
    F: FnOnce(&AppPaths) -> Result<KeychainSecretStore>,
{
    if use_keychain {
        match open_keychain(paths) {
            Ok(kc) => return Ok(Arc::new(kc)),
            Err(err) => {
                if paths.keychain_index_file().exists() && !paths.vault_file().exists() {
                    return Err(err);
                }
                tracing::warn!(
                    error = %err,
                    "OS Keychain unavailable; falling back to encrypted file vault"
                );
            }
        }
    }

    Ok(Arc::new(EncryptedFileVault::open(paths)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn memory_secret_store_crud_and_debug_redaction() {
        let store = MemorySecretStore::new();
        assert_eq!(store.backend_name(), "memory");
        assert!(store.list_keys().expect("list").is_empty());

        store.set("provider:openai:default", "sk-test-secret-123").expect("set");
        assert_eq!(
            store.get("provider:openai:default").expect("get").as_deref().map(String::as_str),
            Some("sk-test-secret-123")
        );
        assert_eq!(
            store.list_keys().expect("list"),
            vec!["provider:openai:default".to_string()]
        );

        let dbg = format!("{store:?}");
        assert!(!dbg.contains("sk-test-secret-123"));

        store.delete("provider:openai:default").expect("delete");
        assert!(store.get("provider:openai:default").expect("get").is_none());
        assert!(store.list_keys().expect("list").is_empty());
    }

    #[test]
    fn encrypted_file_vault_keyfile_roundtrip_perms_and_tamper_detection() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());
        paths.ensure_dirs().expect("dirs");

        let vault = EncryptedFileVault::open_with_keyfile(paths.vault_file(), paths.vault_key_file())
            .expect("open vault");
        assert_eq!(vault.backend_name(), "encrypted-file-vault");

        vault.set("provider:anthropic:primary", "sk-ant-super-secret").expect("set 1");
        vault.set("provider:openai:primary", "sk-openai-super-secret").expect("set 2");

        // Verify 0600 permissions on both vault.key and vault.enc on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in [paths.vault_key_file(), paths.vault_file()] {
                let mode = fs::metadata(&f).expect("meta").permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "file {} must have 0600 permissions", f.display());
            }
        }

        // Verify raw ciphertext file never contains plaintext secret values or key names.
        let raw_vault = fs::read_to_string(paths.vault_file()).expect("read raw");
        assert!(!raw_vault.contains("sk-ant-super-secret"));
        assert!(!raw_vault.contains("sk-openai-super-secret"));
        assert!(!raw_vault.contains("provider:anthropic:primary"));

        // Verify fresh instance reloads decrypted values cleanly.
        let reopened =
            EncryptedFileVault::open_with_keyfile(paths.vault_file(), paths.vault_key_file())
                .expect("reopen vault");
        assert_eq!(
            reopened.get("provider:anthropic:primary").expect("get").as_deref().map(String::as_str),
            Some("sk-ant-super-secret")
        );
        assert_eq!(
            reopened.list_keys().expect("list"),
            vec![
                "provider:anthropic:primary".to_string(),
                "provider:openai:primary".to_string()
            ]
        );

        // Delete one key and verify persistence.
        reopened.delete("provider:openai:primary").expect("delete");
        assert!(reopened.get("provider:openai:primary").expect("get").is_none());
        assert_eq!(
            reopened.list_keys().expect("list"),
            vec!["provider:anthropic:primary".to_string()]
        );

        // Tamper with ciphertext and verify fail-closed error.
        let mut env: VaultEnvelope =
            serde_json::from_slice(&fs::read(paths.vault_file()).expect("read")).expect("parse");
        let mut ct = B64.decode(env.ciphertext_b64.as_bytes()).expect("b64");
        ct[0] ^= 0xFF;
        env.ciphertext_b64 = B64.encode(ct);
        fs::write(paths.vault_file(), serde_json::to_vec(&env).expect("ser")).expect("write");

        assert!(
            EncryptedFileVault::open_with_keyfile(paths.vault_file(), paths.vault_key_file())
                .is_err()
        );
    }

    #[test]
    fn encrypted_file_vault_passphrase_argon2id_and_wrong_passphrase_fails() {
        let tmp = TempDir::new().expect("tempdir");
        let vault_path = tmp.path().join("vault.enc");

        let vault = EncryptedFileVault::open_with_passphrase(vault_path.clone(), "correct-horse-battery-staple")
            .expect("open passphrase vault");
        vault.set("k1", "v1-secret").expect("set");

        let reopened = EncryptedFileVault::open_with_passphrase(vault_path.clone(), "correct-horse-battery-staple")
            .expect("reopen with same passphrase");
        assert_eq!(
            reopened.get("k1").expect("get").as_deref().map(String::as_str),
            Some("v1-secret")
        );

        // Wrong passphrase must fail-closed on open.
        assert!(EncryptedFileVault::open_with_passphrase(vault_path.clone(), "wrong-passphrase").is_err());

        // Attempting keyfile open against passphrase vault must fail-closed.
        let fake_key = tmp.path().join("vault.key");
        let mut random_key = [0u8; 32];
        OsRng.fill_bytes(&mut random_key);
        write_atomic_secure(&fake_key, hex::encode(random_key).as_bytes()).expect("write key");
        assert!(EncryptedFileVault::open_with_keyfile(vault_path, fake_key).is_err());
    }

    #[test]
    fn missing_keyfile_with_existing_vault_fails_closed() {
        let tmp = TempDir::new().expect("tempdir");
        let vault_path = tmp.path().join("vault.enc");
        let key_path = tmp.path().join("vault.key");

        let vault = EncryptedFileVault::open_with_keyfile(vault_path.clone(), key_path.clone())
            .expect("init");
        vault.set("api", "secret").expect("set");
        fs::remove_file(&key_path).expect("remove keyfile");

        assert!(EncryptedFileVault::open_with_keyfile(vault_path, key_path).is_err());
    }

    #[test]
    fn invalid_secret_keys_rejected() {
        let store = MemorySecretStore::new();
        assert!(store.set("", "v").is_err());
        assert!(store.set("bad\0key", "v").is_err());
        assert!(store.set("bad\nkey", "v").is_err());
    }

    #[test]
    fn encrypted_file_vault_rotates_nonce_on_every_write() {
        let tmp = TempDir::new().expect("tempdir");
        let vault_path = tmp.path().join("vault.enc");
        let key_path = tmp.path().join("vault.key");

        let vault = EncryptedFileVault::open_with_keyfile(vault_path.clone(), key_path).expect("open");
        vault.set("k", "v1").expect("set 1");
        let env1: VaultEnvelope =
            serde_json::from_slice(&fs::read(&vault_path).expect("read 1")).expect("parse 1");

        vault.set("k", "v2").expect("set 2");
        let env2: VaultEnvelope =
            serde_json::from_slice(&fs::read(&vault_path).expect("read 2")).expect("parse 2");

        assert_ne!(env1.nonce_b64, env2.nonce_b64, "nonce must be regenerated on every write");
        assert_eq!(
            vault.get("k").expect("get").as_deref().map(String::as_str),
            Some("v2")
        );
    }

    #[test]
    fn open_secret_store_returns_working_backend() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());
        // Exercise the vault path directly without mutating process-global env vars.
        let store = open_secret_store_inner(&paths, false, KeychainSecretStore::open)
            .expect("open_secret_store_inner");
        assert_eq!(store.backend_name(), "encrypted-file-vault");
        store.set("probe:key", "probe-secret").expect("set");
        assert_eq!(
            store.get("probe:key").expect("get").as_deref().map(String::as_str),
            Some("probe-secret")
        );
    }

    #[test]
    fn open_secret_store_refuses_split_brain_when_keychain_index_exists() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());
        paths.ensure_dirs().expect("dirs");

        // When keychain-index.json exists and vault.enc does NOT, a keychain open failure must
        // fail closed instead of silently creating an empty EncryptedFileVault.
        write_atomic_secure(&paths.keychain_index_file(), b"[\"provider:openai:default\"]")
            .expect("write keychain index");
        let res = open_secret_store_inner(&paths, true, |_| {
            Err(CoreError::SecretStore("keychain locked".to_string()))
        });
        assert!(res.is_err(), "expected fail-closed error on keychain split-brain");
        assert!(
            !paths.vault_file().exists() && !paths.vault_key_file().exists(),
            "must not create empty vault files when refusing split-brain"
        );

        // When no keychain index exists yet, fallback to EncryptedFileVault is permitted.
        fs::remove_file(paths.keychain_index_file()).expect("remove index");
        let fallback = open_secret_store_inner(&paths, true, |_| {
            Err(CoreError::SecretStore("keychain unavailable".to_string()))
        })
        .expect("fallback to encrypted file vault");
        assert_eq!(fallback.backend_name(), "encrypted-file-vault");
    }

    #[test]
    fn keychain_cache_invalidates_when_index_file_stamp_changes() {
        let tmp = TempDir::new().expect("tempdir");
        let index_path = tmp.path().join("keychain-index.json");

        write_atomic_secure(&index_path, b"[\"k1\"]").expect("write index 1");
        let stamp1 = stat_file_stamp(&index_path).expect("stamp 1");

        let mut cache = KeychainCache::new(stamp1);
        cache
            .entries
            .insert("k1".to_string(), Zeroizing::new("secret-v1".to_string()));

        // Unchanged file stamp -> cache hit.
        assert_eq!(
            cache
                .get_if_fresh("k1", stat_file_stamp(&index_path).expect("same stamp"))
                .as_deref()
                .map(String::as_str),
            Some("secret-v1")
        );

        // Cross-process rotation rewrites keychain-index.json atomically (new inode/mtime).
        write_atomic_secure(&index_path, b"[\"k1\"]").expect("rewrite index atomically");
        let stamp2 = stat_file_stamp(&index_path).expect("stamp 2");
        assert_ne!(stamp1, stamp2, "atomic rewrite must change FileStamp");

        // Stale cached entry is rejected immediately on get_if_fresh and cleared on reconcile.
        assert!(cache.get_if_fresh("k1", stamp2).is_none());
        cache.reconcile_stamp(stamp2);
        assert!(cache.entries.is_empty());
        assert_eq!(cache.stamp, stamp2);
    }

    #[test]
    fn concurrent_open_with_keyfile_agrees_on_same_key() {
        use std::sync::Barrier;

        let tmp = TempDir::new().expect("tempdir");
        let vault_path = tmp.path().join("vault.enc");
        let key_path = tmp.path().join("vault.key");
        let threads = 8usize;
        let barrier = Arc::new(Barrier::new(threads));

        let mut handles = Vec::with_capacity(threads);
        for i in 0..threads {
            let vp = vault_path.clone();
            let kp = key_path.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let vault = EncryptedFileVault::open_with_keyfile(vp, kp).expect("open_with_keyfile");
                vault
                    .set(&format!("key:{i}"), &format!("secret-{i}"))
                    .expect("set secret");
                vault
            }));
        }

        let vaults: Vec<EncryptedFileVault> = handles
            .into_iter()
            .map(|h| h.join().expect("thread join"))
            .collect();

        // Every vault instance must have agreed on the same master key and be able to read every key.
        for vault in &vaults {
            for i in 0..threads {
                assert_eq!(
                    vault
                        .get(&format!("key:{i}"))
                        .expect("get")
                        .as_deref()
                        .map(String::as_str),
                    Some(format!("secret-{i}").as_str()),
                    "vault missing key:{i}"
                );
            }
        }
    }

    #[test]
    fn concurrent_open_with_passphrase_agrees_on_same_salt() {
        use std::sync::Barrier;

        let tmp = TempDir::new().expect("tempdir");
        let vault_path = tmp.path().join("vault.enc");
        let threads = 4usize;
        let barrier = Arc::new(Barrier::new(threads));

        let mut handles = Vec::with_capacity(threads);
        for i in 0..threads {
            let vp = vault_path.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let vault =
                    EncryptedFileVault::open_with_passphrase(vp, "shared-passphrase").expect("open");
                vault
                    .set(&format!("p:{i}"), &format!("val-{i}"))
                    .expect("set");
                vault
            }));
        }

        let vaults: Vec<EncryptedFileVault> = handles
            .into_iter()
            .map(|h| h.join().expect("join"))
            .collect();

        for vault in &vaults {
            for i in 0..threads {
                assert_eq!(
                    vault
                        .get(&format!("p:{i}"))
                        .expect("get")
                        .as_deref()
                        .map(String::as_str),
                    Some(format!("val-{i}").as_str())
                );
            }
        }
    }

    #[test]
    fn two_vault_instances_concurrent_set_and_cache_hit_invalidation() {
        use std::sync::Barrier;

        let tmp = TempDir::new().expect("tempdir");
        let vault_path = tmp.path().join("vault.enc");
        let key_path = tmp.path().join("vault.key");

        let vault_a =
            Arc::new(EncryptedFileVault::open_with_keyfile(vault_path.clone(), key_path.clone()).expect("open A"));
        let vault_b =
            Arc::new(EncryptedFileVault::open_with_keyfile(vault_path.clone(), key_path.clone()).expect("open B"));

        // Concurrent sets from two separate vault instances must preserve all keys (no lost updates).
        let barrier = Arc::new(Barrier::new(2));
        let va = Arc::clone(&vault_a);
        let ba = Arc::clone(&barrier);
        let t1 = std::thread::spawn(move || {
            ba.wait();
            for i in 0..10 {
                va.set(&format!("a:{i}"), &format!("va-{i}")).expect("set a");
            }
        });

        let vb = Arc::clone(&vault_b);
        let bb = Arc::clone(&barrier);
        let t2 = std::thread::spawn(move || {
            bb.wait();
            for i in 0..10 {
                vb.set(&format!("b:{i}"), &format!("vb-{i}")).expect("set b");
            }
        });

        t1.join().expect("join t1");
        t2.join().expect("join t2");

        let keys = vault_a.list_keys().expect("list_keys");
        assert_eq!(keys.len(), 20);
        for i in 0..10 {
            assert_eq!(
                vault_a.get(&format!("a:{i}")).expect("get a").as_deref().map(String::as_str),
                Some(format!("va-{i}").as_str())
            );
            assert_eq!(
                vault_a.get(&format!("b:{i}")).expect("get b").as_deref().map(String::as_str),
                Some(format!("vb-{i}").as_str())
            );
        }

        // Verify cache hit: repeated get() and list_keys() must NOT re-decrypt when disk is unchanged.
        let before_hits = vault_a.lock_cache().expect("cache").decrypt_count;
        for _ in 0..5 {
            assert_eq!(
                vault_a.get("a:0").expect("cached get").as_deref().map(String::as_str),
                Some("va-0")
            );
            assert_eq!(vault_a.list_keys().expect("cached list").len(), 20);
        }
        let after_hits = vault_a.lock_cache().expect("cache").decrypt_count;
        assert_eq!(
            before_hits, after_hits,
            "cache hits must not trigger disk reload/decryption"
        );

        // Verify cache invalidation when another vault instance writes (even same-length overwrite).
        vault_b.set("a:0", "va-9").expect("external overwrite");
        assert_eq!(
            vault_a.get("a:0").expect("invalidated get").as_deref().map(String::as_str),
            Some("va-9")
        );
        let after_invalidation = vault_a.lock_cache().expect("cache").decrypt_count;
        assert_eq!(
            after_invalidation,
            after_hits + 1,
            "external write must invalidate cache and reload once"
        );

        // Subsequent read is a cache hit again.
        assert_eq!(
            vault_a.get("a:0").expect("re-cached get").as_deref().map(String::as_str),
            Some("va-9")
        );
        assert_eq!(
            vault_a.lock_cache().expect("cache").decrypt_count,
            after_invalidation
        );
    }

    #[cfg(unix)]
    #[test]
    fn existing_vault_files_have_permissions_tightened_to_0600_on_open() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().expect("tempdir");
        let vault_path = tmp.path().join("vault.enc");
        let key_path = tmp.path().join("vault.key");

        let vault =
            EncryptedFileVault::open_with_keyfile(vault_path.clone(), key_path.clone()).expect("init");
        vault.set("k", "v").expect("set");
        drop(vault);

        // Loosen permissions to 0644 and verify reopen tightens both back to 0600.
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).expect("chmod key");
        fs::set_permissions(&vault_path, fs::Permissions::from_mode(0o644)).expect("chmod vault");

        let _reopened =
            EncryptedFileVault::open_with_keyfile(vault_path.clone(), key_path.clone()).expect("reopen");
        for f in [&key_path, &vault_path] {
            let mode = fs::metadata(f).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "expected 0600 on {}", f.display());
        }
    }

    #[test]
    fn secret_store_get_fast_hits_invalidates_and_never_blocks_on_write_lock() {
        let tmp = TempDir::new().expect("tempdir");
        let vault_path = tmp.path().join("vault.enc");
        let key_path = tmp.path().join("vault.key");

        let vault =
            EncryptedFileVault::open_with_keyfile(vault_path.clone(), key_path.clone()).expect("open");
        vault.set("provider:openai:primary", "sk-v1").expect("set v1");

        // Cache hit after set().
        let hit = vault
            .get_fast("provider:openai:primary")
            .expect("expected cache hit")
            .expect("ok");
        assert_eq!(hit.as_deref().map(String::as_str), Some("sk-v1"));

        // Invalid key returns Some(Err(_)) without touching disk or cache.
        assert!(matches!(vault.get_fast(""), Some(Err(_))));
        assert!(matches!(vault.get_fast("bad\0key"), Some(Err(_))));

        // External rewrite via a second vault instance changes FileStamp -> get_fast returns None.
        let external =
            EncryptedFileVault::open_with_keyfile(vault_path, key_path).expect("open external");
        external
            .set("provider:openai:primary", "sk-v2")
            .expect("external overwrite");
        assert!(
            vault.get_fast("provider:openai:primary").is_none(),
            "stale file stamp must cause get_fast to fall back to None"
        );

        // Subsequent get() refreshes the cache so get_fast hits with the updated value.
        assert_eq!(
            vault
                .get("provider:openai:primary")
                .expect("refresh get")
                .as_deref()
                .map(String::as_str),
            Some("sk-v2")
        );
        let refreshed = vault
            .get_fast("provider:openai:primary")
            .expect("cache hit after refresh")
            .expect("ok");
        assert_eq!(refreshed.as_deref().map(String::as_str), Some("sk-v2"));

        // While vault.cache.write() is held, get_fast must return None immediately without blocking.
        {
            let _write_guard = vault.cache.write().expect("acquire write lock");
            std::thread::scope(|s| {
                let res = s
                    .spawn(|| vault.get_fast("provider:openai:primary"))
                    .join()
                    .expect("join reader");
                assert!(
                    res.is_none(),
                    "get_fast must return None without blocking while write lock is held"
                );
            });
        }

        // MemorySecretStore::get_fast hit / miss / invalid key check.
        let mem = MemorySecretStore::new();
        mem.set("mem:key", "mem-val").expect("mem set");
        assert_eq!(
            mem.get_fast("mem:key")
                .expect("mem hit")
                .expect("ok")
                .as_deref()
                .map(String::as_str),
            Some("mem-val")
        );
        assert_eq!(mem.get_fast("mem:missing").expect("mem miss").expect("ok"), None);
        assert!(matches!(mem.get_fast(""), Some(Err(_))));
    }
}
