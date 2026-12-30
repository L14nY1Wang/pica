//! Multi-source quota, coding-plan, and wallet-balance card aggregation for configured providers.
//!
//! Aggregates up to four configured-provider sources concurrently with strict per-source timeouts
//! and a 60-second in-memory cache (auto-invalidated when provider/plugin configuration changes,
//! and always merging fresh live gateway rate-limit windows on top):
//! 1. Enabled `pica-plugin` quota plugins bound to configured, enabled providers (`quota.fetch`)
//! 2. Configured API-key coding plans (Zhipu/Z.AI, Kimi Coding, MiniMax, OpenCode Zen Go, Xiaomi MiMo, Synthetic, TokenCake)
//! 3. Configured API-key wallet balances (DeepSeek, Moonshot, OpenRouter, SiliconFlow, StepFun)
//! 4. Live gateway rate-limit & quota windows for configured, enabled providers (`RouterEngine::snapshot_quotas()`)
//!
//! Local machine subscription configs (such as Antigravity CLI or `~/.codex/auth.json`) are NOT
//! scanned directly; only providers explicitly configured and enabled in `config.providers` appear.
//!
//! Privacy invariant: raw API keys, Bearer tokens, refresh tokens, JWTs, and proxy credentials
//! are NEVER logged or included in any emitted [`QuotaCard`] field.

pub mod balances;
pub mod gateway;
pub mod plans;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
use futures_util::future::join_all;
use pica_core::{
    estimate_cost_usd, infer_model_defaults, lookup_catalog_model, AppConfig, ModelInfo,
    ProviderConfig, ProviderKeyEntry, ProviderKind, UsageDb,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

pub use balances::{
    parse_deepseek_balance, parse_moonshot_balance, parse_openrouter_credits,
    parse_siliconflow_balance, parse_stepfun_balance,
};
pub use gateway::{cards_from_gateway_signals, cards_from_plugin_signals};
pub use plans::{
    parse_kimi_coding_plan, parse_minimax_plan, parse_opencode_zen_plan, parse_synthetic_plan,
    parse_tokencake_plan, parse_xiaomi_plan, parse_zhipu_plan,
};

use crate::state::GatewayState;
use crate::transport::sanitize_reqwest_error;

const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_QUOTA_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_PLAN_KEYS: usize = 8;
pub(super) const MULTI_ACCOUNT_POOL_LABEL: &str = "分账号明细";
pub(super) const MULTI_KEY_POOL_LABEL: &str = "分 Key 明细";

// ---------- Public Data Structures ----------

/// Estimated standard-API monetary value of a quota window, calibrated from observed
/// gateway usage priced at configured or offline-catalog model API rates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindowApiValue {
    /// Estimated total standard-API value of 100% of this window (USD).
    pub full_window_usd: f64,
    /// Estimated standard-API value of the currently remaining quota in this window (USD).
    pub remaining_usd: f64,
    /// Observed standard-API value already spent via Pica in this window (USD).
    pub observed_used_usd: f64,
    /// Number of priced successful requests backing this estimate.
    pub sample_requests: u64,
    /// Calibration source: `"observed"` or `"plugin_peer"`.
    pub basis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_model: Option<String>,
}

/// A single progress/quota window rendered inside a [`QuotaCard`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindowCard {
    pub name: String,
    pub label: String,
    pub used_pct: f64,
    pub remaining_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    #[serde(default)]
    pub aside: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_value: Option<QuotaWindowApiValue>,
}

/// Breakdown sub-item for a wallet balance (e.g. topped-up vs. granted credits).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaBalancePart {
    pub label: String,
    pub amount: String,
}

/// Unified quota, subscription, coding-plan, or wallet-balance card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaCard {
    pub id: String,
    pub kind: String,        // "plugin" | "plan" | "balance" | "gateway"
    pub source: String,      // "plugin" | "plan-api" | "balance-api" | "gateway-headers"
    pub provider_id: String, // configured provider.id
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>, // masked account / email / key label — NEVER raw tokens!
    #[serde(default)]
    pub windows: Vec<QuotaWindowCard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<String>,
    #[serde(default)]
    pub balance_parts: Vec<QuotaBalancePart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub stale: bool,
}

/// Response payload for `GET /api/quotas/cards` and refresh endpoints.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuotaCardsResponse {
    pub cards: Vec<QuotaCard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refreshed_at: Option<DateTime<Utc>>,
    pub cached: bool,
    pub refreshing: bool,
}

// ---------- Cache & Coordinator ----------

#[derive(Debug, Default)]
struct CachedSnapshot {
    /// Cached cards from configured-provider sources (live gateway cards are always merged fresh).
    cards: Vec<QuotaCard>,
    refreshed_at: Option<DateTime<Utc>>,
    fetched_instant: Option<Instant>,
    config_fingerprint: Option<u64>,
}

fn providers_config_fingerprint(config: &AppConfig) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in &config.providers {
        p.id.hash(&mut h);
        p.name.hash(&mut h);
        p.enabled.hash(&mut h);
        p.base_url.hash(&mut h);
        match &p.kind {
            ProviderKind::ApiKey => 0u8.hash(&mut h),
            ProviderKind::Local => 1u8.hash(&mut h),
            ProviderKind::Plugin { plugin_id } => {
                2u8.hash(&mut h);
                plugin_id.hash(&mut h);
            }
        }
        p.key_refs.hash(&mut h);
        for k in &p.keys {
            k.key_ref.hash(&mut h);
            k.label.hash(&mut h);
            k.enabled.hash(&mut h);
        }
    }
    for pl in &config.plugins {
        pl.id.hash(&mut h);
        pl.enabled.hash(&mut h);
    }
    h.finish()
}

/// Thread-safe TTL cache (default 60s) with singleflight refresh serialization so concurrent
/// misses coalesce and targeted single-card refreshes never overwrite each other.
#[derive(Debug)]
pub struct QuotaCardCache {
    ttl: Duration,
    inner: Mutex<CachedSnapshot>,
    refresh_lock: Mutex<()>,
}

impl Default for QuotaCardCache {
    fn default() -> Self {
        Self::new()
    }
}

impl QuotaCardCache {
    pub fn new() -> Self {
        Self {
            ttl: DEFAULT_CACHE_TTL,
            inner: Mutex::new(CachedSnapshot::default()),
            refresh_lock: Mutex::new(()),
        }
    }

    /// Returns cached quota cards (merged with fresh live gateway signals) if within TTL,
    /// or refreshes all (or a targeted `card_id`) source while coalescing concurrent misses.
    pub async fn get_or_refresh(
        &self,
        state: &GatewayState,
        force: bool,
        card_id: Option<&str>,
    ) -> QuotaCardsResponse {
        self.get_or_refresh_with(state, force, card_id, |st, target| {
            Box::pin(async move {
                match target {
                    Some(cid) => fetch_targeted_source(st, cid).await,
                    None => TargetedFetch::Full(fetch_non_gateway_cards(st).await),
                }
            })
        })
        .await
    }

    async fn get_or_refresh_with<'a, F>(
        &'a self,
        state: &'a GatewayState,
        force: bool,
        card_id: Option<&'a str>,
        fetcher: F,
    ) -> QuotaCardsResponse
    where
        F: FnOnce(
            &'a GatewayState,
            Option<&'a str>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = TargetedFetch> + Send + 'a>>,
    {
        let target_id = card_id.map(str::trim).filter(|s| !s.is_empty());
        let config_fp = providers_config_fingerprint(&state.config_snapshot());

        // Fast path: fresh cached snapshot matching current configured providers, merged with live gateway signals.
        if !force && target_id.is_none() {
            if let Some((base_cards, refreshed_at)) = self.try_read_fresh(config_fp).await {
                let cards = merge_with_live_gateway_cards(state, base_cards).await;
                return QuotaCardsResponse {
                    cards,
                    refreshed_at,
                    cached: true,
                    refreshing: false,
                };
            }
        }

        // Serialize in-flight refreshes so concurrent misses coalesce and targeted updates
        // never clobber one another.
        let _refresh_guard = self.refresh_lock.lock().await;
        let config_fp = providers_config_fingerprint(&state.config_snapshot());

        // Coalescing double-check after acquiring `refresh_lock`.
        if !force && target_id.is_none() {
            if let Some((base_cards, refreshed_at)) = self.try_read_fresh(config_fp).await {
                let cards = merge_with_live_gateway_cards(state, base_cards).await;
                return QuotaCardsResponse {
                    cards,
                    refreshed_at,
                    cached: true,
                    refreshing: false,
                };
            }
        }

        let has_matching_prev = {
            let guard = self.inner.lock().await;
            guard.fetched_instant.is_some() && guard.config_fingerprint == Some(config_fp)
        };

        let effective_target = if has_matching_prev { target_id } else { None };
        let fetched = fetcher(state, effective_target).await;

        let now = Utc::now();
        let updated_base = {
            let mut guard = self.inner.lock().await;
            let prev_cards: &[QuotaCard] = if guard.config_fingerprint == Some(config_fp) {
                &guard.cards
            } else {
                &[]
            };
            let (merged, is_full_refresh) = apply_targeted_fetch(prev_cards, fetched);
            guard.cards = merged.clone();
            guard.refreshed_at = Some(now);
            guard.config_fingerprint = Some(config_fp);
            if is_full_refresh || guard.fetched_instant.is_none() {
                guard.fetched_instant = Some(Instant::now());
            }
            merged
        };

        let cards = merge_with_live_gateway_cards(state, updated_base).await;
        QuotaCardsResponse {
            cards,
            refreshed_at: Some(now),
            cached: false,
            refreshing: false,
        }
    }

    async fn try_read_fresh(
        &self,
        config_fp: u64,
    ) -> Option<(Vec<QuotaCard>, Option<DateTime<Utc>>)> {
        let guard = self.inner.lock().await;
        if guard.config_fingerprint == Some(config_fp)
            && guard
                .fetched_instant
                .is_some_and(|ts| ts.elapsed() < self.ttl)
        {
            Some((guard.cards.clone(), guard.refreshed_at))
        } else {
            None
        }
    }
}

