use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::Path;

use chrono::{DateTime, Utc};
use rand::rngs::OsRng;
use rand::RngCore;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::{CoreError, Result};
use crate::paths::{
    lock_file_exclusive, lock_path_for, set_file_perms_0600, write_atomic_secure, AppPaths,
};
use crate::types::{AppConfig, ClientKeyConfig};

const LOCAL_KEY_PREFIX: &str = "pica-local-";
const CLIENT_KEY_PREFIX: &str = "pica-ck-";
const RANDOM_TOKEN_BYTES: usize = 24; // 48 hex chars (192 bits of entropy)

/// Authenticated identity for a request to the local gateway or management API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthPrincipal {
    LocalAdmin,
    ClientKey { id: String },
}

/// Outcome of indexed bearer token verification (distinguishing expired client keys in one pass).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenVerifyResult {
    Valid(AuthPrincipal),
    ExpiredClientKey,
    Invalid,
}

#[derive(Debug, Clone)]
struct IndexedClientKey {
    digest: [u8; 32],
    id: String,
    enabled: bool,
    expires_at: Option<DateTime<Utc>>,
}

/// Pre-decoded O(1) SHA-256 lookup index over configured [`ClientKeyConfig`] entries.
///
/// Built once when config loads or mutates so hot-path authentication never re-runs
/// `hex::decode` or linearly scans all client keys on every request.
#[derive(Debug, Clone, Default)]
pub struct ClientKeyIndex {
    entries: Vec<IndexedClientKey>,
    by_digest: HashMap<[u8; 32], Vec<usize>>,
}

impl ClientKeyIndex {
    pub fn from_config(config: &AppConfig) -> Self {
        let mut entries = Vec::with_capacity(config.client_keys.len());
        let mut by_digest: HashMap<[u8; 32], Vec<usize>> =
            HashMap::with_capacity(config.client_keys.len());
        for ck in &config.client_keys {
            let Ok(decoded) = hex::decode(&ck.key_hash) else {
                continue;
            };
            if decoded.len() != 32 {
                continue;
            }
            let mut digest = [0u8; 32];
            digest.copy_from_slice(&decoded);
            let idx = entries.len();
            entries.push(IndexedClientKey {
                digest,
                id: ck.id.clone(),
                enabled: ck.enabled,
                expires_at: ck.expires_at,
            });
            by_digest.entry(digest).or_default().push(idx);
        }
        Self { entries, by_digest }
    }
}

/// Specification for issuing a new scoped downstream client API key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientKeySpec {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_token_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_token_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpm_limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_providers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Manages the local admin bearer token (`local-key`, `0600` perms) and scoped client keys.
pub struct LocalAuthManager {
    local_key: SecretString,
    local_key_digest: [u8; 32],
}

impl fmt::Debug for LocalAuthManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalAuthManager")
            .field("local_key", &"[REDACTED]")
            .finish()
    }
}

impl LocalAuthManager {
    /// Loads the local admin key from `paths.local_key_file()`, or generates and persists
    /// a new strong `pica-local-<48 hex>` key with `0600` permissions if it does not exist yet.
    pub fn load_or_create(paths: &AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        let key_path = paths.local_key_file();
        let _lock = lock_file_exclusive(&lock_path_for(&key_path))?;

        if key_path.exists() {
            return Self::read_local_key_file(&key_path);
        }

        let generated = generate_prefixed_token(LOCAL_KEY_PREFIX);
        write_atomic_secure(&key_path, generated.as_bytes())?;
        Self::from_key(generated.to_string())
    }

    fn read_local_key_file(key_path: &Path) -> Result<Self> {
        set_file_perms_0600(key_path)?;
        let raw = Zeroizing::new(fs::read_to_string(key_path)?);
        let trimmed = raw.trim();
        if !trimmed.starts_with(LOCAL_KEY_PREFIX)
            || trimmed.len() < LOCAL_KEY_PREFIX.len() + 16
        {
            return Err(CoreError::Auth(
                "local-key file is empty, too short, or malformed".to_string(),
            ));
        }
        Self::from_key(trimmed.to_string())
    }

