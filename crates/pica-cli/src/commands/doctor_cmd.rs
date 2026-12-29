use std::fs;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use pica_agents::AgentRegistry;
use pica_core::{
    run_core_doctor_checks_with_verifiers, uses_encrypted_vault_backend, AppConfig,
    DoctorCheckItem, DoctorStatus, EncryptedFileVault, PluginEntry, SecretStore,
};
use zeroize::Zeroizing;

use crate::context::{probe_gateway_health, CliEnv};

pub type DoctorCheck = DoctorCheckItem;

#[derive(Debug, Clone)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
    pub pass_count: usize,
    pub warn_count: usize,
    pub fail_count: usize,
}

impl DoctorReport {
    pub fn from_checks(checks: Vec<DoctorCheck>) -> Self {
        let pass_count = checks
            .iter()
            .filter(|c| c.status == DoctorStatus::Pass)
            .count();
        let warn_count = checks
            .iter()
            .filter(|c| c.status == DoctorStatus::Warn)
            .count();
        let fail_count = checks
            .iter()
            .filter(|c| c.status == DoctorStatus::Fail)
            .count();
        Self {
            checks,
            pass_count,
            warn_count,
            fail_count,
        }
    }
}

pub async fn run_doctor(env: &CliEnv) -> Result<DoctorReport> {
    let mut extra_parse_fail: Option<DoctorCheck> = None;
    let cfg = match AppConfig::load(&env.paths) {
        Ok(c) => c,
        Err(err) => {
            if env.paths.config_file().exists() {
                extra_parse_fail = Some(DoctorCheck {
                    status: DoctorStatus::Fail,
                    title: "config.json parse".to_string(),
                    detail: format!("failed to parse config.json: {err}"),
                });
            }
            AppConfig::default()
        }
    };

    // Read local-key only when it already exists on disk; doctor must stay strictly read-only.
    let local_key: Option<Zeroizing<String>> = if env.paths.local_key_file().is_file() {
        fs::read_to_string(env.paths.local_key_file())
            .ok()
            .map(|s| Zeroizing::new(s.trim().to_string()))
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let (secret_store, secret_store_open_err) = open_readonly_secret_store(env);

    let plugin_verifier = |entry: &PluginEntry| -> std::result::Result<(), String> {
        pica_plugin::verify_plugin_binary(entry).map_err(|e| e.to_string())
    };

    let mut checks = run_core_doctor_checks_with_verifiers(
        &env.paths,
        &cfg,
        secret_store.as_deref(),
        local_key.as_ref().map(|s| s.as_str()),
        Some(&pica_redact::validate_custom_regex),
        Some(&plugin_verifier),
    );

    if let Some(err_msg) = secret_store_open_err {
        if let Some(item) = checks.iter_mut().find(|c| c.title == "Secret store health") {
            item.status = DoctorStatus::Fail;
            item.detail = err_msg;
        }
    }
    if let Some(parse_fail) = extra_parse_fail {
        checks.push(parse_fail);
    }

    // Live gateway health check.
    let base_url = env.gateway_base_url(&cfg);
    if probe_gateway_health(&base_url, Duration::from_millis(1200)).await {
        checks.push(DoctorCheck {
            status: DoctorStatus::Pass,
            title: "live gateway health".to_string(),
            detail: format!("healthy at {base_url}/api/health"),
        });
    } else {
        checks.push(DoctorCheck {
            status: DoctorStatus::Warn,
            title: "live gateway health".to_string(),
            detail: format!(
                "gateway not responding at {base_url} (start it with 'pica serve' or 'pica web')"
            ),
        });
    }

    // Installed / wired coding agents.
    match AgentRegistry::new(&env.paths) {
        Ok(registry) => match registry.list_status(&env.home_dir, &env.paths, &base_url) {
            Ok(statuses) => {
                let mut installed_any = false;
                for status in statuses {
                    if !status.installed {
                        continue;
                    }
                    installed_any = true;
                    if status.wired {
                        checks.push(DoctorCheck {
                            status: DoctorStatus::Pass,
                            title: format!("agent {}", status.id),
                            detail: format!(
                                "installed and wired (model={}, protocol={})",
                                status.current_model.as_deref().unwrap_or("<unknown>"),
                                status.protocol.as_str()
                            ),
                        });
                    } else if status.port_drifted {
                        let old_url = status
                            .wired_gateway_url
                            .as_deref()
                            .unwrap_or("<unknown gateway URL>");
                        checks.push(DoctorCheck {
                            status: DoctorStatus::Warn,
                            title: format!("agent {}", status.id),
                            detail: format!(
                                "installed, wired to {} (port drifted from {}); run 'pica agent use {} <model_ref>' to re-sync",
                                old_url, base_url, status.id
                            ),
                        });
                    } else {
                        let hint = status
                            .launch_hint
                            .as_deref()
                            .map(|h| format!("; launch hint: {h}"))
                            .unwrap_or_default();
                        checks.push(DoctorCheck {
                            status: DoctorStatus::Warn,
                            title: format!("agent {}", status.id),
                            detail: format!(
                                "installed but not wired; run 'pica agent use {} <model_ref>'{}",
                                status.id, hint
                            ),
                        });
                    }
                }
                if !installed_any {
                    checks.push(DoctorCheck {
                        status: DoctorStatus::Warn,
                        title: "coding agents".to_string(),
                        detail: "no coding agents detected on this machine".to_string(),
                    });
                }
            }
            Err(err) => checks.push(DoctorCheck {
                status: DoctorStatus::Fail,
                title: "coding agents".to_string(),
                detail: format!("failed to inspect agent status: {err}"),
            }),
        },
        Err(err) => checks.push(DoctorCheck {
            status: DoctorStatus::Fail,
            title: "coding agents".to_string(),
            detail: format!("failed to load agent registry: {err}"),
        }),
    }

    Ok(DoctorReport::from_checks(checks))
}

pub async fn cmd_doctor(env: &CliEnv) -> Result<()> {
    let report = run_doctor(env).await?;
    for check in &report.checks {
        println!("[{}] {}: {}", check.status.label(), check.title, check.detail);
    }
    println!(
        "Summary: {} passed, {} warning(s), {} failure(s)",
        report.pass_count, report.warn_count, report.fail_count
    );
    if report.fail_count > 0 {
        return Err(anyhow!(
            "doctor detected {} security/configuration failure(s)",
            report.fail_count
        ));
    }
    Ok(())
}

/// Opens the secret store strictly read-only for doctor diagnostics.
///
/// Returns `(None, None)` when the encrypted vault is not initialized yet so doctor NEVER creates
/// `vault.key`, `vault.enc`, or other files as a side effect.
fn open_readonly_secret_store(env: &CliEnv) -> (Option<Arc<dyn SecretStore>>, Option<String>) {
    if !env.paths.root().is_dir() {
        return (None, None);
    }
    let vault_path = env.paths.vault_file();
    let key_path = env.paths.vault_key_file();

    if let Ok(pass) = std::env::var("PICA_VAULT_PASSPHRASE") {
        if !pass.is_empty() {
            if !vault_path.is_file() {
                return (None, None);
            }
            return match EncryptedFileVault::open_with_passphrase(vault_path, &pass) {
                Ok(v) => (Some(Arc::new(v) as Arc<dyn SecretStore>), None),
                Err(err) => (None, Some(format!("failed to open secret store: {err}"))),
            };
        }
    }

    if uses_encrypted_vault_backend() {
        if !key_path.is_file() || !vault_path.is_file() {
            return (None, None);
        }
        return match EncryptedFileVault::open_with_keyfile(vault_path, key_path) {
            Ok(v) => (Some(Arc::new(v) as Arc<dyn SecretStore>), None),
            Err(err) => (None, Some(format!("failed to open secret store: {err}"))),
        };
    }

    #[cfg(target_os = "macos")]
    {
        if !pica_home_dirs_ready_for_keychain(env) {
            return (None, None);
        }
        match pica_core::KeychainSecretStore::open(&env.paths) {
            Ok(kc) => (Some(Arc::new(kc) as Arc<dyn SecretStore>), None),
            Err(_) => {
                if vault_path.is_file() && key_path.is_file() {
                    match EncryptedFileVault::open_with_keyfile(vault_path, key_path) {
                        Ok(v) => (Some(Arc::new(v) as Arc<dyn SecretStore>), None),
                        Err(err) => (None, Some(format!("failed to open secret store: {err}"))),
                    }
                } else {
                    (None, None)
                }
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (&vault_path, &key_path);
        (None, None)
    }
}

/// Returns true only when all PICA_HOME state directories already exist with 0700 permissions,
/// so opening the macOS keychain secret store cannot create missing directories or mask an
/// insecure-permissions failure in doctor diagnostics.
#[cfg(target_os = "macos")]
fn pica_home_dirs_ready_for_keychain(env: &CliEnv) -> bool {
    let dirs = [
        env.paths.root().to_path_buf(),
        env.paths.agents_dir(),
        env.paths.backups_dir(),
        env.paths.plugins_dir(),
        env.paths.icons_dir(),
    ];
    for dir in &dirs {
        let Ok(meta) = fs::metadata(dir) else {
            return false;
        };
        if !meta.is_dir() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o777 != 0o700 {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_core::{
        AppPaths, ClientKeyConfig, CustomRule, LocalAuthManager, ProviderConfig, ProviderKind,
        ProxyMode, RoutingStrategy, WireProtocol,
    };
    use tempfile::TempDir;

    type CheckStatus = DoctorStatus;

    fn find_check<'a>(report: &'a DoctorReport, title: &str) -> &'a DoctorCheck {
        report
            .checks
            .iter()
            .find(|c| c.title == title)
            .unwrap_or_else(|| panic!("missing check '{title}'"))
    }

    #[tokio::test]
    async fn doctor_passes_clean_home_and_flags_insecure_perms() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("home");
        paths.ensure_dirs().expect("dirs");

        let env = CliEnv::from_parts(paths.clone(), home);

        let cfg = AppConfig::default();
        cfg.save(&paths).expect("save config");
        LocalAuthManager::load_or_create(&paths).expect("local key");

        let report = run_doctor(&env).await.expect("doctor");
        assert_eq!(
            find_check(&report, "PICA_HOME permissions (0700)").status,
            CheckStatus::Pass
        );
        assert_eq!(
            find_check(&report, "config.json permissions (0600)").status,
            CheckStatus::Pass
        );
        assert_eq!(
            find_check(&report, "local-key permissions (0600)").status,
            CheckStatus::Pass
        );
        assert_eq!(
            find_check(&report, "Config contains zero raw secrets").status,
            CheckStatus::Pass
        );
        assert_eq!(report.fail_count, 0);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(paths.config_file(), fs::Permissions::from_mode(0o644))
                .expect("chmod 644");
            let report2 = run_doctor(&env).await.expect("doctor insecure");
            assert_eq!(
                find_check(&report2, "config.json permissions (0600)").status,
                CheckStatus::Fail
            );
            assert!(report2.fail_count >= 1);
        }
    }

    #[tokio::test]
    async fn doctor_scans_raw_secrets_without_false_positive_on_client_prefix() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("home");
        paths.ensure_dirs().expect("dirs");
        let env = CliEnv::from_parts(paths.clone(), home);

        // 16-char client key prefix must NOT trigger false positive.
        let mut cfg = AppConfig::default();
        cfg.client_keys.push(ClientKeyConfig {
            id: "ck_1".to_string(),
            name: "ci".to_string(),
            key_hash: "0".repeat(64),
            prefix: "pica-ck-01234567".to_string(),
            enabled: true,
            daily_budget_usd: None,
            monthly_budget_usd: None,
            daily_token_limit: None,
            monthly_token_limit: None,
            rpm_limit: None,
            allowed_models: Vec::new(),
            allowed_providers: Vec::new(),
            expires_at: None,
            notes: None,
            created_at: chrono::Utc::now(),
        });
        cfg.save(&paths).expect("save");
        let report = run_doctor(&env).await.expect("doctor");
        assert_eq!(
            find_check(&report, "Config contains zero raw secrets").status,
            CheckStatus::Pass
        );

        // Raw secret value embedded in config.json must FAIL and never echo the secret in detail.
        let raw_secret = format!("sk-test-{}", "0123456789abcdef");
        let mut leaky = cfg.clone();
        leaky.providers.push(ProviderConfig {
            id: "leaky".to_string(),
            name: "Leaky".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: "https://api.openai.com/v1".to_string(),
            models: Vec::new(),
            key_refs: vec!["provider:leaky:default".to_string()],
            keys: Vec::new(),
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::default(),
            key_strategy: RoutingStrategy::default(),
            timeout_secs: None,
            icon_url: None,
            extra_headers: Default::default(),
            extra_query_params: Default::default(),
            skip_redaction: None,
        });
        leaky.save(&paths).expect("save leaky");
        // Inject a raw `api_key` field directly into config.json.
        let mut json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(paths.config_file()).expect("read"))
                .expect("json");
        json["api_key"] = serde_json::Value::String(raw_secret.to_string());
        fs::write(
            paths.config_file(),
            serde_json::to_vec_pretty(&json).expect("ser"),
        )
        .expect("write");

        let report2 = run_doctor(&env).await.expect("doctor leaky");
        let check = find_check(&report2, "Config contains zero raw secrets");
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(!check.detail.contains(&raw_secret), "detail must not leak secret");
        assert!(check.detail.contains("api_key"));

        // Remove `api_key` and put raw secret string directly in base_url -> value-pattern detection.
        json.as_object_mut().expect("obj").remove("api_key");
        json["providers"][0]["base_url"] = serde_json::Value::String(raw_secret.clone());
        fs::write(
            paths.config_file(),
            serde_json::to_vec_pretty(&json).expect("ser"),
        )
        .expect("write");
        let report3 = run_doctor(&env).await.expect("doctor pattern");
        let check3 = find_check(&report3, "Config contains zero raw secrets");
        assert_eq!(check3.status, CheckStatus::Fail);
        assert!(!check3.detail.contains(&raw_secret));
        assert!(check3.detail.contains("raw secret pattern"));
    }

    #[tokio::test]
    async fn doctor_flags_missing_pica_home() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("does-not-exist");
        let paths = AppPaths::from_root(root.clone());
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("home");
        let env = CliEnv::from_parts(paths, home);
        let report = run_doctor(&env).await.expect("doctor");
        assert_eq!(
            find_check(&report, "PICA_HOME permissions (0700)").status,
            CheckStatus::Fail
        );
        assert!(report.fail_count >= 1);
        assert!(!root.exists(), "doctor must not create PICA_HOME");
        assert!(
            !root.join("vault.key").exists(),
            "doctor must not create vault.key"
        );
    }

    #[tokio::test]
    async fn doctor_reports_drifted_agent_gateway_url() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("home");
        paths.ensure_dirs().expect("dirs");
        let env = CliEnv::from_parts(paths.clone(), home.clone());

        let cfg = AppConfig::default();
        cfg.save(&paths).expect("save config");
        LocalAuthManager::load_or_create(&paths).expect("local key");

        // Simulate a Codex CLI config wired to an outdated local port.
        let codex_dir = home.join(".codex");
        fs::create_dir_all(&codex_dir).expect("mkdir .codex");
        fs::write(
            codex_dir.join("config.toml"),
            "model_provider = \"pica\"\nmodel = \"openai/gpt-4o\"\n\n[model_providers.pica]\nname = \"pica\"\nbase_url = \"http://127.0.0.1:9999/v1\"\nwire_api = \"responses\"\n",
        )
        .expect("write codex config");

        let report = run_doctor(&env).await.expect("doctor");
        let check = find_check(&report, "agent codex");
        assert_eq!(check.status, CheckStatus::Warn);
        let expected_active = env.gateway_base_url(&cfg);
        assert!(
            check.detail.contains(
                &format!(
                    "installed, wired to http://127.0.0.1:9999/v1 (port drifted from {expected_active})"
                )
            ),
            "detail: {}",
            check.detail
        );
    }

    #[test]
    fn doctor_validates_custom_redaction_regex_syntax() {
        assert!(pica_redact::validate_custom_regex("(?i)secret-[0-9]+").is_ok());
        assert!(pica_redact::validate_custom_regex("([unclosed").is_err());
    }

    #[tokio::test]
    async fn doctor_flags_invalid_custom_regex_rule() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("home");
        paths.ensure_dirs().expect("dirs");
        let env = CliEnv::from_parts(paths.clone(), home);

        let mut cfg = AppConfig::default();
        cfg.redaction.custom_regexes.push(CustomRule {
            name: "bad-rule".to_string(),
            pattern: "([unclosed".to_string(),
            prefix: None,
            kind: "CUSTOM".to_string(),
            enabled: true,
        });
        cfg.save(&paths).expect("save");
        LocalAuthManager::load_or_create(&paths).expect("local key");

        let report = run_doctor(&env).await.expect("doctor");
        let check = find_check(&report, "Custom redaction rules");
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(report.fail_count >= 1);
    }
}
