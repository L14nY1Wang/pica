use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration, Utc};
use pica_core::{
    render_usage_csv, sync_local_sessions_into_db, AppConfig, SourceTotals, UsageDb, UsageFilter,
    UsageScope,
};
use pica_router::RouterEngine;

use crate::cli::{UsageArgs, UsageExportFormat};
use crate::context::CliEnv;

pub fn cmd_usage(env: &CliEnv, args: UsageArgs) -> Result<()> {
    if let Some(days) = args.prune_days {
        let db = UsageDb::open(&env.paths.usage_db()).context("failed to open usage database")?;
        let deleted = db
            .prune_older_than(days)
            .with_context(|| format!("failed to prune usage records older than {days} day(s)"))?;
        println!("Pruned {deleted} usage/redaction record(s) older than {days} day(s).");
        return Ok(());
    }

    let scope = UsageScope::parse(&args.source).ok_or_else(|| {
        anyhow!(
            "invalid --source value '{}': expected one of all, gateway, through, local, direct",
            args.source
        )
    })?;

    let since = usage_since_from_hours(args.hours)?;
    let bucket_hours = if args.hours == 0 {
        24 * 30
    } else if args.hours <= 48 {
        1
    } else {
        24
    };
    let filter = UsageFilter {
        provider_id: clean_filter_value(args.provider),
        model_id: clean_filter_value(args.model),
        group_id: clean_filter_value(args.group),
        client_key_id: clean_filter_value(args.client_key),
        agent_id: clean_filter_value(args.agent),
    };

    let db = UsageDb::open(&env.paths.usage_db()).context("failed to open usage database")?;

    if scope != UsageScope::Gateway && !args.no_sync {
        let home_dir = resolve_local_sessions_home(env);
        let cfg = if env.paths.config_file().is_file() {
            AppConfig::load(&env.paths).unwrap_or_default()
        } else {
            AppConfig::default()
        };
        if let Err(err) = sync_local_sessions_into_db(&db, &home_dir, &cfg) {
            if !args.json && args.export.is_none() {
                eprintln!("warning: local session sync failed: {err}");
            }
        }
    }

    if let Some(format) = args.export {
        let combined = db
            .usage_combined(since, bucket_hours, 10_000, scope, &filter)
            .context("failed to query usage records for export")?;
        let records = &combined.recent_requests;
        match format {
            UsageExportFormat::Csv => {
                print!("{}", render_usage_csv(records));
            }
            UsageExportFormat::Json => {
                let json = serde_json::to_string_pretty(records)
                    .context("failed to serialize usage records as JSON")?;
                println!("{json}");
            }
        }
        return Ok(());
    }

    let combined = db
        .usage_combined(since, bucket_hours, 20, scope, &filter)
        .context("failed to query combined usage")?;

    if args.json {
        let json = serde_json::to_string_pretty(&combined)
            .context("failed to serialize usage output as JSON")?;
        println!("{json}");
        return Ok(());
    }

    let summary = &combined.summary;
    let recent = &combined.recent_requests;

    if args.hours == 0 {
        println!(
            "Usage summary (all time, since {}):",
            summary.since.to_rfc3339()
        );
    } else {
        println!(
            "Usage summary (last {}h, since {}):",
            args.hours,
            summary.since.to_rfc3339()
        );
    }
    if !filter.is_empty() {
        let mut parts = Vec::new();
        if let Some(p) = &filter.provider_id {
            parts.push(format!("provider={p}"));
        }
        if let Some(m) = &filter.model_id {
            parts.push(format!("model={m}"));
        }
        if let Some(g) = &filter.group_id {
            parts.push(format!("group={g}"));
        }
        if let Some(c) = &filter.client_key_id {
            parts.push(format!("client_key={c}"));
        }
        if let Some(a) = &filter.agent_id {
            parts.push(format!("agent={a}"));
        }
        println!("  filters:    {}", parts.join(", "));
    }
    println!(
        "  requests:   {} (errors: {})",
        summary.total_requests, summary.error_requests
    );
    println!(
        "  tokens:     input={} output={} cache_read={} cache_write={} reasoning={}",
        summary.total_input_tokens,
        summary.total_output_tokens,
        summary.total_cache_read_tokens,
        summary.total_cache_write_tokens,
        summary.total_reasoning_tokens
    );
    println!(
        "  latency:    median_ttft_ms={:.1} median_tps={:.1}",
        summary.median_ttft_ms, summary.median_tps
    );
    println!("  cost_usd:   ${:.4}", summary.total_cost_usd);
    println!("  redactions: {}", summary.total_redactions);
    if let Some(sb) = &summary.source_breakdown {
        let gw_tok = total_source_tokens(&sb.gateway);
        let loc_tok = total_source_tokens(&sb.local);
        println!(
            "  Gateway (via pica): {} reqs | {} tok | ${:.4}",
            sb.gateway.requests, gw_tok, sb.gateway.cost_usd
        );
        let meta = if sb.agents_detected.is_empty() {
            format!("{} files indexed", sb.scanned_files)
        } else {
            format!(
                "agents: {}; {} files indexed",
                sb.agents_detected.join(", "),
                sb.scanned_files
            )
        };
        println!(
            "  Local direct:       {} reqs | {} tok | ${:.4}  ({meta})",
            sb.local.requests, loc_tok, sb.local.cost_usd
        );
    }

    if summary.by_provider.is_empty() {
        println!("By provider: (no recorded usage)");
    } else {
        println!("By provider:");
        println!(
            "{:<18} {:<9} {:<7} {:<10} {:<10} {:<10} {:<9} AVG_MS",
            "PROVIDER", "REQUESTS", "ERRORS", "INPUT_TOK", "OUTPUT_TOK", "CACHE_READ", "COST_USD"
        );
        for p in &summary.by_provider {
            println!(
                "{:<18} {:<9} {:<7} {:<10} {:<10} {:<10} {:<9.4} {:.1}",
                p.provider_id,
                p.request_count,
                p.error_count,
                p.input_tokens,
                p.output_tokens,
                p.cache_read_tokens,
                p.cost_usd,
                p.avg_latency_ms
            );
        }
    }

    if summary.by_model.is_empty() {
        println!("By model: (no recorded usage)");
    } else {
        println!("By model:");
        println!(
            "{:<18} {:<24} {:<9} {:<7} {:<10} {:<10} {:<10} {:<10} {:<10} {:<9} AVG_MS",
            "PROVIDER",
            "MODEL",
            "REQUESTS",
            "ERRORS",
            "INPUT_TOK",
            "OUTPUT_TOK",
            "CACHE_READ",
            "CACHE_WRITE",
            "REASONING",
            "COST_USD"
        );
        for m in &summary.by_model {
            println!(
                "{:<18} {:<24} {:<9} {:<7} {:<10} {:<10} {:<10} {:<10} {:<10} {:<9.4} {:.1}",
                m.provider_id,
                m.model_id,
                m.request_count,
                m.error_count,
                m.input_tokens,
                m.output_tokens,
                m.cache_read_tokens,
                m.cache_write_tokens,
                m.reasoning_tokens,
                m.cost_usd,
                m.avg_latency_ms
            );
        }
    }

    if recent.is_empty() {
        println!("Recent requests: (none)");
    } else {
        println!("Recent requests (latest {}):", recent.len());
        println!(
            "{:<8} {:<5} {:<9} {:<9} {:<7} {:<7} {:<6} {:<6} {:<6} ERROR",
            "TIME", "SRC", "PROVIDER", "MODEL", "STATUS", "IN/OUT", "COST", "LAT", "STREAM"
        );
        for rec in recent {
            let time = rec.ts.format("%H:%M:%S").to_string();
            let src_tag = match rec.source.as_deref() {
                Some("local") => "[LOC]",
                _ => "[GW]",
            };
            let err = rec.error_kind.as_deref().unwrap_or("-");
            println!(
                "{:<8} {:<5} {:<9} {:<9} {:<7} {:<7} {:<6} {:<6} {:<6} {}",
                time,
                src_tag,
                rec.provider_id,
                rec.model_id,
                rec.status_code,
                format!("{}/{}", rec.input_tokens, rec.output_tokens),
                format!("${:.4}", rec.cost_usd),
                format!("{}ms", rec.latency_ms),
                if rec.streamed { "yes" } else { "no" },
                err
            );
        }
    }

    Ok(())
}

