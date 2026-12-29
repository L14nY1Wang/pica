use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{Duration as ChronoDuration, Utc};
use pica_agents::AgentRegistry;
use pica_core::{
    detect_lan_ipv4_addresses, is_loopback_host, UsageDb, UsageFilter, UsageScope,
};
use pica_gateway::gateway_base_url;
use reqwest::Client;
use serde_json::Value;

use crate::cli::{ReloadArgs, StatusArgs};
use crate::context::CliEnv;

/// `pica status`: probes `GET /api/health` and (when a local-key is available) `GET /api/overview`
/// on the configured host/port, printing listener status, LAN exposure + detected LAN IPv4
/// addresses, provider/group/agent/client-key counts, and 24h usage summary.
pub async fn cmd_status(env: &CliEnv, args: StatusArgs) -> Result<()> {
    let cfg = env.load_config()?;
    let host = args.host.unwrap_or_else(|| cfg.gateway.host.clone());
    let port = args.port.unwrap_or(cfg.gateway.port);
    let base_url = gateway_base_url(&host, port);

    let client = Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(800))
        .timeout(Duration::from_millis(1500))
        .build()
        .context("failed to build HTTP client")?;

    let (health_json, health_err) = probe_json(&client, &format!("{base_url}/api/health"), None).await;

    let local_key = env.read_local_key_if_present();
    let overview_json = if health_json.is_some() {
        if let Some(key) = local_key.as_deref() {
            let bearer = format!("Bearer {}", key.as_str());
            probe_json(&client, &format!("{base_url}/api/overview"), Some(&bearer))
                .await
                .0
        } else {
            None
        }
    } else {
        None
    };

    println!("Pica daemon status:");
    match &health_json {
        Some(h) => {
            let version = json_str(h, "version").unwrap_or("unknown");
            let auth_req = json_bool(h, "auth_required");
            let auth_str = match auth_req {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            };
            println!(
                "  listener:           healthy at {base_url} (version={version}, auth_required={auth_str})"
            );
        }
        None => {
            let reason = health_err.as_deref().unwrap_or("connection failed");
            println!("  listener:           unreachable at {base_url} ({reason})");
        }
    }

    // LAN exposure + detected LAN IPv4 addresses.
    let (lan_enabled, runtime_host, effective_require_auth, allow_lan_admin, lan_addresses) =
        if let Some(ov) = overview_json.as_ref() {
            let gw = ov.get("gateway");
            let enabled = gw
                .and_then(|g| json_bool(g, "lan_enabled"))
                .unwrap_or_else(|| !is_loopback_host(&host));
            let runtime_host = gw
                .and_then(|g| json_str(g, "runtime_host"))
                .unwrap_or(&host)
                .to_string();
            let req_auth = gw
                .and_then(|g| json_bool(g, "require_local_auth"))
                .unwrap_or(cfg.gateway.require_local_auth);
            let lan_admin = gw
                .and_then(|g| json_bool(g, "allow_lan_admin"))
                .unwrap_or(cfg.gateway.allow_lan_admin);
            let addrs = gw
                .and_then(|g| g.get("lan_addresses"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(detect_lan_ipv4_addresses);
            (enabled, runtime_host, req_auth, lan_admin, addrs)
        } else {
            (
                !is_loopback_host(&host),
                host.clone(),
                cfg.gateway.require_local_auth,
                cfg.gateway.allow_lan_admin,
                detect_lan_ipv4_addresses(),
            )
        };

    if lan_enabled {
        println!(
            "  LAN exposure:       enabled (host={runtime_host}, require_local_auth={effective_require_auth}, allow_lan_admin={allow_lan_admin})"
        );
    } else {
        println!(
            "  LAN exposure:       disabled (loopback host={runtime_host}, require_local_auth={effective_require_auth})"
        );
    }
    if lan_addresses.is_empty() {
        println!("  LAN IPv4 addresses: (none detected)");
    } else {
        println!("  LAN IPv4 addresses: {}", lan_addresses.join(", "));
        if lan_enabled {
            let urls: Vec<String> = lan_addresses
                .iter()
                .map(|ip| format!("http://{ip}:{port}"))
                .collect();
            println!("  LAN URLs:           {}", urls.join(", "));
        }
    }

    // Counts: prefer live overview when reachable, else fall back to local config/agents.
    let providers_count = overview_json
        .as_ref()
        .and_then(|ov| json_u64(ov, "providers_count"))
        .map(|v| v as usize)
        .unwrap_or_else(|| cfg.providers.len());
    let groups_count = overview_json
        .as_ref()
        .and_then(|ov| json_u64(ov, "groups_count"))
        .map(|v| v as usize)
        .unwrap_or_else(|| cfg.groups.len());
    let enabled_client_keys = cfg.client_keys.iter().filter(|k| k.enabled).count();

    let agents_summary = if let Some(ov) = overview_json.as_ref() {
        Some((
            json_u64(ov, "wired_agents_count").unwrap_or(0),
            json_u64(ov, "installed_agents_count").unwrap_or(0),
            json_u64(ov, "drifted_agents_count").unwrap_or(0),
        ))
    } else {
        AgentRegistry::new(&env.paths).ok().and_then(|registry| {
            registry
                .list_status(&env.home_dir, &env.paths, &base_url)
                .ok()
                .map(|statuses| {
                    (
                        statuses.iter().filter(|s| s.wired).count() as u64,
                        statuses.iter().filter(|s| s.installed).count() as u64,
                        statuses.iter().filter(|s| s.port_drifted).count() as u64,
                    )
                })
        })
    };

    println!("  providers:          {providers_count}");
    println!("  groups:             {groups_count}");
    println!(
        "  client keys:        {} ({} enabled)",
        cfg.client_keys.len(),
        enabled_client_keys
    );
    match agents_summary {
        Some((wired, installed, drifted)) => {
            println!(
                "  coding agents:      {wired} wired / {installed} installed ({drifted} drifted)"
            );
        }
        None => println!("  coding agents:      unavailable"),
    }
    if let Some(ov) = overview_json.as_ref() {
        let secret_backend = json_str(ov, "secret_backend").unwrap_or("unknown");
        let redact_enabled = json_bool(ov, "redact_enabled").unwrap_or(false);
        let redact_mode = json_str(ov, "redact_mode").unwrap_or("off");
        println!("  secret backend:     {secret_backend}");
        println!(
            "  redaction:          {} (mode={redact_mode})",
            if redact_enabled { "enabled" } else { "disabled" }
        );
    }

    // 24h usage summary (from live overview when available, else local UsageDb if initialized).
    if let Some(usage) = overview_json.as_ref().and_then(|ov| ov.get("usage_24h")) {
        print_usage_summary_line(usage);
    } else if env.paths.usage_db().exists() {
        let since = Utc::now() - ChronoDuration::hours(24);
        let summary = UsageDb::open(&env.paths.usage_db()).ok().and_then(|db| {
            db.usage_combined(since, 1, 0, UsageScope::All, &UsageFilter::default())
                .ok()
                .map(|c| c.summary)
        });
        if let Some(summary) = summary {
            let (gw_reqs, local_reqs) = summary
                .source_breakdown
                .as_ref()
                .map(|sb| (sb.gateway.requests, sb.local.requests))
                .unwrap_or((summary.total_requests, 0));
            print_usage_line(
                summary.total_requests,
                summary.error_requests,
                summary.total_input_tokens,
                summary.total_output_tokens,
                summary.total_cost_usd,
                summary.total_redactions,
                gw_reqs,
                local_reqs,
            );
        } else {
            println!("  24h usage:          unavailable (failed to read local usage database)");
        }
    } else {
        println!(
            "  24h usage:          0 requests (0 errors), input=0 output=0 tokens, $0.0000, redactions=0"
        );
    }

    Ok(())
}

fn print_usage_summary_line(usage: &Value) {
    let requests = json_u64(usage, "total_requests").unwrap_or(0);
    let errors = json_u64(usage, "error_requests").unwrap_or(0);
    let input = json_u64(usage, "total_input_tokens").unwrap_or(0);
    let output = json_u64(usage, "total_output_tokens").unwrap_or(0);
    let cost = json_f64(usage, "total_cost_usd").unwrap_or(0.0);
    let redactions = json_u64(usage, "total_redactions").unwrap_or(0);
    let gw_reqs = usage
        .get("source_breakdown")
        .and_then(|sb| sb.get("gateway"))
        .and_then(|g| json_u64(g, "requests"))
        .unwrap_or(requests);
    let local_reqs = usage
        .get("source_breakdown")
        .and_then(|sb| sb.get("local"))
        .and_then(|l| json_u64(l, "requests"))
        .unwrap_or(0);
    print_usage_line(
        requests, errors, input, output, cost, redactions, gw_reqs, local_reqs,
    );
}

#[allow(clippy::too_many_arguments)]
fn print_usage_line(
    requests: u64,
    errors: u64,
    input: u64,
    output: u64,
    cost: f64,
    redactions: u64,
    gw_reqs: u64,
    local_reqs: u64,
) {
    if local_reqs > 0 {
        println!(
            "  24h usage:          {requests} reqs (GW: {gw_reqs}, Local: {local_reqs}) ({errors} errors), input={input} output={output} tokens, ${cost:.4}, redactions={redactions}"
        );
    } else {
        println!(
            "  24h usage:          {requests} requests ({errors} errors), input={input} output={output} tokens, ${cost:.4}, redactions={redactions}"
        );
    }
}

/// `pica reload`: explicitly calls `POST /api/reload` on the running daemon and reports whether
/// configuration was reloaded (or a clear error if the daemon is unreachable).
pub async fn cmd_reload(env: &CliEnv, args: ReloadArgs) -> Result<()> {
    let cfg = env.load_config()?;
    let host = args.host.unwrap_or_else(|| cfg.gateway.host.clone());
    let port = args.port.unwrap_or(cfg.gateway.port);
    let base_url = gateway_base_url(&host, port);
    let local_key = env.load_local_key()?;

    let client = Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(1500))
        .timeout(Duration::from_secs(5))
        .build()
        .context("failed to build HTTP client")?;

    let url = format!("{base_url}/api/reload");
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {local_key}"))
        .send()
        .await
        .map_err(|err| {
            anyhow!(
                "failed to reach running daemon at {base_url} ({err}); start it with 'pica serve' or 'pica web'"
            )
        })?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "daemon at {base_url} rejected reload (HTTP {}): {}",
            status.as_u16(),
            body.trim()
        );
    }

    let parsed: Value = serde_json::from_str(&body)
        .with_context(|| format!("daemon at {base_url} returned invalid JSON response"))?;
    match json_bool(&parsed, "reloaded") {
        Some(true) => {
            println!("Configuration reloaded from disk on {base_url}.");
            Ok(())
        }
        Some(false) => {
            println!(
                "Daemon at {base_url} is running; on-disk configuration already matched in-memory state (reloaded=false)."
            );
            Ok(())
        }
        None => bail!(
            "daemon at {base_url} returned unexpected reload response: {}",
            body.trim()
        ),
    }
}

async fn probe_json(
    client: &Client,
    url: &str,
    bearer: Option<&str>,
) -> (Option<Value>, Option<String>) {
    let mut req = client.get(url);
    if let Some(auth) = bearer {
        req = req.header("Authorization", auth);
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status();
            if !status.is_success() {
                return (
                    None,
                    Some(format!("HTTP {}", status.as_u16())),
                );
            }
            match resp.json::<Value>().await {
                Ok(val) => (Some(val), None),
                Err(err) => (None, Some(format!("invalid JSON response: {err}"))),
            }
        }
        Err(err) => (None, Some(err.to_string())),
    }
}

fn json_u64(val: &Value, key: &str) -> Option<u64> {
    val.get(key).and_then(Value::as_u64)
}

fn json_f64(val: &Value, key: &str) -> Option<f64> {
    val.get(key).and_then(Value::as_f64)
}

fn json_bool(val: &Value, key: &str) -> Option<bool> {
    val.get(key).and_then(Value::as_bool)
}

fn json_str<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key).and_then(Value::as_str)
}
