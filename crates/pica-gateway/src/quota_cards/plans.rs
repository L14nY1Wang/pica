//! Source 2: API-key coding plans (`plan-api`):
//! Zhipu/Z.AI, Kimi Coding, MiniMax, OpenCode Zen Go, Xiaomi MiMo, Synthetic, and TokenCake.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::future::join_all;
use pica_core::{resolve_proxy, ProviderConfig, ProviderKeyEntry, ProviderKind, QuotaSignal};
use pica_router::format_member_key;
use serde_json::Value;
use url::Url;
use zeroize::Zeroizing;

use crate::quota_cards::{
    clamp_pct, duration_after, format_plan_name, infer_window_secs, infer_window_secs_with_reset,
    key_account_label, name_and_label_from_secs, parse_timestamp_value,
    resolve_provider_enabled_keys, round2, send_json_request, value_as_f64, value_as_u64,
    window_label, QuotaCard, QuotaWindowCard, MAX_PLAN_KEYS, MULTI_KEY_POOL_LABEL,
};
use crate::state::GatewayState;

const PLAN_API_TIMEOUT: Duration = Duration::from_secs(7);

#[derive(Debug, Clone)]
enum PlanTarget {
    Zhipu(String),
    KimiCoding(String),
    MiniMax(String),
    OpenCodeZen,
    XiaomiMimo(String),
    Synthetic,
    TokenCake(String),
}

pub(super) async fn fetch_plan_cards(
    state: &GatewayState,
    filter_provider_id: Option<&str>,
) -> Vec<QuotaCard> {
    let config = state.config_snapshot();
    let api_key_providers: Vec<ProviderConfig> = config
        .providers
        .iter()
        .filter(|p| {
            p.enabled
                && matches!(p.kind, ProviderKind::ApiKey)
                && filter_provider_id.is_none_or(|pid| p.id == pid)
        })
        .cloned()
        .collect();

    let default_proxy = config.gateway.default_proxy.clone();
    let futures = api_key_providers.into_iter().map(|provider| {
        let proxy = default_proxy.clone();
        async move { fetch_single_plan_card(state, &provider, proxy.as_deref()).await }
    });

    join_all(futures).await.into_iter().flatten().collect()
}

async fn fetch_single_plan_card(
    state: &GatewayState,
    provider: &ProviderConfig,
    default_proxy: Option<&str>,
) -> Option<QuotaCard> {
    let parsed_url = Url::parse(provider.base_url.trim()).ok()?;
    if !parsed_url.scheme().eq_ignore_ascii_case("https") {
        return None;
    }
    let host = parsed_url.host_str()?.to_ascii_lowercase();
    let path_lower = parsed_url.path().to_ascii_lowercase();

    let target = if matches!(host.as_str(), "open.bigmodel.cn" | "api.z.ai") {
        PlanTarget::Zhipu(format!("https://{host}/api/monitor/usage/quota/limit"))
    } else if matches!(host.as_str(), "api.kimi.com" | "api.kimi.ai")
        && path_lower.contains("/coding")
    {
        let coding_base = derive_kimi_coding_base(&parsed_url);
        PlanTarget::KimiCoding(format!("{coding_base}/usages"))
    } else if matches!(
        host.as_str(),
        "api.minimaxi.com" | "api.minimax.cn" | "api.minimax.io"
    ) {
        PlanTarget::MiniMax(format!("https://{host}/v1/token_plan/remains"))
    } else if host == "opencode.ai" && path_lower.contains("/zen/go") {
        PlanTarget::OpenCodeZen
    } else if matches!(
        host.as_str(),
        "token-plan-cn.xiaomimimo.com"
            | "token-plan-sgp.xiaomimimo.com"
            | "token-plan-ams.xiaomimimo.com"
    ) {
        PlanTarget::XiaomiMimo(format!("https://{host}/v1/platform/token_plan"))
    } else if host == "api.synthetic.new" {
        PlanTarget::Synthetic
    } else if host == "tokenca.ke" || host.ends_with(".tokenca.ke") {
        PlanTarget::TokenCake(derive_tokencake_usage_url(&parsed_url))
    } else {
        return None;
    };

    let keys = resolve_provider_enabled_keys(state, provider, MAX_PLAN_KEYS).await;
    if keys.is_empty() {
        return None;
    }
    let now = Utc::now();

    if keys.len() == 1 {
        let (key_entry, secret) = &keys[0];
        let mut card =
            fetch_single_key_plan_card(state, provider, &target, key_entry, secret, default_proxy, now)
                .await?;
        fill_missing_window_secs(&mut card, now);
        if card.error.is_none() && !card.windows.is_empty() {
            sync_plan_card_to_router(state, provider, &key_entry.key_ref, &card, now).await;
        }
        return Some(card);
    }

    let futures = keys.iter().enumerate().map(|(idx, (entry, secret))| {
        let tgt = target.clone();
        async move {
            let mut card =
                fetch_single_key_plan_card(state, provider, &tgt, entry, secret, default_proxy, now)
                    .await;
            if let Some(ref mut c) = card {
                fill_missing_window_secs(c, now);
            }
            (idx, entry, card)
        }
    });

    let results = join_all(futures).await;
    let mut succeeded: Vec<(String, QuotaCard)> = Vec::new();
    let mut first_error: Option<QuotaCard> = None;
    let mut failed_count: usize = 0;

    for (idx, entry, card_opt) in results {
        let Some(card) = card_opt else {
            continue;
        };
        if card.error.is_none() && !card.windows.is_empty() {
            sync_plan_card_to_router(state, provider, &entry.key_ref, &card, now).await;
            let key_label = card
                .account
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Key #{}", idx + 1));
            succeeded.push((key_label, card));
        } else if card.error.is_some() {
            failed_count += 1;
            if first_error.is_none() {
                first_error = Some(card);
            }
        }
    }

    aggregate_multi_key_plan_cards(provider, succeeded, first_error, failed_count, keys.len(), now)
}

