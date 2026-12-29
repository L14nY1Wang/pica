use std::time::Duration;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use pica_core::{QuotaSignal, UsageDb};
use pica_gateway::gateway_base_url;
use reqwest::Client;
use serde_json::{json, Value};

use crate::cli::QuotasArgs;
use crate::context::CliEnv;

const BAR_WIDTH: usize = 10;

/// `pica quotas`: fetches live quota cards from the running daemon (`GET /api/quotas/cards` or
/// `POST /api/quotas/cards/refresh`), falling back to cached gateway `QuotaSignal` snapshots
/// in `usage.db` when the daemon is not running.
pub async fn cmd_quotas(env: &CliEnv, args: QuotasArgs) -> Result<()> {
    let cfg = env.load_config()?;
    let base_url = gateway_base_url(&cfg.gateway.host, cfg.gateway.port);
    let path = if args.refresh {
        "/api/quotas/cards/refresh"
    } else {
        "/api/quotas/cards"
    };
    let url = format!("{base_url}{path}");
    let req_timeout = if args.refresh {
        Duration::from_secs(25)
    } else {
        Duration::from_secs(20)
    };

    let client = Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(800))
        .timeout(req_timeout)
        .build()
        .context("failed to build HTTP client")?;

    let mut req = if args.refresh {
        client.post(&url)
    } else {
        client.get(&url)
    };
    if let Some(key) = env.read_local_key_if_present() {
        req = req.header("Authorization", format!("Bearer {}", key.as_str()));
    }

    match req.send().await {
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                bail!(
                    "daemon at {base_url} returned HTTP {} for {path}: {}",
                    status.as_u16(),
                    body.trim()
                );
            }
            let parsed: Value = serde_json::from_str(&body).with_context(|| {
                format!("daemon at {base_url} returned invalid JSON for {path}")
            })?;
            if args.json {
                let pretty = serde_json::to_string_pretty(&parsed)
                    .context("failed to format quota cards JSON")?;
                println!("{pretty}");
            } else {
                print!("{}", render_quota_cards(&parsed, Utc::now()));
            }
            Ok(())
        }
        Err(err) if err.is_connect() => {
            if args.refresh {
                bail!("daemon is not running at {base_url}; cannot perform live --refresh");
            }
            let quotas = load_cached_quotas(env)?;
            if args.json {
                let cards = cached_quotas_to_cards(&quotas);
                let payload = json!({
                    "source": "cache",
                    "daemon_running": false,
                    "cards": cards,
                    "quotas": quotas,
                });
                let pretty = serde_json::to_string_pretty(&payload)
                    .context("failed to format cached quotas JSON")?;
                println!("{pretty}");
            } else {
                println!(
                    "Daemon not running; showing cached gateway quota snapshots. Run 'pica serve' for live provider, plan & balance quotas."
                );
                print!("{}", render_cached_quotas(&quotas, Utc::now()));
            }
            Ok(())
        }
        Err(err) => {
            bail!("failed to query quotas from daemon at {base_url}: {err}");
        }
    }
}

fn cached_quotas_to_cards(quotas: &[QuotaSignal]) -> Vec<Value> {
    let mut by_member: std::collections::BTreeMap<&str, Vec<&QuotaSignal>> =
        std::collections::BTreeMap::new();
    for q in quotas {
        by_member.entry(q.member_key.as_str()).or_default().push(q);
    }
    by_member
        .into_iter()
        .map(|(member_key, signals)| {
            let refreshed_at = signals.iter().map(|s| s.updated_at).max();
            let windows: Vec<Value> = signals
                .iter()
                .map(|s| {
                    let mut w = json!({
                        "label": s.window_name,
                        "remaining_pct": s.remaining_pct,
                        "resets_at": s.resets_at.map(|t| t.to_rfc3339()),
                    });
                    if let Some(usd) = s.remaining_usd {
                        w["display"] = json!(format!("${usd:.4} remaining"));
                    }
                    w
                })
                .collect();
            json!({
                "kind": "cached",
                "name": member_key,
                "stale": true,
                "windows": windows,
                "refreshed_at": refreshed_at.map(|t| t.to_rfc3339()),
            })
        })
        .collect()
}

fn load_cached_quotas(env: &CliEnv) -> Result<Vec<QuotaSignal>> {
    let db_path = env.paths.usage_db();
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let db = UsageDb::open(&db_path).context("failed to open usage database")?;
    db.list_quotas().context("failed to load quota snapshots")
}