enum TargetedFetch {
    Full(Vec<QuotaCard>),
    /// Replace cards belonging to one specific plugin entry id (`plugin:<entry_id>` or `plugin:<entry_id>:*`).
    SinglePlugin {
        entry_id: String,
        fresh: Vec<QuotaCard>,
    },
    /// Replace a single provider's `plan:<provider_id>` or `balance:<provider_id>` card.
    SingleProviderKind {
        kind: &'static str,
        provider_id: String,
        fresh: Vec<QuotaCard>,
    },
    /// Gateway cards are always merged live; keep cached non-gateway snapshot unchanged.
    GatewayOnly,
}

fn apply_targeted_fetch(prev_cards: &[QuotaCard], fetched: TargetedFetch) -> (Vec<QuotaCard>, bool) {
    match fetched {
        TargetedFetch::Full(fresh) => (merge_with_stale_fallback(fresh, prev_cards), true),
        TargetedFetch::SinglePlugin { entry_id, fresh } => {
            let exact = format!("plugin:{entry_id}");
            let prefix = format!("plugin:{entry_id}:");
            (
                replace_card_group(
                    prev_cards,
                    |c| c.kind == "plugin" && (c.id == exact || c.id.starts_with(&prefix)),
                    fresh,
                ),
                false,
            )
        }
        TargetedFetch::SingleProviderKind {
            kind,
            provider_id,
            fresh,
        } => (
            replace_card_group(
                prev_cards,
                |c| c.kind == kind && c.provider_id == provider_id,
                fresh,
            ),
            false,
        ),
        TargetedFetch::GatewayOnly => (prev_cards.to_vec(), false),
    }
}

/// Fetches quota cards for all configured, enabled providers concurrently with strict per-source
/// timeouts and returns deterministically sorted [`QuotaCard`] items.
pub async fn fetch_all_quota_cards(state: &GatewayState) -> Vec<QuotaCard> {
    let base_cards = fetch_non_gateway_cards(state).await;
    merge_with_live_gateway_cards(state, base_cards).await
}

/// Refreshes quota signals for configured plugin and coding-plan providers in the background
/// (used by periodic server maintenance so `RouterEngine` stays up to date even when the UI is closed).
pub(crate) async fn refresh_configured_quota_signals(state: &GatewayState) {
    let (_plugin_cards, _plan_cards) = tokio::join!(
        gateway::fetch_plugin_cards(state, None),
        plans::fetch_plan_cards(state, None),
    );
}

async fn fetch_non_gateway_cards(state: &GatewayState) -> Vec<QuotaCard> {
    let (plugin_cards, plan_cards, balance_cards) = tokio::join!(
        gateway::fetch_plugin_cards(state, None),
        plans::fetch_plan_cards(state, None),
        balances::fetch_balance_cards(state, None),
    );

    let mut cards = Vec::with_capacity(plugin_cards.len() + plan_cards.len() + balance_cards.len());
    cards.extend(plugin_cards);
    cards.extend(plan_cards);
    cards.extend(balance_cards);
    sort_quota_cards(&mut cards);
    cards
}

async fn fetch_targeted_source(state: &GatewayState, card_id: &str) -> TargetedFetch {
    if let Some(rest) = card_id.strip_prefix("plugin:") {
        let entry_id = rest.split(':').next().unwrap_or("").trim();
        if !entry_id.is_empty() {
            let fresh = gateway::fetch_plugin_cards(state, Some(entry_id)).await;
            return TargetedFetch::SinglePlugin {
                entry_id: entry_id.to_string(),
                fresh,
            };
        }
    }
    if let Some(pid) = card_id
        .strip_prefix("plan:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let fresh = plans::fetch_plan_cards(state, Some(pid)).await;
        return TargetedFetch::SingleProviderKind {
            kind: "plan",
            provider_id: pid.to_string(),
            fresh,
        };
    }
    if let Some(pid) = card_id
        .strip_prefix("balance:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let fresh = balances::fetch_balance_cards(state, Some(pid)).await;
        return TargetedFetch::SingleProviderKind {
            kind: "balance",
            provider_id: pid.to_string(),
            fresh,
        };
    }
    if card_id.starts_with("gateway:") {
        return TargetedFetch::GatewayOnly;
    }

    TargetedFetch::Full(fetch_non_gateway_cards(state).await)
}

fn replace_card_group(
    prev_cards: &[QuotaCard],
    matches_group: impl Fn(&QuotaCard) -> bool,
    fresh_group: Vec<QuotaCard>,
) -> Vec<QuotaCard> {
    let mut kept: Vec<QuotaCard> = prev_cards
        .iter()
        .filter(|c| !matches_group(c))
        .cloned()
        .collect();
    let prev_group: Vec<QuotaCard> = prev_cards
        .iter()
        .filter(|c| matches_group(c))
        .cloned()
        .collect();
    let merged_group = merge_with_stale_fallback(fresh_group, &prev_group);
    kept.extend(merged_group);
    sort_quota_cards(&mut kept);
    kept
}

fn merge_with_stale_fallback(fresh: Vec<QuotaCard>, prev: &[QuotaCard]) -> Vec<QuotaCard> {
    let prev_by_id: HashMap<&str, &QuotaCard> = prev.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut out = Vec::with_capacity(fresh.len());

    for card in fresh {
        let has_data = !card.windows.is_empty() || card.balance.is_some();
        if card.error.is_some() && !has_data {
            if let Some(old) = prev_by_id
                .get(card.id.as_str())
                .filter(|o| !o.windows.is_empty() || o.balance.is_some())
            {
                let mut stale_card = (*old).clone();
                stale_card.stale = true;
                stale_card.error = card.error;
                out.push(stale_card);
                continue;
            }
            if card.kind == "plugin" {
                let prefix = format!("{}:", card.id);
                let old_plugin_cards: Vec<&QuotaCard> = prev
                    .iter()
                    .filter(|c| {
                        c.id.starts_with(&prefix) && (!c.windows.is_empty() || c.balance.is_some())
                    })
                    .collect();
                if !old_plugin_cards.is_empty() {
                    for old in old_plugin_cards {
                        let mut stale_card = old.clone();
                        stale_card.stale = true;
                        stale_card.error = card.error.clone();
                        out.push(stale_card);
                    }
                    continue;
                }
            }
        }
        out.push(card);
    }

    sort_quota_cards(&mut out);
    out
}

async fn merge_with_live_gateway_cards(
    state: &GatewayState,
    mut base_cards: Vec<QuotaCard>,
) -> Vec<QuotaCard> {
    let config = state.config_snapshot();
    base_cards.retain(|c| {
        c.kind != "gateway"
            && config
                .find_provider(&c.provider_id)
                .is_some_and(|p| p.enabled)
    });

    let plugin_providers: HashSet<String> = base_cards
        .iter()
        .filter(|c| c.kind == "plugin")
        .map(|c| c.provider_id.clone())
        .collect();

    let mut covered_plan_signals: HashSet<(String, Option<String>, String)> = HashSet::new();
    for card in base_cards
        .iter()
        .filter(|c| c.kind == "plan" && !c.windows.is_empty())
    {
        let key_refs: Vec<Option<String>> = config
            .find_provider(&card.provider_id)
            .map(|p| {
                p.effective_keys()
                    .into_iter()
                    .filter(|k| k.enabled && !k.key_ref.is_empty())
                    .take(MAX_PLAN_KEYS)
                    .map(|k| Some(k.key_ref))
                    .collect()
            })
            .unwrap_or_default();
        let covered_refs: Vec<Option<String>> = if key_refs.is_empty() {
            vec![None]
        } else {
            key_refs
        };
        for w in card.windows.iter().filter(|w| !w.aside) {
            for kr in &covered_refs {
                covered_plan_signals.insert((card.provider_id.clone(), kr.clone(), w.name.clone()));
            }
        }
    }

    let now = Utc::now();
    let signals = state.router.snapshot_quotas();
    let gateway_cards = gateway::cards_from_gateway_signals_filtered(
        &signals,
        &config,
        &plugin_providers,
        &covered_plan_signals,
        now,
    );

    base_cards.extend(gateway_cards);

    let db = std::sync::Arc::clone(&state.db);
    let cfg_for_enrich = std::sync::Arc::clone(&config);
    let mut enriched = tokio::task::spawn_blocking(move || {
        enrich_cards_with_api_value(&db, &cfg_for_enrich, &mut base_cards, now);
        base_cards
    })
    .await
    .unwrap_or_default();

    sort_quota_cards(&mut enriched);
    enriched
}

#[derive(Debug, Clone)]
struct ObservedWindowApiCost {
    api_usd: f64,
    priced_requests: u64,
    top_model: Option<String>,
}

#[derive(Debug, Clone)]
struct PluginPeerCreditRate {
    usd_per_unit: f64,
    provider_name: String,
    sample_requests: u64,
    top_model: Option<String>,
}

fn has_nonzero_api_price(m: &ModelInfo) -> bool {
    (m.input_price_per_m.is_finite() && m.input_price_per_m > 0.0)
        || (m.output_price_per_m.is_finite() && m.output_price_per_m > 0.0)
}

fn bare_model_key(model_id: &str) -> String {
    model_id
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or(model_id.trim())
        .trim()
        .to_ascii_lowercase()
}

fn resolve_standard_api_model_pricing(
    config: &AppConfig,
    provider_id: &str,
    model_id: &str,
) -> Option<ModelInfo> {
    if let Some(provider) = config.find_provider(provider_id) {
        if let Some(found) = provider
            .models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(model_id) && has_nonzero_api_price(m))
        {
            return Some(found.clone());
        }
    }

    if let Some(cat) = lookup_catalog_model(model_id) {
        if has_nonzero_api_price(&cat) {
            return Some(cat);
        }
    }

    let bare = bare_model_key(model_id);
    if !bare.is_empty() {
        for p in &config.providers {
            if let Some(found) = p
                .models
                .iter()
                .find(|m| bare_model_key(&m.id) == bare && has_nonzero_api_price(m))
            {
                return Some(found.clone());
            }
        }
    }

    if let Some(inferred) = infer_model_defaults(model_id) {
        if has_nonzero_api_price(&inferred) {
            return Some(inferred);
        }
    }

    None
}

fn is_currency_unit(unit: Option<&str>) -> bool {
    matches!(
        unit.unwrap_or("").trim().to_ascii_uppercase().as_str(),
        "USD" | "$" | "CNY" | "RMB" | "¥" | "EUR" | "€"
    )
}

