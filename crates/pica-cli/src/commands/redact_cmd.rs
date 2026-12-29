use anyhow::{Context, Result};
use pica_core::RedactMode;
use pica_redact::{RedactError, RedactionEngine};

use crate::cli::RedactModeArg;
use crate::context::CliEnv;

pub fn cmd_redact_status(env: &CliEnv) -> Result<()> {
    let cfg = env.load_config()?;
    print_redact_config(&cfg.redaction);
    Ok(())
}

pub fn print_redact_config(cfg: &pica_core::RedactConfig) {
    println!("Redaction: {}", if cfg.enabled { "enabled" } else { "disabled" });
    println!("  mode:           {}", cfg.mode.as_str());
    println!("  detect_secrets: {}", cfg.detect_secrets);
    println!("  detect_pii:     {}", cfg.detect_pii);
    println!("  custom_terms:   {}", cfg.custom_terms.len());
    println!("  custom_regexes: {}", cfg.custom_regexes.len());
    println!("  never_redact:   {}", cfg.never_redact.len());
    println!("  session_ttl:    {}s", cfg.session_ttl_secs);
}

pub fn cmd_redact_on(env: &CliEnv, mode: Option<RedactModeArg>) -> Result<()> {
    let redaction = env.update_config(|cfg| {
        cfg.redaction.enabled = true;
        if let Some(m) = mode {
            cfg.redaction.mode = RedactMode::from(m);
        } else if cfg.redaction.mode == RedactMode::Off {
            cfg.redaction.mode = RedactMode::Redact;
        }

        // Fail fast if enabled custom regexes are invalid — never persist a broken config.
        RedactionEngine::new(cfg.redaction.clone())
            .context("invalid redaction configuration; refusing to save")?;

        Ok(cfg.redaction.clone())
    })?;

    println!("Outbound redaction enabled.");
    print_redact_config(&redaction);
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_redact_off(env: &CliEnv) -> Result<()> {
    let redaction = env.update_config(|cfg| {
        cfg.redaction.enabled = false;
        Ok(cfg.redaction.clone())
    })?;
    println!("Outbound redaction disabled.");
    print_redact_config(&redaction);
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_redact_test(env: &CliEnv, text: &str) -> Result<()> {
    let cfg = env.load_config()?;
    let configured = cfg.redaction.clone();
    let engine = RedactionEngine::new(configured.clone())
        .context("failed to initialize redaction engine from current config")?;

    let needs_masked_preview = !configured.enabled || configured.mode != RedactMode::Redact;
    let masked_preview = if needs_masked_preview {
        let mut preview_cfg = configured.clone();
        preview_cfg.enabled = true;
        preview_cfg.mode = RedactMode::Redact;
        let preview_engine = RedactionEngine::new(preview_cfg)
            .context("failed to initialize masked preview redaction engine")?;
        match preview_engine.preview(text) {
            Ok(outcome) => Some(outcome.text),
            Err(RedactError::Blocked { .. }) => None,
            Err(RedactError::EngineFailure(msg)) => {
                anyhow::bail!("redaction preview engine failure: {msg}")
            }
        }
    } else {
        None
    };

    let mode_note = if !configured.enabled {
        format!("{} (disabled, preview masked)", configured.mode.as_str())
    } else if configured.mode != RedactMode::Redact {
        format!("{} (preview masked)", configured.mode.as_str())
    } else {
        configured.mode.as_str().to_string()
    };

    match engine.preview(text) {
        Ok(outcome) => {
            let preview_text = masked_preview
                .as_deref()
                .unwrap_or(outcome.text.as_str());
            println!("blocked: {}", outcome.blocked);
            println!("mode: {mode_note}");
            println!("redacted: {preview_text}");
            println!("matches: {}", outcome.matches.len());
            for m in &outcome.matches {
                println!(
                    "  - kind={} action={} len={} hint={}",
                    m.kind, m.action, m.value_len, m.prefix_hint
                );
            }
            Ok(())
        }
        Err(RedactError::Blocked { kind, count }) => {
            println!("blocked: true");
            println!("mode: {mode_note}");
            if let Some(preview) = masked_preview.as_deref() {
                println!("redacted: {preview}");
            }
            println!("matches: {count}");
            println!("reason: blocked by redaction policy (kind={kind})");
            Ok(())
        }
        Err(RedactError::EngineFailure(msg)) => {
            anyhow::bail!("redaction engine failure: {msg}")
        }
    }
}