fn render_quota_cards(root: &Value, now: DateTime<Utc>) -> String {
    let Some(cards) = root.get("cards").and_then(Value::as_array) else {
        return "No quota cards returned.\n".to_string();
    };
    if cards.is_empty() {
        return "No quota cards available yet.\n".to_string();
    }

    let mut out = String::new();
    for (idx, card) in cards.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let name = json_str(card, "name").unwrap_or("unknown");
        let kind = json_str(card, "kind");
        let plan = json_str(card, "plan");
        let account = json_str(card, "account");
        let stale = card.get("stale").and_then(Value::as_bool).unwrap_or(false);

        let mut meta = Vec::new();
        if let Some(k) = kind {
            meta.push(k.to_string());
        }
        if let Some(p) = plan {
            meta.push(format!("plan={p}"));
        }
        if let Some(a) = account {
            meta.push(a.to_string());
        }
        if stale {
            meta.push("stale".to_string());
        }
        if meta.is_empty() {
            out.push_str(&format!("{name}\n"));
        } else {
            out.push_str(&format!("{name} ({})\n", meta.join(" · ")));
        }

        if let Some(balance) = card.get("balance").and_then(format_balance_value) {
            out.push_str(&format!("  balance: {balance}\n"));
        }
        if let Some(parts) = card.get("balance_parts").and_then(Value::as_array) {
            let formatted: Vec<String> = parts.iter().filter_map(format_balance_part).collect();
            if !formatted.is_empty() {
                out.push_str(&format!("  breakdown: {}\n", formatted.join(" · ")));
            }
        }

        if let Some(windows) = card.get("windows").and_then(Value::as_array) {
            for win in windows {
                let label = json_str(win, "label").unwrap_or("window");
                let pool = json_str(win, "pool");
                let full_label = match pool {
                    Some(p) if !p.is_empty() => format!("{label} ({p})"),
                    _ => label.to_string(),
                };
                let rem_pct = win
                    .get("remaining_pct")
                    .and_then(Value::as_f64)
                    .or_else(|| {
                        win.get("used_pct")
                            .and_then(Value::as_f64)
                            .map(|used| 100.0 - used)
                    });
                let display = json_str(win, "display");
                let reset = json_str(win, "resets_at").and_then(|s| format_reset_countdown(s, now));

                let mut details = Vec::new();
                if let Some(pct) = rem_pct {
                    let bar = render_quota_bar(pct, BAR_WIDTH);
                    let pct_clamped = clamp_pct(pct);
                    details.push(format!("{bar} {pct_clamped:.0}% left"));
                }
                if let Some(d) = display {
                    details.push(d.to_string());
                }
                if let Some(r) = reset {
                    details.push(r);
                }
                if details.is_empty() {
                    out.push_str(&format!("  {full_label:<22} -\n"));
                } else {
                    out.push_str(&format!("  {full_label:<22} {}\n", details.join(" · ")));
                }
            }
        }

        if let Some(err) = json_str(card, "error") {
            out.push_str(&format!("  error: {err}\n"));
        }
        if let Some(refreshed) = json_str(card, "refreshed_at") {
            out.push_str(&format!("  updated: {refreshed}\n"));
        }
    }
    out
}

fn render_cached_quotas(quotas: &[QuotaSignal], now: DateTime<Utc>) -> String {
    if quotas.is_empty() {
        return "No cached quota snapshots recorded yet.\n".to_string();
    }
    let mut out = String::new();
    for q in quotas {
        let bar = render_quota_bar(q.remaining_pct, BAR_WIDTH);
        let pct = clamp_pct(q.remaining_pct);
        let mut details = vec![format!("{bar} {pct:.1}% left")];
        if let Some(usd) = q.remaining_usd {
            details.push(format!("${usd:.4} remaining"));
        }
        if let Some(resets) = q.resets_at {
            details.push(format_reset_duration(resets, now));
        }
        details.push(format!(
            "updated {}",
            q.updated_at.format("%Y-%m-%d %H:%M UTC")
        ));
        let label = format!("{} [{}]", q.member_key, q.window_name);
        out.push_str(&format!("  {label:<36} {}\n", details.join(" · ")));
    }
    out
}

