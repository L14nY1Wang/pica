use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use pica_core::{PluginEntry, UsageDb};
use pica_plugin::{compute_file_sha256, PluginAuthStatus, PluginHost, PluginManifest, PluginModel};

use crate::cli::PluginAddArgs;
use crate::context::{probe_gateway_health, validate_id, CliEnv};

pub fn cmd_plugin_ls(env: &CliEnv) -> Result<()> {
    let cfg = env.load_config()?;
    if cfg.plugins.is_empty() {
        println!("No plugins registered. Register one with 'pica plugin add <id> <executable>'.");
        return Ok(());
    }

    println!(
        "{:<18} {:<20} {:<8} {:<12} {:<12} EXECUTABLE",
        "ID", "NAME", "ENABLED", "SHA256", "PROVIDERS"
    );
    for p in &cfg.plugins {
        let short_sha = if p.sha256.chars().count() >= 12 {
            format!("{}...", p.sha256.chars().take(12).collect::<String>())
        } else {
            p.sha256.clone()
        };
        let providers = if p.providers.is_empty() {
            "-".to_string()
        } else {
            p.providers.join(",")
        };
        println!(
            "{:<18} {:<20} {:<8} {:<12} {:<12} {}",
            p.id,
            p.name,
            if p.enabled { "yes" } else { "no" },
            short_sha,
            providers,
            p.executable
        );
    }
    Ok(())
}

pub fn cmd_plugin_add(env: &CliEnv, args: PluginAddArgs) -> Result<()> {
    let id = validate_id("plugin", &args.id)?;
    let raw_exe = args.executable.trim();
    if raw_exe.is_empty() {
        bail!("plugin executable path must not be empty");
    }

    let resolved_path = std::fs::canonicalize(Path::new(raw_exe))
        .with_context(|| format!("plugin executable not found: {raw_exe}"))?;
    let sha256 = compute_file_sha256(&resolved_path)
        .with_context(|| format!("failed to compute SHA-256 for '{}'", resolved_path.display()))?;

    let providers: Vec<String> = args
        .providers
        .as_deref()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let name = args
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| id.clone());
    let plugin_args = args.args;

    let entry = PluginEntry {
        id: id.clone(),
        name,
        executable: resolved_path.to_string_lossy().to_string(),
        sha256: sha256.clone(),
        enabled: args.enable,
        providers: providers.clone(),
        args: plugin_args.clone(),
    };

    env.update_config(move |cfg| {
        cfg.upsert_plugin(entry);
        Ok(())
    })?;

    println!("Registered plugin '{id}':");
    println!("  executable: {}", resolved_path.display());
    println!("  sha256:     {sha256}");
    println!("  enabled:    {}", args.enable);
    if !providers.is_empty() {
        println!("  providers:  {}", providers.join(", "));
    }
    if !plugin_args.is_empty() {
        println!("  args:       {}", plugin_args.join(" "));
    }
    if !args.enable {
        println!("Run 'pica plugin enable {id}' to allow execution.");
    }
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_plugin_set_enabled(env: &CliEnv, id: &str, enabled: bool) -> Result<()> {
    let id = id.trim();
    env.update_config(|cfg| {
        let plugin = cfg
            .plugins
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| anyhow!("plugin not found: {id}"))?;
        plugin.enabled = enabled;
        Ok(())
    })?;
    println!(
        "Plugin '{id}' is now {}",
        if enabled { "enabled" } else { "disabled" }
    );
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_plugin_rm(env: &CliEnv, id: &str) -> Result<()> {
    let id = id.trim();
    env.update_config(|cfg| {
        if !cfg.remove_plugin(id) {
            bail!("plugin not found: {id}");
        }
        Ok(())
    })?;
    println!("Removed plugin '{id}'");
    env.notify_daemon_reload();
    Ok(())
}

pub async fn cmd_plugin_probe(env: &CliEnv, id: &str) -> Result<()> {
    let id = id.trim();
    let cfg = env.load_config()?;
    let entry = cfg
        .find_plugin(id)
        .cloned()
        .ok_or_else(|| anyhow!("plugin not found: {id}"))?;
    if !entry.enabled {
        bail!("plugin '{id}' is disabled; enable it with 'pica plugin enable {id}'");
    }

    let started = Instant::now();
    let host = PluginHost::default();
    let manifest: PluginManifest = host
        .manifest(&entry)
        .await
        .with_context(|| format!("plugin '{id}' manifest probe failed"))?;
    let auth_status: PluginAuthStatus = host
        .auth_status(&entry)
        .await
        .with_context(|| format!("plugin '{id}' auth_status probe failed"))?;
    let elapsed = started.elapsed().as_millis() as u64;

    println!("Plugin '{id}' probe OK (latency={elapsed}ms):");
    println!(
        "  manifest:     {} v{} (id={}, protocol_version={})",
        manifest.name, manifest.version, manifest.id, manifest.protocol_version
    );
    println!(
        "  capabilities: quota={}, login={}, http_fetch={}",
        manifest.supports_quota, manifest.supports_login, manifest.supports_http_fetch
    );
    if manifest.providers.is_empty() {
        println!("  providers:    -");
    } else {
        println!("  providers:    {}", manifest.providers.join(","));
    }
    println!("  auth:         authenticated={}", auth_status.authenticated);
    if let Some(account) = &auth_status.account_label {
        println!("  account:      {account}");
    }
    if let Some(details) = &auth_status.details {
        println!("  details:      {details}");
    }
    Ok(())
}