fn is_rate_limit_window_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "requests" | "rpm" | "tokens" | "tpm" | "retry_after" | "cooldown"
    )
}

fn window_usage_since(w: &QuotaWindowCard, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if let (Some(reset), Some(secs)) = (w.resets_at, w.window_secs) {
        if reset <= now || secs == 0 {
            return None;
        }
        let remaining_secs = (reset - now).num_seconds() as u64;
        let lower = w.name.trim().to_ascii_lowercase();
        let is_monthly = matches!(lower.as_str(), "monthly" | "month")
            || (lower == "30d" && w.label.contains("月度"));
        if is_monthly {
            if let Some(cal_secs) = calendar_month_window_secs("monthly", reset, remaining_secs) {
                let since = reset - chrono::Duration::seconds(cal_secs as i64);
                if since < now {
                    return Some(since);
                }
            }
        }
        let candidate = reset - chrono::Duration::seconds(secs as i64);
        if candidate < now {
            return Some(candidate);
        }
        // e.g. Day 1 of a 31-day month with a nominal 30-day window_secs: try actual
        // calendar-month duration first, then fall back to `now - secs` so `since_utc`
        // is never in the future.
        if let Some(cal_secs) = calendar_month_window_secs(&w.name, reset, remaining_secs) {
            let cal_since = reset - chrono::Duration::seconds(cal_secs as i64);
            if cal_since < now {
                return Some(cal_since);
            }
        }
        return Some(now - chrono::Duration::seconds(secs as i64));
    }
    if let Some(secs) = w.window_secs.filter(|s| *s > 0) {
        return Some(now - chrono::Duration::seconds(secs as i64));
    }
    Some(now - chrono::Duration::days(30))
}

fn round4(v: f64) -> f64 {
    if v.is_finite() {
        (v * 10_000.0).round() / 10_000.0
    } else {
        0.0
    }
}

fn enrich_cards_with_api_value(
    db: &UsageDb,
    config: &AppConfig,
    cards: &mut [QuotaCard],
    now: DateTime<Utc>,
) {
    let mut usage_cache: HashMap<(String, i64), ObservedWindowApiCost> = HashMap::new();
    let mut plugin_peer_rates: HashMap<(String, String), PluginPeerCreditRate> = HashMap::new();

    // Pass 1: Calibrate primary windows directly from this provider's observed gateway usage.
    for card in cards.iter_mut() {
        if card.kind == "balance" || card.windows.is_empty() {
            continue;
        }
        let plugin_id = config.find_provider(&card.provider_id).and_then(|p| match &p.kind {
            ProviderKind::Plugin { plugin_id } => Some(plugin_id.clone()),
            _ => None,
        });

        for w in card.windows.iter_mut() {
            w.api_value = None;
            if w.aside
                || is_currency_unit(w.unit.as_deref())
                || is_rate_limit_window_name(&w.name)
                || !w.used_pct.is_finite()
                || w.used_pct < 0.5
            {
                continue;
            }
            let Some(since_utc) = window_usage_since(w, now) else {
                continue;
            };
            let cache_key = (card.provider_id.clone(), since_utc.timestamp());
            let observed = usage_cache.entry(cache_key).or_insert_with(|| {
                let rows = db
                    .provider_model_usage_since(&card.provider_id, since_utc)
                    .unwrap_or_default();
                let mut total_usd = 0.0;
                let mut priced_requests = 0u64;
                let mut top_model: Option<(String, f64)> = None;

                for row in rows {
                    let row_usd = if let Some(model) =
                        resolve_standard_api_model_pricing(config, &card.provider_id, &row.model_id)
                    {
                        let computed = estimate_cost_usd(
                            &model,
                            row.input_tokens,
                            row.output_tokens,
                            row.cache_read_tokens,
                            row.cache_write_tokens,
                        );
                        if computed > 0.0 {
                            computed
                        } else {
                            row.recorded_cost_usd.max(0.0)
                        }
                    } else {
                        row.recorded_cost_usd.max(0.0)
                    };

                    if row_usd > 0.0 && row.requests > 0 {
                        total_usd += row_usd;
                        priced_requests = priced_requests.saturating_add(row.requests);
                        if top_model.as_ref().is_none_or(|(_, prev)| row_usd > *prev) {
                            top_model = Some((row.model_id, row_usd));
                        }
                    }
                }

                ObservedWindowApiCost {
                    api_usd: total_usd,
                    priced_requests,
                    top_model: top_model.map(|(m, _)| m),
                }
            });

            if observed.api_usd <= 0.0001 || observed.priced_requests == 0 {
                continue;
            }

            let used_frac = (w.used_pct / 100.0).clamp(0.005, 1.0);
            let full_window_usd = observed.api_usd / used_frac;
            if !full_window_usd.is_finite() || full_window_usd <= 0.0 {
                continue;
            }
            let remaining_usd =
                full_window_usd * (clamp_pct(w.remaining_pct) / 100.0);

            w.api_value = Some(QuotaWindowApiValue {
                full_window_usd: round4(full_window_usd),
                remaining_usd: round4(remaining_usd),
                observed_used_usd: round4(observed.api_usd),
                sample_requests: observed.priced_requests,
                basis: "observed".to_string(),
                basis_provider: None,
                top_model: observed.top_model.clone(),
            });

            if let (Some(pid), Some(limit), Some(unit)) = (
                plugin_id.as_ref(),
                w.amount_limit.filter(|l| l.is_finite() && *l > 0.0),
                w.unit.as_deref().map(str::trim).filter(|u| !u.is_empty()),
            ) {
                let peer_key = (pid.clone(), unit.to_ascii_lowercase());
                let usd_per_unit = full_window_usd / limit;
                let replace = plugin_peer_rates
                    .get(&peer_key)
                    .is_none_or(|prev| observed.priced_requests > prev.sample_requests);
                if replace && usd_per_unit.is_finite() && usd_per_unit > 0.0 {
                    plugin_peer_rates.insert(
                        peer_key,
                        PluginPeerCreditRate {
                            usd_per_unit,
                            provider_name: card.name.clone(),
                            sample_requests: observed.priced_requests,
                            top_model: observed.top_model.clone(),
                        },
                    );
                }
            }
        }
    }

    // Pass 2: Calibrate sibling providers on the same plugin & credit unit when they lack own samples.
    if !plugin_peer_rates.is_empty() {
        for card in cards.iter_mut() {
            if card.kind != "plugin" {
                continue;
            }
            let Some(plugin_id) = config.find_provider(&card.provider_id).and_then(|p| match &p.kind
            {
                ProviderKind::Plugin { plugin_id } => Some(plugin_id.clone()),
                _ => None,
            }) else {
                continue;
            };
            for w in card.windows.iter_mut() {
                if w.aside || w.api_value.is_some() || is_currency_unit(w.unit.as_deref()) {
                    continue;
                }
                let Some(limit) = w.amount_limit.filter(|l| l.is_finite() && *l > 0.0) else {
                    continue;
                };
                let Some(unit) = w.unit.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
                    continue;
                };
                let peer_key = (plugin_id.clone(), unit.to_ascii_lowercase());
                if let Some(peer) = plugin_peer_rates.get(&peer_key) {
                    let full_window_usd = limit * peer.usd_per_unit;
                    let remaining_usd = full_window_usd * (clamp_pct(w.remaining_pct) / 100.0);
                    w.api_value = Some(QuotaWindowApiValue {
                        full_window_usd: round4(full_window_usd),
                        remaining_usd: round4(remaining_usd),
                        observed_used_usd: 0.0,
                        sample_requests: peer.sample_requests,
                        basis: "plugin_peer".to_string(),
                        basis_provider: Some(peer.provider_name.clone()),
                        top_model: peer.top_model.clone(),
                    });
                }
            }
        }
    }

    // Pass 3: Proportionally project pool API value onto per-account / per-key breakdown rows.
    for card in cards.iter_mut() {
        let mut primary_by_name: HashMap<String, (QuotaWindowApiValue, f64, Option<String>)> =
            HashMap::new();
        let mut single_pool_basis: Option<(QuotaWindowApiValue, f64, Option<String>)> = None;

        for w in card.windows.iter() {
            if w.aside {
                continue;
            }
            let (Some(val), Some(limit)) = (
                w.api_value.as_ref(),
                w.amount_limit.filter(|l| l.is_finite() && *l > 0.0),
            ) else {
                continue;
            };
            let entry = (val.clone(), limit, w.unit.clone());
            if single_pool_basis.is_none() {
                single_pool_basis = Some(entry.clone());
            }
            primary_by_name.insert(w.name.clone(), entry);
        }

        if primary_by_name.is_empty() {
            continue;
        }

        for w in card.windows.iter_mut() {
            if !w.aside {
                continue;
            }
            let basis = match w.pool.as_deref() {
                Some(MULTI_KEY_POOL_LABEL) => {
                    // Format emitted by `aggregate_multi_key_plan_cards`: `"key:<idx>:<window_name>"`.
                    let window_name = w
                        .name
                        .strip_prefix("key:")
                        .and_then(|rest| rest.split_once(':'))
                        .map(|(_, wname)| wname);
                    window_name.and_then(|wn| primary_by_name.get(wn))
                }
                Some(MULTI_ACCOUNT_POOL_LABEL) => single_pool_basis.as_ref(),
                _ => None,
            };
            let Some((pool_val, pool_limit, pool_unit)) = basis else {
                continue;
            };
            if w.unit != *pool_unit {
                continue;
            }
            let usd_per_unit = pool_val.full_window_usd / *pool_limit;
            if !usd_per_unit.is_finite() || usd_per_unit <= 0.0 {
                continue;
            }
            let Some(member_limit) = w.amount_limit.filter(|l| l.is_finite() && *l > 0.0) else {
                continue;
            };
            let member_full = member_limit * usd_per_unit;
            let member_rem = member_full * (clamp_pct(w.remaining_pct) / 100.0);
            let member_used = (member_full - member_rem).max(0.0);
            w.api_value = Some(QuotaWindowApiValue {
                full_window_usd: round4(member_full),
                remaining_usd: round4(member_rem),
                observed_used_usd: round4(member_used),
                sample_requests: pool_val.sample_requests,
                basis: pool_val.basis.clone(),
                basis_provider: pool_val.basis_provider.clone(),
                top_model: pool_val.top_model.clone(),
            });
        }
    }
}

