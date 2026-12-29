use std::collections::HashSet;
use std::path::Path;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use pica_core::{
    is_loopback_host, scan_json_for_secrets, validate_proxy_url, write_atomic_secure, AppConfig,
    ProviderKind,
};
use pica_redact::{validate_custom_regex, RedactionEngine};
use serde_json::{json, Value};

use crate::cli::{ConfigExportArgs, ConfigImportArgs};
use crate::context::CliEnv;

pub fn cmd_config_export(env: &CliEnv, args: ConfigExportArgs) -> Result<()> {
    let cfg = env.load_config()?;
    let cfg_val = serde_json::to_value(&cfg).context("failed to serialize configuration")?;

    let local_key = env.read_local_key_if_present();
    let mut findings = Vec::new();
    scan_json_for_secrets(
        &cfg_val,
        "$",
        local_key.as_deref().map(String::as_str),
        &mut findings,
    );
    if !findings.is_empty() {
        bail!(
            "config export aborted: potential raw secret(s) detected: {}",
            findings.join("; ")
        );
    }

    let payload = json!({
        "version": 1,
        "exported_at": Utc::now(),
        "config": cfg_val,
    });
    let pretty =
        serde_json::to_string_pretty(&payload).context("failed to format exported config JSON")?;

    if let Some(output_path) = args.output.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        write_atomic_secure(Path::new(output_path), format!("{pretty}\n").as_bytes())
            .with_context(|| format!("failed to write exported config to '{output_path}'"))?;
        println!("Exported redacted configuration backup to '{output_path}' (0600)");
    } else {
        println!("{pretty}");
    }
    Ok(())
}

pub fn cmd_config_import(env: &CliEnv, args: ConfigImportArgs) -> Result<()> {
    let path_trimmed = args.path.trim();
    if path_trimmed.is_empty() {
        bail!("import file path must not be empty");
    }
    let raw_text = std::fs::read_to_string(Path::new(path_trimmed))
        .with_context(|| format!("failed to read config import file '{path_trimmed}'"))?;
    let raw_val: Value = serde_json::from_str(&raw_text)
        .with_context(|| format!("invalid JSON in config import file '{path_trimmed}'"))?;

    let Some(obj) = raw_val.as_object() else {
        bail!("config import payload must be a JSON object");
    };
    let cfg_val = if let Some(inner) = obj.get("config") {
        if let Some(version_val) = obj.get("version") {
            if version_val.as_u64() != Some(1) {
                bail!("unsupported config export version: {version_val}");
            }
        }
        inner.clone()
    } else {
        raw_val
    };

    let local_key = env.read_local_key_if_present();
    let mut findings = Vec::new();
    scan_json_for_secrets(
        &cfg_val,
        "$",
        local_key.as_deref().map(String::as_str),
        &mut findings,
    );
    if !findings.is_empty() {
        bail!(
            "config import rejected: potential raw secret(s) detected: {}",
            findings.join("; ")
        );
    }

    let mut imported: AppConfig =
        serde_json::from_value(cfg_val).context("invalid configuration structure")?;
    validate_imported_config(&mut imported)?;

    let providers_count = imported.providers.len();
    let groups_count = imported.groups.len();
    let plugins_count = imported.plugins.len();

    env.update_config(move |cfg| {
        *cfg = imported;
        Ok(())
    })?;

    println!(
        "Imported configuration from '{path_trimmed}' ({providers_count} provider(s), {groups_count} group(s), {plugins_count} plugin(s))"
    );
    env.sync_wired_agents_best_effort();
    env.notify_daemon_reload();
    Ok(())
}

fn looks_like_raw_secret_ref(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("sk-") || t.starts_with("pica-local-") || t.starts_with("pica-ck-")
}