fn render_quota_bar(remaining_pct: f64, width: usize) -> String {
    let pct = clamp_pct(remaining_pct);
    let filled = ((pct / 100.0) * width as f64).round() as usize;
    let filled = filled.min(width);
    let empty = width.saturating_sub(filled);
    format!("[{}{}]", "█".repeat(filled), "░".repeat(empty))
}

fn clamp_pct(pct: f64) -> f64 {
    if pct.is_finite() {
        pct.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn format_reset_countdown(raw: &str, now: DateTime<Utc>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match DateTime::parse_from_rfc3339(trimmed) {
        Ok(dt) => Some(format_reset_duration(dt.with_timezone(&Utc), now)),
        Err(_) => Some(format!("resets {trimmed}")),
    }
}

fn format_reset_duration(resets_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (resets_at - now).num_seconds();
    if secs <= 0 {
        return "resetting now".to_string();
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days >= 1 {
        format!("resets in {days}d{hours}h")
    } else if hours >= 1 {
        format!("resets in {hours}h{mins:02}m")
    } else if mins >= 1 {
        format!("resets in {mins}m")
    } else {
        "resets in <1m".to_string()
    }
}

fn format_balance_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Number(n) => n.as_f64().map(|v| format!("${v:.2}")),
        _ => None,
    }
}

fn format_balance_part(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let t = s.trim();
        return (!t.is_empty()).then(|| t.to_string());
    }
    if let Some(obj) = val.as_object() {
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let amount = obj
            .get("display")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .or_else(|| obj.get("amount").and_then(format_balance_value))
            .or_else(|| obj.get("value").and_then(format_balance_value));
        return match (label, amount) {
            (Some(l), Some(a)) => Some(format!("{l}: {a}")),
            (Some(l), None) => Some(l.to_string()),
            (None, Some(a)) => Some(a),
            (None, None) => None,
        };
    }
    None
}

fn json_str<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;

    #[test]
    fn quota_bar_and_reset_formatting() {
        assert_eq!(render_quota_bar(87.0, 10), "[█████████░]");
        assert_eq!(render_quota_bar(0.0, 10), "[░░░░░░░░░░]");
        assert_eq!(render_quota_bar(100.0, 10), "[██████████]");
        assert_eq!(render_quota_bar(f64::NAN, 10), "[░░░░░░░░░░]");

        let now = DateTime::parse_from_rfc3339("2026-12-29T00:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        assert_eq!(
            format_reset_duration(now + ChronoDuration::minutes(192), now),
            "resets in 3h12m"
        );
        assert_eq!(
            format_reset_duration(now + ChronoDuration::hours(26), now),
            "resets in 1d2h"
        );
        assert_eq!(
            format_reset_duration(now + ChronoDuration::minutes(15), now),
            "resets in 15m"
        );
        assert_eq!(
            format_reset_duration(now - ChronoDuration::seconds(5), now),
            "resetting now"
        );
    }

    #[test]
    fn render_quota_cards_displays_bars_balances_and_errors() {
        let now = DateTime::parse_from_rfc3339("2026-12-29T00:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        let payload = json!({
            "cards": [
                {
                    "kind": "subscription",
                    "name": "Codex",
                    "plan": "Pro",
                    "account": "dev@example.com",
                    "stale": false,
                    "windows": [
                        {
                            "label": "5h window",
                            "remaining_pct": 87.0,
                            "used_pct": 13.0,
                            "resets_at": "2026-12-29T03:12:00Z",
                            "pool": "primary"
                        }
                    ],
                    "refreshed_at": "2026-12-29T00:00:00Z"
                },
                {
                    "kind": "balance",
                    "name": "OpenRouter",
                    "balance": "$12.50",
                    "balance_parts": [
                        {"label": "credits", "amount": 12.5}
                    ],
                    "error": "rate limited",
                    "stale": true,
                    "windows": []
                }
            ]
        });

        let out = render_quota_cards(&payload, now);
        assert!(out.contains("Codex (subscription · plan=Pro · dev@example.com)"), "{out}");
        assert!(out.contains("5h window (primary)"), "{out}");
        assert!(out.contains("[█████████░] 87% left · resets in 3h12m"), "{out}");
        assert!(out.contains("OpenRouter (balance · stale)"), "{out}");
        assert!(out.contains("balance: $12.50"), "{out}");
        assert!(out.contains("breakdown: credits: $12.50"), "{out}");
        assert!(out.contains("error: rate limited"), "{out}");
    }
}