pub async fn cmd_plugin_models(env: &CliEnv, id: &str) -> Result<()> {
    let id = id.trim();
    let cfg = env.load_config()?;
    let entry = cfg
        .find_plugin(id)
        .cloned()
        .ok_or_else(|| anyhow!("plugin not found: {id}"))?;
    if !entry.enabled {
        bail!("plugin '{id}' is disabled; enable it with 'pica plugin enable {id}'");
    }

    let host = PluginHost::default();
    let models: Vec<PluginModel> = host
        .list_models(&entry)
        .await
        .with_context(|| format!("plugin '{id}' models.list failed"))?;

    if models.is_empty() {
        println!("Plugin '{id}' returned no models.");
        return Ok(());
    }

    println!(
        "{:<28} {:<28} {:<10} MAX_OUTPUT",
        "ID", "DISPLAY_NAME", "CONTEXT"
    );
    for model in &models {
        let context = model
            .context_window
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        let max_out = model
            .max_output_tokens
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        println!(
            "{:<28} {:<28} {:<10} {}",
            model.id, model.display_name, context, max_out
        );
    }
    Ok(())
}

async fn try_login_via_daemon(
    env: &CliEnv,
    cfg: &pica_core::AppConfig,
    id: &str,
    params: &Option<serde_json::Value>,
) -> Result<Option<(PluginAuthStatus, u64)>> {
    if id.contains('/') || id.contains('?') || id.contains('#') {
        return Ok(None);
    }
    let Some(local_key) = env.read_local_key_if_present() else {
        return Ok(None);
    };
    let base_url = env.gateway_base_url(cfg);
    if !probe_gateway_health(&base_url, Duration::from_millis(400)).await {
        return Ok(None);
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(125))
        .build()
        .context("failed to build local daemon HTTP client")?;
    let url = format!("{}/api/plugins/{id}/login", base_url.trim_end_matches('/'));
    let mut req = client
        .post(&url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {}", local_key.as_str()));
    if let Some(body) = params {
        req = req.json(body);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(err) if err.is_connect() => return Ok(None),
        Err(err) if err.is_timeout() => {
            bail!(
                "plugin '{id}' login via local daemon timed out (avoiding duplicate local login): {err}"
            );
        }
        Err(err) => {
            return Err(err).with_context(|| {
                format!("plugin '{id}' login request to local daemon failed after connecting")
            });
        }
    };
    let status = resp.status();
    if status.is_success() {
        let parsed: serde_json::Value = resp
            .json()
            .await
            .context("failed to parse daemon plugin login response")?;
        let auth_status: PluginAuthStatus = serde_json::from_value(
            parsed
                .get("auth_status")
                .cloned()
                .ok_or_else(|| anyhow!("daemon plugin login response missing auth_status"))?,
        )
        .context("failed to decode daemon plugin auth_status")?;
        let latency_ms = parsed
            .get("latency_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        return Ok(Some((auth_status, latency_ms)));
    }
    // 401/404 likely means another instance is bound or hasn't loaded this plugin yet;
    // fall back to local PluginHost execution cleanly.
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let body_text = resp.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<serde_json::Value>(&body_text)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(ToString::to_string))
        .unwrap_or_else(|| body_text.trim().to_string());
    bail!(
        "plugin '{id}' login failed via local daemon (HTTP {}): {}",
        status.as_u16(),
        if detail.is_empty() { "unknown error" } else { &detail }
    );
}

fn details_expect_oauth_code(details: Option<&str>) -> bool {
    details.is_some_and(|d| {
        let lower = d.to_ascii_lowercase();
        lower.contains("submit code") || lower.contains("code required")
    })
}

pub async fn cmd_plugin_login(
    env: &CliEnv,
    id: &str,
    api_key: Option<&str>,
    code: Option<&str>,
    method_index: Option<usize>,
    site: Option<&str>,
) -> Result<()> {
    let id = id.trim();
    let cfg = env.load_config()?;
    let entry = cfg
        .find_plugin(id)
        .cloned()
        .ok_or_else(|| anyhow!("plugin not found: {id}"))?;

    let mut map = serde_json::Map::new();
    if let Some(k) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("api_key".to_string(), serde_json::Value::String(k.to_string()));
    }
    if let Some(c) = code.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("code".to_string(), serde_json::Value::String(c.to_string()));
    }
    if let Some(idx) = method_index {
        map.insert(
            "method_index".to_string(),
            serde_json::Value::Number(serde_json::Number::from(idx as u64)),
        );
    }
    if let Some(s) = site.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("site".to_string(), serde_json::Value::String(s.to_string()));
    }
    let params = if map.is_empty() {
        None
    } else {
        Some(serde_json::Value::Object(map.clone()))
    };

    // Route through the running local daemon when available so stateful two-step OAuth
    // plugins (e.g. PKCE verifier closures in pica-opencode-bridge) keep state across
    // separate `pica plugin login` invocations.
    let (status, elapsed) = if let Some(daemon_res) =
        try_login_via_daemon(env, &cfg, id, &params).await?
    {
        daemon_res
    } else {
        let started = Instant::now();
        let host = PluginHost::default();
        let first_status = host
            .auth_login_with_params(&entry, params)
            .await
            .with_context(|| format!("plugin '{id}' login failed"))?;
        let mut final_status = first_status;
        let mut final_elapsed = started.elapsed().as_millis() as u64;

        let awaiting_code = !final_status.authenticated
            && code.is_none()
            && api_key.is_none()
            && details_expect_oauth_code(final_status.details.as_deref());

        if awaiting_code {
            if std::io::stdin().is_terminal() {
                if let Some(details) = &final_status.details {
                    println!("{details}");
                }
                print!("Enter authorization code (leave empty to cancel): ");
                let _ = std::io::stdout().flush();
                let mut line = String::new();
                if std::io::stdin().lock().read_line(&mut line).is_ok() {
                    let entered = line.trim();
                    if !entered.is_empty() {
                        map.insert(
                            "code".to_string(),
                            serde_json::Value::String(entered.to_string()),
                        );
                        let step2_started = Instant::now();
                        final_status = host
                            .auth_login_with_params(&entry, Some(serde_json::Value::Object(map)))
                            .await
                            .with_context(|| format!("plugin '{id}' login code submission failed"))?;
                        final_elapsed = step2_started.elapsed().as_millis() as u64;
                    }
                }
            } else {
                eprintln!(
                    "note: no running pica daemon detected; two-step OAuth code state is kept in memory per process. Start 'pica serve' first or run 'pica plugin login {id}' in an interactive terminal."
                );
            }
        }
        (final_status, final_elapsed)
    };

    println!("Plugin '{id}' login result:");
    println!("  authenticated: {}", status.authenticated);
    if let Some(account) = &status.account_label {
        println!("  account:       {account}");
    }
    if let Some(details) = &status.details {
        println!("  details:       {details}");
    }
    println!("  latency_ms:    {elapsed}");
    Ok(())
}