    /// Constructs a `LocalAuthManager` from an explicit local admin key (for tests or injection).
    pub fn from_key(key: impl Into<String>) -> Result<Self> {
        let key_str = Zeroizing::new(key.into());
        if key_str.trim().is_empty() {
            return Err(CoreError::Auth("local key must not be empty".to_string()));
        }
        let digest = sha256_bytes(key_str.as_bytes());
        Ok(Self {
            local_key: SecretString::from(key_str.to_string()),
            local_key_digest: digest,
        })
    }

    /// Generates and atomically persists a fresh local admin key (`pica-local-*`) with `0600`
    /// permissions under the `local-key.lock` advisory lock.
    pub fn rotate_local_key(paths: &AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        let key_path = paths.local_key_file();
        let _lock = lock_file_exclusive(&lock_path_for(&key_path))?;
        let generated = generate_prefixed_token(LOCAL_KEY_PREFIX);
        write_atomic_secure(&key_path, generated.as_bytes())?;
        Self::from_key(generated.to_string())
    }

    /// Returns the local admin bearer token. Callers must NEVER log this value.
    pub fn local_key(&self) -> &str {
        self.local_key.expose_secret()
    }

    /// Returns the hex-encoded SHA-256 digest of the local admin key for safe change detection
    /// on reload without exposing the raw secret.
    pub fn local_key_digest_hex(&self) -> String {
        hex::encode(self.local_key_digest)
    }

    /// Issues a new scoped client key using a [`ClientKeySpec`].
    ///
    /// Returns `(raw_key_once, config)`. Only the SHA-256 hash and non-sensitive prefix are
    /// stored in `ClientKeyConfig`; the raw key is returned once in `Zeroizing<String>`.
    pub fn issue_scoped_client_key(
        &self,
        spec: ClientKeySpec,
    ) -> (Zeroizing<String>, ClientKeyConfig) {
        let raw_key = generate_prefixed_token(CLIENT_KEY_PREFIX);
        let key_hash = hash_token(&raw_key);
        let prefix: String = raw_key.chars().take(16).collect();
        let config = ClientKeyConfig {
            id: format!("ck_{}", Uuid::new_v4().simple()),
            name: spec.name,
            key_hash,
            prefix,
            enabled: true,
            daily_budget_usd: spec.daily_budget_usd,
            monthly_budget_usd: spec.monthly_budget_usd,
            daily_token_limit: spec.daily_token_limit,
            monthly_token_limit: spec.monthly_token_limit,
            rpm_limit: spec.rpm_limit,
            allowed_models: spec.allowed_models,
            allowed_providers: spec.allowed_providers,
            expires_at: spec.expires_at,
            notes: spec.notes,
            created_at: Utc::now(),
        };
        (raw_key, config)
    }

    /// Issues a new scoped client key (backwards-compatible convenience helper).
    ///
    /// Returns `(raw_key_once, config)`. Only the SHA-256 hash and non-sensitive prefix are
    /// stored in `ClientKeyConfig`; the raw key is returned once in `Zeroizing<String>`.
    pub fn issue_client_key(
        &self,
        name: impl Into<String>,
        daily_budget_usd: Option<f64>,
        monthly_budget_usd: Option<f64>,
        daily_token_limit: Option<u64>,
    ) -> (Zeroizing<String>, ClientKeyConfig) {
        self.issue_scoped_client_key(ClientKeySpec {
            name: name.into(),
            daily_budget_usd,
            monthly_budget_usd,
            daily_token_limit,
            ..ClientKeySpec::default()
        })
    }

    /// Verifies a raw bearer token against the local admin key and enabled, non-expired client
    /// keys in `config` using constant-time SHA-256 digest comparison (`subtle::ConstantTimeEq`).
    ///
    /// Fails closed (returns `None`) on empty tokens, disabled/expired keys, or malformed hashes.
    pub fn verify_token(&self, token: &str, config: &AppConfig) -> Option<AuthPrincipal> {
        if token.trim().is_empty() {
            return None;
        }
        let candidate_digest = sha256_bytes(token.as_bytes());
        if bool::from(candidate_digest.ct_eq(&self.local_key_digest)) {
            return Some(AuthPrincipal::LocalAdmin);
        }

        let now = Utc::now();
        let mut matched: Option<AuthPrincipal> = None;
        for ck in &config.client_keys {
            if !ck.enabled || ck.is_expired(now) {
                continue;
            }
            let Ok(decoded) = hex::decode(&ck.key_hash) else {
                continue;
            };
            if decoded.len() != 32 {
                continue;
            }
            if bool::from(candidate_digest.ct_eq(decoded.as_slice())) && matched.is_none() {
                matched = Some(AuthPrincipal::ClientKey { id: ck.id.clone() });
            }
        }
        matched
    }

