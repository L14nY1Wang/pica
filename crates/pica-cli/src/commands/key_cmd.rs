use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{Duration as ChronoDuration, Utc};
use pica_core::{
    open_secret_store, rotate_client_key, ClientKeyConfig, ClientKeySpec, LocalAuthManager,
};
use zeroize::Zeroizing;

use crate::cli::{KeyCreateArgs, KeyEditArgs};
use crate::context::CliEnv;

pub fn cmd_key_local(env: &CliEnv) -> Result<()> {
    let key = env.load_local_key()?;
    println!("{key}");
    Ok(())
}

/// `pica key rotate-local`: rotates `local-key`, preferring the running daemon's authenticated
/// endpoint when reachable, otherwise rotating on disk via `LocalAuthManager::rotate_local_key`
/// and notifying the daemon with the pre-rotation key. Never fails because no daemon is running.
pub async fn cmd_key_rotate_local(env: &CliEnv) -> Result<()> {
    let cfg = env.load_config()?;
    let old_key = env.read_local_key_if_present();
    let base_url = env.gateway_base_url(&cfg);

    if let Some(old) = old_key.as_deref() {
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_millis(800))
            .timeout(Duration::from_millis(5000))
            .build()
            .context("failed to build HTTP client")?;
        let url = format!("{base_url}/api/client-keys/local/rotate");
        match client
            .post(&url)
            .header("Authorization", format!("Bearer {}", old.as_str()))
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    bail!(
                        "daemon at {base_url} rejected local key rotation (HTTP {}): {}",
                        status.as_u16(),
                        body.trim()
                    );
                }
                let val: serde_json::Value = serde_json::from_str(&body).with_context(|| {
                    format!("daemon at {base_url} returned invalid JSON for local key rotation")
                })?;
                let raw_key = val
                    .get("raw_key")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow!(
                            "daemon at {base_url} returned unexpected local key rotation response"
                        )
                    })?;
                let new_key = Zeroizing::new(raw_key.to_string());
                println!("Rotated local admin key (local-key) via running daemon:");
                println!("  key:    {}", new_key.as_str());
                println!(
                    "IMPORTANT: Save this key now. Previous local admin tokens are no longer valid."
                );
                return Ok(());
            }
            Err(err) if err.is_connect() => {
                // Daemon is unreachable; fall through to on-disk rotation.
            }
            Err(err) => {
                bail!("failed to rotate local admin key via daemon at {base_url}: {err}");
            }
        }
    }

    let auth = LocalAuthManager::rotate_local_key(&env.paths)
        .context("failed to rotate local admin key")?;
    let new_key = Zeroizing::new(auth.local_key().to_string());
    env.sync_wired_agents_best_effort();
    if let Some(old) = old_key.as_deref() {
        env.notify_daemon_reload_with_key(&cfg, old.as_str());
    }
    println!("Rotated local admin key (local-key):");
    println!("  key:    {}", new_key.as_str());
    println!(
        "IMPORTANT: Save this key now. Previous local admin tokens are no longer valid."
    );
    Ok(())
}

pub fn cmd_key_ls(env: &CliEnv) -> Result<()> {
    let cfg = env.load_config()?;
    if cfg.client_keys.is_empty() {
        println!("No scoped client keys configured. Create one with 'pica key create <name>'.");
        return Ok(());
    }

    println!(
        "{:<24} {:<18} {:<18} {:<7} {:<9} {:<11} {:<10} {:<11} {:<6} {:<14} SCOPES",
        "ID", "NAME", "PREFIX", "ENABLED", "DAILY_USD", "MONTHLY_USD", "DAILY_TOK", "MONTHLY_TOK", "RPM", "EXPIRES"
    );
    let now = Utc::now();
    for ck in &cfg.client_keys {
        let daily = ck
            .daily_budget_usd
            .map(|v| format!("${v:.2}"))
            .unwrap_or_else(|| "-".to_string());
        let monthly = ck
            .monthly_budget_usd
            .map(|v| format!("${v:.2}"))
            .unwrap_or_else(|| "-".to_string());
        let daily_tok = format_optional_u64(ck.daily_token_limit);
        let monthly_tok = format_optional_u64(ck.monthly_token_limit);
        let rpm = ck
            .rpm_limit
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        let expires = match ck.expires_at {
            Some(ts) => {
                let date = ts.format("%Y-%m-%d").to_string();
                if ck.is_expired(now) {
                    format!("{date}(exp)")
                } else {
                    date
                }
            }
            None => "-".to_string(),
        };
        let scopes = format_client_key_scopes(ck);
        println!(
            "{:<24} {:<18} {:<18} {:<7} {:<9} {:<11} {:<10} {:<11} {:<6} {:<14} {}",
            ck.id,
            ck.name,
            ck.prefix,
            if ck.enabled { "yes" } else { "no" },
            daily,
            monthly,
            daily_tok,
            monthly_tok,
            rpm,
            expires,
            scopes
        );
    }
    Ok(())
}