/// Deterministically sorts quota cards:
/// kind priority (`plugin` -> `plan` -> `balance` -> `gateway`), then `name`, then `id`.
pub fn sort_quota_cards(cards: &mut [QuotaCard]) {
    cards.sort_by(|a, b| {
        kind_priority(&a.kind)
            .cmp(&kind_priority(&b.kind))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn kind_priority(kind: &str) -> u8 {
    match kind {
        "plugin" => 0,
        "plan" => 1,
        "balance" => 2,
        "gateway" => 3,
        _ => 4,
    }
}

// ---------- Shared HTTP, Parsing, Formatting & Privacy Helpers ----------

pub(super) async fn resolve_provider_first_key(
    state: &GatewayState,
    provider: &ProviderConfig,
) -> Option<(ProviderKeyEntry, Zeroizing<String>)> {
    let entry = provider
        .effective_keys()
        .into_iter()
        .find(|k| k.enabled && !k.key_ref.is_empty())?;
    let secret = state.secret_get_async(entry.key_ref.clone()).await.ok()??;
    if secret.trim().is_empty() {
        return None;
    }
    Some((entry, secret))
}

pub(super) async fn resolve_provider_enabled_keys(
    state: &GatewayState,
    provider: &ProviderConfig,
    max_keys: usize,
) -> Vec<(ProviderKeyEntry, Zeroizing<String>)> {
    let entries: Vec<ProviderKeyEntry> = provider
        .effective_keys()
        .into_iter()
        .filter(|k| k.enabled && !k.key_ref.is_empty())
        .take(max_keys.max(1))
        .collect();
    if entries.is_empty() {
        return Vec::new();
    }
    let futures = entries.into_iter().map(|entry| async move {
        let secret = state.secret_get_async(entry.key_ref.clone()).await.ok()??;
        if secret.trim().is_empty() {
            return None;
        }
        Some((entry, secret))
    });
    join_all(futures).await.into_iter().flatten().collect()
}

pub(super) async fn send_json_request(
    req: reqwest::RequestBuilder,
    proxy_url: Option<&str>,
) -> Result<(reqwest::StatusCode, Option<Value>), String> {
    let mut resp = req
        .send()
        .await
        .map_err(|e| sanitize_reqwest_error(e, proxy_url))?;
    let status = resp.status();

    if resp
        .content_length()
        .is_some_and(|len| len as usize > MAX_QUOTA_RESPONSE_BYTES)
    {
        return Ok((status, None));
    }

    let is_html = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html"));
    if is_html {
        return Ok((status, None));
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| sanitize_reqwest_error(e, proxy_url))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_QUOTA_RESPONSE_BYTES {
            return Ok((status, None));
        }
        buf.extend_from_slice(&chunk);
    }

    let first_non_ws = buf.iter().copied().find(|b| !b.is_ascii_whitespace());
    if first_non_ws == Some(b'<') {
        return Ok((status, None));
    }

    let parsed = serde_json::from_slice::<Value>(&buf).ok();
    Ok((status, parsed))
}

pub(super) fn key_account_label(entry: &ProviderKeyEntry) -> Option<String> {
    let label = entry.label.trim();
    if label.is_empty() {
        None
    } else {
        Some(mask_if_email(label))
    }
}

/// Masks an email address (e.g. `alex@example.com` -> `al***@example.com`,
/// `alice@domain.com` -> `al***@domain.com`, `a@b.com` -> `a***@b.com`).
pub fn mask_email(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some((local, domain)) = trimmed.split_once('@') else {
        return "***".to_string();
    };
    let local = local.trim();
    let domain = domain.trim();
    if local.is_empty() || domain.is_empty() {
        return "***".to_string();
    }
    let chars: Vec<char> = local.chars().collect();
    let keep = match chars.len().cmp(&4) {
        Ordering::Less => 1,
        Ordering::Equal | Ordering::Greater => 2,
    };
    let prefix: String = chars.into_iter().take(keep).collect();
    format!("{prefix}***@{domain}")
}

pub(super) fn mask_if_email(raw: &str) -> String {
    if raw.contains('@') {
        mask_email(raw)
    } else {
        raw.to_string()
    }
}

pub(super) fn clamp_pct(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

pub(super) fn round2(v: f64) -> f64 {
    if v.is_finite() {
        (v * 100.0).round() / 100.0
    } else {
        0.0
    }
}

pub(super) fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

pub(super) fn value_as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f.round() as u64)
        }),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

pub(super) fn parse_timestamp_value(v: &Value) -> Option<DateTime<Utc>> {
    match v {
        Value::String(s) => parse_timestamp_str(s),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                timestamp_from_epoch(i)
            } else if let Some(f) = n.as_f64().filter(|f| f.is_finite()) {
                timestamp_from_epoch(f.round() as i64)
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(super) fn parse_timestamp_str(s: &str) -> Option<DateTime<Utc>> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(num) = trimmed.parse::<i64>() {
        return timestamp_from_epoch(num);
    }
    None
}

fn timestamp_from_epoch(val: i64) -> Option<DateTime<Utc>> {
    if val > 1_000_000_000_000 {
        DateTime::from_timestamp_millis(val)
    } else if val > 1_000_000_000 {
        DateTime::from_timestamp(val, 0)
    } else {
        None
    }
}

pub(super) fn earliest_reset(
    resets: impl Iterator<Item = Option<DateTime<Utc>>>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let mut earliest_future: Option<DateTime<Utc>> = None;
    let mut earliest_any: Option<DateTime<Utc>> = None;
    for r in resets.flatten() {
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
    earliest_future.or(earliest_any)
}

pub(super) fn duration_after(now: DateTime<Utc>, secs: f64) -> Option<DateTime<Utc>> {
    if !secs.is_finite() || secs <= 0.0 || secs > 365.0 * 86_400.0 * 5.0 {
        return None;
    }
    Some(now + chrono::Duration::seconds(secs.round() as i64))
}

pub(super) fn infer_window_secs(window_name: &str) -> Option<u64> {
    let lower = window_name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "5h" | "5hour" | "5hours" | "5_hour" | "five_hour" => Some(18_000),
        "24h" | "1d" | "daily" | "day" | "24_hour" => Some(86_400),
        "7d" | "weekly" | "week" | "7_day" | "seven_day" => Some(604_800),
        "30d" | "monthly" | "month" | "30_day" => Some(2_592_000),
        other => {
            if let Some(h) = other.strip_suffix('h') {
                let hours = h.parse::<u64>().ok()?;
                if (1..=720).contains(&hours) {
                    return Some(hours.saturating_mul(3600));
                }
            }
            if let Some(d) = other.strip_suffix('d') {
                let days = d.parse::<u64>().ok()?;
                if (1..=365).contains(&days) {
                    return Some(days.saturating_mul(86_400));
                }
            }
            if let Some(m) = other.strip_suffix('m') {
                let mins = m.parse::<u64>().ok()?;
                if (1..=1440).contains(&mins) {
                    return Some(mins.saturating_mul(60));
                }
            }
            None
        }
    }
}

/// Infers `window_secs` from `window_name` first, then falls back to detecting calendar-month
/// reset boundaries (e.g. `2026-12-31T15:59:59Z` = month-end in UTC+8, or `2027-01-01T00:00:00Z`)
/// so monthly credit pools without an explicit duration still get accurate pace markers & forecasts.
pub(super) fn infer_window_secs_with_reset(
    window_name: &str,
    resets_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<u64> {
    if let Some(secs) = infer_window_secs(window_name) {
        return Some(secs);
    }
    let lower = window_name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "requests" | "rpm" | "tokens" | "tpm" | "retry_after" | "cooldown"
    ) {
        return None;
    }
    let reset = resets_at?;
    let remaining_secs = (reset - now).num_seconds();
    if remaining_secs <= 0 {
        return None;
    }
    calendar_month_window_secs(window_name, reset, remaining_secs as u64)
}

fn is_monthly_or_credits_window_name(window_name: &str) -> bool {
    matches!(
        window_name.trim().to_ascii_lowercase().as_str(),
        "total credits" | "credits" | "monthly" | "month"
    )
}

fn billing_tz_offsets() -> Vec<i64> {
    let mut offsets = vec![0i64, 8, -5, -8, 9];
    let local_secs = chrono::Local::now().offset().local_minus_utc();
    if local_secs % 3600 == 0 {
        let local_h = i64::from(local_secs / 3600);
        if (-12..=14).contains(&local_h) && !offsets.contains(&local_h) {
            offsets.push(local_h);
        }
    }
    offsets
}

fn calendar_month_window_secs(
    window_name: &str,
    reset: DateTime<Utc>,
    remaining_secs: u64,
) -> Option<u64> {
    // Check both exact midnight (`00:00:00`) and end-of-day (`23:59:59`, i.e. +1s = next midnight).
    let candidates = [
        (reset, true),
        (reset + chrono::Duration::seconds(1), false),
    ];
    let offsets = billing_tz_offsets();
    let is_monthly_name = is_monthly_or_credits_window_name(window_name);

    for (cand, is_exact_midnight) in candidates {
        if cand.minute() != 0 || cand.second() != 0 {
            continue;
        }
        // Prevent short custom rolling windows resetting near month-end from being misclassified
        // as 30-day cycles when hitting an exact `:00:00` midnight boundary.
        if is_exact_midnight && remaining_secs <= 7 * 86_400 && !is_monthly_name {
            continue;
        }
        for &offset_h in &offsets {
            let shifted = cand + chrono::Duration::hours(offset_h);
            if shifted.day() == 1 && shifted.hour() == 0 {
                let (prev_y, prev_m) = if shifted.month() == 1 {
                    (shifted.year() - 1, 12)
                } else {
                    (shifted.year(), shifted.month() - 1)
                };
                let start = NaiveDate::from_ymd_opt(prev_y, prev_m, 1)?;
                let end = NaiveDate::from_ymd_opt(shifted.year(), shifted.month(), 1)?;
                let days = (end - start).num_days();
                if days >= 28 {
                    let secs = (days as u64).saturating_mul(86_400);
                    if remaining_secs <= secs {
                        return Some(secs);
                    }
                }
            }
        }
    }
    None
}

pub(super) fn known_window_label(window_name: &str) -> Option<String> {
    let lower = window_name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "5h" | "5hour" | "5hours" | "5_hour" | "five_hour" => Some("5 小时窗口".to_string()),
        "24h" | "1d" | "daily" | "day" | "24_hour" => Some("24 小时窗口".to_string()),
        "7d" | "weekly" | "week" | "7_day" | "seven_day" => Some("7 天窗口".to_string()),
        "30d" | "monthly" | "month" | "30_day" => Some("30 天窗口".to_string()),
        "total credits" | "credits" => Some("总积分".to_string()),
        "requests" | "rpm" => Some("请求速率".to_string()),
        "tokens" | "tpm" => Some("Token 速率".to_string()),
        "retry_after" | "cooldown" => Some("退避冷却".to_string()),
        other => {
            if let Some(hours) = other
                .strip_suffix('h')
                .and_then(|h| h.parse::<u64>().ok())
                .filter(|h| (1..=720).contains(h))
            {
                return Some(format!("{hours} 小时窗口"));
            }
            if let Some(days) = other
                .strip_suffix('d')
                .and_then(|d| d.parse::<u64>().ok())
                .filter(|d| (1..=365).contains(d))
            {
                return Some(format!("{days} 天窗口"));
            }
            None
        }
    }
}