    /// O(1) indexed variant of [`Self::verify_token`] using a pre-decoded [`ClientKeyIndex`].
    ///
    /// Computes SHA-256 once, performs an O(1) digest bucket lookup followed by constant-time
    /// digest comparison (`subtle::ConstantTimeEq`), and distinguishes expired enabled keys
    /// without a second hash/scan pass.
    pub fn verify_token_indexed(
        &self,
        token: &str,
        index: &ClientKeyIndex,
    ) -> TokenVerifyResult {
        if token.trim().is_empty() {
            return TokenVerifyResult::Invalid;
        }
        let candidate_digest = sha256_bytes(token.as_bytes());
        if bool::from(candidate_digest.ct_eq(&self.local_key_digest)) {
            return TokenVerifyResult::Valid(AuthPrincipal::LocalAdmin);
        }

        let Some(indices) = index.by_digest.get(&candidate_digest) else {
            return TokenVerifyResult::Invalid;
        };

        let now = Utc::now();
        let mut saw_expired = false;
        for &idx in indices {
            let entry = &index.entries[idx];
            if !entry.enabled {
                continue;
            }
            if !bool::from(candidate_digest.ct_eq(&entry.digest)) {
                continue;
            }
            if entry.expires_at.is_some_and(|exp| now >= exp) {
                saw_expired = true;
                continue;
            }
            return TokenVerifyResult::Valid(AuthPrincipal::ClientKey {
                id: entry.id.clone(),
            });
        }

        if saw_expired {
            TokenVerifyResult::ExpiredClientKey
        } else {
            TokenVerifyResult::Invalid
        }
    }
}

/// Rotates a client key in place, generating a fresh `pica-ck-*` token and updating
/// `ck.key_hash` and `ck.prefix`.
pub fn rotate_client_key(ck: &mut ClientKeyConfig) -> Zeroizing<String> {
    let raw_key = generate_prefixed_token(CLIENT_KEY_PREFIX);
    ck.key_hash = hash_token(&raw_key);
    ck.prefix = raw_key.chars().take(16).collect();
    raw_key
}

/// Computes the hex-encoded SHA-256 digest of a token string.
pub fn hash_token(token: &str) -> String {
    hex::encode(sha256_bytes(token.as_bytes()))
}

/// Extracts the bearer token from an HTTP `Authorization` header value (`Bearer <token>`).
pub fn extract_bearer_token(auth_header: &str) -> Option<&str> {
    let mut parts = auth_header.trim().splitn(2, char::is_whitespace);
    let scheme = parts.next()?;
    let token = parts.next()?.trim();
    if scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() {
        Some(token)
    } else {
        None
    }
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let out = hasher.finalize();
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&out);
    bytes
}