pub async fn cmd_plugin_quota(env: &CliEnv, id: &str) -> Result<()> {
    let id = id.trim();
    let cfg = env.load_config()?;
    let entry = cfg
        .find_plugin(id)
        .cloned()
        .ok_or_else(|| anyhow!("plugin not found: {id}"))?;

    let host = PluginHost::default();
    let signals = host
        .fetch_quotas(&entry)
        .await
        .with_context(|| format!("plugin '{id}' quota fetch failed"))?;

    if !signals.is_empty() {
        if let Ok(db) = UsageDb::open(&env.paths.usage_db()) {
            for signal in &signals {
                if let Err(err) = db.upsert_quota(signal) {
                    eprintln!(
                        "warning: failed to persist quota snapshot for '{}': {err}",
                        signal.member_key
                    );
                }
            }
        }
    }

    if signals.is_empty() {
        println!("Plugin '{id}' returned no quota snapshots.");
        return Ok(());
    }

    println!(
        "{:<32} {:<16} {:<9} {:<10} RESETS_AT",
        "MEMBER_KEY", "WINDOW", "REMAINING", "USD_LEFT"
    );
    for sig in &signals {
        let rem = format!("{:.1}%", sig.remaining_pct);
        let usd = sig
            .remaining_usd
            .map(|v| format!("${v:.4}"))
            .unwrap_or_else(|| "-".to_string());
        let resets = sig
            .resets_at
            .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
            .unwrap_or_else(|| "-".to_string());
        println!(
            "{:<32} {:<16} {:<9} {:<10} {}",
            sig.member_key, sig.window_name, rem, usd, resets
        );
    }
    Ok(())
}