pub fn cmd_key_create(env: &CliEnv, args: KeyCreateArgs) -> Result<()> {
    let name = args.name.trim();
    if name.is_empty() {
        bail!("client key name must not be empty");
    }
    validate_budget("daily-usd", args.daily_usd)?;
    validate_budget("monthly-usd", args.monthly_usd)?;
    let allowed_models = parse_csv_list("allowed-models", args.allowed_models.as_deref())?;
    let allowed_providers = parse_csv_list("allowed-providers", args.allowed_providers.as_deref())?;
    let expires_at = compute_expires_at(args.expires_days)?;
    let notes = clean_notes(args.notes);

    let spec = ClientKeySpec {
        name: name.to_string(),
        daily_budget_usd: args.daily_usd,
        monthly_budget_usd: args.monthly_usd,
        daily_token_limit: args.daily_tokens,
        monthly_token_limit: args.monthly_tokens,
        rpm_limit: args.rpm,
        allowed_models,
        allowed_providers,
        expires_at,
        notes,
    };

    let auth = LocalAuthManager::load_or_create(&env.paths)?;
    let (raw_key, ck) = env.update_config(|cfg| {
        let (raw_key, ck) = auth.issue_scoped_client_key(spec);
        cfg.upsert_client_key(ck.clone());
        Ok((raw_key, ck))
    })?;
    if let Ok(secrets) = open_secret_store(&env.paths) {
        let _ = secrets.set(&format!("client_key:{}", ck.id), raw_key.as_str());
    }

    println!("Created scoped client key '{name}':");
    println!("  id:     {}", ck.id);
    println!("  prefix: {}", ck.prefix);
    println!("  key:    {}", raw_key.as_str());
    print_client_key_details(&ck);
    println!(
        "IMPORTANT: Save this key now. Only its SHA-256 hash is stored in config.json and it cannot be recovered later."
    );
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_key_edit(env: &CliEnv, args: KeyEditArgs) -> Result<()> {
    let id = args.id.trim();
    if id.is_empty() {
        bail!("client key id must not be empty");
    }

    let has_any_change = args.name.is_some()
        || args.daily_usd.is_some()
        || args.monthly_usd.is_some()
        || args.daily_tokens.is_some()
        || args.monthly_tokens.is_some()
        || args.rpm.is_some()
        || args.allowed_models.is_some()
        || args.allowed_providers.is_some()
        || args.expires_days.is_some()
        || args.notes.is_some()
        || args.clear_budgets
        || args.clear_scopes
        || args.clear_expiry;
    if !has_any_change {
        bail!("no changes specified; pass at least one edit flag");
    }

    let next_name = match args.name {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                bail!("--name must not be empty");
            }
            Some(trimmed)
        }
        None => None,
    };
    validate_budget("daily-usd", args.daily_usd)?;
    validate_budget("monthly-usd", args.monthly_usd)?;
    let next_allowed_models = match args.allowed_models {
        Some(raw) => Some(parse_csv_list("allowed-models", Some(&raw))?),
        None => None,
    };
    let next_allowed_providers = match args.allowed_providers {
        Some(raw) => Some(parse_csv_list("allowed-providers", Some(&raw))?),
        None => None,
    };
    let next_expires_at = match args.expires_days {
        Some(days) => compute_expires_at(Some(days))?,
        None => None,
    };
    let next_notes = args.notes.map(|n| clean_notes(Some(n)));

    let updated = env.update_config(|cfg| {
        let ck = cfg
            .client_keys
            .iter_mut()
            .find(|k| k.id == id)
            .ok_or_else(|| anyhow!("client key not found: {id}"))?;

        if args.clear_budgets {
            ck.daily_budget_usd = None;
            ck.monthly_budget_usd = None;
            ck.daily_token_limit = None;
            ck.monthly_token_limit = None;
        }
        if args.clear_scopes {
            ck.allowed_models.clear();
            ck.allowed_providers.clear();
        }
        if args.clear_expiry {
            ck.expires_at = None;
        }

        if let Some(name) = next_name {
            ck.name = name;
        }
        if let Some(v) = args.daily_usd {
            ck.daily_budget_usd = Some(v);
        }
        if let Some(v) = args.monthly_usd {
            ck.monthly_budget_usd = Some(v);
        }
        if let Some(v) = args.daily_tokens {
            ck.daily_token_limit = Some(v);
        }
        if let Some(v) = args.monthly_tokens {
            ck.monthly_token_limit = Some(v);
        }
        if let Some(v) = args.rpm {
            ck.rpm_limit = Some(v);
        }
        if let Some(models) = next_allowed_models {
            ck.allowed_models = models;
        }
        if let Some(providers) = next_allowed_providers {
            ck.allowed_providers = providers;
        }
        if let Some(exp) = next_expires_at {
            ck.expires_at = Some(exp);
        }
        if let Some(notes) = next_notes {
            ck.notes = notes;
        }
        Ok(ck.clone())
    })?;

    println!("Updated client key '{}' ({})", updated.id, updated.name);
    print_client_key_details(&updated);
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_key_rotate(env: &CliEnv, id: &str) -> Result<()> {
    let id = id.trim();
    if id.is_empty() {
        bail!("client key id must not be empty");
    }
    let (name, raw_key, ck_id, prefix) = env.update_config(|cfg| {
        let ck = cfg
            .client_keys
            .iter_mut()
            .find(|k| k.id == id)
            .ok_or_else(|| anyhow!("client key not found: {id}"))?;
        let raw = rotate_client_key(ck);
        Ok((ck.name.clone(), raw, ck.id.clone(), ck.prefix.clone()))
    })?;
    if let Ok(secrets) = open_secret_store(&env.paths) {
        let _ = secrets.set(&format!("client_key:{ck_id}"), raw_key.as_str());
    }

    env.notify_daemon_reload();
    println!("Rotated scoped client key '{name}':");
    println!("  id:     {ck_id}");
    println!("  prefix: {prefix}");
    println!("  key:    {}", raw_key.as_str());
    println!(
        "IMPORTANT: Save this key now. Only its SHA-256 hash is stored in config.json and it cannot be recovered later."
    );
    Ok(())
}

