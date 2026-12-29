//! Configured-provider plugin quota sources (`pica-plugin`) and live gateway rate-limit signals.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::future::join_all;
use pica_core::{AppConfig, PluginEntry, ProviderConfig, ProviderKind, QuotaSignal};
use pica_plugin::PluginManifest;
use tokio::time::timeout;
use tracing::debug;

use crate::quota_cards::{
    clamp_pct, infer_window_secs, key_account_label, round2, window_label, QuotaCard,
    QuotaWindowCard,
};
use crate::state::GatewayState;

const PLUGIN_MANIFEST_TIMEOUT: Duration = Duration::from_secs(5);
const PLUGIN_QUOTA_TIMEOUT: Duration = Duration::from_secs(14);

pub(crate) fn is_configured_plugin_provider(
    config: &AppConfig,
    plugin_id: &str,
    provider_id: &str,
) -> bool {
    config.find_provider(provider_id).is_some_and(|p| {
        p.enabled && matches!(&p.kind, ProviderKind::Plugin { plugin_id: pid } if pid == plugin_id)
    })
}

pub(crate) fn plugin_signal_provider_id<'a>(sig: &'a QuotaSignal, fallback: &'a str) -> &'a str {
    let prefix = sig.member_key.split(':').next().unwrap_or("").trim();
    if prefix.is_empty() {
        fallback
    } else {
        prefix
    }
}

fn first_configured_plugin_provider<'a>(
    config: &'a AppConfig,
    plugin_id: &str,
) -> Option<&'a ProviderConfig> {
    config.providers.iter().find(|p| {
        p.enabled && matches!(&p.kind, ProviderKind::Plugin { plugin_id: pid } if pid == plugin_id)
    })
}

// ---------- Source 1: Enabled `pica-plugin` Quota Plugins for Configured Providers ----------

pub(super) async fn fetch_plugin_cards(
    state: &GatewayState,
    filter_plugin_id: Option<&str>,
) -> Vec<QuotaCard> {
    let config = state.config_snapshot();
    let enabled_plugins: Vec<PluginEntry> = config
        .plugins
        .iter()
        .filter(|p| {
            p.enabled
                && first_configured_plugin_provider(&config, &p.id).is_some()
                && filter_plugin_id.is_none_or(|pid| p.id == pid)
        })
        .cloned()
        .collect();

    if enabled_plugins.is_empty() {
        return Vec::new();
    }

    let futures = enabled_plugins.into_iter().map(|entry| {
        let cfg = std::sync::Arc::clone(&config);
        async move { fetch_single_plugin_cards(state, &entry, &cfg).await }
    });

    join_all(futures).await.into_iter().flatten().collect()
}

async fn fetch_single_plugin_cards(
    state: &GatewayState,
    entry: &PluginEntry,
    config: &AppConfig,
) -> Vec<QuotaCard> {
    let manifest = match timeout(PLUGIN_MANIFEST_TIMEOUT, state.plugins.manifest(entry)).await {
        Ok(Ok(m)) => m,
        Ok(Err(err)) => {
            debug!(plugin_id = %entry.id, error = %err, "skipping plugin manifest error during quota fetch");
            return Vec::new();
        }
        Err(_) => {
            debug!(plugin_id = %entry.id, "skipping plugin manifest timeout during quota fetch");
            return Vec::new();
        }
    };

    if !manifest.supports_quota {
        return Vec::new();
    }

    let now = Utc::now();
    match timeout(PLUGIN_QUOTA_TIMEOUT, state.plugins.fetch_quotas(entry)).await {
        Ok(Ok(signals)) => {
            for sig in &signals {
                let pid = plugin_signal_provider_id(sig, &entry.id);
                if !is_configured_plugin_provider(config, &entry.id, pid) {
                    continue;
                }
                state.router.ingest_quota(sig.clone());
                let _ = state.upsert_quota_async(sig.clone()).await;
            }
            cards_from_plugin_signals(entry, &manifest, &signals, config, now)
        }
        Ok(Err(err)) => vec![plugin_error_card(entry, &manifest, config, err.to_string(), now)],
        Err(_) => vec![plugin_error_card(
            entry,
            &manifest,
            config,
            "插件额度查询超时".to_string(),
            now,
        )],
    }
}