pub(super) fn window_label(window_name: &str) -> String {
    known_window_label(window_name).unwrap_or_else(|| window_name.to_string())
}

pub(super) fn name_and_label_from_secs(secs: u64) -> (String, String) {
    if secs == 18_000 {
        return ("5h".to_string(), "5 小时窗口".to_string());
    }
    if secs == 86_400 {
        return ("24h".to_string(), "24 小时窗口".to_string());
    }
    if secs == 604_800 {
        return ("7d".to_string(), "7 天窗口".to_string());
    }
    if secs == 2_592_000 {
        return ("30d".to_string(), "30 天窗口".to_string());
    }
    if secs >= 86_400 && secs.is_multiple_of(86_400) {
        let days = secs / 86_400;
        return (format!("{days}d"), format!("{days} 天窗口"));
    }
    if secs >= 3600 && secs.is_multiple_of(3600) {
        let hours = secs / 3600;
        return (format!("{hours}h"), format!("{hours} 小时窗口"));
    }
    if secs >= 60 && secs.is_multiple_of(60) {
        let mins = secs / 60;
        return (format!("{mins}m"), format!("{mins} 分钟窗口"));
    }
    (format!("{secs}s"), format!("{secs} 秒窗口"))
}

pub(super) fn format_plan_name(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "plus" => "Plus".to_string(),
        "pro" => "Pro".to_string(),
        "max" => "Max".to_string(),
        "team" => "Team".to_string(),
        "enterprise" => "Enterprise".to_string(),
        "free" => "Free".to_string(),
        "lite" => "Lite".to_string(),
        "advanced" => "Advanced".to_string(),
        _ => trimmed.to_string(),
    }
}