fn resolve_local_sessions_home(env: &CliEnv) -> PathBuf {
    if let Some(raw) = std::env::var_os("PICA_LOCAL_SESSIONS_HOME") {
        if !raw.is_empty() {
            return PathBuf::from(raw);
        }
    }
    env.home_dir.clone()
}

fn total_source_tokens(t: &SourceTotals) -> u64 {
    t.input_tokens
        .saturating_add(t.output_tokens)
        .saturating_add(t.cache_read_tokens)
        .saturating_add(t.cache_write_tokens)
        .saturating_add(t.reasoning_tokens)
}

fn usage_since_from_hours(hours: u32) -> Result<DateTime<Utc>> {
    if hours == 0 {
        return Ok(DateTime::<Utc>::UNIX_EPOCH);
    }
    let window = Duration::try_hours(i64::from(hours)).ok_or_else(|| {
        anyhow!("invalid --hours value {hours}: usage time window is out of range")
    })?;
    Utc::now()
        .checked_sub_signed(window)
        .ok_or_else(|| anyhow!("invalid --hours value {hours}: usage time window is out of range"))
}

fn clean_filter_value(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub fn cmd_quota(env: &CliEnv) -> Result<()> {
    let db = UsageDb::open(&env.paths.usage_db()).context("failed to open usage database")?;
    let quotas = db.list_quotas().context("failed to load quota snapshots")?;

    if quotas.is_empty() {
        println!("No quota snapshots recorded yet.");
    } else {
        println!(
            "{:<32} {:<16} {:<9} {:<22} {:<10} UPDATED_AT",
            "MEMBER_KEY", "WINDOW", "REMAINING", "RESETS_AT", "REMAIN_USD"
        );
        for q in &quotas {
            let rem = format!("{:.1}%", q.remaining_pct);
            let resets = q
                .resets_at
                .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                .unwrap_or_else(|| "-".to_string());
            let rem_usd = q
                .remaining_usd
                .map(|u| format!("${u:.4}"))
                .unwrap_or_else(|| "-".to_string());
            println!(
                "{:<32} {:<16} {:<9} {:<22} {:<10} {}",
                q.member_key,
                q.window_name,
                rem,
                resets,
                rem_usd,
                q.updated_at.format("%Y-%m-%d %H:%M:%S UTC")
            );
        }
    }

    // Show active routing cooldowns derived from persisted quota/health observations.
    let router = RouterEngine::new();
    router.ingest_quotas(quotas.clone());
    let cooldowns: Vec<_> = router
        .snapshot_health()
        .into_iter()
        .filter(|h| h.cooldown_until.is_some())
        .collect();
    if !cooldowns.is_empty() {
        println!("Active cooldowns:");
        for h in cooldowns {
            println!(
                "  - {} (status={:?}, cooldown_until={})",
                h.member_key,
                h.last_status_code,
                h.cooldown_until
                    .map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                    .unwrap_or_default()
            );
        }
    }

    Ok(())
}