fn plugin_error_card(
    entry: &PluginEntry,
    manifest: &PluginManifest,
    config: &AppConfig,
    error: String,
    now: DateTime<Utc>,
) -> QuotaCard {
    let configured = first_configured_plugin_provider(config, &entry.id);
    let provider_id = configured
        .map(|p| p.id.clone())
        .or_else(|| manifest.providers.first().cloned())
        .unwrap_or_else(|| entry.id.clone());
    let name = configured
        .map(|p| p.name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            if manifest.name.trim().is_empty() {
                entry.name.clone()
            } else {
                manifest.name.clone()
            }
        });

    QuotaCard {
        id: format!("plugin:{}", entry.id),
        kind: "plugin".to_string(),
        source: "plugin".to_string(),
        provider_id,
        name,
        plan: None,
        account: None,
        windows: Vec::new(),
        balance: None,
        balance_parts: Vec::new(),
        subscription_until: None,
        updated_at: Some(now),
        error: Some(error),
        stale: false,
    }
}

/// Groups plugin `QuotaSignal`s by configured, enabled provider prefix, deduplicating identical
/// `(window_name, remaining_pct, resets_at)` entries emitted across multiple models.
pub fn cards_from_plugin_signals(
    entry: &PluginEntry,
    manifest: &PluginManifest,
    signals: &[QuotaSignal],
    config: &AppConfig,
    now: DateTime<Utc>,
) -> Vec<QuotaCard> {
    let mut by_provider: BTreeMap<String, Vec<&QuotaSignal>> = BTreeMap::new();
    for sig in signals {
        let prefix = sig.member_key.split(':').next().unwrap_or("").trim();
        let pid = if prefix.is_empty() {
            entry.id.as_str()
        } else {
            prefix
        };
        if !is_configured_plugin_provider(config, &entry.id, pid) {
            continue;
        }
        by_provider.entry(pid.to_string()).or_default().push(sig);
    }

    let mut cards = Vec::with_capacity(by_provider.len());
    for (provider_id, group_signals) in by_provider {
        let mut seen: HashSet<(String, i64, Option<i64>)> = HashSet::new();
        let mut windows = Vec::new();
        let mut balance: Option<String> = None;
        let mut latest_update: Option<DateTime<Utc>> = None;

        for sig in group_signals {
            latest_update = Some(match latest_update {
                Some(prev) => prev.max(sig.updated_at),
                None => sig.updated_at,
            });
            if balance.is_none() {
                balance = sig
                    .remaining_usd
                    .filter(|v| v.is_finite())
                    .map(|usd| format!("${usd:.2}"));
            }

            let remaining_pct = round2(clamp_pct(sig.remaining_pct));
            let dedup_key = (
                sig.window_name.clone(),
                (remaining_pct * 100.0).round() as i64,
                sig.resets_at.map(|t| t.timestamp()),
            );
            if !seen.insert(dedup_key) {
                continue;
            }

            let used_pct = round2(100.0 - remaining_pct);
            windows.push(QuotaWindowCard {
                name: sig.window_name.clone(),
                label: window_label(&sig.window_name),
                used_pct,
                remaining_pct,
                resets_at: sig.resets_at,
                window_secs: infer_window_secs(&sig.window_name),
                amount_used: None,
                amount_limit: None,
                unit: None,
                pool: None,
                display: None,
                aside: false,
            });
        }

        if windows.is_empty() && balance.is_none() {
            continue;
        }

        let name = config
            .find_provider(&provider_id)
            .map(|p| p.name.clone())
            .or_else(|| {
                if manifest.providers.len() <= 1 && !manifest.name.trim().is_empty() {
                    Some(manifest.name.clone())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| provider_id.clone());

        cards.push(QuotaCard {
            id: format!("plugin:{}:{provider_id}", entry.id),
            kind: "plugin".to_string(),
            source: "plugin".to_string(),
            provider_id,
            name,
            plan: None,
            account: None,
            windows,
            balance,
            balance_parts: Vec::new(),
            subscription_until: None,
            updated_at: latest_update.or(Some(now)),
            error: None,
            stale: false,
        });
    }

    cards
}

// ---------- Source 6: Live Gateway Rate-Limit & Quota Windows (`gateway-headers`) ----------

/// Parses a `member_key` formatted as `<provider_id>:<model_id>` or
/// `<provider_id>:<model_id>:<key_ref>` into `(provider_id, Option<model_id>, Option<key_ref>)`.
///
/// Matches known `key_ref` suffixes from `provider.effective_keys()` first so colon-containing
/// key refs (e.g. `provider:openai:default`) and colon-containing model IDs (e.g.
/// `ollama:llama3.2:latest`) are both parsed without truncation.
fn parse_gateway_member_key<'a>(
    member_key: &'a str,
    provider: Option<&ProviderConfig>,
) -> (&'a str, Option<&'a str>, Option<String>) {
    let Some((raw_pid, raw_rest)) = member_key.split_once(':') else {
        return (member_key.trim(), None, None);
    };
    let provider_id = raw_pid.trim();
    let rest = raw_rest.trim();
    if rest.is_empty() {
        return (provider_id, None, None);
    }

    // 1. Match known configured key_refs by suffix (longest first to handle nested suffixes).
    if let Some(p) = provider {
        let mut key_refs: Vec<String> = p
            .effective_keys()
            .into_iter()
            .map(|k| k.key_ref.trim().to_string())
            .filter(|kr| !kr.is_empty())
            .collect();
        key_refs.sort_by_key(|a| std::cmp::Reverse(a.len()));
        for kr in key_refs {
            let suffix = format!(":{kr}");
            if let Some(model) = rest.strip_suffix(&suffix) {
                let model_opt = (!model.trim().is_empty()).then_some(model.trim());
                return (provider_id, model_opt, Some(kr));
            }
        }
    }

    // 2. Fallback for removed/unconfigured `provider:<id>:<slot>` suffixes without breaking
    //    colon-containing models like `ollama:llama3.2:latest`.
    let provider_prefix = format!(":provider:{provider_id}:");
    if let Some(idx) = rest.rfind(&provider_prefix) {
        let model = rest[..idx].trim();
        let kr = rest[idx + 1..].trim();
        return (
            provider_id,
            (!model.is_empty()).then_some(model),
            (!kr.is_empty()).then(|| kr.to_string()),
        );
    }

    (provider_id, Some(rest), None)
}

/// Converts live `RouterEngine::snapshot_quotas()` signals into [`QuotaCard`] items,
/// skipping any `provider_id` already represented by a `"plugin"` card.
pub fn cards_from_gateway_signals(
    signals: &[QuotaSignal],
    config: &AppConfig,
    excluded_plugin_providers: &HashSet<String>,
    now: DateTime<Utc>,
) -> Vec<QuotaCard> {
    cards_from_gateway_signals_filtered(
        signals,
        config,
        excluded_plugin_providers,
        &HashSet::new(),
        now,
    )
}

/// Converts live `RouterEngine::snapshot_quotas()` signals into [`QuotaCard`] items,
/// skipping `provider_id`s covered by `"plugin"` cards and specific `(provider_id, key_ref, window_name)`
/// tuples already displayed on a `"plan"` card (so other keys and `retry_after` alerts stay visible).
pub(super) fn cards_from_gateway_signals_filtered(
    signals: &[QuotaSignal],
    config: &AppConfig,
    excluded_plugin_providers: &HashSet<String>,
    covered_plan_signals: &HashSet<(String, Option<String>, String)>,
    now: DateTime<Utc>,
) -> Vec<QuotaCard> {
    let mut grouped: BTreeMap<String, Vec<&QuotaSignal>> = BTreeMap::new();
    for sig in signals {
        if sig.resets_at.is_some_and(|reset| reset <= now) {
            continue;
        }
        let provider_id = sig.member_key.split(':').next().unwrap_or("").trim();
        if provider_id.is_empty() || excluded_plugin_providers.contains(provider_id) {
            continue;
        }
        let Some(provider) = config.find_provider(provider_id).filter(|p| p.enabled) else {
            continue;
        };
        let (_, _, key_ref) = parse_gateway_member_key(&sig.member_key, Some(provider));
        if covered_plan_signals.contains(&(
            provider_id.to_string(),
            key_ref,
            sig.window_name.clone(),
        )) {
            continue;
        }
        grouped.entry(sig.member_key.clone()).or_default().push(sig);
    }

    let mut cards = Vec::with_capacity(grouped.len());
    for (member_key, group_signals) in grouped {
        let raw_pid = member_key.split(':').next().unwrap_or("").trim();
        let Some(provider) = config.find_provider(raw_pid).filter(|p| p.enabled) else {
            continue;
        };
        let (provider_id_str, model_id, key_ref) =
            parse_gateway_member_key(&member_key, Some(provider));
        let provider_id = provider_id_str.to_string();

        let provider_name = provider.name.clone();
        let name = match model_id {
            Some(m) => format!("{provider_name} · {m}"),
            None => provider_name,
        };
        let account = key_ref.as_deref().and_then(|kr| {
            provider
                .find_key_entry(kr)
                .and_then(|entry| key_account_label(&entry))
        });

        let mut windows = Vec::with_capacity(group_signals.len());
        let mut balance: Option<String> = None;
        let mut latest_update: Option<DateTime<Utc>> = None;

        for sig in group_signals {
            latest_update = Some(match latest_update {
                Some(prev) => prev.max(sig.updated_at),
                None => sig.updated_at,
            });
            if balance.is_none() {
                balance = sig
                    .remaining_usd
                    .filter(|v| v.is_finite())
                    .map(|usd| format!("${usd:.2}"));
            }

            let remaining_pct = round2(clamp_pct(sig.remaining_pct));
            let used_pct = round2(100.0 - remaining_pct);
            windows.push(QuotaWindowCard {
                name: sig.window_name.clone(),
                label: window_label(&sig.window_name),
                used_pct,
                remaining_pct,
                resets_at: sig.resets_at,
                window_secs: infer_window_secs(&sig.window_name),
                amount_used: None,
                amount_limit: None,
                unit: None,
                pool: None,
                display: None,
                aside: false,
            });
        }

        windows.sort_by(|a, b| {
            a.window_secs
                .unwrap_or(u64::MAX)
                .cmp(&b.window_secs.unwrap_or(u64::MAX))
                .then_with(|| a.name.cmp(&b.name))
        });

        cards.push(QuotaCard {
            id: format!("gateway:{member_key}"),
            kind: "gateway".to_string(),
            source: "gateway-headers".to_string(),
            provider_id,
            name,
            plan: None,
            account,
            windows,
            balance,
            balance_parts: Vec::new(),
            subscription_until: None,
            updated_at: latest_update,
            error: None,
            stale: false,
        });
    }

    cards
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use chrono::TimeZone;
    use pica_core::{ProviderKeyEntry, ProviderKind, ProxyMode, WireProtocol};

    use crate::quota_cards::sort_quota_cards;

    fn sample_provider(id: &str, name: &str, base_url: &str) -> ProviderConfig {
        ProviderConfig {
            id: id.to_string(),
            name: name.to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: base_url.to_string(),
            models: Vec::new(),
            key_refs: vec![format!("provider:{id}:default")],
            keys: Vec::new(),
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::Inherit,
            key_strategy: Default::default(),
            timeout_secs: None,
            extra_headers: BTreeMap::new(),
            extra_query_params: BTreeMap::new(),
            skip_redaction: None,
            icon_url: None,
        }
    }

    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 4, 15, 12, 0, 0)
            .single()
            .expect("ts")
    }

    #[test]
    fn plugin_dedup_gateway_exclusion_sorting_and_member_key_suffix_parsing() {
        let now = fixed_now();
        let reset = now + chrono::Duration::hours(3);

        let mut cfg = AppConfig::default();
        cfg.providers.push(sample_provider(
            "anthropic",
            "Anthropic",
            "https://api.anthropic.com",
        ));

        let mut openai = sample_provider("openai", "OpenAI", "https://api.openai.com/v1");
        openai.keys = vec![ProviderKeyEntry {
            key_ref: "provider:openai:default".to_string(),
            label: "Work Team Key".to_string(),
            enabled: true,
            ..ProviderKeyEntry::default()
        }];
        cfg.providers.push(openai);

        let mut ollama = sample_provider("ollama", "Ollama", "http://127.0.0.1:11434/v1");
        ollama.kind = ProviderKind::Local;
        ollama.key_refs.clear();
        cfg.providers.push(ollama);

        let mut wb_provider = sample_provider("workbuddy", "WorkBuddy", "http://plugin.local");
        wb_provider.kind = ProviderKind::Plugin {
            plugin_id: "workbuddy".to_string(),
        };
        wb_provider.key_refs.clear();
        cfg.providers.push(wb_provider);

        let mut wb_ai_disabled =
            sample_provider("workbuddy-ai", "WorkBuddy AI", "http://plugin.local");
        wb_ai_disabled.kind = ProviderKind::Plugin {
            plugin_id: "workbuddy".to_string(),
        };
        wb_ai_disabled.key_refs.clear();
        wb_ai_disabled.enabled = false;
        cfg.providers.push(wb_ai_disabled);

        let entry = PluginEntry {
            id: "workbuddy".to_string(),
            name: "WorkBuddy".to_string(),
            executable: "/usr/local/bin/pica-workbuddy".to_string(),
            sha256: "0".repeat(64),
            enabled: true,
            providers: vec!["workbuddy".to_string(), "workbuddy-ai".to_string()],
            args: Vec::new(),
        };
        let manifest = PluginManifest {
            id: "workbuddy".to_string(),
            name: "WorkBuddy".to_string(),
            version: "0.1.0".to_string(),
            protocol_version: 1,
            providers: vec!["workbuddy".to_string(), "workbuddy-ai".to_string()],
            supports_quota: true,
            supports_login: true,
            supports_http_fetch: false,
        };

        let plugin_signals = vec![
            QuotaSignal {
                member_key: "workbuddy:claude-sonnet".to_string(),
                window_name: "5h".to_string(),
                remaining_pct: 65.0,
                resets_at: Some(reset),
                remaining_usd: Some(12.34),
                updated_at: now,
            },
            QuotaSignal {
                member_key: "workbuddy:gpt-5".to_string(),
                window_name: "5h".to_string(),
                remaining_pct: 65.0,
                resets_at: Some(reset),
                remaining_usd: Some(12.34),
                updated_at: now,
            },
            // Disabled plugin provider must NOT produce a quota card.
            QuotaSignal {
                member_key: "workbuddy-ai:gpt-5".to_string(),
                window_name: "5h".to_string(),
                remaining_pct: 80.0,
                resets_at: Some(reset),
                remaining_usd: None,
                updated_at: now,
            },
            // Unconfigured plugin provider must NOT produce a quota card.
            QuotaSignal {
                member_key: "unconfigured-wb:gpt-5".to_string(),
                window_name: "5h".to_string(),
                remaining_pct: 50.0,
                resets_at: Some(reset),
                remaining_usd: None,
                updated_at: now,
            },
        ];

        let plugin_cards = cards_from_plugin_signals(&entry, &manifest, &plugin_signals, &cfg, now);
        assert_eq!(plugin_cards.len(), 1);
        assert_eq!(plugin_cards[0].id, "plugin:workbuddy:workbuddy");
        assert_eq!(plugin_cards[0].windows.len(), 1);
        assert_eq!(plugin_cards[0].balance.as_deref(), Some("$12.34"));

        let mut all_signals = plugin_signals;
        // Unconfigured gateway provider signal must be ignored.
        all_signals.push(QuotaSignal {
            member_key: "deleted-provider:model-x".to_string(),
            window_name: "5h".to_string(),
            remaining_pct: 50.0,
            resets_at: Some(reset),
            remaining_usd: None,
            updated_at: now,
        });
        all_signals.push(QuotaSignal {
            member_key: "anthropic:claude-sonnet-4".to_string(),
            window_name: "requests".to_string(),
            remaining_pct: 80.0,
            resets_at: Some(reset),
            remaining_usd: None,
            updated_at: now,
        });
        all_signals.push(QuotaSignal {
            member_key: "anthropic:claude-sonnet-4".to_string(),
            window_name: "5h".to_string(),
            remaining_pct: 55.0,
            resets_at: Some(reset),
            remaining_usd: None,
            updated_at: now,
        });
        // Multi-segment key_ref with colons must resolve label & preserve model name!
        all_signals.push(QuotaSignal {
            member_key: "openai:gpt-4o:provider:openai:default".to_string(),
            window_name: "requests".to_string(),
            remaining_pct: 40.0,
            resets_at: Some(reset),
            remaining_usd: None,
            updated_at: now,
        });
        // Colon-containing model tag without key_ref must NOT truncate `:latest`!
        all_signals.push(QuotaSignal {
            member_key: "ollama:llama3.2:latest".to_string(),
            window_name: "requests".to_string(),
            remaining_pct: 90.0,
            resets_at: Some(reset),
            remaining_usd: None,
            updated_at: now,
        });

        let excluded: HashSet<String> =
            plugin_cards.iter().map(|c| c.provider_id.clone()).collect();
        let gw_cards = cards_from_gateway_signals(&all_signals, &cfg, &excluded, now);
        assert_eq!(gw_cards.len(), 3);

        let anth = gw_cards
            .iter()
            .find(|c| c.provider_id == "anthropic")
            .expect("anthropic card");
        assert_eq!(anth.id, "gateway:anthropic:claude-sonnet-4");
        assert_eq!(anth.name, "Anthropic · claude-sonnet-4");
        assert_eq!(anth.windows[0].label, "5 小时窗口");
        assert_eq!(anth.windows[1].label, "请求速率");

        let oai = gw_cards
            .iter()
            .find(|c| c.provider_id == "openai")
            .expect("openai card");
        assert_eq!(oai.name, "OpenAI · gpt-4o");
        assert_eq!(
            oai.account.as_deref(),
            Some("Work Team Key"),
            "key_ref containing colons must resolve configured key label"
        );

        let oll = gw_cards
            .iter()
            .find(|c| c.provider_id == "ollama")
            .expect("ollama card");
        assert_eq!(
            oll.name, "Ollama · llama3.2:latest",
            "colon-containing model name must not be truncated"
        );
        assert_eq!(oll.account, None);

        let plan_card = QuotaCard {
            id: "plan:kimi".to_string(),
            kind: "plan".to_string(),
            source: "plan-api".to_string(),
            provider_id: "kimi".to_string(),
            name: "Kimi Coding".to_string(),
            plan: None,
            account: None,
            windows: Vec::new(),
            balance: None,
            balance_parts: Vec::new(),
            subscription_until: None,
            updated_at: Some(now),
            error: None,
            stale: false,
        };
        let mut combined = vec![anth.clone(), plan_card, plugin_cards[0].clone()];
        sort_quota_cards(&mut combined);
        assert_eq!(combined[0].kind, "plugin");
        assert_eq!(combined[1].kind, "plan");
        assert_eq!(combined[2].kind, "gateway");
    }
}