fn generate_prefixed_token(prefix: &str) -> Zeroizing<String> {
    let mut bytes = [0u8; RANDOM_TOKEN_BYTES];
    OsRng.fill_bytes(&mut bytes);
    Zeroizing::new(format!("{prefix}{}", hex::encode(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn local_key_creation_persistence_and_0600_permissions() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());

        let mgr1 = LocalAuthManager::load_or_create(&paths).expect("create");
        let key1 = mgr1.local_key().to_string();
        assert!(key1.starts_with("pica-local-"));
        assert_eq!(key1.len(), "pica-local-".len() + 48);

        // Debug must never leak the raw key.
        let dbg = format!("{mgr1:?}");
        assert!(!dbg.contains(&key1));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(paths.local_key_file())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Reloading returns the exact same key.
        let mgr2 = LocalAuthManager::load_or_create(&paths).expect("reload");
        assert_eq!(mgr2.local_key(), key1);
    }

    #[test]
    fn verify_local_admin_and_client_keys_constant_time() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());
        let mgr = LocalAuthManager::load_or_create(&paths).expect("init");
        let mut cfg = AppConfig::default();

        assert_eq!(
            mgr.verify_token(mgr.local_key(), &cfg),
            Some(AuthPrincipal::LocalAdmin)
        );
        assert_eq!(mgr.verify_token("", &cfg), None);
        assert_eq!(mgr.verify_token("pica-local-wrong", &cfg), None);

        let (raw_client_key, client_cfg) =
            mgr.issue_client_key("ci-bot", Some(5.0), Some(50.0), Some(100_000));
        assert!(raw_client_key.starts_with("pica-ck-"));
        assert_eq!(client_cfg.key_hash, hash_token(&raw_client_key));
        assert_ne!(client_cfg.key_hash, *raw_client_key);
        assert!(client_cfg.prefix.len() < raw_client_key.len());

        let client_id = client_cfg.id.clone();
        cfg.upsert_client_key(client_cfg);

        assert_eq!(
            mgr.verify_token(&raw_client_key, &cfg),
            Some(AuthPrincipal::ClientKey {
                id: client_id.clone(),
            })
        );

        // Disabling the client key must immediately fail verification.
        cfg.client_keys[0].enabled = false;
        assert_eq!(mgr.verify_token(&raw_client_key, &cfg), None);

        // Malformed stored hash must fail closed.
        cfg.client_keys[0].enabled = true;
        cfg.client_keys[0].key_hash = "not-valid-hex".to_string();
        assert_eq!(mgr.verify_token(&raw_client_key, &cfg), None);
    }

    #[test]
    fn malformed_or_short_local_key_file_fails_closed() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());
        paths.ensure_dirs().expect("dirs");

        fs::write(paths.local_key_file(), "garbage-key").expect("write");
        assert!(LocalAuthManager::load_or_create(&paths).is_err());

        // Prefix-only and <16 suffix chars must be rejected.
        fs::write(paths.local_key_file(), "pica-local-").expect("write prefix only");
        assert!(LocalAuthManager::load_or_create(&paths).is_err());

        fs::write(paths.local_key_file(), "pica-local-1234567890abcde").expect("write 15-char");
        assert!(LocalAuthManager::load_or_create(&paths).is_err());

        // Exactly 16 suffix chars is accepted.
        let min_valid = "pica-local-0123456789abcdef";
        fs::write(paths.local_key_file(), min_valid).expect("write 16-char");
        let mgr = LocalAuthManager::load_or_create(&paths).expect("min valid accepted");
        assert_eq!(mgr.local_key(), min_valid);
    }

    #[test]
    fn bearer_header_extraction() {
        assert_eq!(extract_bearer_token("Bearer abc123"), Some("abc123"));
        assert_eq!(extract_bearer_token("bearer  xyz "), Some("xyz"));
        assert_eq!(extract_bearer_token("Basic dXNlcjpwYXNz"), None);
        assert_eq!(extract_bearer_token("Bearer   "), None);
        assert_eq!(extract_bearer_token(""), None);
    }

    #[test]
    fn concurrent_load_or_create_returns_same_local_key() {
        use std::sync::{Arc, Barrier};

        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());
        let threads = 8usize;
        let barrier = Arc::new(Barrier::new(threads));

        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let paths = paths.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mgr = LocalAuthManager::load_or_create(&paths).expect("load_or_create");
                mgr.local_key().to_string()
            }));
        }

        let keys: Vec<String> = handles
            .into_iter()
            .map(|h| h.join().expect("thread join"))
            .collect();
        let first = &keys[0];
        assert!(first.starts_with(LOCAL_KEY_PREFIX));
        assert!(
            keys.iter().all(|k| k == first),
            "all concurrent callers must converge on the same local-key"
        );
    }

    #[test]
    fn scoped_client_key_expiry_and_rotation_and_local_key_rotation() {
        use chrono::Duration;

        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());
        let mgr1 = LocalAuthManager::load_or_create(&paths).expect("init");
        let key1 = mgr1.local_key().to_string();
        let digest1 = mgr1.local_key_digest_hex();
        assert_eq!(digest1.len(), 64);
        assert_eq!(digest1, hash_token(&key1));

        let mut cfg = AppConfig::default();

        // Issue a scoped client key with expiry in the future.
        let (raw_ck1, ck) = mgr1.issue_scoped_client_key(ClientKeySpec {
            name: "scoped-bot".into(),
            daily_budget_usd: Some(2.0),
            monthly_budget_usd: Some(20.0),
            daily_token_limit: Some(50_000),
            monthly_token_limit: Some(500_000),
            rpm_limit: Some(30),
            allowed_models: vec!["openai/*".into()],
            allowed_providers: vec!["openai".into()],
            expires_at: Some(Utc::now() + Duration::hours(1)),
            notes: Some("CI runner".into()),
        });
        assert_eq!(ck.monthly_token_limit, Some(500_000));
        assert_eq!(ck.rpm_limit, Some(30));
        assert_eq!(ck.allowed_models, vec!["openai/*"]);
        assert_eq!(ck.allowed_providers, vec!["openai"]);
        assert_eq!(ck.notes.as_deref(), Some("CI runner"));
        let ck_id = ck.id.clone();
        cfg.upsert_client_key(ck);

        assert_eq!(
            mgr1.verify_token(&raw_ck1, &cfg),
            Some(AuthPrincipal::ClientKey { id: ck_id.clone() })
        );

        // Expired client key must fail closed in verify_token.
        cfg.client_keys[0].expires_at = Some(Utc::now() - Duration::seconds(1));
        assert_eq!(mgr1.verify_token(&raw_ck1, &cfg), None);

        // Clear expiry and rotate client key: old token rejected, new token accepted.
        cfg.client_keys[0].expires_at = None;
        let raw_ck2 = rotate_client_key(&mut cfg.client_keys[0]);
        assert!(raw_ck2.starts_with(CLIENT_KEY_PREFIX));
        assert_ne!(*raw_ck1, *raw_ck2);
        assert_eq!(cfg.client_keys[0].key_hash, hash_token(&raw_ck2));
        assert_eq!(mgr1.verify_token(&raw_ck1, &cfg), None);
        assert_eq!(
            mgr1.verify_token(&raw_ck2, &cfg),
            Some(AuthPrincipal::ClientKey { id: ck_id })
        );

        // Rotate local admin key: disk updated with 0600 perms, digest changes, old key fails.
        let mgr2 = LocalAuthManager::rotate_local_key(&paths).expect("rotate local key");
        assert!(mgr2.local_key().starts_with(LOCAL_KEY_PREFIX));
        assert_ne!(mgr2.local_key(), key1);
        assert_ne!(mgr2.local_key_digest_hex(), digest1);
        assert_eq!(mgr2.verify_token(&key1, &cfg), None);
        assert_eq!(
            mgr2.verify_token(mgr2.local_key(), &cfg),
            Some(AuthPrincipal::LocalAdmin)
        );

        // Reloading from disk returns the rotated key with 0600 permissions.
        let mgr3 = LocalAuthManager::load_or_create(&paths).expect("reload rotated");
        assert_eq!(mgr3.local_key(), mgr2.local_key());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(paths.local_key_file())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn verify_token_indexed_matches_linear_semantics_including_expiry_and_disabled() {
        use chrono::Duration;
        let mgr = LocalAuthManager::from_key("pica-local-0123456789abcdef0123456789").unwrap();
        let mut cfg = AppConfig::default();

        let (raw_ok, ck_ok) = mgr.issue_client_key("ok", None, None, None);
        let (raw_exp, mut ck_exp) = mgr.issue_client_key("exp", None, None, None);
        ck_exp.expires_at = Some(Utc::now() - Duration::seconds(5));
        let (raw_dis, mut ck_dis) = mgr.issue_client_key("dis", None, None, None);
        ck_dis.enabled = false;

        let ok_id = ck_ok.id.clone();
        cfg.upsert_client_key(ck_ok);
        cfg.upsert_client_key(ck_exp);
        cfg.upsert_client_key(ck_dis);

        let index = ClientKeyIndex::from_config(&cfg);
        assert_eq!(
            mgr.verify_token_indexed(mgr.local_key(), &index),
            TokenVerifyResult::Valid(AuthPrincipal::LocalAdmin)
        );
        assert_eq!(
            mgr.verify_token_indexed(&raw_ok, &index),
            TokenVerifyResult::Valid(AuthPrincipal::ClientKey { id: ok_id })
        );
        assert_eq!(
            mgr.verify_token_indexed(&raw_exp, &index),
            TokenVerifyResult::ExpiredClientKey
        );
        assert_eq!(
            mgr.verify_token_indexed(&raw_dis, &index),
            TokenVerifyResult::Invalid
        );
        assert_eq!(
            mgr.verify_token_indexed("pica-ck-nonexistent", &index),
            TokenVerifyResult::Invalid
        );
    }
}