fn validate_imported_config(config: &mut AppConfig) -> Result<()> {
    config.gateway.host = config.gateway.host.trim().to_string();
    if config.gateway.host.is_empty() {
        bail!("gateway.host must not be empty");
    }
    if config.gateway.port == 0 {
        bail!("gateway.port must be between 1 and 65535");
    }
    if config.gateway.request_timeout_secs == 0 {
        bail!("gateway.request_timeout_secs must be at least 1");
    }
    if !is_loopback_host(&config.gateway.host) && !config.gateway.require_local_auth {
        bail!("gateway.require_local_auth cannot be disabled when binding to a non-loopback host");
    }
    if let Some(dp) = config
        .gateway
        .default_proxy
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_proxy_url(dp).map_err(|e| anyhow::anyhow!("invalid gateway.default_proxy: {e}"))?;
    }

    let mut provider_ids = HashSet::new();
    for p in &mut config.providers {
        p.id = p.id.trim().to_string();
        if p.id.is_empty() {
            bail!("providers[].id must not be empty");
        }
        if !provider_ids.insert(p.id.clone()) {
            bail!("duplicate provider id '{}'", p.id);
        }
        if p.name.trim().is_empty() {
            p.name = p.id.clone();
        }
        if !matches!(p.kind, ProviderKind::Plugin { .. }) && p.base_url.trim().is_empty() {
            bail!("provider '{}' base_url must not be empty", p.id);
        }
        if p.timeout_secs == Some(0) {
            bail!("provider '{}' timeout_secs must be at least 1", p.id);
        }
        if let Some(legacy_proxy) = p
            .proxy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_proxy_url(legacy_proxy)
                .map_err(|e| anyhow::anyhow!("invalid proxy for provider '{}': {e}", p.id))?;
        }
        p.proxy_mode
            .validate()
            .map_err(|e| anyhow::anyhow!("invalid proxy_mode for provider '{}': {e}", p.id))?;
        for k in &p.keys {
            if looks_like_raw_secret_ref(&k.key_ref) {
                bail!(
                    "provider '{}' keys[].key_ref must contain logical secret names, never raw API keys",
                    p.id
                );
            }
            k.proxy_mode.validate().map_err(|e| {
                anyhow::anyhow!(
                    "invalid proxy_mode for key '{}' on provider '{}': {e}",
                    k.key_ref,
                    p.id
                )
            })?;
        }
        if p.key_refs.iter().any(|r| looks_like_raw_secret_ref(r)) {
            bail!(
                "provider '{}' key_refs must contain logical secret names, never raw API keys",
                p.id
            );
        }
        p.sync_key_refs();
    }

    let mut group_ids = HashSet::new();
    for g in &mut config.groups {
        g.id = g.id.trim().to_string();
        if g.id.is_empty() {
            bail!("groups[].id must not be empty");
        }
        if !group_ids.insert(g.id.clone()) {
            bail!("duplicate group id '{}'", g.id);
        }
    }
    config
        .validate_group_cycles()
        .map_err(|e| anyhow::anyhow!("invalid routing groups: {e}"))?;

    for rule in &config.redaction.custom_regexes {
        if !rule.enabled {
            continue;
        }
        let has_pattern = !rule.pattern.trim().is_empty();
        let has_prefix = rule
            .prefix
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !has_pattern && !has_prefix {
            bail!("redaction rule '{}' has neither pattern nor prefix", rule.name);
        }
        if has_pattern {
            validate_custom_regex(&rule.pattern).map_err(|e| {
                anyhow::anyhow!("invalid custom regex in redaction rule '{}': {e}", rule.name)
            })?;
        }
    }
    RedactionEngine::new(config.redaction.clone())
        .map_err(|e| anyhow::anyhow!("invalid redaction configuration: {e}"))?;

    let mut plugin_ids = HashSet::new();
    for plugin in &mut config.plugins {
        plugin.id = plugin.id.trim().to_string();
        plugin.sha256 = plugin.sha256.trim().to_ascii_lowercase();
        if plugin.id.is_empty() {
            bail!("plugins[].id must not be empty");
        }
        if !plugin_ids.insert(plugin.id.clone()) {
            bail!("duplicate plugin id '{}'", plugin.id);
        }
        if plugin.sha256.len() != 64 || !plugin.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!(
                "plugin '{}' sha256 must be a 64-character hex digest",
                plugin.id
            );
        }
    }

    let mut client_key_ids = HashSet::new();
    for ck in &config.client_keys {
        let id = ck.id.trim();
        if id.is_empty() {
            bail!("client_keys[].id must not be empty");
        }
        if !client_key_ids.insert(id.to_string()) {
            bail!("duplicate client_key id '{id}'");
        }
        if ck.key_hash.trim().is_empty() {
            bail!("client_key '{id}' key_hash must not be empty");
        }
    }

    Ok(())
}