pub(super) fn format_currency_amount(currency: &str, amount: f64) -> String {
    match currency.trim().to_ascii_uppercase().as_str() {
        "CNY" | "RMB" => format!("¥{amount:.2}"),
        "USD" => format!("${amount:.2}"),
        "EUR" => format!("€{amount:.2}"),
        other if !other.is_empty() => format!("{other} {amount:.2}"),
        _ => format!("{amount:.2}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use chrono::TimeZone;
    use pica_core::{
        AppConfig, AppPaths, LocalAuthManager, MemorySecretStore, ProviderKind, ProxyMode, UsageDb,
        WireProtocol,
    };
    use serde_json::json;

    fn sample_api_provider(id: &str, base_url: &str) -> ProviderConfig {
        ProviderConfig {
            id: id.to_string(),
            name: id.to_string(),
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

    fn test_state_with_config(cfg: AppConfig) -> (tempfile::TempDir, Arc<GatewayState>) {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        let state = GatewayState::new_custom(
            paths,
            home,
            cfg,
            Arc::new(MemorySecretStore::new()),
            Arc::new(
                LocalAuthManager::from_key("pica-local-test-key-0123456789abcdef").expect("auth"),
            ),
            Arc::new(UsageDb::open_in_memory().expect("db")),
        )
        .expect("state");
        (tmp, state)
    }

    fn test_state() -> (tempfile::TempDir, Arc<GatewayState>) {
        let mut cfg = AppConfig::default();
        cfg.upsert_provider(sample_api_provider("deepseek", "https://api.deepseek.com/v1"));
        cfg.upsert_provider(sample_api_provider(
            "openrouter",
            "https://openrouter.ai/api/v1",
        ));
        test_state_with_config(cfg)
    }

    fn make_balance_card(pid: &str, balance: &str) -> QuotaCard {
        QuotaCard {
            id: format!("balance:{pid}"),
            kind: "balance".to_string(),
            source: "balance-api".to_string(),
            provider_id: pid.to_string(),
            name: pid.to_string(),
            plan: None,
            account: None,
            windows: Vec::new(),
            balance: Some(balance.to_string()),
            balance_parts: Vec::new(),
            subscription_until: None,
            updated_at: Some(Utc::now()),
            error: None,
            stale: false,
        }
    }

    #[tokio::test]
    async fn cache_coalesces_concurrent_misses_and_serializes_targeted_refreshes() {
        let (_tmp, state) = test_state();
        let cache = Arc::new(QuotaCardCache::new());
        let fetch_count = Arc::new(AtomicUsize::new(0));

        // 1. Fire 4 concurrent misses -> refresh_lock + TTL re-check must coalesce to 1 fetch.
        let mut handles = Vec::new();
        for _ in 0..4 {
            let st = Arc::clone(&state);
            let c = Arc::clone(&cache);
            let cnt = Arc::clone(&fetch_count);
            handles.push(tokio::spawn(async move {
                c.get_or_refresh_with(&st, false, None, |_st, _target| {
                    let cnt = Arc::clone(&cnt);
                    Box::pin(async move {
                        cnt.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        TargetedFetch::Full(vec![
                            make_balance_card("deepseek", "¥10.00"),
                            make_balance_card("openrouter", "$20.00"),
                        ])
                    })
                })
                .await
            }));
        }
        let mut results = Vec::new();
        for h in handles {
            results.push(h.await.expect("join"));
        }
        assert_eq!(
            fetch_count.load(Ordering::SeqCst),
            1,
            "concurrent misses must coalesce into a single refresh"
        );
        assert_eq!(results.iter().filter(|r| !r.cached).count(), 1);
        assert_eq!(results.iter().filter(|r| r.cached).count(), 3);

        // 2. Fire two concurrent targeted refreshes for DIFFERENT single balance cards ->
        //    both updates must survive (neither overwrites the other!).
        let st1 = Arc::clone(&state);
        let c1 = Arc::clone(&cache);
        let h1 = tokio::spawn(async move {
            c1.get_or_refresh_with(&st1, true, Some("balance:deepseek"), |_st, _t| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    TargetedFetch::SingleProviderKind {
                        kind: "balance",
                        provider_id: "deepseek".to_string(),
                        fresh: vec![make_balance_card("deepseek", "¥99.00")],
                    }
                })
            })
            .await
        });

        let st2 = Arc::clone(&state);
        let c2 = Arc::clone(&cache);
        let h2 = tokio::spawn(async move {
            c2.get_or_refresh_with(&st2, true, Some("balance:openrouter"), |_st, _t| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    TargetedFetch::SingleProviderKind {
                        kind: "balance",
                        provider_id: "openrouter".to_string(),
                        fresh: vec![make_balance_card("openrouter", "$88.00")],
                    }
                })
            })
            .await
        });

        let _ = h1.await.expect("join 1");
        let _ = h2.await.expect("join 2");

        let final_resp = cache.get_or_refresh(&state, false, None).await;
        assert!(final_resp.cached);
        let ds = final_resp
            .cards
            .iter()
            .find(|c| c.id == "balance:deepseek")
            .expect("ds");
        let or = final_resp
            .cards
            .iter()
            .find(|c| c.id == "balance:openrouter")
            .expect("or");
        assert_eq!(ds.balance.as_deref(), Some("¥99.00"));
        assert_eq!(or.balance.as_deref(), Some("$88.00"));
    }

    #[test]
    fn stale_merge_preserves_previously_valid_card_on_transient_error() {
        let now = Utc
            .with_ymd_and_hms(2026, 4, 15, 12, 0, 0)
            .single()
            .expect("ts");
        let kimi_provider = ProviderConfig {
            id: "kimi".to_string(),
            name: "Kimi Coding".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: "https://api.kimi.com/coding/v1".to_string(),
            models: Vec::new(),
            key_refs: vec!["kimi_key".to_string()],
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
        };
        let kimi = parse_kimi_coding_plan(
            &json!({
                "usage": { "limit": "100", "used": "33", "remaining": "67" }
            }),
            &kimi_provider,
            None,
            now,
        )
        .expect("kimi");

        let prev = vec![kimi];
        let transient_err = vec![plans::plan_error_card(
            &kimi_provider,
            None,
            "HTTP 503".to_string(),
            now,
        )];
        let merged = merge_with_stale_fallback(transient_err, &prev);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].stale);
        assert_eq!(merged[0].error.as_deref(), Some("HTTP 503"));
        assert_eq!(merged[0].windows.len(), 1);
    }

    #[tokio::test]
    async fn quota_cards_ignore_local_codex_auth_and_invalidate_on_provider_change() {
        let (tmp, state) = test_state_with_config(AppConfig::default());
        // Seed a local ~/.codex/auth.json in the fake home directory; quota cards must NOT scan it.
        let codex_dir = tmp.path().join("home").join(".codex");
        std::fs::create_dir_all(&codex_dir).expect("mkdir .codex");
        std::fs::write(
            codex_dir.join("auth.json"),
            r#"{"tokens":{"access_token":"eyJhbGciOiJub25lIn0.eyJlbWFpbCI6ImRldkBleGFtcGxlLmNvbSJ9."}}"#,
        )
        .expect("write codex auth");

        let cards = fetch_all_quota_cards(&state).await;
        assert!(
            cards.is_empty(),
            "unconfigured providers and local machine subscriptions must not appear: {cards:?}"
        );

        // Cache invalidates automatically when configured providers change.
        let cache = QuotaCardCache::new();
        state
            .mutate_config_async(|cfg| {
                cfg.upsert_provider(sample_api_provider("deepseek", "https://api.deepseek.com/v1"));
                Ok(())
            })
            .await
            .expect("add deepseek");
        let first = cache
            .get_or_refresh_with(&state, false, None, |_st, _target| {
                Box::pin(async move {
                    TargetedFetch::Full(vec![make_balance_card("deepseek", "¥10.00")])
                })
            })
            .await;
        assert!(!first.cached);
        assert_eq!(first.cards.len(), 1);

        // Disabling deepseek immediately invalidates cache and hides the card.
        state
            .mutate_config_async(|cfg| {
                cfg.find_provider_mut("deepseek").expect("ds").enabled = false;
                Ok(())
            })
            .await
            .expect("disable deepseek");
        let after_disable = cache
            .get_or_refresh_with(&state, false, None, |_st, _target| {
                Box::pin(async move { TargetedFetch::Full(Vec::new()) })
            })
            .await;
        assert!(!after_disable.cached);
        assert!(after_disable.cards.is_empty());

        assert_eq!(mask_email("a@domain.com"), "a***@domain.com");
        assert_eq!(mask_email("ab@domain.com"), "a***@domain.com");
        assert_eq!(mask_email("alex@example.com"), "al***@example.com");
        assert_eq!(mask_email("not-an-email"), "***");
    }

    #[tokio::test]
    async fn plan_router_sync_dedups_only_covered_key_window_and_keeps_retry_after_and_other_keys() {
        let now = Utc::now();
        let reset = now + chrono::Duration::hours(12);
        let mut tc = sample_api_provider("TokenCake", "https://api.test.tokenca.ke/v1");
        tc.key_refs = vec![
            "provider:TokenCake:k1".to_string(),
            "provider:TokenCake:k2".to_string(),
        ];
        tc.models = vec![pica_core::ModelInfo {
            id: "deepseek/deepseek-v4.1-flash".to_string(),
            display_name: "DeepSeek Flash".to_string(),
            context_window: 128_000,
            max_output_tokens: 8_192,
            input_price_per_m: 0.0,
            output_price_per_m: 0.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: true,
            upstream_id: None,
            user_modified: false,
        }];
        let mut cfg = AppConfig::default();
        cfg.upsert_provider(tc.clone());
        let (_tmp, state) = test_state_with_config(cfg);

        let plan_card = parse_tokencake_plan(
            &json!({
                "plan": { "name": "party-plan-max" },
                "unit": "credits",
                "windows": [{
                    "window": "7d",
                    "used": 1000,
                    "limit": 10000,
                    "remaining": 9000,
                    "reset_at": reset.to_rfc3339()
                }]
            }),
            &tc,
            Some("k1".to_string()),
            now,
        )
        .expect("tokencake plan card");

        plans::sync_plan_card_to_router(&state, &tc, "provider:TokenCake:k1", &plan_card, now).await;

        // 1. Router and SQLite received k1's 7d window.
        let router_snaps = state.router.snapshot_quotas();
        assert_eq!(router_snaps.len(), 1);
        assert_eq!(
            router_snaps[0].member_key,
            "TokenCake:deepseek/deepseek-v4.1-flash:provider:TokenCake:k1"
        );
        assert_eq!(router_snaps[0].window_name, "7d");
        assert_eq!(router_snaps[0].remaining_pct, 90.0);
        assert_eq!(state.db.list_quotas().expect("db quotas").len(), 1);

        // 2. Merging with only k1's covered 7d signal emits NO duplicate gateway card.
        let merged_clean = merge_with_live_gateway_cards(&state, vec![plan_card.clone()]).await;
        assert_eq!(merged_clean.len(), 1);
        assert_eq!(merged_clean[0].id, "plan:TokenCake");

        // 3. A 429 retry_after on k1 and a rate-limit window on k2 remain visible as gateway cards!
        state.router.ingest_quota(pica_core::QuotaSignal {
            member_key: "TokenCake:deepseek/deepseek-v4.1-flash:provider:TokenCake:k1".to_string(),
            window_name: "retry_after".to_string(),
            remaining_pct: 0.0,
            resets_at: Some(now + chrono::Duration::seconds(60)),
            remaining_usd: None,
            updated_at: now,
        });
        state.router.ingest_quota(pica_core::QuotaSignal {
            member_key: "TokenCake:deepseek/deepseek-v4.1-flash:provider:TokenCake:k2".to_string(),
            window_name: "requests".to_string(),
            remaining_pct: 25.0,
            resets_at: Some(now + chrono::Duration::seconds(60)),
            remaining_usd: None,
            updated_at: now,
        });

        let merged_alerts = merge_with_live_gateway_cards(&state, vec![plan_card]).await;
        let ids: Vec<&str> = merged_alerts.iter().map(|c| c.id.as_str()).collect();
        assert!(ids.contains(&"plan:TokenCake"), "ids={ids:?}");
        assert!(
            ids.contains(&"gateway:TokenCake:deepseek/deepseek-v4.1-flash:provider:TokenCake:k1"),
            "k1 retry_after must stay visible: ids={ids:?}"
        );
        assert!(
            ids.contains(&"gateway:TokenCake:deepseek/deepseek-v4.1-flash:provider:TokenCake:k2"),
            "k2 rate-limit window must stay visible: ids={ids:?}"
        );
        let k1_gw = merged_alerts
            .iter()
            .find(|c| c.id == "gateway:TokenCake:deepseek/deepseek-v4.1-flash:provider:TokenCake:k1")
            .expect("k1 gw");
        assert_eq!(k1_gw.windows.len(), 1);
        assert_eq!(k1_gw.windows[0].name, "retry_after");
    }

    #[test]
    fn infer_window_secs_with_reset_detects_calendar_month_boundaries_only() {
        let now_dec = Utc
            .with_ymd_and_hms(2026, 12, 30, 1, 30, 0)
            .single()
            .expect("ts");
        // 2026-12-31 23:59:59 +08:00 == 2026-12-31T15:59:59Z -> 31-day December cycle.
        let dec_end_cn = Utc
            .with_ymd_and_hms(2026, 12, 31, 15, 59, 59)
            .single()
            .expect("ts");
        assert_eq!(
            infer_window_secs_with_reset("Total credits", Some(dec_end_cn), now_dec),
            Some(31 * 86_400)
        );

        // UTC Apr 30 23:59:59Z -> 30-day April cycle.
        let now_apr = Utc
            .with_ymd_and_hms(2026, 4, 15, 12, 0, 0)
            .single()
            .expect("ts");
        let apr_end_utc = Utc
            .with_ymd_and_hms(2026, 4, 30, 23, 59, 59)
            .single()
            .expect("ts");
        assert_eq!(
            infer_window_secs_with_reset("Total credits", Some(apr_end_utc), now_apr),
            Some(30 * 86_400)
        );

        // Non-leap February -> 28-day cycle.
        let now_feb = Utc
            .with_ymd_and_hms(2027, 2, 10, 0, 0, 0)
            .single()
            .expect("ts");
        let feb_end_cn = Utc
            .with_ymd_and_hms(2027, 2, 28, 15, 59, 59)
            .single()
            .expect("ts");
        assert_eq!(
            infer_window_secs_with_reset("Total credits", Some(feb_end_cn), now_feb),
            Some(28 * 86_400)
        );

        // Multi-month / quarterly reset (>31d away) is NOT misclassified as monthly.
        let far_end = Utc
            .with_ymd_and_hms(2027, 3, 31, 15, 59, 59)
            .single()
            .expect("ts");
        assert_eq!(
            infer_window_secs_with_reset("Total credits", Some(far_end), now_dec),
            None
        );

        // Non-boundary mid-month timestamp returns None.
        let mid_month = Utc
            .with_ymd_and_hms(2026, 12, 30, 14, 0, 0)
            .single()
            .expect("ts");
        assert_eq!(
            infer_window_secs_with_reset("Total credits", Some(mid_month), now_dec),
            None
        );

        // Rate-limit windows never infer a monthly duration.
        assert_eq!(
            infer_window_secs_with_reset("requests", Some(dec_end_cn), now_dec),
            None
        );

        // Explicit window names always win.
        assert_eq!(
            infer_window_secs_with_reset("5h", Some(dec_end_cn), now_dec),
            Some(18_000)
        );
    }

    #[test]
    fn enrich_cards_with_api_value_uses_catalog_pricing_peer_rate_and_member_split() {
        let now = Utc
            .with_ymd_and_hms(2026, 12, 30, 1, 30, 0)
            .single()
            .expect("ts");
        let reset = Utc
            .with_ymd_and_hms(2026, 12, 31, 15, 59, 59)
            .single()
            .expect("ts");

        let mut cfg = AppConfig::default();
        let mut wb = sample_api_provider("workbuddy", "http://plugin.local");
        wb.name = "WorkBuddy".to_string();
        wb.kind = ProviderKind::Plugin {
            plugin_id: "pica-workbuddy".to_string(),
        };
        wb.key_refs.clear();
        // Model configured with zero prices (typical for free/subscription plugins).
        wb.models = vec![ModelInfo {
            id: "deepseek-v4.1-flash".to_string(),
            display_name: "DeepSeek V4.1 Flash".to_string(),
            context_window: 1_000_000,
            max_output_tokens: 384_000,
            input_price_per_m: 0.0,
            output_price_per_m: 0.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: true,
            upstream_id: None,
            user_modified: false,
        }];
        cfg.upsert_provider(wb);

        let mut wbai = sample_api_provider("workbuddy-ai", "http://plugin.local");
        wbai.name = "WorkBuddy AI".to_string();
        wbai.kind = ProviderKind::Plugin {
            plugin_id: "pica-workbuddy".to_string(),
        };
        wbai.key_refs.clear();
        cfg.upsert_provider(wbai);

        let (_tmp, state) = test_state_with_config(cfg.clone());

        // Seed 2 requests on workbuddy in this window with cost_usd=0.0 (catalog prices apply!).
        // deepseek-v4.1-flash catalog: in=$0.2975/M, out=$1.1902/M, cache_r=$0.0149/M
        // 1M in + 1M out => $1.4877 exact API value across 20% window usage => ~$7.4385 full window.
        state
            .db
            .record_request(&pica_core::UsageRecord {
                id: "req-wb-1".to_string(),
                ts: now - chrono::Duration::hours(5),
                client_key_id: None,
                provider_id: "workbuddy".to_string(),
                model_id: "deepseek-v4.1-flash".to_string(),
                group_id: None,
                protocol: "openai".to_string(),
                status_code: 200,
                input_tokens: 1_000_000,
                output_tokens: 1_000_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.0,
                latency_ms: 800,
                ttft_ms: Some(120),
                redacted_count: 0,
                streamed: true,
                error_kind: None,
                agent_id: None,
                source: None,
            })
            .expect("record wb req");

        let mut cards = vec![
            QuotaCard {
                id: "plugin:pica-workbuddy:workbuddy".to_string(),
                kind: "plugin".to_string(),
                source: "plugin".to_string(),
                provider_id: "workbuddy".to_string(),
                name: "WorkBuddy".to_string(),
                plan: Some("Free plan".to_string()),
                account: Some("2 个账号".to_string()),
                windows: vec![
                    QuotaWindowCard {
                        name: "Total credits".to_string(),
                        label: "总积分 · 2 账号池".to_string(),
                        used_pct: 20.0,
                        remaining_pct: 80.0,
                        resets_at: Some(reset),
                        window_secs: Some(31 * 86_400),
                        amount_used: Some(2000.0),
                        amount_limit: Some(10000.0),
                        unit: Some("credits".to_string()),
                        pool: None,
                        display: None,
                        aside: false,
                        api_value: None,
                    },
                    QuotaWindowCard {
                        name: "account:a1".to_string(),
                        label: "acct1 · 默认".to_string(),
                        used_pct: 25.0,
                        remaining_pct: 75.0,
                        resets_at: Some(reset),
                        window_secs: Some(31 * 86_400),
                        amount_used: Some(1500.0),
                        amount_limit: Some(6000.0),
                        unit: Some("credits".to_string()),
                        pool: Some(MULTI_ACCOUNT_POOL_LABEL.to_string()),
                        display: None,
                        aside: true,
                        api_value: None,
                    },
                    QuotaWindowCard {
                        name: "account:a2".to_string(),
                        label: "acct2".to_string(),
                        used_pct: 12.5,
                        remaining_pct: 87.5,
                        resets_at: Some(reset),
                        window_secs: Some(31 * 86_400),
                        amount_used: Some(500.0),
                        amount_limit: Some(4000.0),
                        unit: Some("credits".to_string()),
                        pool: Some(MULTI_ACCOUNT_POOL_LABEL.to_string()),
                        display: None,
                        aside: true,
                        api_value: None,
                    },
                ],
                balance: None,
                balance_parts: Vec::new(),
                subscription_until: None,
                updated_at: Some(now),
                error: None,
                stale: false,
            },
            QuotaCard {
                id: "plugin:pica-workbuddy:workbuddy-ai".to_string(),
                kind: "plugin".to_string(),
                source: "plugin".to_string(),
                provider_id: "workbuddy-ai".to_string(),
                name: "WorkBuddy AI".to_string(),
                plan: Some("Free plan".to_string()),
                account: Some("li***@gmail.com".to_string()),
                windows: vec![QuotaWindowCard {
                    name: "Total credits".to_string(),
                    label: "总积分".to_string(),
                    used_pct: 10.0,
                    remaining_pct: 90.0,
                    resets_at: Some(reset),
                    window_secs: Some(31 * 86_400),
                    amount_used: Some(100.0),
                    amount_limit: Some(1000.0),
                    unit: Some("credits".to_string()),
                    pool: None,
                    display: None,
                    aside: false,
                    api_value: None,
                }],
                balance: None,
                balance_parts: Vec::new(),
                subscription_until: None,
                updated_at: Some(now),
                error: None,
                stale: false,
            },
        ];

        enrich_cards_with_api_value(&state.db, &cfg, &mut cards, now);

        let wb_pool = cards[0].windows[0].api_value.as_ref().expect("wb pool value");
        assert_eq!(wb_pool.basis, "observed");
        assert_eq!(wb_pool.sample_requests, 1);
        assert_eq!(wb_pool.top_model.as_deref(), Some("deepseek-v4.1-flash"));
        assert!((wb_pool.observed_used_usd - 1.4877).abs() < 0.001);
        assert!((wb_pool.full_window_usd - 7.4385).abs() < 0.002);
        assert!((wb_pool.remaining_usd - 5.9508).abs() < 0.002);

        // Breakdown accounts sum exactly to pool full_window_usd (60% + 40% = 100%).
        let m1 = cards[0].windows[1].api_value.as_ref().expect("m1 value");
        let m2 = cards[0].windows[2].api_value.as_ref().expect("m2 value");
        assert!((m1.full_window_usd + m2.full_window_usd - wb_pool.full_window_usd).abs() < 0.002);

        // Sibling WorkBuddy AI (1000 credits = 10% of WorkBuddy's 10000 credits) calibrated via plugin_peer!
        let wbai_val = cards[1].windows[0]
            .api_value
            .as_ref()
            .expect("wbai peer value");
        assert_eq!(wbai_val.basis, "plugin_peer");
        assert_eq!(wbai_val.basis_provider.as_deref(), Some("WorkBuddy"));
        assert!((wbai_val.full_window_usd - 0.7439).abs() < 0.002);
        assert!((wbai_val.remaining_usd - 0.6695).abs() < 0.002);
    }

    #[test]
    fn enrich_cards_pass3_maps_multi_window_key_rows_to_matching_primary_window() {
        let now = Utc
            .with_ymd_and_hms(2026, 4, 15, 12, 0, 0)
            .single()
            .expect("ts");
        let reset_5h = now + chrono::Duration::hours(2);
        let reset_7d = now + chrono::Duration::days(3);
        let reset_30d = now + chrono::Duration::days(15);

        let mut cfg = AppConfig::default();
        let mut tc = sample_api_provider("TokenCake", "https://api.test.tokenca.ke/v1");
        tc.models = vec![ModelInfo {
            id: "test-model".to_string(),
            display_name: "Test Model".to_string(),
            context_window: 128_000,
            max_output_tokens: 8_192,
            input_price_per_m: 1.0,
            output_price_per_m: 0.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: false,
            supports_tools: false,
            reasoning_levels: Vec::new(),
            enabled: true,
            upstream_id: None,
            user_modified: false,
        }];
        cfg.upsert_provider(tc);
        let (_tmp, state) = test_state_with_config(cfg.clone());

        // 2M input tokens ($2) inside 5h window (now - 1h), and 8M input tokens ($8) earlier inside 7d (now - 2d).
        // So 5h observed = $2 at 20% used => full_window_usd = $10 over 1000 credits ($0.01/credit).
        // And 7d observed = $10 at 20% used => full_window_usd = $50 over 10000 credits ($0.005/credit).
        for (id, ts, input_tokens) in [
            ("r-5h", now - chrono::Duration::hours(1), 2_000_000u64),
            ("r-7d", now - chrono::Duration::days(2), 8_000_000u64),
        ] {
            state
                .db
                .record_request(&pica_core::UsageRecord {
                    id: id.to_string(),
                    ts,
                    client_key_id: None,
                    provider_id: "TokenCake".to_string(),
                    model_id: "test-model".to_string(),
                    group_id: None,
                    protocol: "openai".to_string(),
                    status_code: 200,
                    input_tokens,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    reasoning_tokens: 0,
                    cost_usd: 0.0,
                    latency_ms: 100,
                    ttft_ms: None,
                    redacted_count: 0,
                    streamed: false,
                    error_kind: None,
                    agent_id: None,
                    source: None,
                })
                .expect("seed");
        }

        let mut cards = vec![QuotaCard {
            id: "plan:TokenCake".to_string(),
            kind: "plan".to_string(),
            source: "plan-api".to_string(),
            provider_id: "TokenCake".to_string(),
            name: "TokenCake".to_string(),
            plan: Some("Max".to_string()),
            account: Some("2 把 Key".to_string()),
            windows: vec![
                QuotaWindowCard {
                    name: "5h".to_string(),
                    label: "5 小时窗口 · 2 Key 池".to_string(),
                    used_pct: 20.0,
                    remaining_pct: 80.0,
                    resets_at: Some(reset_5h),
                    window_secs: Some(18_000),
                    amount_used: Some(200.0),
                    amount_limit: Some(1000.0),
                    unit: Some("credits".to_string()),
                    pool: None,
                    display: None,
                    aside: false,
                    api_value: None,
                },
                QuotaWindowCard {
                    name: "7d".to_string(),
                    label: "7 天窗口 · 2 Key 池".to_string(),
                    used_pct: 20.0,
                    remaining_pct: 80.0,
                    resets_at: Some(reset_7d),
                    window_secs: Some(604_800),
                    amount_used: Some(2000.0),
                    amount_limit: Some(10_000.0),
                    unit: Some("credits".to_string()),
                    pool: None,
                    display: None,
                    aside: false,
                    api_value: None,
                },
                // 30d window has 0% used -> no Pass 1 calibration; key:0:30d must remain None!
                QuotaWindowCard {
                    name: "30d".to_string(),
                    label: "月度窗口 · 2 Key 池".to_string(),
                    used_pct: 0.0,
                    remaining_pct: 100.0,
                    resets_at: Some(reset_30d),
                    window_secs: Some(2_592_000),
                    amount_used: Some(0.0),
                    amount_limit: Some(50_000.0),
                    unit: Some("credits".to_string()),
                    pool: None,
                    display: None,
                    aside: false,
                    api_value: None,
                },
                QuotaWindowCard {
                    name: "key:0:5h".to_string(),
                    label: "K1 · 5 小时窗口".to_string(),
                    used_pct: 25.0,
                    remaining_pct: 75.0,
                    resets_at: Some(reset_5h),
                    window_secs: Some(18_000),
                    amount_used: Some(150.0),
                    amount_limit: Some(600.0),
                    unit: Some("credits".to_string()),
                    pool: Some(MULTI_KEY_POOL_LABEL.to_string()),
                    display: None,
                    aside: true,
                    api_value: None,
                },
                QuotaWindowCard {
                    name: "key:1:5h".to_string(),
                    label: "K2 · 5 小时窗口".to_string(),
                    used_pct: 12.5,
                    remaining_pct: 87.5,
                    resets_at: Some(reset_5h),
                    window_secs: Some(18_000),
                    amount_used: Some(50.0),
                    amount_limit: Some(400.0),
                    unit: Some("credits".to_string()),
                    pool: Some(MULTI_KEY_POOL_LABEL.to_string()),
                    display: None,
                    aside: true,
                    api_value: None,
                },
                QuotaWindowCard {
                    name: "key:0:7d".to_string(),
                    label: "K1 · 7 天窗口".to_string(),
                    used_pct: 10.0,
                    remaining_pct: 90.0,
                    resets_at: Some(reset_7d),
                    window_secs: Some(604_800),
                    amount_used: Some(700.0),
                    amount_limit: Some(7000.0),
                    unit: Some("credits".to_string()),
                    pool: Some(MULTI_KEY_POOL_LABEL.to_string()),
                    display: None,
                    aside: true,
                    api_value: None,
                },
                QuotaWindowCard {
                    name: "key:1:7d".to_string(),
                    label: "K2 · 7 天窗口".to_string(),
                    used_pct: 43.33,
                    remaining_pct: 56.67,
                    resets_at: Some(reset_7d),
                    window_secs: Some(604_800),
                    amount_used: Some(1300.0),
                    amount_limit: Some(3000.0),
                    unit: Some("credits".to_string()),
                    pool: Some(MULTI_KEY_POOL_LABEL.to_string()),
                    display: None,
                    aside: true,
                    api_value: None,
                },
                QuotaWindowCard {
                    name: "key:0:30d".to_string(),
                    label: "K1 · 月度窗口".to_string(),
                    used_pct: 0.0,
                    remaining_pct: 100.0,
                    resets_at: Some(reset_30d),
                    window_secs: Some(2_592_000),
                    amount_used: Some(0.0),
                    amount_limit: Some(25_000.0),
                    unit: Some("credits".to_string()),
                    pool: Some(MULTI_KEY_POOL_LABEL.to_string()),
                    display: None,
                    aside: true,
                    api_value: None,
                },
            ],
            balance: None,
            balance_parts: Vec::new(),
            subscription_until: None,
            updated_at: Some(now),
            error: None,
            stale: false,
        }];

        enrich_cards_with_api_value(&state.db, &cfg, &mut cards, now);

        let win = |name: &str| {
            cards[0]
                .windows
                .iter()
                .find(|w| w.name == name)
                .unwrap_or_else(|| panic!("missing window {name}"))
        };

        let p5 = win("5h").api_value.as_ref().expect("5h primary");
        let p7 = win("7d").api_value.as_ref().expect("7d primary");
        assert!((p5.full_window_usd - 10.0).abs() < 0.001);
        assert!((p7.full_window_usd - 50.0).abs() < 0.001);
        assert!(win("30d").api_value.is_none());

        // 5h per-key rows use $0.01/credit ($6 + $4 = $10).
        let k0_5h = win("key:0:5h").api_value.as_ref().expect("key:0:5h");
        let k1_5h = win("key:1:5h").api_value.as_ref().expect("key:1:5h");
        assert!((k0_5h.full_window_usd - 6.0).abs() < 0.001);
        assert!((k1_5h.full_window_usd - 4.0).abs() < 0.001);

        // 7d per-key rows use $0.005/credit ($35 + $15 = $50), NOT 5h's $0.01/credit!
        let k0_7d = win("key:0:7d").api_value.as_ref().expect("key:0:7d");
        let k1_7d = win("key:1:7d").api_value.as_ref().expect("key:1:7d");
        assert!((k0_7d.full_window_usd - 35.0).abs() < 0.001);
        assert!((k1_7d.full_window_usd - 15.0).abs() < 0.001);

        // Uncalibrated 30d breakdown row must NOT inherit 5h's rate.
        assert!(win("key:0:30d").api_value.is_none());
    }

    #[tokio::test]
    async fn plan_dedup_covers_partial_failure_second_key_only_and_stale_fallback_cards() {
        let now = Utc::now();
        let reset = now + chrono::Duration::hours(24);
        let mut tc = sample_api_provider("TokenCake", "https://api.test.tokenca.ke/v1");
        tc.key_refs = vec![
            "provider:TokenCake:k1".to_string(),
            "provider:TokenCake:k2".to_string(),
        ];
        tc.models = vec![ModelInfo {
            id: "deepseek/deepseek-v4.1-flash".to_string(),
            display_name: "DeepSeek Flash".to_string(),
            context_window: 128_000,
            max_output_tokens: 8_192,
            input_price_per_m: 0.0,
            output_price_per_m: 0.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: true,
            upstream_id: None,
            user_modified: false,
        }];
        let mut cfg = AppConfig::default();
        cfg.upsert_provider(tc.clone());
        let (_tmp, state) = test_state_with_config(cfg);

        // Suppose k1 failed plan fetch, only k2 succeeded and synced its 7d window to router.
        let mut partial_plan = parse_tokencake_plan(
            &json!({
                "plan": { "name": "party-plan-max" },
                "unit": "credits",
                "windows": [{
                    "window": "7d",
                    "used": 1000,
                    "limit": 10000,
                    "remaining": 9000,
                    "reset_at": reset.to_rfc3339()
                }]
            }),
            &tc,
            Some("k2".to_string()),
            now,
        )
        .expect("plan");
        partial_plan.error = Some("另有 1 把 Key 额度查询失败".to_string());

        plans::sync_plan_card_to_router(&state, &tc, "provider:TokenCake:k2", &partial_plan, now)
            .await;

        // Also add a live `requests` rate-limit window on k2 — must remain visible.
        state.router.ingest_quota(pica_core::QuotaSignal {
            member_key: "TokenCake:deepseek/deepseek-v4.1-flash:provider:TokenCake:k2".to_string(),
            window_name: "requests".to_string(),
            remaining_pct: 50.0,
            resets_at: Some(now + chrono::Duration::seconds(60)),
            remaining_usd: None,
            updated_at: now,
        });

        // 1. Partial-failure single-key-succeeded card deduplicates k2's 7d window, keeps requests.
        let merged_partial = merge_with_live_gateway_cards(&state, vec![partial_plan.clone()]).await;
        let k2_gw = merged_partial
            .iter()
            .find(|c| c.id == "gateway:TokenCake:deepseek/deepseek-v4.1-flash:provider:TokenCake:k2")
            .expect("k2 requests gateway card must remain visible");
        assert_eq!(k2_gw.windows.len(), 1);
        assert_eq!(k2_gw.windows[0].name, "requests");

        // 2. Stale-fallback plan card (error + stale=true + non-empty windows) also deduplicates 7d.
        let mut stale_plan = partial_plan;
        stale_plan.stale = true;
        stale_plan.error = Some("HTTP 503".to_string());
        let merged_stale = merge_with_live_gateway_cards(&state, vec![stale_plan]).await;
        let k2_gw_stale = merged_stale
            .iter()
            .find(|c| c.id == "gateway:TokenCake:deepseek/deepseek-v4.1-flash:provider:TokenCake:k2")
            .expect("k2 requests gateway card remains visible on stale plan");
        assert_eq!(k2_gw_stale.windows.len(), 1);
        assert_eq!(k2_gw_stale.windows[0].name, "requests");
    }

    #[test]
    fn window_usage_since_day1_31_day_month_and_short_custom_window_not_misclassified() {
        // 1. Day 1 of a 31-day month (Dec 1) with nominal 30d window_secs and Jan 1 reset:
        //    `since` must be Dec 1 00:00:00Z, NEVER Dec 2 (future)!
        let dec1_now = Utc
            .with_ymd_and_hms(2026, 12, 1, 10, 0, 0)
            .single()
            .expect("ts");
        let jan1_reset = Utc
            .with_ymd_and_hms(2027, 1, 1, 0, 0, 0)
            .single()
            .expect("ts");
        let dec1_start = Utc
            .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
            .single()
            .expect("ts");

        let monthly_win = QuotaWindowCard {
            name: "monthly".to_string(),
            label: "30 天窗口".to_string(),
            used_pct: 5.0,
            remaining_pct: 95.0,
            resets_at: Some(jan1_reset),
            window_secs: Some(30 * 86_400),
            amount_used: None,
            amount_limit: None,
            unit: None,
            pool: None,
            display: None,
            aside: false,
            api_value: None,
        };
        assert_eq!(window_usage_since(&monthly_win, dec1_now), Some(dec1_start));

        // On Day 15 of Dec, monthly window still starts at Dec 1 (does not clip Day 1).
        let dec15_now = Utc
            .with_ymd_and_hms(2026, 12, 15, 12, 0, 0)
            .single()
            .expect("ts");
        assert_eq!(window_usage_since(&monthly_win, dec15_now), Some(dec1_start));

        // Also works for a generic 30d window on Day 1 of a 31-day month.
        let mut d30_win = monthly_win.clone();
        d30_win.name = "30d".to_string();
        assert_eq!(window_usage_since(&d30_win, dec1_now), Some(dec1_start));

        // Non-calendar reset further away than window_secs falls back to `now - secs` (< now).
        let skewed_now = Utc
            .with_ymd_and_hms(2026, 4, 15, 12, 0, 0)
            .single()
            .expect("ts");
        let skewed_win = QuotaWindowCard {
            name: "5h".to_string(),
            label: "5 小时窗口".to_string(),
            used_pct: 10.0,
            remaining_pct: 90.0,
            resets_at: Some(skewed_now + chrono::Duration::hours(8)),
            window_secs: Some(18_000),
            amount_used: None,
            amount_limit: None,
            unit: None,
            pool: None,
            display: None,
            aside: false,
            api_value: None,
        };
        let skewed_since = window_usage_since(&skewed_win, skewed_now).expect("since");
        assert!(skewed_since < skewed_now, "since must never be in the future");
        assert_eq!(skewed_since, skewed_now - chrono::Duration::hours(5));

        // 2. Short custom non-credit window resetting at exact midnight on month-end (2h away)
        //    must NOT be misclassified as a 31-day monthly cycle.
        let dec31_late = Utc
            .with_ymd_and_hms(2026, 12, 31, 22, 0, 0)
            .single()
            .expect("ts");
        assert_eq!(
            infer_window_secs_with_reset("custom_burst", Some(jan1_reset), dec31_late),
            None
        );
        // Whereas a credits/monthly window resetting at the same midnight IS recognized.
        assert_eq!(
            infer_window_secs_with_reset("Total credits", Some(jan1_reset), dec31_late),
            Some(31 * 86_400)
        );
    }
}
