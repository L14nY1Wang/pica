use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use pica_core::{scan_json_for_secrets, write_atomic_secure, AppConfig};
use pica_gateway::api::system::{
    redact_config_for_export, unwrap_config_import_payload, validate_imported_config,
};
use pica_redact::RedactionEngine;
use serde_json::{json, Value};

use crate::cli::{ConfigExportArgs, ConfigImportArgs};
use crate::context::CliEnv;

pub fn cmd_config_export(env: &CliEnv, args: ConfigExportArgs) -> Result<()> {
    let raw_cfg = env.load_config()?;
    let cfg = redact_config_for_export(&raw_cfg);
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

    let cfg_val = unwrap_config_import_payload(raw_val).map_err(|e| anyhow!("{e}"))?;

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
    validate_imported_config(&mut imported).map_err(|e| anyhow!("{e}"))?;
    RedactionEngine::new(imported.redaction.clone())
        .map_err(|e| anyhow!("invalid redaction configuration: {e}"))?;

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
