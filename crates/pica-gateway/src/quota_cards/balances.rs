//! Source 5: API-key wallet balances (`balance-api`) for explicitly known vendor endpoints:
//! DeepSeek, Moonshot, OpenRouter, SiliconFlow, and StepFun.
//!
//! Security invariant: NEVER blind-probe unknown or third-party hosts with real API keys.

use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::future::join_all;
use pica_core::{resolve_proxy, ProviderConfig, ProviderKind};
use serde_json::Value;
use url::Url;

use crate::quota_cards::{
    format_currency_amount, key_account_label, resolve_provider_first_key, send_json_request,
    value_as_f64, QuotaBalancePart, QuotaCard,
};
use crate::state::GatewayState;

const BALANCE_API_TIMEOUT: Duration = Duration::from_secs(7);

pub(super) async fn fetch_balance_cards(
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
        async move { fetch_single_balance_card(state, &provider, proxy.as_deref()).await }
    });

    join_all(futures).await.into_iter().flatten().collect()
}

async fn fetch_single_balance_card(
    state: &GatewayState,
    provider: &ProviderConfig,
    default_proxy: Option<&str>,
) -> Option<QuotaCard> {
    let parsed_url = Url::parse(provider.base_url.trim()).ok()?;
    let host = parsed_url.host_str()?.to_ascii_lowercase();

    enum BalanceTarget {
        DeepSeek,
        Moonshot(String),
        OpenRouter,
        SiliconFlow(String),
        StepFun(String),
    }

    // Only probe explicitly known vendor balance hosts — never send real API keys to unknown
    // host roots (e.g. Cloudflare AI Gateway, Vertex AI, corporate proxies, or arbitrary relays).
    let target = if host == "api.deepseek.com" {
        BalanceTarget::DeepSeek
    } else if matches!(host.as_str(), "api.moonshot.cn" | "api.moonshot.ai") {
        BalanceTarget::Moonshot(host)
    } else if host == "openrouter.ai" {
        BalanceTarget::OpenRouter
    } else if matches!(host.as_str(), "api.siliconflow.cn" | "api.siliconflow.com") {
        BalanceTarget::SiliconFlow(host)
    } else if matches!(host.as_str(), "api.stepfun.com" | "api.stepfun.ai") {
        BalanceTarget::StepFun(host)
    } else {
        return None;
    };

    let (key_entry, secret) = resolve_provider_first_key(state, provider).await?;
    let secret_str = secret.trim();
    let account = key_account_label(&key_entry);
    let resolved_proxy = resolve_proxy(
        &key_entry.proxy_mode,
        &provider.proxy_mode,
        provider.proxy.as_deref(),
        default_proxy,
    );
    let client = state
        .http_client(&resolved_proxy, BALANCE_API_TIMEOUT.as_secs())
        .ok()?;
    let now = Utc::now();

    match target {
        BalanceTarget::DeepSeek => {
            let req = client
                .get("https://api.deepseek.com/user/balance")
                .timeout(BALANCE_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_deepseek_balance(&body, provider, account, now)
                }
                Ok((status, _)) => Some(balance_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(balance_error_card(provider, account, err, now)),
            }
        }
        BalanceTarget::Moonshot(host) => {
            let url = format!("https://{host}/v1/users/me/balance");
            let req = client
                .get(&url)
                .timeout(BALANCE_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_moonshot_balance(&body, &host, provider, account, now)
                }
                Ok((status, _)) => Some(balance_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(balance_error_card(provider, account, err, now)),
            }
        }
        BalanceTarget::OpenRouter => {
            let req = client
                .get("https://openrouter.ai/api/v1/credits")
                .timeout(BALANCE_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_openrouter_credits(&body, provider, account, now)
                }
                Ok((status, _)) => Some(balance_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(balance_error_card(provider, account, err, now)),
            }
        }
        BalanceTarget::SiliconFlow(host) => {
            let url = format!("https://{host}/v1/user/info");
            let req = client
                .get(&url)
                .timeout(BALANCE_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_siliconflow_balance(&body, &host, provider, account, now)
                }
                Ok((status, _)) => Some(balance_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(balance_error_card(provider, account, err, now)),
            }
        }
        BalanceTarget::StepFun(host) => {
            let url = format!("https://{host}/v1/accounts");
            let req = client
                .get(&url)
                .timeout(BALANCE_API_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {secret_str}"));
            match send_json_request(req, resolved_proxy.custom_url()).await {
                Ok((status, Some(body))) if status.is_success() => {
                    parse_stepfun_balance(&body, &host, provider, account, now)
                }
                Ok((status, _)) => Some(balance_error_card(
                    provider,
                    account,
                    format!("HTTP {}", status.as_u16()),
                    now,
                )),
                Err(err) => Some(balance_error_card(provider, account, err, now)),
            }
        }
    }
}

fn balance_error_card(
    provider: &ProviderConfig,
    account: Option<String>,
    error: String,
    now: DateTime<Utc>,
) -> QuotaCard {
    QuotaCard {
        id: format!("balance:{}", provider.id),
        kind: "balance".to_string(),
        source: "balance-api".to_string(),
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

/// Parses DeepSeek `GET https://api.deepseek.com/user/balance`.
pub fn parse_deepseek_balance(
    val: &Value,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let infos = val.get("balance_infos").and_then(Value::as_array)?;
    if infos.is_empty() {
        return None;
    }

    let primary_idx = infos
        .iter()
        .position(|info| {
            info.get("total_balance")
                .and_then(value_as_f64)
                .is_some_and(|v| v > 0.0)
        })
        .unwrap_or(0);
    let primary = infos.get(primary_idx)?;
    let currency = primary
        .get("currency")
        .and_then(Value::as_str)
        .unwrap_or("CNY");
    let total = primary.get("total_balance").and_then(value_as_f64)?;
    let balance = Some(format_currency_amount(currency, total));

    let mut balance_parts = Vec::new();
    if let Some(topped) = primary.get("topped_up_balance").and_then(value_as_f64) {
        balance_parts.push(QuotaBalancePart {
            label: "充值".to_string(),
            amount: format_currency_amount(currency, topped),
        });
    }
    if let Some(granted) = primary.get("granted_balance").and_then(value_as_f64) {
        balance_parts.push(QuotaBalancePart {
            label: "赠金".to_string(),
            amount: format_currency_amount(currency, granted),
        });
    }

    for (idx, info) in infos.iter().enumerate() {
        if idx == primary_idx {
            continue;
        }
        if let Some(other_total) = info
            .get("total_balance")
            .and_then(value_as_f64)
            .filter(|v| *v > 0.0)
        {
            let other_cur = info
                .get("currency")
                .and_then(Value::as_str)
                .unwrap_or("USD");
            balance_parts.push(QuotaBalancePart {
                label: other_cur.to_string(),
                amount: format_currency_amount(other_cur, other_total),
            });
        }
    }

    Some(QuotaCard {
        id: format!("balance:{}", provider.id),
        kind: "balance".to_string(),
        source: "balance-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan: None,
        account,
        windows: Vec::new(),
        balance,
        balance_parts,
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

/// Parses Moonshot `GET https://api.moonshot.{cn,ai}/v1/users/me/balance`.
pub fn parse_moonshot_balance(
    val: &Value,
    host: &str,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let data = val.get("data").unwrap_or(val);
    let avail = data.get("available_balance").and_then(value_as_f64)?;
    let symbol = if host.ends_with(".cn") { "¥" } else { "$" };

    let mut balance_parts = Vec::new();
    if let Some(cash) = data.get("cash_balance").and_then(value_as_f64) {
        balance_parts.push(QuotaBalancePart {
            label: "现金".to_string(),
            amount: format!("{symbol}{cash:.2}"),
        });
    }
    if let Some(voucher) = data
        .get("voucher_balance")
        .and_then(value_as_f64)
        .filter(|v| *v > 0.0)
    {
        balance_parts.push(QuotaBalancePart {
            label: "代金券".to_string(),
            amount: format!("{symbol}{voucher:.2}"),
        });
    }

    Some(QuotaCard {
        id: format!("balance:{}", provider.id),
        kind: "balance".to_string(),
        source: "balance-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan: None,
        account,
        windows: Vec::new(),
        balance: Some(format!("{symbol}{avail:.2}")),
        balance_parts,
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

/// Parses OpenRouter `GET https://openrouter.ai/api/v1/credits`.
pub fn parse_openrouter_credits(
    val: &Value,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let data = val.get("data").unwrap_or(val);
    let total_credits = data.get("total_credits").and_then(value_as_f64)?;
    let total_usage = data
        .get("total_usage")
        .and_then(value_as_f64)
        .unwrap_or(0.0)
        .max(0.0);
    let remaining = (total_credits - total_usage).max(0.0);

    Some(QuotaCard {
        id: format!("balance:{}", provider.id),
        kind: "balance".to_string(),
        source: "balance-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan: None,
        account,
        windows: Vec::new(),
        balance: Some(format!("${remaining:.2}")),
        balance_parts: vec![
            QuotaBalancePart {
                label: "总额".to_string(),
                amount: format!("${total_credits:.2}"),
            },
            QuotaBalancePart {
                label: "已用".to_string(),
                amount: format!("${total_usage:.2}"),
            },
        ],
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

/// Parses SiliconFlow `GET https://api.siliconflow.{cn,com}/v1/user/info`.
pub fn parse_siliconflow_balance(
    val: &Value,
    host: &str,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let data = val.get("data").unwrap_or(val);
    let total = data
        .get("totalBalance")
        .or_else(|| data.get("balance"))
        .and_then(value_as_f64)?;
    let symbol = if host.ends_with(".cn") { "¥" } else { "$" };

    let mut balance_parts = Vec::new();
    if let Some(charge) = data.get("chargeBalance").and_then(value_as_f64) {
        balance_parts.push(QuotaBalancePart {
            label: "充值".to_string(),
            amount: format!("{symbol}{charge:.2}"),
        });
    }
    if let Some(gift) = data
        .get("totalBalance")
        .and_then(|_| data.get("balance"))
        .and_then(value_as_f64)
    {
        balance_parts.push(QuotaBalancePart {
            label: "赠金".to_string(),
            amount: format!("{symbol}{gift:.2}"),
        });
    }

    Some(QuotaCard {
        id: format!("balance:{}", provider.id),
        kind: "balance".to_string(),
        source: "balance-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan: None,
        account,
        windows: Vec::new(),
        balance: Some(format!("{symbol}{total:.2}")),
        balance_parts,
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

/// Parses StepFun `GET https://api.stepfun.{com,ai}/v1/accounts`.
pub fn parse_stepfun_balance(
    val: &Value,
    host: &str,
    provider: &ProviderConfig,
    account: Option<String>,
    now: DateTime<Utc>,
) -> Option<QuotaCard> {
    let data = val.get("data").unwrap_or(val);
    let balance_num = data
        .get("balance")
        .or_else(|| data.get("available_balance"))
        .or_else(|| data.get("cash_balance"))
        .and_then(value_as_f64)?;
    let symbol = if host.ends_with(".ai") { "$" } else { "¥" };

    Some(QuotaCard {
        id: format!("balance:{}", provider.id),
        kind: "balance".to_string(),
        source: "balance-api".to_string(),
        provider_id: provider.id.clone(),
        name: provider.name.clone(),
        plan: None,
        account,
        windows: Vec::new(),
        balance: Some(format!("{symbol}{balance_num:.2}")),
        balance_parts: Vec::new(),
        subscription_until: None,
        updated_at: Some(now),
        error: None,
        stale: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use chrono::TimeZone;
    use pica_core::{
        AppConfig, AppPaths, LocalAuthManager, MemorySecretStore, ProxyMode, SecretStore, UsageDb,
        WireProtocol,
    };
    use serde_json::json;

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
            proxy_mode: ProxyMode::Direct,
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
    fn parse_deepseek_openrouter_moonshot_siliconflow_stepfun_balances() {
        let now = fixed_now();

        let ds_provider = sample_provider("deepseek", "DeepSeek", "https://api.deepseek.com/v1");
        let ds = parse_deepseek_balance(
            &json!({
                "is_available": true,
                "balance_infos": [{
                    "currency": "CNY",
                    "total_balance": "42.50",
                    "granted_balance": "2.50",
                    "topped_up_balance": "40.00"
                }]
            }),
            &ds_provider,
            None,
            now,
        )
        .expect("deepseek");
        assert_eq!(ds.balance.as_deref(), Some("¥42.50"));
        assert_eq!(ds.balance_parts.len(), 2);
        assert_eq!(ds.balance_parts[0].amount, "¥40.00");
        assert_eq!(ds.balance_parts[1].amount, "¥2.50");

        let or_provider =
            sample_provider("openrouter", "OpenRouter", "https://openrouter.ai/api/v1");
        let or_card = parse_openrouter_credits(
            &json!({ "data": { "total_credits": 25.0, "total_usage": 6.75 } }),
            &or_provider,
            None,
            now,
        )
        .expect("openrouter");
        assert_eq!(or_card.balance.as_deref(), Some("$18.25"));

        let ms_provider = sample_provider("moonshot", "Moonshot", "https://api.moonshot.cn/v1");
        let ms_payload = json!({ "data": { "available_balance": 19.8, "cash_balance": 19.8 } });
        assert_eq!(
            parse_moonshot_balance(&ms_payload, "api.moonshot.cn", &ms_provider, None, now)
                .expect("ms cn")
                .balance
                .as_deref(),
            Some("¥19.80")
        );
        assert_eq!(
            parse_moonshot_balance(&ms_payload, "api.moonshot.ai", &ms_provider, None, now)
                .expect("ms ai")
                .balance
                .as_deref(),
            Some("$19.80")
        );

        let sf_provider =
            sample_provider("siliconflow", "SiliconFlow", "https://api.siliconflow.cn/v1");
        assert_eq!(
            parse_siliconflow_balance(
                &json!({ "data": { "totalBalance": "15.0", "chargeBalance": "10.0", "balance": "5.0" } }),
                "api.siliconflow.cn",
                &sf_provider,
                None,
                now
            )
            .expect("sf")
            .balance
            .as_deref(),
            Some("¥15.00")
        );

        let step_provider = sample_provider("stepfun", "StepFun", "https://api.stepfun.com/v1");
        assert_eq!(
            parse_stepfun_balance(
                &json!({ "data": { "balance": 8.25 } }),
                "api.stepfun.com",
                &step_provider,
                None,
                now
            )
            .expect("step")
            .balance
            .as_deref(),
            Some("¥8.25")
        );
    }

    #[tokio::test]
    async fn unknown_https_host_is_never_blind_probed_with_api_key() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("home");

        let mut cfg = AppConfig::default();
        // Multi-tenant gateway URL whose stripped origin root must NEVER receive blind API key probes.
        let unknown = sample_provider(
            "cf-ai-gateway",
            "Cloudflare AI Gateway",
            "https://gateway.ai.cloudflare.com/v1/acct-123/gw-456/openai",
        );
        cfg.upsert_provider(unknown.clone());

        let secrets = Arc::new(MemorySecretStore::new());
        secrets
            .set("provider:cf-ai-gateway:default", "sk-real-secret-never-leak")
            .expect("set secret");
        let auth = Arc::new(LocalAuthManager::from_key("pica-local-test-key-0123456789abcdef").expect("auth"));
        let db = Arc::new(UsageDb::open_in_memory().expect("db"));
        let state = GatewayState::new_custom(paths, home, cfg, secrets, auth, db).expect("state");

        // Must immediately return None without issuing any outbound HTTP request.
        let card = fetch_single_balance_card(&state, &unknown, None).await;
        assert!(card.is_none(), "unknown HTTPS host must never be blind-probed");
    }
}
