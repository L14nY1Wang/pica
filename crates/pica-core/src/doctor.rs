use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::paths::AppPaths;
use crate::secrets::SecretStore;
use crate::types::{AppConfig, PluginEntry};

/// Optional regex syntax validator callback passed by callers that depend on `regex`.
pub type RegexValidator<'a> = &'a dyn Fn(&str) -> std::result::Result<(), String>;

/// Optional plugin binary verifier callback passed by callers that depend on `pica-plugin`.
pub type PluginBinaryVerifier =
    dyn Fn(&PluginEntry) -> std::result::Result<(), String> + Send + Sync;

/// Result severity of a single doctor check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStatus {
    Pass,
    Warn,
    Fail,
}

impl DoctorStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

impl fmt::Display for DoctorStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One diagnostic check item produced by `run_core_doctor_checks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheckItem {
    pub status: DoctorStatus,
    pub title: String,
    pub detail: String,
}

const FORBIDDEN_SECRET_KEYS: &[&str] = &[
    "api_key",
    "raw_key",
    "raw_api_key",
    "secret",
    "api_secret",
    "password",
    "token",
    "access_token",
    "refresh_token",
    "authorization",
    "x-api-key",
    "x-goog-api-key",
];

/// Runs the unified core security & configuration integrity checks shared by CLI and gateway.
///
/// Strictly read-only: NEVER creates `PICA_HOME`, `vault.key`, `config.json`, or any other file,
/// and NEVER includes raw secret values in any returned `DoctorCheckItem::detail`.
pub fn run_core_doctor_checks(
    paths: &AppPaths,
    config: &AppConfig,
    secret_store: Option<&dyn SecretStore>,
    local_key_opt: Option<&str>,
    validate_regex: Option<RegexValidator<'_>>,
) -> Vec<DoctorCheckItem> {
    run_core_doctor_checks_with_verifiers(
        paths,
        config,
        secret_store,
        local_key_opt,
        validate_regex,
        None,
    )
}

/// Runs the unified core security & configuration integrity checks with optional caller-supplied
/// regex and plugin binary verifiers (e.g. `pica_plugin::verify_plugin_binary`).
///
/// Strictly read-only: NEVER creates `PICA_HOME`, `vault.key`, `config.json`, or any other file,
/// and NEVER includes raw secret values in any returned `DoctorCheckItem::detail`.
pub fn run_core_doctor_checks_with_verifiers(
    paths: &AppPaths,
    config: &AppConfig,
    secret_store: Option<&dyn SecretStore>,
    local_key_opt: Option<&str>,
    validate_regex: Option<RegexValidator<'_>>,
    plugin_verifier: Option<&PluginBinaryVerifier>,
) -> Vec<DoctorCheckItem> {
    let mut checks = Vec::with_capacity(11);

    // 1. PICA_HOME & subdirectories (`icons`, `agents`, `backups`, `plugins`) 0700 perms.
    checks.push(check_pica_home_perms(paths));

    // 2. Sensitive state files (`config.json`, `local-key`, and `usage.db` when present) 0600 perms.
    checks.push(check_file_0600(
        &paths.config_file(),
        "config.json permissions (0600)",
        "config.json does not exist on disk yet",
    ));
    checks.push(check_file_0600(
        &paths.local_key_file(),
        "local-key permissions (0600)",
        "local-key does not exist on disk yet",
    ));
    if paths.usage_db().exists() {
        checks.push(check_file_0600(
            &paths.usage_db(),
            "usage.db permissions (0600)",
            "usage.db does not exist on disk yet",
        ));
    }

    // 3. Raw secret scan in config.json (or in-memory config if not persisted yet).
    checks.push(check_config_raw_secrets(paths, config, local_key_opt));

    // 4. Secret store backend & vault/keychain-index file permissions (strictly read-only).
    checks.push(check_secret_store(paths, secret_store));

    // 5. Local auth + LAN exposure safety check.
    checks.push(check_local_auth_and_lan(config));

    // 6. Dangling provider key_refs check.
    checks.push(check_dangling_key_refs(config, secret_store));

    // 7. Routing group integrity (cycles + dangling provider/group references).
    checks.push(check_routing_groups(config));

    // 8. Enabled plugin binary existence & SHA-256 verification.
    checks.push(check_plugin_binaries(config, plugin_verifier));

    // 9. Custom redaction rules validation.
    checks.push(check_custom_redaction_rules(config, validate_regex));

    checks
}

fn item(status: DoctorStatus, title: impl Into<String>, detail: impl Into<String>) -> DoctorCheckItem {
    DoctorCheckItem {
        status,
        title: title.into(),
        detail: detail.into(),
    }
}

#[cfg(unix)]
fn unix_mode(path: &Path) -> std::io::Result<u32> {
    use std::os::unix::fs::PermissionsExt;
    Ok(fs::metadata(path)?.permissions().mode() & 0o777)
}

fn check_pica_home_perms(paths: &AppPaths) -> DoctorCheckItem {
    let title = "PICA_HOME permissions (0700)";
    let root = paths.root();
    if !root.exists() {
        return item(
            DoctorStatus::Fail,
            title,
            format!(
                "PICA_HOME directory '{}' does not exist (create with 0700 permissions)",
                root.display()
            ),
        );
    }
    if !root.is_dir() {
        return item(
            DoctorStatus::Fail,
            title,
            format!("PICA_HOME '{}' is not a directory", root.display()),
        );
    }

    #[cfg(unix)]
    {
        let dirs = [
            root.to_path_buf(),
            paths.agents_dir(),
            paths.backups_dir(),
            paths.plugins_dir(),
            paths.icons_dir(),
        ];
        let mut problems = Vec::new();
        for dir in &dirs {
            if !dir.exists() {
                continue;
            }
            match unix_mode(dir) {
                Ok(0o700) => {}
                Ok(mode) => problems.push(format!("{}={:04o}", dir.display(), mode)),
                Err(err) => problems.push(format!("{} (stat error: {err})", dir.display())),
            }
        }
        if problems.is_empty() {
            item(
                DoctorStatus::Pass,
                title,
                format!(
                    "PICA_HOME '{}' and state subdirectories enforce 0700 permissions",
                    root.display()
                ),
            )
        } else {
            item(
                DoctorStatus::Fail,
                title,
                format!(
                    "insecure directory permissions detected (expected 0700): {}",
                    problems.join(", ")
                ),
            )
        }
    }

    #[cfg(not(unix))]
    {
        item(
            DoctorStatus::Pass,
            title,
            format!(
                "PICA_HOME '{}' exists (non-Unix permissions not checked)",
                root.display()
            ),
        )
    }
}

fn check_file_0600(path: &Path, title: &str, missing_detail: &str) -> DoctorCheckItem {
    if !path.exists() {
        return item(DoctorStatus::Warn, title, missing_detail);
    }
    #[cfg(unix)]
    {
        match unix_mode(path) {
            Ok(0o600) => item(
                DoctorStatus::Pass,
                title,
                format!("'{}' has 0600 permissions", path.display()),
            ),
            Ok(mode) => item(
                DoctorStatus::Fail,
                title,
                format!(
                    "'{}' has mode {:04o} (expected 0600); run 'chmod 600 {}'",
                    path.display(),
                    mode,
                    path.display()
                ),
            ),
            Err(err) => item(
                DoctorStatus::Fail,
                title,
                format!("unable to stat '{}': {err}", path.display()),
            ),
        }
    }
    #[cfg(not(unix))]
    {
        item(
            DoctorStatus::Pass,
            title,
            format!("'{}' exists (non-Unix permissions not checked)", path.display()),
        )
    }
}

fn check_config_raw_secrets(
    paths: &AppPaths,
    config: &AppConfig,
    local_key_opt: Option<&str>,
) -> DoctorCheckItem {
    let title = "Config contains zero raw secrets";
    let config_file = paths.config_file();
    let (label, value) = if config_file.is_file() {
        let parsed = fs::read_to_string(&config_file)
            .map_err(|e| format!("unable to read config.json: {e}"))
            .and_then(|raw| {
                serde_json::from_str::<Value>(&raw)
                    .map_err(|e| format!("config.json is not valid JSON: {e}"))
            });
        match parsed {
            Ok(v) => ("config.json", v),
            Err(msg) => return item(DoctorStatus::Fail, title, msg),
        }
    } else {
        match serde_json::to_value(config) {
            Ok(v) => ("in-memory config", v),
            Err(e) => {
                return item(
                    DoctorStatus::Fail,
                    title,
                    format!("unable to serialize in-memory config: {e}"),
                );
            }
        }
    };

    let mut findings = Vec::new();
    scan_json_for_secrets(&value, "$", local_key_opt, &mut findings);

    if findings.is_empty() {
        item(
            DoctorStatus::Pass,
            title,
            format!("0 raw secrets detected in {label}"),
        )
    } else {
        item(
            DoctorStatus::Fail,
            title,
            format!(
                "{} potential raw secret(s) detected in {label}: {}",
                findings.len(),
                findings.join("; ")
            ),
        )
    }
}

fn is_redaction_rule_field(path: &str) -> bool {
    path.starts_with("$.redaction.custom_regexes[")
        && (path.ends_with("].pattern") || path.ends_with("].prefix"))
}

pub fn scan_json_for_secrets(
    value: &Value,
    path: &str,
    local_key_opt: Option<&str>,
    findings: &mut Vec<String>,
) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let child_path = format!("{path}.{k}");
                let lower = k.to_ascii_lowercase();
                if FORBIDDEN_SECRET_KEYS.contains(&lower.as_str()) {
                    let offending = match v {
                        Value::String(s) => !s.trim().is_empty(),
                        Value::Number(_) => true,
                        _ => false,
                    };
                    if offending {
                        findings.push(format!("{child_path}: forbidden secret field"));
                        continue;
                    }
                }
                scan_json_for_secrets(v, &child_path, local_key_opt, findings);
            }
        }
        Value::Array(items) => {
            for (idx, elem) in items.iter().enumerate() {
                scan_json_for_secrets(elem, &format!("{path}[{idx}]"), local_key_opt, findings);
            }
        }
        Value::String(s) => {
            if let Some(lk) = local_key_opt {
                if lk.len() >= 12 && s.contains(lk) {
                    findings.push(format!("{path}: contains local admin key"));
                    return;
                }
            }
            if !is_redaction_rule_field(path) {
                if has_url_embedded_password(s) {
                    findings.push(format!("{path}: URL contains embedded password"));
                } else if looks_like_raw_secret_value(s) {
                    findings.push(format!("{path}: value matches raw secret pattern"));
                }
            }
        }
        _ => {}
    }
}

fn has_url_embedded_password(s: &str) -> bool {
    s.split_whitespace().any(token_has_url_embedded_password)
}

fn token_has_url_embedded_password(token: &str) -> bool {
    let t = token.trim_matches(|c: char| {
        matches!(c, '"' | '\'' | ',' | ';' | '(' | ')' | '<' | '>')
    });
    let Some((scheme, rest)) = t.split_once("://") else {
        return false;
    };
    let mut scheme_chars = scheme.chars();
    let Some(first) = scheme_chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic()
        || !scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return false;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some((userinfo, host_part)) = authority.rsplit_once('@') else {
        return false;
    };
    if host_part.is_empty() {
        return false;
    }
    let Some((_user, password)) = userinfo.split_once(':') else {
        return false;
    };
    !password.is_empty()
}

fn looks_like_raw_secret_value(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("BEGIN PRIVATE KEY")
        || (trimmed.contains("BEGIN ") && trimmed.contains("PRIVATE KEY"))
    {
        return true;
    }
    if matches_secret_token(trimmed) {
        return true;
    }
    trimmed.split_whitespace().any(matches_secret_token)
}

fn matches_secret_token(token: &str) -> bool {
    let t = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
    if t.len() < 16 {
        return false;
    }
    if t.starts_with("sk-ant-")
        || t.starts_with("sk-or-")
        || t.starts_with("sk-")
        || t.starts_with("pica-local-")
        || t.starts_with("AKIA")
    {
        return true;
    }
    // `ClientKeyConfig.prefix` is intentionally 16 chars (`pica-ck-` + 8 hex chars);
    // full issued keys are 56 chars, so threshold > 20 prevents false positives.
    if t.starts_with("pica-ck-") && t.len() > 20 {
        return true;
    }
    if t.starts_with("xox") {
        return true;
    }
    if t.len() >= 20
        && (t.starts_with("AIza")
            || t.starts_with("ghp_")
            || t.starts_with("gho_")
            || t.starts_with("ghs_")
            || t.starts_with("github_pat_"))
    {
        return true;
    }
    false
}

fn check_secret_store(paths: &AppPaths, secret_store: Option<&dyn SecretStore>) -> DoctorCheckItem {
    let title = "Secret store health";

    // Strictly read-only permission audit on any existing secret store files.
    #[cfg(unix)]
    {
        let mut bad_perms = Vec::new();
        for path in [
            paths.vault_file(),
            paths.vault_key_file(),
            paths.keychain_index_file(),
        ] {
            if !path.exists() {
                continue;
            }
            match unix_mode(&path) {
                Ok(0o600) => {}
                Ok(mode) => bad_perms.push(format!("{}={:04o}", path.display(), mode)),
                Err(err) => bad_perms.push(format!("{} (stat error: {err})", path.display())),
            }
        }
        if !bad_perms.is_empty() {
            return item(
                DoctorStatus::Fail,
                title,
                format!(
                    "secret store files must have 0600 permissions: {}",
                    bad_perms.join(", ")
                ),
            );
        }
    }
    let dual_vault = paths.vault_file().exists() && paths.keychain_index_file().exists();

    let Some(store) = secret_store else {
        if dual_vault {
            return item(
                DoctorStatus::Warn,
                title,
                format!(
                    "both encrypted file vault ({}) and keychain index ({}) exist (potential dual-vault split-brain); remove the unused store after verifying keys",
                    paths.vault_file().display(),
                    paths.keychain_index_file().display(),
                ),
            );
        }
        return item(
            DoctorStatus::Warn,
            title,
            "secret store not initialized or unavailable (read-only check)",
        );
    };

    let backend = store.backend_name();
    let key_count = match store.list_keys() {
        Ok(keys) => keys.len(),
        Err(err) => {
            return item(
                DoctorStatus::Fail,
                title,
                format!("secret store ({backend}) list_keys failed: {err}"),
            );
        }
    };

    if dual_vault {
        return item(
            DoctorStatus::Warn,
            title,
            format!(
                "both encrypted file vault ({}) and keychain index ({}) exist (potential dual-vault split-brain; active backend '{backend}' has {key_count} keys); remove the unused store after verifying keys",
                paths.vault_file().display(),
                paths.keychain_index_file().display(),
            ),
        );
    }

    match backend {
        "memory" => item(
            DoctorStatus::Warn,
            title,
            format!(
                "in-memory secret store active ({key_count} keys); credentials are not persisted across restarts"
            ),
        ),
        "keychain" => item(
            DoctorStatus::Pass,
            title,
            format!("OS Keychain active under service ai.pica.secrets ({key_count} keys)"),
        ),
        "encrypted-file-vault" => item(
            DoctorStatus::Pass,
            title,
            format!("encrypted file vault active ({key_count} keys; vault files enforce 0600)"),
        ),
        other => item(
            DoctorStatus::Pass,
            title,
            format!("secret store backend '{other}' active ({key_count} keys)"),
        ),
    }
}

fn check_local_auth_and_lan(config: &AppConfig) -> DoctorCheckItem {
    let title = "Local authentication & LAN safety";
    let lan_exposed = config.gateway.is_lan_exposed();
    let auth_required = config.gateway.require_local_auth;
    let host = &config.gateway.host;

    if lan_exposed && !auth_required {
        item(
            DoctorStatus::Fail,
            title,
            format!(
                "gateway host '{host}' is LAN-exposed with require_local_auth=false; enable require_local_auth or bind to 127.0.0.1"
            ),
        )
    } else if lan_exposed {
        let admin_note = if config.gateway.allow_lan_admin {
            "allow_lan_admin=true"
        } else {
            "allow_lan_admin=false (admin restricted to loopback)"
        };
        item(
            DoctorStatus::Pass,
            title,
            format!(
                "LAN sharing active on '{host}' with require_local_auth=true enforced ({admin_note})"
            ),
        )
    } else if auth_required {
        item(
            DoctorStatus::Pass,
            title,
            format!("require_local_auth=true on loopback host '{host}'"),
        )
    } else {
        item(
            DoctorStatus::Warn,
            title,
            format!(
                "require_local_auth=false on loopback host '{host}'; local callers may access endpoints without a token"
            ),
        )
    }
}

fn check_dangling_key_refs(
    config: &AppConfig,
    secret_store: Option<&dyn SecretStore>,
) -> DoctorCheckItem {
    let title = "Provider key references";
    let mut required_refs: Vec<(String, String)> = Vec::new();
    for prov in config.providers.iter().filter(|p| p.enabled) {
        for entry in prov.effective_keys().into_iter().filter(|k| k.enabled) {
            required_refs.push((prov.id.clone(), entry.key_ref));
        }
    }

    if required_refs.is_empty() {
        return item(
            DoctorStatus::Pass,
            title,
            "no enabled provider key references configured",
        );
    }

    let Some(store) = secret_store else {
        return item(
            DoctorStatus::Warn,
            title,
            format!(
                "secret store unavailable; cannot verify {} enabled provider key reference(s)",
                required_refs.len()
            ),
        );
    };

    let stored_keys: std::collections::HashSet<String> = match store.list_keys() {
        Ok(keys) => keys.into_iter().collect(),
        Err(err) => {
            return item(
                DoctorStatus::Warn,
                title,
                format!("unable to list keys from secret store: {err}"),
            );
        }
    };

    let mut missing = Vec::new();
    for (provider_id, key_ref) in &required_refs {
        if !stored_keys.contains(key_ref) {
            missing.push(format!("{provider_id} -> {key_ref}"));
        }
    }

    if missing.is_empty() {
        item(
            DoctorStatus::Pass,
            title,
            format!(
                "all {} enabled provider key reference(s) present in secret store",
                required_refs.len()
            ),
        )
    } else {
        item(
            DoctorStatus::Warn,
            title,
            format!(
                "{} dangling provider key reference(s) missing from secret store: {}",
                missing.len(),
                missing.join(", ")
            ),
        )
    }
}

fn check_routing_groups(config: &AppConfig) -> DoctorCheckItem {
    let title = "Routing group integrity";

    if let Err(err) = config.validate_group_cycles() {
        return item(
            DoctorStatus::Fail,
            title,
            format!("routing group cycle detected: {err}"),
        );
    }

    let mut dangling = Vec::new();
    if let Some(default_group) = config
        .default_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if config.find_group(default_group).is_none() {
            dangling.push(format!("default_group '{default_group}' not found"));
        }
    }

    for group in &config.groups {
        for member in &group.members {
            if let Some(child_id) = member.nested_group_id() {
                if config.find_group(child_id).is_none() {
                    dangling.push(format!(
                        "group '{}' references missing nested group '{}'",
                        group.id, child_id
                    ));
                }
            } else if config.find_provider(&member.provider_id).is_none() {
                dangling.push(format!(
                    "group '{}' references missing provider '{}'",
                    group.id, member.provider_id
                ));
            }
        }
    }

    if dangling.is_empty() {
        item(
            DoctorStatus::Pass,
            title,
            format!(
                "{} routing group(s) validated with no cycles or dangling references",
                config.groups.len()
            ),
        )
    } else {
        item(
            DoctorStatus::Warn,
            title,
            format!(
                "{} dangling routing group reference(s): {}",
                dangling.len(),
                dangling.join("; ")
            ),
        )
    }
}

fn check_plugin_binaries(
    config: &AppConfig,
    plugin_verifier: Option<&PluginBinaryVerifier>,
) -> DoctorCheckItem {
    let title = "Plugin binary verification";
    let enabled: Vec<_> = config.plugins.iter().filter(|p| p.enabled).collect();
    if enabled.is_empty() {
        return item(DoctorStatus::Pass, title, "no enabled plugins configured");
    }

    let mut failures = Vec::new();
    for plugin in &enabled {
        if let Some(verify) = plugin_verifier {
            if let Err(err) = verify(plugin) {
                failures.push(format!("plugin '{}': {err}", plugin.id));
            }
            continue;
        }

        let exe_trimmed = plugin.executable.trim();
        if exe_trimmed.is_empty() {
            failures.push(format!("plugin '{}' has empty executable path", plugin.id));
            continue;
        }
        let exe_path = Path::new(exe_trimmed);
        let sym_meta = match fs::symlink_metadata(exe_path) {
            Ok(m) => m,
            Err(err) => {
                failures.push(format!(
                    "plugin '{}' binary '{}' missing or unreadable: {err}",
                    plugin.id,
                    exe_path.display()
                ));
                continue;
            }
        };
        if sym_meta.file_type().is_symlink() {
            failures.push(format!(
                "plugin '{}' binary '{}' must not be a symlink",
                plugin.id,
                exe_path.display()
            ));
            continue;
        }
        if !sym_meta.is_file() {
            failures.push(format!(
                "plugin '{}' binary '{}' is not a regular file",
                plugin.id,
                exe_path.display()
            ));
            continue;
        }

        let expected_hex = plugin.sha256.trim().to_ascii_lowercase();
        let Ok(expected_bytes) = hex::decode(&expected_hex) else {
            failures.push(format!(
                "plugin '{}' has malformed sha256 digest",
                plugin.id
            ));
            continue;
        };
        if expected_bytes.len() != 32 {
            failures.push(format!(
                "plugin '{}' sha256 must be 64 hex chars (32 bytes)",
                plugin.id
            ));
            continue;
        }

        match sha256_file(exe_path) {
            Ok(actual_bytes) => {
                if !bool::from(actual_bytes.as_slice().ct_eq(expected_bytes.as_slice())) {
                    failures.push(format!(
                        "plugin '{}' binary SHA-256 mismatch (expected {}, got {})",
                        plugin.id,
                        expected_hex,
                        hex::encode(actual_bytes)
                    ));
                }
            }
            Err(err) => {
                failures.push(format!(
                    "plugin '{}' failed to hash '{}': {err}",
                    plugin.id,
                    exe_path.display()
                ));
            }
        }
    }

    if failures.is_empty() {
        item(
            DoctorStatus::Pass,
            title,
            format!(
                "all {} enabled plugin binary SHA-256 digest(s) verified",
                enabled.len()
            ),
        )
    } else {
        item(
            DoctorStatus::Fail,
            title,
            format!(
                "{} plugin verification failure(s): {}",
                failures.len(),
                failures.join("; ")
            ),
        )
    }
}

fn sha256_file(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(out)
}

fn check_custom_redaction_rules(
    config: &AppConfig,
    validate_regex: Option<RegexValidator<'_>>,
) -> DoctorCheckItem {
    let title = "Custom redaction rules";
    let enabled_rules: Vec<_> = config
        .redaction
        .custom_regexes
        .iter()
        .filter(|r| r.enabled)
        .collect();

    if enabled_rules.is_empty() {
        return item(
            DoctorStatus::Pass,
            title,
            "no enabled custom redaction rules configured",
        );
    }

    let mut invalid = Vec::new();
    let mut regex_count = 0usize;

    for rule in &enabled_rules {
        let has_pattern = !rule.pattern.trim().is_empty();
        let has_prefix = rule
            .prefix
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());

        if !has_pattern && !has_prefix {
            invalid.push(format!(
                "rule '{}' has neither pattern nor prefix",
                rule.name
            ));
            continue;
        }

        if has_pattern {
            regex_count += 1;
            if let Some(validator) = validate_regex {
                if let Err(err) = validator(&rule.pattern) {
                    invalid.push(format!("rule '{}' invalid regex: {err}", rule.name));
                }
            }
        }
    }

    if !invalid.is_empty() {
        return item(
            DoctorStatus::Fail,
            title,
            format!(
                "{} invalid custom redaction rule(s): {}",
                invalid.len(),
                invalid.join("; ")
            ),
        );
    }

    if regex_count > 0 && validate_regex.is_none() {
        item(
            DoctorStatus::Pass,
            title,
            format!(
                "{} custom redaction rule(s) configured (regex syntax validator not supplied)",
                enabled_rules.len()
            ),
        )
    } else {
        item(
            DoctorStatus::Pass,
            title,
            format!(
                "all {} enabled custom redaction rule(s) valid",
                enabled_rules.len()
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    use crate::auth::LocalAuthManager;
    use crate::db::UsageDb;
    use crate::secrets::MemorySecretStore;
    use crate::types::{
        CustomRule, GroupMember, PluginEntry, ProviderConfig, ProviderKind, ProxyMode,
        RoutingGroup, RoutingStrategy, WireProtocol,
    };

    fn find_check<'a>(checks: &'a [DoctorCheckItem], title: &str) -> &'a DoctorCheckItem {
        checks
            .iter()
            .find(|c| c.title == title)
            .unwrap_or_else(|| panic!("missing check '{title}'"))
    }

    #[test]
    fn clean_home_passes_and_does_not_create_vault_key() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");

        let cfg = AppConfig::default();
        cfg.save(&paths).expect("save config");
        let auth = LocalAuthManager::load_or_create(&paths).expect("local key");
        let _db = UsageDb::open(&paths.usage_db()).expect("usage db");

        let checks = run_core_doctor_checks(
            &paths,
            &cfg,
            None,
            Some(auth.local_key()),
            None,
        );
        assert_eq!(
            find_check(&checks, "PICA_HOME permissions (0700)").status,
            DoctorStatus::Pass
        );
        assert_eq!(
            find_check(&checks, "config.json permissions (0600)").status,
            DoctorStatus::Pass
        );
        assert_eq!(
            find_check(&checks, "local-key permissions (0600)").status,
            DoctorStatus::Pass
        );
        assert_eq!(
            find_check(&checks, "usage.db permissions (0600)").status,
            DoctorStatus::Pass
        );
        assert_eq!(
            find_check(&checks, "Config contains zero raw secrets").status,
            DoctorStatus::Pass
        );
        assert_eq!(
            find_check(&checks, "Secret store health").status,
            DoctorStatus::Warn
        );
        assert!(
            !paths.vault_key_file().exists(),
            "doctor must remain read-only and must never create vault.key"
        );
    }

    #[test]
    fn detects_raw_secrets_lan_misconfig_dangling_refs_cycles_plugins_and_regex() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");

        let store = MemorySecretStore::new();
        store
            .set("provider:openai:default", "sk-stored-in-vault-1234567890")
            .expect("set secret");

        // Build a valid plugin binary and a tampered one.
        let valid_bin = tmp.path().join("plugin-ok");
        fs::write(&valid_bin, b"#!/bin/sh\necho ok\n").expect("write plugin");
        let valid_sha = hex::encode(sha256_file(&valid_bin).expect("hash"));

        let mut cfg = AppConfig::default();
        // LAN-exposed without local auth -> FAIL.
        cfg.gateway.host = "0.0.0.0".into();
        cfg.gateway.require_local_auth = false;

        // Enabled provider with 1 valid key_ref and 1 dangling key_ref -> WARN.
        cfg.providers.push(ProviderConfig {
            id: "openai".into(),
            name: "OpenAI".into(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: "https://api.openai.com/v1".into(),
            models: vec![],
            key_refs: vec![
                "provider:openai:default".into(),
                "provider:openai:missing".into(),
            ],
            keys: vec![],
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::Inherit,
            key_strategy: RoutingStrategy::Order,
            timeout_secs: None,
            extra_headers: BTreeMap::new(),
            extra_query_params: BTreeMap::new(),
            skip_redaction: None,
            icon_url: None,
        });

        // Routing group cycle -> FAIL.
        cfg.groups.push(RoutingGroup {
            id: "g1".into(),
            name: "G1".into(),
            members: vec![GroupMember {
                provider_id: "group".into(),
                model_id: "g1".into(),
                key_ref: None,
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: Some("g1".into()),
            }],
            ..RoutingGroup::default()
        });

        // Plugin with wrong sha256 -> FAIL.
        cfg.plugins.push(PluginEntry {
            id: "p-bad".into(),
            name: "Bad Plugin".into(),
            executable: valid_bin.to_string_lossy().to_string(),
            sha256: "0".repeat(64),
            enabled: true,
            providers: vec![],
            args: vec![],
        });

        // Custom redaction rules: one prefix-only (valid), one bad regex (FAIL).
        cfg.redaction.custom_regexes.push(CustomRule {
            name: "corp-prefix".into(),
            pattern: String::new(),
            prefix: Some("CORP_".into()),
            kind: "corp_token".into(),
            enabled: true,
        });
        cfg.redaction.custom_regexes.push(CustomRule {
            name: "broken-regex".into(),
            pattern: "[unclosed".into(),
            prefix: None,
            kind: "bad".into(),
            enabled: true,
        });

        let fake_validator = |pat: &str| -> std::result::Result<(), String> {
            if pat.contains('[') && !pat.contains(']') {
                Err("unclosed character class".into())
            } else {
                Ok(())
            }
        };

        let checks = run_core_doctor_checks(
            &paths,
            &cfg,
            Some(&store),
            Some("pica-local-0123456789abcdef0123456789abcdef0123456789abcdef"),
            Some(&fake_validator),
        );

        assert_eq!(
            find_check(&checks, "Local authentication & LAN safety").status,
            DoctorStatus::Fail
        );
        assert_eq!(
            find_check(&checks, "Provider key references").status,
            DoctorStatus::Warn
        );
        assert!(
            find_check(&checks, "Provider key references")
                .detail
                .contains("provider:openai:missing")
        );
        assert_eq!(
            find_check(&checks, "Routing group integrity").status,
            DoctorStatus::Fail
        );
        assert_eq!(
            find_check(&checks, "Plugin binary verification").status,
            DoctorStatus::Fail
        );
        assert_eq!(
            find_check(&checks, "Custom redaction rules").status,
            DoctorStatus::Fail
        );

        // Fix LAN auth, fix group cycle to dangling provider, fix plugin sha256, fix regex -> verify updated statuses.
        cfg.gateway.require_local_auth = true;
        cfg.groups[0].members = vec![GroupMember {
            provider_id: "ghost-provider".into(),
            model_id: "m1".into(),
            key_ref: None,
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: None,
        }];
        cfg.plugins[0].sha256 = valid_sha;
        cfg.redaction.custom_regexes.pop();

        let checks2 = run_core_doctor_checks(
            &paths,
            &cfg,
            Some(&store),
            None,
            Some(&fake_validator),
        );
        assert_eq!(
            find_check(&checks2, "Local authentication & LAN safety").status,
            DoctorStatus::Pass
        );
        assert!(
            find_check(&checks2, "Local authentication & LAN safety")
                .detail
                .contains("LAN sharing active")
        );
        assert_eq!(
            find_check(&checks2, "Routing group integrity").status,
            DoctorStatus::Warn
        );
        assert_eq!(
            find_check(&checks2, "Plugin binary verification").status,
            DoctorStatus::Pass
        );
        assert_eq!(
            find_check(&checks2, "Custom redaction rules").status,
            DoctorStatus::Pass
        );
    }

    #[test]
    fn raw_secret_scanner_catches_all_patterns_without_leaking_values() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");

        let patterns = [
            format!("sk-ant-api03-{}", "1234567890abcdef"),
            format!("sk-or-v1-{}", "1234567890abcdef"),
            format!("AIza{}", "SyDummyGoogleKey1234567890"),
            format!("ghp_{}", "1234567890abcdefghij1234567890"),
            format!("github_pat_{}", "1234567890abcdefghij"),
            format!("xoxb-{}", "1234567890-abcdef"),
            "AKIAIOSFODNN7EXAMPLE".to_string(),
            format!(
                "{}PRIVATE KEY-----\nMIIEvQIBADANBg==\n-----END PRIVATE KEY-----",
                "-----BEGIN "
            ),
            "pica-local-0123456789abcdef".to_string(),
            "pica-ck-0123456789abcdef012345".to_string(),
        ];

        for secret in &patterns {
            let mut cfg = AppConfig::default();
            cfg.gateway.allowed_origins.push(secret.clone());
            let checks = run_core_doctor_checks(&paths, &cfg, None, None, None);
            let check = find_check(&checks, "Config contains zero raw secrets");
            assert_eq!(
                check.status,
                DoctorStatus::Fail,
                "expected secret pattern to fail: {}",
                &secret[..8]
            );
            assert!(
                !check.detail.contains(secret.as_str()),
                "doctor detail must never echo raw secret value"
            );
        }

        // Local key match even if non-standard format.
        let custom_lk = "custom-local-admin-secret-9999";
        let mut cfg = AppConfig::default();
        cfg.gateway.allowed_origins.push(format!("prefix-{custom_lk}-suffix"));
        let checks = run_core_doctor_checks(&paths, &cfg, None, Some(custom_lk), None);
        let check = find_check(&checks, "Config contains zero raw secrets");
        assert_eq!(check.status, DoctorStatus::Fail);
        assert!(!check.detail.contains(custom_lk));

        // 16-char client key prefix must NOT trigger false positive.
        let mut clean_cfg = AppConfig::default();
        let mgr = LocalAuthManager::from_key("pica-local-0123456789abcdef0123456789abcdef0123456789abcdef")
            .expect("mgr");
        let (_raw, ck) = mgr.issue_client_key("ci", None, None, None);
        clean_cfg.upsert_client_key(ck);
        let checks_clean = run_core_doctor_checks(&paths, &clean_cfg, None, Some(mgr.local_key()), None);
        assert_eq!(
            find_check(&checks_clean, "Config contains zero raw secrets").status,
            DoctorStatus::Pass
        );
    }

    #[cfg(unix)]
    #[test]
    fn flags_insecure_icons_dir_and_usage_db_and_vault_perms() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        AppConfig::default().save(&paths).expect("save");
        LocalAuthManager::load_or_create(&paths).expect("local key");
        let _db = UsageDb::open(&paths.usage_db()).expect("db");
        fs::write(paths.vault_file(), b"{}").expect("vault");

        fs::set_permissions(paths.icons_dir(), fs::Permissions::from_mode(0o755)).expect("chmod icons");
        fs::set_permissions(paths.usage_db(), fs::Permissions::from_mode(0o644)).expect("chmod db");
        fs::set_permissions(paths.vault_file(), fs::Permissions::from_mode(0o644)).expect("chmod vault");

        let checks = run_core_doctor_checks(&paths, &AppConfig::default(), None, None, None);
        assert_eq!(
            find_check(&checks, "PICA_HOME permissions (0700)").status,
            DoctorStatus::Fail
        );
        assert_eq!(
            find_check(&checks, "usage.db permissions (0600)").status,
            DoctorStatus::Fail
        );
        assert_eq!(
            find_check(&checks, "Secret store health").status,
            DoctorStatus::Fail
        );
    }

    #[test]
    fn warns_on_dual_vault_split_brain_and_delegates_plugin_verifier() {
        use crate::paths::write_atomic_secure;

        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");

        write_atomic_secure(&paths.vault_file(), b"{}").expect("write vault");
        write_atomic_secure(&paths.keychain_index_file(), b"[]").expect("write kc index");

        // Both vault.enc and keychain-index.json exist -> Warn (with and without active store).
        let store = MemorySecretStore::new();
        let checks_with_store =
            run_core_doctor_checks(&paths, &AppConfig::default(), Some(&store), None, None);
        let secret_check = find_check(&checks_with_store, "Secret store health");
        assert_eq!(secret_check.status, DoctorStatus::Warn);
        assert!(secret_check.detail.contains("split-brain"));

        let checks_no_store =
            run_core_doctor_checks(&paths, &AppConfig::default(), None, None, None);
        let secret_check_none = find_check(&checks_no_store, "Secret store health");
        assert_eq!(secret_check_none.status, DoctorStatus::Warn);
        assert!(secret_check_none.detail.contains("split-brain"));

        // Custom PluginBinaryVerifier callback is invoked for enabled plugins.
        let mut cfg = AppConfig::default();
        cfg.plugins.push(PluginEntry {
            id: "p-custom".into(),
            name: "Custom Plugin".into(),
            executable: "/nonexistent/delegated".into(),
            sha256: "0".repeat(64),
            enabled: true,
            providers: vec![],
            args: vec![],
        });

        let fail_verifier = |entry: &PluginEntry| -> std::result::Result<(), String> {
            Err(format!("custom policy rejected {}", entry.id))
        };
        let failed = run_core_doctor_checks_with_verifiers(
            &paths,
            &cfg,
            Some(&store),
            None,
            None,
            Some(&fail_verifier),
        );
        let p_fail = find_check(&failed, "Plugin binary verification");
        assert_eq!(p_fail.status, DoctorStatus::Fail);
        assert!(p_fail.detail.contains("custom policy rejected p-custom"));

        let ok_verifier = |_entry: &PluginEntry| -> std::result::Result<(), String> { Ok(()) };
        let passed = run_core_doctor_checks_with_verifiers(
            &paths,
            &cfg,
            Some(&store),
            None,
            None,
            Some(&ok_verifier),
        );
        assert_eq!(
            find_check(&passed, "Plugin binary verification").status,
            DoctorStatus::Pass
        );
    }

    #[test]
    fn scan_json_for_secrets_detects_url_embedded_passwords_without_false_positives() {
        // URLs with non-empty passwords must be detected without echoing the credential.
        for bad_url in [
            "http://alice:s3cr3tPass@proxy.example.com:8080",
            "https://:onlypass@proxy.example.com:8443/path",
            "socks5h://user:p@ss:word@127.0.0.1:1080",
            "postgres://dbuser:DbPass99@db.internal:5432/app",
            "proxy is http://u:p@127.0.0.1:7890 here",
        ] {
            let val = serde_json::json!({
                "gateway": { "default_proxy": bad_url }
            });
            let mut findings = Vec::new();
            scan_json_for_secrets(&val, "$", None, &mut findings);
            assert_eq!(
                findings.len(),
                1,
                "expected embedded URL password finding for '{bad_url}', got {findings:?}"
            );
            assert!(
                findings[0].contains("$.gateway.default_proxy"),
                "unexpected finding path: {:?}",
                findings
            );
            assert!(
                !findings[0].contains("s3cr3tPass")
                    && !findings[0].contains("onlypass")
                    && !findings[0].contains("DbPass99"),
                "finding must never echo raw password: {:?}",
                findings
            );
        }

        // Clean URLs, username-only URLs, empty passwords, and `@` in path/query must NOT trigger.
        for clean_url in [
            "http://proxy.example.com:8080",
            "socks5h://127.0.0.1:1080",
            "http://***@proxy.example.com:8080",
            "http://alice@proxy.example.com:8080",
            "http://alice:@proxy.example.com:8080",
            "https://example.com/user:pass@segment",
            "https://example.com/api?email=a:b@example.com",
            "mailto:alice@example.com",
        ] {
            let val = serde_json::json!({
                "gateway": { "default_proxy": clean_url }
            });
            let mut findings = Vec::new();
            scan_json_for_secrets(&val, "$", None, &mut findings);
            assert!(
                findings.is_empty(),
                "clean URL '{clean_url}' triggered false positive: {findings:?}"
            );
        }
    }
}