fn validate_budget(field: &str, val: Option<f64>) -> Result<()> {
    if let Some(v) = val {
        if !v.is_finite() || v < 0.0 {
            bail!("--{field} must be a finite non-negative number");
        }
    }
    Ok(())
}

fn parse_csv_list(field: &str, raw: Option<&str>) -> Result<Vec<String>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let items: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if items.is_empty() {
        bail!("--{field} must list at least one entry");
    }
    Ok(items)
}

fn compute_expires_at(days: Option<u32>) -> Result<Option<chrono::DateTime<Utc>>> {
    let Some(days) = days else {
        return Ok(None);
    };
    let delta = ChronoDuration::try_days(i64::from(days))
        .ok_or_else(|| anyhow!("--expires-days value {days} is out of range"))?;
    let ts = Utc::now()
        .checked_add_signed(delta)
        .ok_or_else(|| anyhow!("--expires-days value {days} is out of range"))?;
    Ok(Some(ts))
}

fn clean_notes(raw: Option<String>) -> Option<String> {
    raw.map(|n| n.trim().to_string()).filter(|s| !s.is_empty())
}

fn format_optional_u64(val: Option<u64>) -> String {
    val.map(|v| v.to_string())
        .unwrap_or_else(|| "-".to_string())
}

fn format_budget_usd(val: Option<f64>) -> String {
    val.map(|v| format!("${v:.2}"))
        .unwrap_or_else(|| "-".to_string())
}

fn format_client_key_scopes(ck: &ClientKeyConfig) -> String {
    let mut parts = Vec::new();
    if !ck.allowed_models.is_empty() {
        parts.push(format!("models=[{}]", ck.allowed_models.join(",")));
    }
    if !ck.allowed_providers.is_empty() {
        parts.push(format!("providers=[{}]", ck.allowed_providers.join(",")));
    }
    if parts.is_empty() {
        "all".to_string()
    } else {
        parts.join(" ")
    }
}

fn print_client_key_details(ck: &ClientKeyConfig) {
    println!(
        "  limits: daily_usd={}, monthly_usd={}, daily_tokens={}, monthly_tokens={}, rpm={}",
        format_budget_usd(ck.daily_budget_usd),
        format_budget_usd(ck.monthly_budget_usd),
        format_optional_u64(ck.daily_token_limit),
        format_optional_u64(ck.monthly_token_limit),
        ck.rpm_limit
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string())
    );
    println!("  scopes: {}", format_client_key_scopes(ck));
    if let Some(exp) = ck.expires_at {
        println!("  expires: {}", exp.to_rfc3339());
    }
    if let Some(notes) = ck.notes.as_deref().filter(|n| !n.is_empty()) {
        println!("  notes:  {notes}");
    }
}

pub fn cmd_key_set_enabled(env: &CliEnv, id: &str, enabled: bool) -> Result<()> {
    let id = id.trim();
    let ck_name = env.update_config(|cfg| {
        let ck = cfg
            .client_keys
            .iter_mut()
            .find(|k| k.id == id)
            .ok_or_else(|| anyhow!("client key not found: {id}"))?;
        ck.enabled = enabled;
        Ok(ck.name.clone())
    })?;
    println!(
        "Client key '{id}' ({ck_name}) is now {}",
        if enabled { "enabled" } else { "disabled" }
    );
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_key_rm(env: &CliEnv, id: &str) -> Result<()> {
    let id = id.trim();
    env.update_config(|cfg| {
        if !cfg.remove_client_key(id) {
            bail!("client key not found: {id}");
        }
        Ok(())
    })?;
    if let Ok(secrets) = open_secret_store(&env.paths) {
        let _ = secrets.delete(&format!("client_key:{id}"));
    }
    println!("Removed client key '{id}'");
    env.notify_daemon_reload();
    Ok(())
}