async fn fetch_single_key_plan_card(
    state: &GatewayState,
    provider: &ProviderConfig,
    target: &PlanTarget,
    key_entry: &ProviderKeyEntry,
    secret: &Zeroizing<String>,
    default_proxy: Option<&str>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let secret_str = secret.trim();

    // MiniMax pay-as-you-go keys (`sk-api-...`) are not token-plan keys.
    if matches!(target, PlanTarget::MiniMax(_)) && secret_str.starts_with("sk-api-") {
        return None;
    }

    let account = key_account_label(key_entry);
    let resolved_proxy = resolve_proxy(
        &key_entry.proxy_mode,
        &provider.proxy_mode,
        provider.proxy.as_deref(),
        default_proxy,
    );
    let client = state
        .http_client(&resolved_proxy, PLAN_API_TIMEOUT.as_secs())
        .ok()?;

    match target {
        PlanTarget::Zhipu(url) => {
            // Zhipu quota monitor expects bare API key (NOT Bearer).
            let req = client
                .get(url)
                .timeout(PLAN_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", secret_str);
            let Ok((status, Some(body))) =
                send_json_request(req, resolved_proxy.custom_url()).await
            else {
                return None;
            };
            if !status.is_success() {
                return None;
            }
            parse_zhipu_plan(&body, provider, account, now)
        }
        PlanTarget::KimiCoding(url) => {
            let req = client
                .get(url)
                .timeout(PLAN_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_kimi_coding_plan(&body, provider, account, now)
                }
                Ok((status, _)) => Some(plan_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(plan_error_card(provider, account, err, now)),
            }
        }
        PlanTarget::MiniMax(url) => {
            let req = client
                .get(url)
                .timeout(PLAN_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            let Ok((status, Some(body))) =
                send_json_request(req, resolved_proxy.custom_url()).await
            else {
                return None;
            };
            if !status.is_success() {
                return None;
            }
            parse_minimax_plan(&body, provider, account, now)
        }
        PlanTarget::OpenCodeZen => {
            let req = client
                .get("https://opencode.ai/zen/go/v1/usage")
                .timeout(PLAN_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_opencode_zen_plan(&body, provider, account, now)
                }
                Ok((status, _)) => Some(plan_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(plan_error_card(provider, account, err, now)),
            }
        }
        PlanTarget::XiaomiMimo(url) => {
            let req = client
                .get(url)
                .timeout(PLAN_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_xiaomi_plan(&body, provider, account, now)
                }
                Ok((status, _)) => Some(plan_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(plan_error_card(provider, account, err, now)),
            }
        }
        PlanTarget::Synthetic => {
            let req = client
                .get("https://api.synthetic.new/v2/quotas")
                .timeout(PLAN_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_synthetic_plan(&body, provider, account, now)
                }
                Ok((status, _)) => Some(plan_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(plan_error_card(provider, account, err, now)),
            }
        }
        PlanTarget::TokenCake(url) => {
            let req = client
                .get(url)
                .timeout(PLAN_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_tokencake_plan(&body, provider, account, now)
                }
                Ok((status, _)) => Some(plan_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(plan_error_card(provider, account, err, now)),
            }
        }
    }
}

fn fill_missing_window_secs(card: &mut QuotaCard, now: DateTime<Utc>) {
    for w in &mut card.windows {
        if w.window_secs.is_none() {
            w.window_secs = infer_window_secs_with_reset(&w.name, w.resets_at, now);
        }
    }
}

fn aggregate_multi_key_plan_cards(
    provider: &ProviderConfig,
    mut succeeded: Vec<(String, QuotaCard)>,
    first_error: Option<QuotaCard>,
    failed_count: usize,
    total_keys: usize,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    if succeeded.is_empty() {
        return first_error.map(|mut err_card| {
            err_card.account = Some(format!("{total_keys} 把 Key"));
            err_card
        });
    }
    if succeeded.len() == 1 {
        let (_, mut single) = succeeded.remove(0);
        if failed_count > 0 {
            single.error = Some(format!("另有 {failed_count} 把 Key 额度查询失败"));
        }
        return Some(single);
    }

    let key_count = succeeded.len();
    let mut window_order: Vec<String> = Vec::new();
    let mut by_name: HashMap<String, Vec<&QuotaWindowCard>> = HashMap::new();

    for (_, card) in &succeeded {
        for w in card.windows.iter().filter(|w| !w.aside) {
            if !by_name.contains_key(&w.name) {
                window_order.push(w.name.clone());
            }
            by_name.entry(w.name.clone()).or_default().push(w);
        }
    }

    let mut windows: Vec<QuotaWindowCard> = Vec::new();
    for wname in &window_order {
        let Some(members) = by_name.get(wname) else {
            continue;
        };
        if members.is_empty() {
            continue;
        }
        let first = members[0];
        let all_have_limits = members
            .iter()
            .all(|m| m.amount_limit.is_some_and(|l| l > 0.0) && m.amount_used.is_some());
        let unit = first.unit.clone();
        let compatible_units = members.iter().all(|m| m.unit == unit);

        let (amount_used, amount_limit, remaining_pct, used_pct) =
            if all_have_limits && compatible_units {
                let mut total_used = 0.0;
                let mut total_limit = 0.0;
                for m in members {
                    let lim = m.amount_limit.unwrap_or(0.0);
                    let u = m.amount_used.unwrap_or(0.0).clamp(0.0, lim);
                    total_limit += lim;
                    total_used += u;
                }
                let rem_pct = if total_limit > 0.0 {
                    round2(clamp_pct(((total_limit - total_used) / total_limit) * 100.0))
                } else {
                    0.0
                };
                (
                    Some(round2(total_used)),
                    Some(round2(total_limit)),
                    rem_pct,
                    round2(100.0 - rem_pct),
                )
            } else {
                let avg_rem = round2(clamp_pct(
                    members.iter().map(|m| m.remaining_pct).sum::<f64>() / (members.len() as f64),
                ));
                (None, None, avg_rem, round2(100.0 - avg_rem))
            };

        let mut earliest_future: Option<DateTime<Utc>> = None;
        let mut earliest_any: Option<DateTime<Utc>> = None;
        for m in members {
            if let Some(r) = m.resets_at {
                earliest_any = Some(match earliest_any {
                    Some(prev) => prev.min(r),
                    None => r,
                });
                if r > now {
                    earliest_future = Some(match earliest_future {
                        Some(prev) => prev.min(r),
                        None => r,
                    });
                }
            }
        }
        let resets_at = earliest_future.or(earliest_any);
        let window_secs = members
            .iter()
            .find_map(|m| m.window_secs)
            .or_else(|| infer_window_secs_with_reset(wname, resets_at, now));

        windows.push(QuotaWindowCard {
            name: wname.clone(),
            label: format!("{} · {} Key 池", first.label, members.len()),
            used_pct,
            remaining_pct,
            resets_at,
            window_secs,
            amount_used,
            amount_limit,
            unit,
            pool: None,
            display: None,
            aside: false,
            api_value: None,
        });
    }

    windows.sort_by(|a, b| {
        a.window_secs
            .unwrap_or(u64::MAX)
            .cmp(&b.window_secs.unwrap_or(u64::MAX))
            .then_with(|| a.name.cmp(&b.name))
    });

    // Append compact per-key breakdown rows under `"分 Key 明细"`.
    let multi_primary_windows = window_order.len() > 1;
    for (idx, (key_label, card)) in succeeded.iter().enumerate() {
        for w in card.windows.iter().filter(|w| !w.aside) {
            let row_label = if multi_primary_windows {
                format!("{key_label} · {}", w.label)
            } else {
                key_label.clone()
            };
            windows.push(QuotaWindowCard {
                name: format!("key:{idx}:{}", w.name),
                label: row_label,
                used_pct: w.used_pct,
                remaining_pct: w.remaining_pct,
                resets_at: w.resets_at,
                window_secs: w.window_secs,
                amount_used: w.amount_used,
                amount_limit: w.amount_limit,
                unit: w.unit.clone(),
                pool: Some(MULTI_KEY_POOL_LABEL.to_string()),
                display: w.display.clone(),
                aside: true,
                api_value: None,
            });
        }
    }

    let plan = succeeded.iter().find_map(|(_, c)| c.plan.clone());
    let subscription_until = succeeded
        .iter()
        .filter_map(|(_, c)| c.subscription_until)
        .min();
    let error = (failed_count > 0).then(|| format!("另有 {failed_count} 把 Key 额度查询失败"));

    Some(QuotaCard {
        id: format!("plan:{}", provider.id),
        kind: "plan".to_string(),
        source: "plan-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan,
        account: Some(format!("{key_count} 把 Key")),
        windows,
        balance: None,
        balance_parts: Vec::new(),
        subscription_until,
        updated_at: Some(now),
        error,
        stale: false,
    })
}

pub(super) async fn sync_plan_card_to_router(
    state: &GatewayState,
    provider: &ProviderConfig,
    key_ref: &str,
    card: &QuotaCard,
    now: DateTime<Utc>,
) {
    let primary_windows: Vec<&QuotaWindowCard> =
        card.windows.iter().filter(|w| !w.aside).collect();
    if primary_windows.is_empty() {
        return;
    }

    for model in provider.models.iter().filter(|m| m.enabled) {
        let member_key = format_member_key(&provider.id, &model.id, Some(key_ref));
        for w in &primary_windows {
            let sig = QuotaSignal {
                member_key: member_key.clone(),
                window_name: w.name.clone(),
                remaining_pct: w.remaining_pct,
                resets_at: w.resets_at,
                remaining_usd: None,
                updated_at: now,
            };
            state.router.ingest_quota(sig.clone());
            let _ = state.upsert_quota_async(sig).await;
        }
    }
}

fn derive_tokencake_usage_url(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let trimmed = url.path().trim_end_matches('/');
    let base_path = trimmed
        .strip_suffix("/v1")
        .or_else(|| trimmed.strip_suffix("/V1"))
        .unwrap_or(trimmed);
    format!("https://{authority}{base_path}/v1/codeplan/usage")
}

fn derive_kimi_coding_base(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let trimmed = url.path().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    if let Some(idx) = lower.find("/coding") {
        return format!("https://{authority}{}/coding/v1", &trimmed[..idx]);
    }
    format!("https://{authority}/coding/v1")
}

pub(super) fn plan_error_card(
    provider: &ProviderConfig,
    account: Option<String>,
    error: String,
    now: DateTime<Utc>,
) -> QuotaCard {
    QuotaCard {
        id: format!("plan:{}", provider.id),
        kind: "plan".to_string(),
        source: "plan-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan: None,
        account,
        windows: Vec::new(),
        balance: None,
        balance_parts: Vec::new(),
        subscription_until: None,
        updated_at: Some(now),
        error: Some(error),
        stale: false,
    }
}

/// Parses Zhipu / Z.AI `GET /api/monitor/usage/quota/limit`.
///
/// Returns `None` when `data.limits` is empty so pay-as-you-go keys emit zero noise.
pub fn parse_zhipu_plan(
    val: &Value,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let data = val.get("data").unwrap_or(val);
    let limits = data.get("limits").and_then(Value::as_array)?;
    if limits.is_empty() {
        return None;
    }

    let plan = data
        .get("level")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(format_plan_name);

    let mut windows = Vec::new();
    for item in limits {
        let limit_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        let unit_code = item.get("unit").and_then(value_as_u64);
        let number = item
            .get("number")
            .and_then(value_as_u64)
            .unwrap_or(1)
            .max(1);
        let amount_limit = item.get("usage").and_then(value_as_f64);
        let amount_used = item.get("currentValue").and_then(value_as_f64);

        let used_pct = if let Some(pct) = item.get("percentage").and_then(value_as_f64) {
            round2(clamp_pct(pct))
        } else if let (Some(used), Some(limit)) = (amount_used, amount_limit) {
            if limit > 0.0 {
                round2(clamp_pct((used / limit) * 100.0))
            } else {
                0.0
            }
        } else {
            continue;
        };
        let remaining_pct = round2(100.0 - used_pct);
        let resets_at = item.get("nextResetTime").and_then(parse_timestamp_value);

        match limit_type {
            "TOKENS_LIMIT" => {
                let (name, label, window_secs) = match unit_code {
                    Some(3) => (
                        format!("{number}h"),
                        format!("{number} 小时窗口"),
                        Some(number.saturating_mul(3600)),
                    ),
                    Some(6) => {
                        let days = if number == 1 || number == 7 {
                            7
                        } else {
                            number.saturating_mul(7)
                        };
                        (
                            format!("{days}d"),
                            format!("{days} 天窗口"),
                            Some(days.saturating_mul(86_400)),
                        )
                    }
                    _ => ("tokens".to_string(), "Token 额度".to_string(), None),
                };
                windows.push(QuotaWindowCard {
                    name,
                    label,
                    used_pct,
                    remaining_pct,
                    resets_at,
                    window_secs,
                    amount_used,
                    amount_limit,
                    unit: None,
                    pool: None,
                    display: None,
                    aside: false,
                    api_value: None,
                });
            }
            "TIME_LIMIT" => {
                windows.push(QuotaWindowCard {
                    name: "mcp_monthly".to_string(),
                    label: "MCP · 月度".to_string(),
                    used_pct,
                    remaining_pct,
                    resets_at,
                    window_secs: Some(2_592_000),
                    amount_used,
                    amount_limit,
                    unit: Some("次".to_string()),
                    pool: None,
                    display: None,
                    aside: true,
                    api_value: None,
                });
            }
            other if !other.is_empty() => {
                windows.push(QuotaWindowCard {
                    name: other.to_ascii_lowercase(),
                    label: other.to_string(),
                    used_pct,
                    remaining_pct,
                    resets_at,
                    window_secs: None,
                    amount_used,
                    amount_limit,
                    unit: None,
                    pool: None,
                    display: None,
                    aside: false,
                    api_value: None,
                });
            }
            _ => {}
        }
    }

    if windows.is_empty() {
        return None;
    }

    Some(QuotaCard {
        id: format!("plan:{}", provider.id),
        kind: "plan".to_string(),
        source: "plan-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan,
        account,
        windows,
        balance: None,
        balance_parts: Vec::new(),
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

/// Parses Kimi Coding `GET <coding_base>/usages` (`usage` + `limits[]` or `usages[]`).
pub fn parse_kimi_coding_plan(
    val: &Value,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let plan = val
        .pointer("/user/membership/level")
        .and_then(Value::as_str)
        .map(|s| format_plan_name(s.strip_prefix("LEVEL_").unwrap_or(s)));

    let mut windows = Vec::new();

    if let Some(usage) = val.get("usage").filter(|v| v.is_object()) {
        if let Some(w) = parse_kimi_usage_object(usage, "weekly", "周期额度", Some(604_800)) {
            windows.push(w);
        }
    }

    if let Some(limits) = val.get("limits").and_then(Value::as_array) {
        for item in limits {
            let detail = item.get("detail").unwrap_or(item);
            let window_secs = item.get("window").and_then(parse_kimi_window_secs);
            let (name, label) = match window_secs {
                Some(secs) => name_and_label_from_secs(secs),
                None => ("window".to_string(), "速率窗口".to_string()),
            };
            if let Some(w) = parse_kimi_usage_object(detail, &name, &label, window_secs) {
                windows.push(w);
            }
        }
    }

    if windows.is_empty() {
        if let Some(usages) = val.get("usages").and_then(Value::as_array) {
            for (idx, item) in usages.iter().enumerate() {
                let raw_name = item
                    .get("name")
                    .or_else(|| item.get("window"))
                    .and_then(Value::as_str)
                    .unwrap_or(if idx == 0 { "primary" } else { "secondary" });
                let window_secs = infer_window_secs(raw_name);
                let label = window_label(raw_name);
                if let Some(w) = parse_kimi_usage_object(item, raw_name, &label, window_secs) {
                    windows.push(w);
                }
            }
        }
    }

    if windows.is_empty() {
        return None;
    }

    Some(QuotaCard {
        id: format!("plan:{}", provider.id),
        kind: "plan".to_string(),
        source: "plan-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan,
        account,
        windows,
        balance: None,
        balance_parts: Vec::new(),
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

fn parse_kimi_window_secs(w: &Value) -> Option<u64> {
    let duration = w.get("duration").and_then(value_as_u64)?;
    let unit = w.get("timeUnit").and_then(Value::as_str).unwrap_or("");
    let mult = match unit {
        "TIME_UNIT_SECOND" => 1,
        "TIME_UNIT_MINUTE" => 60,
        "TIME_UNIT_HOUR" => 3600,
        "TIME_UNIT_DAY" => 86_400,
        _ => 60,
    };
    Some(duration.saturating_mul(mult))
}

fn parse_kimi_usage_object(
    obj: &Value,
    name: &str,
    label: &str,
    window_secs: Option<u64>,
) -> Option<QuotaWindowCard> {
    let limit = obj.get("limit").and_then(value_as_f64)?;
    if limit <= 0.0 {
        return None;
    }
    let used = obj.get("used").and_then(value_as_f64).or_else(|| {
        obj.get("remaining")
            .and_then(value_as_f64)
            .map(|rem| (limit - rem).max(0.0))
    })?;

    let used_pct = round2(clamp_pct((used / limit) * 100.0));
    let remaining_pct = round2(100.0 - used_pct);
    let resets_at = obj
        .get("resetTime")
        .or_else(|| obj.get("reset_time"))
        .or_else(|| obj.get("resets_at"))
        .and_then(parse_timestamp_value);

    Some(QuotaWindowCard {
        name: name.to_string(),
        label: label.to_string(),
        used_pct,
        remaining_pct,
        resets_at,
        window_secs,
        amount_used: Some(used),
        amount_limit: Some(limit),
        unit: None,
        pool: None,
        display: None,
        aside: false,
        api_value: None,
    })
}

/// Parses MiniMax Token Plan `GET /v1/token_plan/remains`.
///
/// Note: in MiniMax's API, `current_interval_usage_count` (and `current_weekly_usage_count`)
/// report the **remaining** allowance in the interval rather than consumed count.
pub fn parse_minimax_plan(
    val: &Value,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    if val
        .pointer("/base_resp/status_code")
        .and_then(value_as_u64)
        .is_some_and(|code| code != 0)
    {
        return None;
    }

    let items = val
        .get("model_remains")
        .or_else(|| val.pointer("/data/model_remains"))
        .and_then(Value::as_array)?;
    if items.is_empty() {
        return None;
    }

    let mut windows = Vec::new();
    let mut seen_pools: HashSet<(i64, i64, Option<i64>)> = HashSet::new();
    let mut added_weekly = false;

    for item in items {
        let total = item
            .get("current_interval_total_count")
            .and_then(value_as_f64)
            .filter(|t| *t > 0.0);
        let remaining = item
            .get("current_interval_usage_count")
            .and_then(value_as_f64);

        if let (Some(total), Some(rem_raw)) = (total, remaining) {
            let rem = rem_raw.clamp(0.0, total);
            let used = (total - rem).max(0.0);
            let remaining_pct = round2(clamp_pct((rem / total) * 100.0));
            let used_pct = round2(100.0 - remaining_pct);

            let start_at = item.get("start_time").and_then(parse_timestamp_value);
            let end_at = item.get("end_time").and_then(parse_timestamp_value);
            let window_secs = match (start_at, end_at) {
                (Some(s), Some(e)) if e > s => Some((e - s).num_seconds() as u64),
                _ => Some(18_000),
            };

            let dedup_key = (
                total.round() as i64,
                rem.round() as i64,
                end_at.map(|t| t.timestamp()),
            );
            if seen_pools.insert(dedup_key) {
                let (name, label) = match window_secs {
                    Some(secs) => name_and_label_from_secs(secs),
                    None => ("5h".to_string(), "5 小时窗口".to_string()),
                };
                let pool = item
                    .get("model_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);

                windows.push(QuotaWindowCard {
                    name,
                    label,
                    used_pct,
                    remaining_pct,
                    resets_at: end_at,
                    window_secs,
                    amount_used: Some(used),
                    amount_limit: Some(total),
                    unit: None,
                    pool,
                    display: None,
                    aside: false,
                    api_value: None,
                });
            }
        }

        if !added_weekly {
            if let (Some(w_total), Some(w_rem_raw)) = (
                item.get("current_weekly_total_count")
                    .and_then(value_as_f64)
                    .filter(|t| *t > 0.0),
                item.get("current_weekly_usage_count")
                    .and_then(value_as_f64),
            ) {
                let w_rem = w_rem_raw.clamp(0.0, w_total);
                let w_used = (w_total - w_rem).max(0.0);
                let remaining_pct = round2(clamp_pct((w_rem / w_total) * 100.0));
                let used_pct = round2(100.0 - remaining_pct);
                let resets_at = item.get("weekly_end_time").and_then(parse_timestamp_value);
                windows.push(QuotaWindowCard {
                    name: "7d".to_string(),
                    label: "7 天窗口".to_string(),
                    used_pct,
                    remaining_pct,
                    resets_at,
                    window_secs: Some(604_800),
                    amount_used: Some(w_used),
                    amount_limit: Some(w_total),
                    unit: None,
                    pool: None,
                    display: None,
                    aside: false,
                    api_value: None,
                });
                added_weekly = true;
            }
        }
    }

    if windows.is_empty() {
        return None;
    }

    if windows.len() == 1 {
        windows[0].pool = None;
    }

    Some(QuotaCard {
        id: format!("plan:{}", provider.id),
        kind: "plan".to_string(),
        source: "plan-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan: Some("Token Plan".to_string()),
        account,
        windows,
        balance: None,
        balance_parts: Vec::new(),
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

/// Parses OpenCode Zen Go `GET https://opencode.ai/zen/go/v1/usage`.
pub fn parse_opencode_zen_plan(
    val: &Value,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let data = val.get("data").unwrap_or(val);
    let mut windows = Vec::new();

    for (field, name, label, default_secs) in [
        ("rollingUsage", "5h", "5 小时窗口", 18_000u64),
        ("weeklyUsage", "7d", "7 天窗口", 604_800u64),
        ("monthlyUsage", "30d", "30 天窗口", 2_592_000u64),
    ] {
        let Some(obj) = data.get(field).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(pct) = obj
            .get("usagePercent")
            .or_else(|| obj.get("usedPercent"))
            .and_then(value_as_f64)
        else {
            continue;
        };
        let used_pct = round2(clamp_pct(pct));
        let remaining_pct = round2(100.0 - used_pct);
        let resets_at = obj
            .get("resetInSec")
            .and_then(value_as_f64)
            .and_then(|s| duration_after(now, s))
            .or_else(|| obj.get("resetsAt").and_then(parse_timestamp_value));

        windows.push(QuotaWindowCard {
            name: name.to_string(),
            label: label.to_string(),
            used_pct,
            remaining_pct,
            resets_at,
            window_secs: Some(default_secs),
            amount_used: None,
            amount_limit: None,
            unit: None,
            pool: None,
            display: None,
            aside: false,
            api_value: None,
        });
    }

    if windows.is_empty() {
        return None;
    }

    Some(QuotaCard {
        id: format!("plan:{}", provider.id),
        kind: "plan".to_string(),
        source: "plan-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan: Some("Zen Go".to_string()),
        account,
        windows,
        balance: None,
        balance_parts: Vec::new(),
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

/// Parses Xiaomi MiMo Token Plan `GET /v1/platform/token_plan`.
pub fn parse_xiaomi_plan(
    val: &Value,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let data = val.get("data").unwrap_or(val);
    let plan = data
        .get("plan_code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let quota = data.get("quota").unwrap_or(data);
    let total = quota.get("total_credits").and_then(value_as_f64)?;
    if total <= 0.0 {
        return None;
    }
    let used = quota
        .get("used_credits")
        .and_then(value_as_f64)
        .unwrap_or(0.0)
        .max(0.0);

    let used_pct = round2(clamp_pct((used / total) * 100.0));
    let remaining_pct = round2(100.0 - used_pct);

    let period = data.get("period");
    let start_at = period
        .and_then(|p| p.get("start_at"))
        .and_then(parse_timestamp_value);
    let end_at = period
        .and_then(|p| p.get("end_at"))
        .and_then(parse_timestamp_value);

    let window_secs = match (start_at, end_at) {
        (Some(s), Some(e)) if e > s => Some((e - s).num_seconds() as u64),
        _ => None,
    };
    let (name, label) = match window_secs {
        Some(secs) => name_and_label_from_secs(secs),
        None => ("period".to_string(), "周期额度".to_string()),
    };

    let windows = vec![QuotaWindowCard {
        name,
        label,
        used_pct,
        remaining_pct,
        resets_at: end_at,
        window_secs,
        amount_used: Some(used),
        amount_limit: Some(total),
        unit: Some("credits".to_string()),
        pool: None,
        display: None,
        aside: false,
        api_value: None,
    }];

    Some(QuotaCard {
        id: format!("plan:{}", provider.id),
        kind: "plan".to_string(),
        source: "plan-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan,
        account,
        windows,
        balance: None,
        balance_parts: Vec::new(),
        subscription_until: end_at,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

/// Parses Synthetic `GET https://api.synthetic.new/v2/quotas`.
pub fn parse_synthetic_plan(
    val: &Value,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let mut windows = Vec::new();

    for (key, name, label, default_secs, aside) in [
        ("subscription", "5h", "5 小时窗口", Some(18_000u64), false),
        (
            "rollingFiveHourLimit",
            "5h",
            "5 小时窗口",
            Some(18_000u64),
            false,
        ),
        (
            "weeklyTokenLimit",
            "7d",
            "7 天窗口",
            Some(604_800u64),
            false,
        ),
        ("search", "search", "搜索额度", None, true),
        ("freeToolCalls", "free_tools", "免费工具调用", None, true),
    ] {
        let Some(obj) = val.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(limit) = obj
            .get("limit")
            .or_else(|| obj.get("maxCredits"))
            .and_then(value_as_f64)
            .filter(|l| *l > 0.0)
        else {
            continue;
        };
        let used = obj
            .get("requests")
            .or_else(|| obj.get("used"))
            .or_else(|| obj.get("usedCredits"))
            .and_then(value_as_f64)
            .or_else(|| {
                obj.get("remaining")
                    .and_then(value_as_f64)
                    .map(|r| (limit - r).max(0.0))
            })
            .unwrap_or(0.0)
            .max(0.0);

        let used_pct = round2(clamp_pct((used / limit) * 100.0));
        let remaining_pct = round2(100.0 - used_pct);
        let resets_at = obj
            .get("renewsAt")
            .or_else(|| obj.get("resetsAt"))
            .or_else(|| obj.get("nextRegenAt"))
            .and_then(parse_timestamp_value);

        windows.push(QuotaWindowCard {
            name: name.to_string(),
            label: label.to_string(),
            used_pct,
            remaining_pct,
            resets_at,
            window_secs: default_secs,
            amount_used: Some(used),
            amount_limit: Some(limit),
            unit: None,
            pool: None,
            display: None,
            aside,
            api_value: None,
        });
    }

    if windows.is_empty() {
        return None;
    }

    Some(QuotaCard {
        id: format!("plan:{}", provider.id),
        kind: "plan".to_string(),
        source: "plan-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan: Some("Synthetic".to_string()),
        account,
        windows,
        balance: None,
        balance_parts: Vec::new(),
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

/// Parses TokenCake `GET <origin>/v1/codeplan/usage`.
pub fn parse_tokencake_plan(
    val: &Value,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let data = val.get("data").filter(|v| v.is_object()).unwrap_or(val);
    let plan_val = data.get("plan");
    let plan = plan_val
        .and_then(|p| {
            p.get("name")
                .or_else(|| p.get("display_name"))
                .or_else(|| p.get("code"))
                .and_then(Value::as_str)
                .or_else(|| p.as_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let subscription_until = plan_val
        .and_then(|p| {
            p.get("expires_at")
                .or_else(|| p.get("end_at"))
                .or_else(|| p.get("valid_until"))
        })
        .or_else(|| data.get("expires_at"))
        .and_then(parse_timestamp_value);

    let unit = data
        .get("unit")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let raw_windows = data.get("windows").and_then(Value::as_array)?;
    let mut windows = Vec::new();
    for item in raw_windows {
        let Some(raw_kind) = item
            .get("window")
            .or_else(|| item.get("kind"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(limit) = item
            .get("limit")
            .and_then(value_as_f64)
            .filter(|l| *l > 0.0)
        else {
            continue;
        };

        let (used, remaining) = match (
            item.get("used").and_then(value_as_f64),
            item.get("remaining").and_then(value_as_f64),
        ) {
            (Some(u), Some(r)) => (u.max(0.0), r.clamp(0.0, limit)),
            (None, Some(r)) => {
                let rem = r.clamp(0.0, limit);
                ((limit - rem).max(0.0), rem)
            }
            (Some(u), None) => {
                let u_clamped = u.clamp(0.0, limit);
                (u_clamped, (limit - u_clamped).max(0.0))
            }
            (None, None) => continue,
        };

        let remaining_pct = round2(clamp_pct((remaining / limit) * 100.0));
        let used_pct = round2(100.0 - remaining_pct);
        let resets_at = item
            .get("reset_at")
            .or_else(|| item.get("resets_at"))
            .and_then(parse_timestamp_value);

        let lower = raw_kind.to_ascii_lowercase();
        let (name, label, window_secs) = match lower.as_str() {
            "5h" | "five_hour" => ("5h".to_string(), "5 小时窗口".to_string(), Some(18_000)),
            "7d" | "weekly" => ("7d".to_string(), "7 天窗口".to_string(), Some(604_800)),
            "14d" | "biweekly" => ("14d".to_string(), "14 天窗口".to_string(), Some(1_209_600)),
            "monthly" | "30d" => ("30d".to_string(), "月度窗口".to_string(), Some(2_592_000)),
            _ => (
                raw_kind.to_string(),
                window_label(raw_kind),
                infer_window_secs(raw_kind),
            ),
        };

        windows.push(QuotaWindowCard {
            name,
            label,
            used_pct,
            remaining_pct,
            resets_at,
            window_secs,
            amount_used: Some(used),
            amount_limit: Some(limit),
            unit: unit.clone(),
            pool: None,
            display: None,
            aside: false,
            api_value: None,
        });
    }

    windows.sort_by(|a, b| {
        a.window_secs
            .unwrap_or(u64::MAX)
            .cmp(&b.window_secs.unwrap_or(u64::MAX))
            .then_with(|| a.name.cmp(&b.name))
    });

    if windows.is_empty() && plan.is_none() {
        return None;
    }

    Some(QuotaCard {
        id: format!("plan:{}", provider.id),
        kind: "plan".to_string(),
        source: "plan-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan,
        account,
        windows,
        balance: None,
        balance_parts: Vec::new(),
        subscription_until,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use chrono::TimeZone;
    use pica_core::{ProxyMode, WireProtocol};
    use serde_json::json;

    fn sample_provider(id: &str, name: &str, base_url: &str) -> ProviderConfig {
        ProviderConfig {
            id: id.to_string(),
            name: name.to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: base_url.to_string(),
            models: Vec::new(),
            key_refs: vec![format!("{id}_key")],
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
    fn parse_zhipu_plan_windows_and_empty_payg_skip() {
        let now = fixed_now();
        let provider = sample_provider("zhipu", "Zhipu AI", "https://open.bigmodel.cn/api/paas/v4");

        let payg = json!({ "data": { "limits": [] } });
        assert!(parse_zhipu_plan(&payg, &provider, None, now).is_none());

        let coding_plan = json!({
            "data": {
                "level": "pro",
                "limits": [
                    {
                        "type": "TOKENS_LIMIT",
                        "unit": 3,
                        "number": 5,
                        "percentage": 24,
                        "nextResetTime": 1776268800000_i64
                    },
                    {
                        "type": "TOKENS_LIMIT",
                        "unit": 6,
                        "number": 1,
                        "percentage": 12
                    },
                    {
                        "type": "TIME_LIMIT",
                        "usage": 1000,
                        "currentValue": 120,
                        "percentage": 12
                    }
                ]
            }
        });

        let card = parse_zhipu_plan(&coding_plan, &provider, Some("work".to_string()), now)
            .expect("zhipu plan card");
        assert_eq!(card.id, "plan:zhipu");
        assert_eq!(card.plan.as_deref(), Some("Pro"));
        assert_eq!(card.windows.len(), 3);
        assert_eq!(card.windows[0].name, "5h");
        assert_eq!(card.windows[0].window_secs, Some(18_000));
        assert_eq!(card.windows[0].remaining_pct, 76.0);
        assert!(!card.windows[0].aside);
        assert_eq!(card.windows[1].name, "7d");
        assert_eq!(card.windows[1].window_secs, Some(604_800));
        assert_eq!(card.windows[2].label, "MCP · 月度");
        assert!(card.windows[2].aside);
        assert_eq!(card.windows[2].amount_used, Some(120.0));
        assert_eq!(card.windows[2].amount_limit, Some(1000.0));
    }

    #[test]
    fn parse_minimax_xiaomi_kimi_opencode_and_synthetic_plans() {
        let now = fixed_now();

        let minimax_provider = sample_provider("minimax", "MiniMax", "https://api.minimax.io/v1");
        let minimax_payload = json!({
            "base_resp": { "status_code": 0 },
            "model_remains": [
                {
                    "model_name": "MiniMax-M2",
                    "start_time": 1776240000000_i64,
                    "end_time": 1776258000000_i64,
                    "current_interval_total_count": 1500,
                    "current_interval_usage_count": 1200
                },
                {
                    "model_name": "MiniMax-M2.1",
                    "start_time": 1776240000000_i64,
                    "end_time": 1776258000000_i64,
                    "current_interval_total_count": 1500,
                    "current_interval_usage_count": 1200
                }
            ]
        });
        let mm = parse_minimax_plan(&minimax_payload, &minimax_provider, None, now)
            .expect("minimax card");
        assert_eq!(mm.windows.len(), 1);
        assert_eq!(mm.windows[0].remaining_pct, 80.0);
        assert_eq!(mm.windows[0].used_pct, 20.0);
        assert_eq!(mm.windows[0].amount_used, Some(300.0));

        let mimo_provider = sample_provider(
            "mimo",
            "Xiaomi MiMo",
            "https://token-plan-cn.xiaomimimo.com/v1",
        );
        let mimo = parse_xiaomi_plan(
            &json!({
                "plan_code": "PRO_MONTHLY",
                "quota": { "total_credits": 5000, "used_credits": 1250 },
                "period": { "start_at": "2026-04-01T00:00:00Z", "end_at": "2026-05-01T00:00:00Z" }
            }),
            &mimo_provider,
            None,
            now,
        )
        .expect("xiaomi card");
        assert_eq!(mimo.windows[0].used_pct, 25.0);
        assert_eq!(mimo.windows[0].remaining_pct, 75.0);

        let kimi_provider = sample_provider("kimi", "Kimi Coding", "https://api.kimi.com/coding/v1");
        let kimi = parse_kimi_coding_plan(
            &json!({
                "user": { "membership": { "level": "LEVEL_ADVANCED" } },
                "usage": { "limit": "100", "used": "33", "remaining": "67", "resetTime": "2026-04-20T00:00:00Z" },
                "limits": [
                    {
                        "window": { "duration": 300, "timeUnit": "TIME_UNIT_MINUTE" },
                        "detail": { "limit": "100", "used": "10", "remaining": "90", "resetTime": "2026-04-15T15:00:00Z" }
                    }
                ]
            }),
            &kimi_provider,
            None,
            now,
        )
        .expect("kimi");
        assert_eq!(kimi.plan.as_deref(), Some("Advanced"));
        assert_eq!(kimi.windows.len(), 2);

        let oc_provider = sample_provider("opencode", "OpenCode", "https://opencode.ai/zen/go/v1");
        let oc = parse_opencode_zen_plan(
            &json!({
                "rollingUsage": { "usagePercent": 42.0, "resetInSec": 3600 },
                "weeklyUsage": { "usagePercent": 15.5, "resetInSec": 86400 }
            }),
            &oc_provider,
            None,
            now,
        )
        .expect("opencode");
        assert_eq!(oc.windows[0].used_pct, 42.0);

        let syn_provider =
            sample_provider("synthetic", "Synthetic", "https://api.synthetic.new/v1");
        let syn = parse_synthetic_plan(
            &json!({
                "subscription": { "limit": 135, "requests": 27, "renewsAt": "2026-04-15T17:00:00Z" }
            }),
            &syn_provider,
            None,
            now,
        )
        .expect("synthetic");
        assert_eq!(syn.windows[0].used_pct, 20.0);
    }

    #[test]
    fn parse_tokencake_plan_windows_and_usage_url_derivation() {
        let now = fixed_now();
        assert_eq!(
            derive_tokencake_usage_url(
                &Url::parse("https://api.test.tokenca.ke/v1").expect("url")
            ),
            "https://api.test.tokenca.ke/v1/codeplan/usage"
        );
        assert_eq!(
            derive_tokencake_usage_url(
                &Url::parse("https://api.tokenca.ke/v1/").expect("url")
            ),
            "https://api.tokenca.ke/v1/codeplan/usage"
        );
        assert_eq!(
            derive_tokencake_usage_url(&Url::parse("https://api.tokenca.ke").expect("url")),
            "https://api.tokenca.ke/v1/codeplan/usage"
        );
        assert_eq!(
            derive_tokencake_usage_url(&Url::parse("http://api.tokenca.ke/v1").expect("url")),
            "https://api.tokenca.ke/v1/codeplan/usage"
        );

        let tc_provider = sample_provider(
            "TokenCake",
            "TokenCake",
            "https://api.test.tokenca.ke/v1",
        );
        let payload = json!({
            "plan": {
                "name": "Pro Coding",
                "expires_at": "2027-01-15T00:00:00Z"
            },
            "unit": "credits",
            "windows": [
                {
                    "window": "monthly",
                    "used": 2500,
                    "limit": 10000,
                    "remaining": 7500,
                    "reset_at": "2027-01-01T00:00:00Z"
                },
                {
                    "window": "5h",
                    "used": 200,
                    "limit": 1000,
                    "remaining": 800,
                    "reset_at": "2026-04-15T16:30:00Z"
                },
                {
                    "window": "7d",
                    "used": 0,
                    "limit": 5000,
                    "remaining": 5000,
                    "reset_at": null
                }
            ]
        });

        let card = parse_tokencake_plan(&payload, &tc_provider, Some("k1".to_string()), now)
            .expect("tokencake card");
        assert_eq!(card.id, "plan:TokenCake");
        assert_eq!(card.provider_id, "TokenCake");
        assert_eq!(card.plan.as_deref(), Some("Pro Coding"));
        assert_eq!(card.account.as_deref(), Some("k1"));
        assert!(card.subscription_until.is_some());
        assert_eq!(card.windows.len(), 3);
        // Sorted ascending by window duration: 5h -> 7d -> 30d.
        assert_eq!(card.windows[0].name, "5h");
        assert_eq!(card.windows[0].window_secs, Some(18_000));
        assert_eq!(card.windows[0].remaining_pct, 80.0);
        assert_eq!(card.windows[0].used_pct, 20.0);
        assert_eq!(card.windows[0].amount_used, Some(200.0));
        assert_eq!(card.windows[0].amount_limit, Some(1000.0));
        assert_eq!(card.windows[0].unit.as_deref(), Some("credits"));
        assert!(card.windows[0].resets_at.is_some());

        assert_eq!(card.windows[1].name, "7d");
        assert_eq!(card.windows[1].remaining_pct, 100.0);
        assert_eq!(card.windows[1].resets_at, None);

        assert_eq!(card.windows[2].name, "30d");
        assert_eq!(card.windows[2].label, "月度窗口");
        assert_eq!(card.windows[2].remaining_pct, 75.0);

        // Missing windows array returns None.
        assert!(parse_tokencake_plan(&json!({ "error": "bad" }), &tc_provider, None, now).is_none());
    }

    #[test]
    fn aggregate_multi_key_plan_cards_sums_credits_and_emits_per_key_breakdown() {
        let now = fixed_now();
        let tc = sample_provider("TokenCake", "TokenCake", "https://api.test.tokenca.ke/v1");
        let reset_early = now + chrono::Duration::hours(48);
        let reset_late = now + chrono::Duration::hours(96);

        let k1 = parse_tokencake_plan(
            &json!({
                "plan": { "name": "party-plan-max" },
                "unit": "credits",
                "windows": [{
                    "window": "7d",
                    "used": 20_000_000,
                    "limit": 100_000_000,
                    "remaining": 80_000_000,
                    "reset_at": reset_late.to_rfc3339()
                }]
            }),
            &tc,
            Some("主力 Key".to_string()),
            now,
        )
        .expect("k1");
        let k2 = parse_tokencake_plan(
            &json!({
                "plan": { "name": "party-plan-max" },
                "unit": "credits",
                "windows": [{
                    "window": "7d",
                    "used": 60_000_000,
                    "limit": 100_000_000,
                    "remaining": 40_000_000,
                    "reset_at": reset_early.to_rfc3339()
                }]
            }),
            &tc,
            Some("备用 Key".to_string()),
            now,
        )
        .expect("k2");

        let combined = aggregate_multi_key_plan_cards(
            &tc,
            vec![("主力 Key".to_string(), k1), ("备用 Key".to_string(), k2)],
            None,
            1,
            3,
            now,
        )
        .expect("combined card");

        assert_eq!(combined.account.as_deref(), Some("2 把 Key"));
        assert_eq!(combined.plan.as_deref(), Some("party-plan-max"));
        assert_eq!(
            combined.error.as_deref(),
            Some("另有 1 把 Key 额度查询失败")
        );
        assert_eq!(combined.windows.len(), 3);

        // Pool summary row
        assert_eq!(combined.windows[0].name, "7d");
        assert_eq!(combined.windows[0].label, "7 天窗口 · 2 Key 池");
        assert!(!combined.windows[0].aside);
        assert_eq!(combined.windows[0].amount_used, Some(80_000_000.0));
        assert_eq!(combined.windows[0].amount_limit, Some(200_000_000.0));
        assert_eq!(combined.windows[0].remaining_pct, 60.0);
        assert_eq!(combined.windows[0].used_pct, 40.0);
        assert_eq!(combined.windows[0].resets_at, Some(reset_early));

        // Per-key breakdown rows
        assert_eq!(combined.windows[1].label, "主力 Key");
        assert!(combined.windows[1].aside);
        assert_eq!(
            combined.windows[1].pool.as_deref(),
            Some(MULTI_KEY_POOL_LABEL)
        );
        assert_eq!(combined.windows[1].remaining_pct, 80.0);

        assert_eq!(combined.windows[2].label, "备用 Key");
        assert!(combined.windows[2].aside);
        assert_eq!(combined.windows[2].remaining_pct, 40.0);
    }
}
