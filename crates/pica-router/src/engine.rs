use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use chrono::{DateTime, Utc};
use pica_types::{
    AppConfig, ProviderKeyEntry, QuotaSignal, RoutingGroup, RoutingStrategy, StickyMode,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::{Result, RouterError};
use crate::health::{
    HealthTracker, MemberHealthSnapshot, BASE_COOLDOWN_SECS, MAX_COOLDOWN_SECS,
    MAX_TRACKED_ENTRIES,
};
use crate::quota::{
    constraining_remaining_pct, constraining_window, pace_hold_trigger, pace_score, smart_score,
    soonest_reset, soonest_window_reset, PaceHoldDetail, QuotaTracker,
};
use crate::sticky::{StickyCache, StickySnapshotEntry, DEFAULT_AUTO_CACHE_TTL_SECS};
use crate::target::{format_member_key, ModelTarget, RouteCandidate, RoutePlan};

/// Default capacity of the in-memory routing decision ring buffer.
pub const DEFAULT_DECISION_HISTORY_CAP: usize = 100;

/// Maximum recursion depth allowed when expanding nested routing groups.
const MAX_GROUP_NESTING_DEPTH: usize = 8;

/// Maximum distinct expanded members allowed in a single routing group plan.
const MAX_EXPANDED_GROUP_MEMBERS: usize = 256;

/// Maximum group node visits allowed while expanding a routing group DAG.
const MAX_GROUP_EXPAND_VISITS: usize = 1024;

/// Non-sensitive summary of a single routing decision for observability and UI display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingDecisionRecord {
    pub ts: DateTime<Utc>,
    pub target: String,
    pub chosen_member: String,
    pub strategy: String,
    pub reason: String,
    pub sticky_hit: bool,
    pub attempts: usize,
}

#[derive(Debug, Clone)]
struct ExpandedMember {
    provider_id: String,
    model_id: String,
    key_ref: Option<String>,
    member_key: String,
    weight: u32,
    member_max_rpm: Option<u32>,
    key_max_rpm: Option<u32>,
    cooldown_secs: Option<u64>,
}

#[derive(Debug, Clone)]
struct EvaluatedMember {
    idx: usize,
    provider_id: String,
    model_id: String,
    key_ref: Option<String>,
    member_key: String,
    weight: u32,
    cooldown_secs: Option<u64>,
    rpm_limited: bool,
    rpm_detail: Option<(usize, u32)>,
    cooldown_until: Option<DateTime<Utc>>,
    requests: u64,
    tokens: u64,
    exhausted: bool,
    quota_reserve: bool,
    pace_held: bool,
    pace_hold_detail: Option<PaceHoldDetail>,
    quota_recovery: Option<DateTime<Utc>>,
    smart: Option<f64>,
    pace: Option<f64>,
    remaining_pct: Option<f64>,
    reset_at: Option<DateTime<Utc>>,
    constraining_window_name: Option<String>,
    smart_reset_window: Option<(String, DateTime<Utc>)>,
}

/// Thread-safe, lock-light routing and quota-window-aware scheduling engine.
#[derive(Debug)]
pub struct RouterEngine {
    quotas: RwLock<QuotaTracker>,
    health: RwLock<HealthTracker>,
    sticky: Mutex<StickyCache>,
    rr_cursors: Mutex<HashMap<String, usize>>,
    weighted_state: Mutex<HashMap<String, HashMap<String, i64>>>,
    multi_key_direct_scopes: Mutex<HashSet<String>>,
    decisions: Mutex<VecDeque<RoutingDecisionRecord>>,
    decision_cap: usize,
}

impl Default for RouterEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl RouterEngine {
    pub fn new() -> Self {
        Self::with_decision_capacity(DEFAULT_DECISION_HISTORY_CAP)
    }

    pub fn with_decision_capacity(decision_cap: usize) -> Self {
        Self {
            quotas: RwLock::new(QuotaTracker::new()),
            health: RwLock::new(HealthTracker::new()),
            sticky: Mutex::new(StickyCache::new()),
            rr_cursors: Mutex::new(HashMap::new()),
            weighted_state: Mutex::new(HashMap::new()),
            multi_key_direct_scopes: Mutex::new(HashSet::new()),
            decisions: Mutex::new(VecDeque::with_capacity(decision_cap.min(256))),
            decision_cap,
        }
    }

    /// Computes an ordered failover plan for `requested_model`.
    ///
    /// Healthy members are ordered by the group's [`RoutingStrategy`] (with optional sticky
    /// affinity overriding position 0 when the pinned member is healthy, below `max_rpm`, and
    /// outside quota reserve). RPM-limited, quota-reserve, and exhausted members are placed in a
    /// deprioritized tier; members in active cooldown are placed last ordered by earliest recovery.
    pub fn plan_route(
        &self,
        config: &AppConfig,
        requested_model: &str,
        session_fingerprint: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Vec<RouteCandidate>> {
        self.plan_route_detailed(config, requested_model, session_fingerprint, now)
            .map(|plan| plan.candidates)
    }

    /// Computes a detailed failover plan including group retry counts, failover HTTP statuses,
    /// and cooldown timing policies alongside the ordered candidates.
    pub fn plan_route_detailed(
        &self,
        config: &AppConfig,
        requested_model: &str,
        session_fingerprint: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<RoutePlan> {
        let target = ModelTarget::parse(requested_model, config)?;
        match target {
            ModelTarget::Direct {
                provider_id,
                model_id,
            } => self.plan_direct_internal(
                config,
                requested_model,
                &provider_id,
                &model_id,
                session_fingerprint,
                now,
            ),
            ModelTarget::Group { group_id } => {
                self.plan_group(config, requested_model, &group_id, session_fingerprint, now)
            }
        }
    }

    /// Computes a direct provider/model failover plan with optional cache-aware sticky affinity
    /// across multiple enabled provider keys.
    pub fn plan_direct_with_session(
        &self,
        config: &AppConfig,
        provider_id: &str,
        model_id: &str,
        session_fingerprint: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<RoutePlan> {
        let requested = format!("{provider_id}/{model_id}");
        self.plan_direct_internal(
            config,
            &requested,
            provider_id,
            model_id,
            session_fingerprint,
            now,
        )
    }

    fn plan_direct_internal(
        &self,
        config: &AppConfig,
        requested_model: &str,
        provider_id: &str,
        model_id: &str,
        session_fingerprint: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<RoutePlan> {
        let provider = config
            .find_provider(provider_id)
            .filter(|p| p.enabled)
            .ok_or_else(|| RouterError::ProviderNotFound(provider_id.to_string()))?;

        if provider
            .models
            .iter()
            .any(|m| m.id == model_id && !m.enabled)
        {
            return Err(RouterError::NoEligibleMembers(format!(
                "{provider_id}/{model_id}"
            )));
        }

        let effective = provider.effective_keys();
        let mut expanded: Vec<ExpandedMember> = Vec::new();
        if effective.is_empty() {
            expanded.push(ExpandedMember {
                provider_id: provider_id.to_string(),
                model_id: model_id.to_string(),
                key_ref: None,
                member_key: format_member_key(provider_id, model_id, None),
                weight: 1,
                member_max_rpm: None,
                key_max_rpm: None,
                cooldown_secs: None,
            });
        } else {
            for entry in effective.into_iter().filter(|k| k.enabled) {
                let key_ref = Some(entry.key_ref.clone());
                expanded.push(ExpandedMember {
                    provider_id: provider_id.to_string(),
                    model_id: model_id.to_string(),
                    member_key: format_member_key(provider_id, model_id, key_ref.as_deref()),
                    key_ref,
                    weight: entry.weight.max(1),
                    member_max_rpm: None,
                    key_max_rpm: entry.max_rpm,
                    cooldown_secs: entry.cooldown_secs,
                });
            }
            if expanded.is_empty() {
                return Err(RouterError::NoEligibleMembers(format!(
                    "{provider_id}/{model_id}"
                )));
            }
        }

        let multi_key = expanded.len() > 1;
        let strategy = provider.key_strategy;
        let evaluated = self.evaluate_candidates(expanded, 0.0, false, now);
        let schedule_key = format!("direct:{provider_id}:{model_id}");
        {
            let mut scopes = lock_mutex(&self.multi_key_direct_scopes, "multi_key_direct_scopes");
            if multi_key {
                if !scopes.contains(&schedule_key) && scopes.len() >= MAX_TRACKED_ENTRIES {
                    if let Some(evict) = scopes.iter().min().cloned() {
                        scopes.remove(&evict);
                    }
                }
                scopes.insert(schedule_key.clone());
            } else {
                scopes.remove(&schedule_key);
            }
        }

        let sticky_cfg = multi_key.then_some((
            schedule_key.as_str(),
            StickyMode::Auto,
            DEFAULT_AUTO_CACHE_TTL_SECS,
        ));
        let candidates = self.finalize_plan(
            config,
            requested_model,
            None,
            &schedule_key,
            strategy,
            0.0,
            evaluated,
            sticky_cfg,
            session_fingerprint,
            now,
        );

        Ok(RoutePlan::direct(candidates))
    }

    fn plan_group(
        &self,
        config: &AppConfig,
        requested_model: &str,
        group_id: &str,
        session_fingerprint: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<RoutePlan> {
        let group = config
            .find_group(group_id)
            .filter(|g| g.enabled)
            .ok_or_else(|| RouterError::GroupNotFound(group_id.to_string()))?;

        let mut visited: HashSet<String> = HashSet::new();
        visited.insert(group_id.to_string());
        let mut visits = 0usize;
        let mut expanded: Vec<ExpandedMember> = Vec::new();
        expand_group_members(
            config,
            group,
            1,
            None,
            0,
            &mut visits,
            &mut visited,
            &mut expanded,
        )?;

        if expanded.is_empty() {
            return Err(RouterError::NoEligibleMembers(group_id.to_string()));
        }

        let reserve_pct = group.clamped_quota_reserve_pct();
        let evaluated = self.evaluate_candidates(expanded, reserve_pct, group.pace_hold, now);
        let schedule_key = format!("group:{group_id}");
        let sticky_cfg = (group.sticky_mode != StickyMode::Off && group.sticky_ttl_secs > 0)
            .then_some((group_id, group.sticky_mode, group.sticky_ttl_secs));
        let candidates = self.finalize_plan(
            config,
            requested_model,
            Some(group_id),
            &schedule_key,
            group.strategy,
            reserve_pct,
            evaluated,
            sticky_cfg,
            session_fingerprint,
            now,
        );

        Ok(RoutePlan {
            candidates,
            group_id: Some(group_id.to_string()),
            max_retries: group.max_retries,
            failover_on_statuses: group.failover_on_statuses.clone(),
            cooldown_base_secs: group.cooldown_base_secs,
            cooldown_max_secs: group.cooldown_max_secs,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_plan(
        &self,
        config: &AppConfig,
        requested_model: &str,
        group_id: Option<&str>,
        schedule_key: &str,
        strategy: RoutingStrategy,
        reserve_pct: f64,
        evaluated: Vec<EvaluatedMember>,
        sticky_cfg: Option<(&str, StickyMode, u64)>,
        session_fingerprint: Option<&str>,
        now: DateTime<Utc>,
    ) -> Vec<RouteCandidate> {
        let mut primary = Vec::new();
        let mut deprioritized = Vec::new();
        let mut cooling = Vec::new();
        for ev in evaluated {
            if ev.cooldown_until.is_some() {
                cooling.push(ev);
            } else if ev.rpm_limited || ev.exhausted || ev.quota_reserve || ev.pace_held {
                deprioritized.push(ev);
            } else {
                primary.push(ev);
            }
        }

        let mut sticky_member: Option<String> = None;
        if let Some((sticky_scope, mode, ttl_secs)) = sticky_cfg {
            if let Some(fp) = session_fingerprint.filter(|s| !s.is_empty()) {
                let mut sticky = lock_mutex(&self.sticky, "sticky");
                if let Some(pinned) = sticky.get_for_mode(
                    sticky_scope,
                    fp,
                    mode,
                    ttl_secs,
                    |pid| config.find_provider(pid).map(|p| p.protocol),
                    now,
                ) {
                    if primary.iter().any(|ev| ev.member_key == pinned) {
                        sticky_member = Some(pinned);
                    } else {
                        sticky.remove(sticky_scope, fp);
                    }
                }
            }
        }

        self.order_by_strategy(strategy, &mut primary, schedule_key, sticky_member.is_some());
        order_deprioritized(&mut deprioritized, strategy);
        cooling.sort_by(|a, b| {
            a.cooldown_until
                .cmp(&b.cooldown_until)
                .then_with(|| a.idx.cmp(&b.idx))
        });

        let group_id_owned = group_id.map(str::to_string);
        let mut candidates = Vec::with_capacity(primary.len() + deprioritized.len() + cooling.len());
        for ev in primary {
            let reason = if group_id.is_none() && strategy == RoutingStrategy::Order {
                "direct".to_string()
            } else {
                format_strategy_reason(strategy, &ev, reserve_pct, now)
            };
            candidates.push(RouteCandidate {
                provider_id: ev.provider_id,
                model_id: ev.model_id,
                key_ref: ev.key_ref,
                member_key: ev.member_key,
                group_id: group_id_owned.clone(),
                reason,
                cooldown_secs: ev.cooldown_secs,
            });
        }

        for ev in deprioritized {
            let reason = format_deprioritized_reason(strategy, &ev, reserve_pct, now);
            candidates.push(RouteCandidate {
                provider_id: ev.provider_id,
                model_id: ev.model_id,
                key_ref: ev.key_ref,
                member_key: ev.member_key,
                group_id: group_id_owned.clone(),
                reason,
                cooldown_secs: ev.cooldown_secs,
            });
        }

        for ev in cooling {
            let until_str = ev
                .cooldown_until
                .map(|u| u.format("%H:%M:%S UTC").to_string())
                .unwrap_or_default();
            let reason = if group_id.is_none() {
                format!("direct (cooldown until {until_str})")
            } else {
                format!("cooldown fallback (until {until_str})")
            };
            candidates.push(RouteCandidate {
                provider_id: ev.provider_id,
                model_id: ev.model_id,
                key_ref: ev.key_ref,
                member_key: ev.member_key,
                group_id: group_id_owned.clone(),
                reason,
                cooldown_secs: ev.cooldown_secs,
            });
        }

        let mut sticky_hit = false;
        if let Some(pinned_key) = sticky_member {
            if let Some(pos) = candidates.iter().position(|c| c.member_key == pinned_key) {
                let mut pinned = candidates.remove(pos);
                pinned.reason = format!("sticky: 命中会话缓存粘性（{}）", strategy.as_str());
                candidates.insert(0, pinned);
                sticky_hit = true;
            }
        }

        if let Some(first) = candidates.first() {
            self.record_decision(RoutingDecisionRecord {
                ts: now,
                target: requested_model.trim().to_string(),
                chosen_member: first.member_key.clone(),
                strategy: strategy.as_str().to_string(),
                reason: first.reason.clone(),
                sticky_hit,
                attempts: candidates.len(),
            });
        }

        candidates
    }

    fn evaluate_candidates(
        &self,
        expanded: Vec<ExpandedMember>,
        reserve_pct: f64,
        pace_hold_enabled: bool,
        now: DateTime<Utc>,
    ) -> Vec<EvaluatedMember> {
        let mut evaluated = Vec::with_capacity(expanded.len());
        {
            let health = read_lock(&self.health, "health");
            for (idx, spec) in expanded.into_iter().enumerate() {
                let provider_key = spec
                    .key_ref
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|kr| format!("{}:{}", spec.provider_id, kr));
                let cooldown_until =
                    health.cooldown_until_for(&spec.member_key, provider_key.as_deref(), now);
                let (requests, tokens) = health.usage(&spec.member_key);

                let mut rpm_limited = false;
                let mut rpm_detail = None;
                if let Some(limit) = spec.member_max_rpm.filter(|&l| l > 0) {
                    let count = health.member_rpm(&spec.member_key, now);
                    if count >= limit as usize {
                        rpm_limited = true;
                        rpm_detail = Some((count, limit));
                    }
                }
                if let Some(limit) = spec.key_max_rpm.filter(|&l| l > 0) {
                    let count = match provider_key.as_deref() {
                        Some(pk) => health.provider_key_rpm(pk, now),
                        None => health.member_rpm(&spec.member_key, now),
                    };
                    if count >= limit as usize {
                        rpm_limited = true;
                        rpm_detail = Some((count, limit));
                    }
                }

                evaluated.push(EvaluatedMember {
                    idx,
                    provider_id: spec.provider_id,
                    model_id: spec.model_id,
                    key_ref: spec.key_ref,
                    member_key: spec.member_key,
                    weight: spec.weight,
                    cooldown_secs: spec.cooldown_secs,
                    rpm_limited,
                    rpm_detail,
                    cooldown_until,
                    requests,
                    tokens,
                    exhausted: false,
                    quota_reserve: false,
                    pace_held: false,
                    pace_hold_detail: None,
                    quota_recovery: None,
                    smart: None,
                    pace: None,
                    remaining_pct: None,
                    reset_at: None,
                    constraining_window_name: None,
                    smart_reset_window: None,
                });
            }
        }
        {
            let quotas = read_lock(&self.quotas, "quotas");
            for ev in &mut evaluated {
                let signals = quotas.active_signals_for(&ev.member_key, now);
                ev.exhausted = quotas.is_exhausted(&ev.member_key, now);
                ev.quota_recovery = quotas.earliest_recovery(&ev.member_key, now);
                ev.smart = smart_score(&signals, now);
                ev.pace = pace_score(&signals, now);
                if let Some(cw) = constraining_window(&signals, now) {
                    ev.remaining_pct = Some(cw.remaining_pct);
                    ev.quota_reserve = cw.remaining_pct <= reserve_pct;
                    ev.constraining_window_name = Some(cw.window_name);
                    ev.reset_at = cw.resets_at;
                } else {
                    ev.remaining_pct = constraining_remaining_pct(&signals, now);
                    ev.quota_reserve = false;
                }
                if pace_hold_enabled {
                    if let Some(detail) = pace_hold_trigger(&signals, now) {
                        ev.pace_held = true;
                        ev.pace_hold_detail = Some(detail);
                    }
                }
                if let Some((win, reset)) = soonest_window_reset(&signals, now) {
                    ev.smart_reset_window = Some((win, reset));
                } else if let Some(reset) = soonest_reset(&signals, now) {
                    ev.smart_reset_window = Some((
                        ev.constraining_window_name
                            .clone()
                            .unwrap_or_else(|| "quota".to_string()),
                        reset,
                    ));
                }
            }
        }
        evaluated
    }

    fn order_by_strategy(
        &self,
        strategy: RoutingStrategy,
        healthy: &mut [EvaluatedMember],
        schedule_key: &str,
        sticky_hit: bool,
    ) {
        if healthy.len() <= 1 {
            return;
        }

        match strategy {
            RoutingStrategy::Order => {
                healthy.sort_by_key(|ev| ev.idx);
            }
            RoutingStrategy::Rotate => {
                healthy.sort_by_key(|ev| ev.idx);
                if !sticky_hit {
                    let mut cursors = lock_mutex(&self.rr_cursors, "rr_cursors");
                    if !cursors.contains_key(schedule_key) {
                        evict_one_if_full(&mut cursors);
                    }
                    let cursor = cursors.entry(schedule_key.to_string()).or_insert(0);
                    let start = *cursor % healthy.len();
                    *cursor = cursor.wrapping_add(1);
                    healthy.rotate_left(start);
                }
            }
            RoutingStrategy::Weighted => {
                healthy.sort_by_key(|ev| ev.idx);
                if !sticky_hit {
                    smooth_weighted_round_robin(
                        &self.weighted_state,
                        schedule_key.to_string(),
                        healthy,
                    );
                }
            }
            RoutingStrategy::Usage => {
                healthy.sort_by(|a, b| {
                    a.tokens
                        .cmp(&b.tokens)
                        .then_with(|| a.requests.cmp(&b.requests))
                        .then_with(|| a.idx.cmp(&b.idx))
                });
            }
            RoutingStrategy::Smart => {
                healthy.sort_by(|a, b| compare_quota_members(a, b, a.smart, b.smart));
            }
            RoutingStrategy::Pace => {
                healthy.sort_by(|a, b| compare_quota_members(a, b, a.pace, b.pace));
            }
        }
    }

    /// Records a dispatch-time request attempt in the sliding-window RPM tracker before
    /// the upstream call completes, so `max_rpm` throttling applies immediately even while
    /// in-flight requests have not resolved yet.
    pub fn record_request(&self, candidate: &RouteCandidate, now: DateTime<Utc>) {
        let provider_key = candidate.provider_key_window_key();
        let mut health = write_lock(&self.health, "health");
        health.record_request(&candidate.member_key, provider_key.as_deref(), now);
    }

    /// Atomically checks both `member_max_rpm` and `key_max_rpm` limits under the health write
    /// lock and records the request timestamp only if both limits permit.
    ///
    /// Returns `false` (without recording) when throttled.
    pub fn try_acquire_rpm(
        &self,
        candidate: &RouteCandidate,
        member_max_rpm: Option<u32>,
        key_max_rpm: Option<u32>,
        now: DateTime<Utc>,
    ) -> bool {
        let provider_key = candidate.provider_key_window_key();
        let mut health = write_lock(&self.health, "health");
        health.try_acquire_rpm(
            &candidate.member_key,
            provider_key.as_deref(),
            member_max_rpm,
            key_max_rpm,
            now,
        )
    }

    /// Records a successful attempt: clears member/key transient failure backoff, clears any
    /// lingering `"retry_after"` quota signal, updates usage counters, and refreshes sticky
    /// affinity if applicable, enabled, and the member is outside quota reserve/exhaustion.
    pub fn record_success(
        &self,
        candidate: &RouteCandidate,
        group: Option<&RoutingGroup>,
        session_fingerprint: Option<&str>,
        tokens_used: u64,
        now: DateTime<Utc>,
    ) {
        let provider_key = candidate.provider_key_window_key();
        {
            let mut health = write_lock(&self.health, "health");
            health.record_success_with_provider_key(
                &candidate.member_key,
                provider_key.as_deref(),
                tokens_used,
                now,
            );
        }
        {
            write_lock(&self.quotas, "quotas").clear_retry_after(&candidate.member_key);
        }

        if let Some(fp) = session_fingerprint.filter(|s| !s.is_empty()) {
            if let Some(g) = group {
                if g.sticky_mode != StickyMode::Off && g.sticky_ttl_secs > 0 {
                    let reserve_pct = g.clamped_quota_reserve_pct();
                    let reserve_hit = {
                        let quotas = read_lock(&self.quotas, "quotas");
                        let signals = quotas.active_signals_for(&candidate.member_key, now);
                        quotas.is_exhausted(&candidate.member_key, now)
                            || constraining_remaining_pct(&signals, now)
                                .is_some_and(|rem| rem <= reserve_pct)
                    };
                    let mut sticky = lock_mutex(&self.sticky, "sticky");
                    if reserve_hit {
                        sticky.remove(&g.id, fp);
                    } else {
                        sticky.put_target(
                            &g.id,
                            fp,
                            &candidate.provider_id,
                            &candidate.model_id,
                            &candidate.member_key,
                            g.sticky_ttl_secs,
                            now,
                        );
                    }
                }
            } else {
                let scope_key = format!("direct:{}:{}", candidate.provider_id, candidate.model_id);
                let is_multi_key =
                    lock_mutex(&self.multi_key_direct_scopes, "multi_key_direct_scopes")
                        .contains(&scope_key);
                if is_multi_key {
                    let exhausted = {
                        let quotas = read_lock(&self.quotas, "quotas");
                        quotas.is_exhausted(&candidate.member_key, now)
                    };
                    let mut sticky = lock_mutex(&self.sticky, "sticky");
                    if exhausted {
                        sticky.remove(&scope_key, fp);
                    } else {
                        sticky.put_target(
                            &scope_key,
                            fp,
                            &candidate.provider_id,
                            &candidate.model_id,
                            &candidate.member_key,
                            DEFAULT_AUTO_CACHE_TTL_SECS,
                            now,
                        );
                    }
                }
            }
        }
    }

    /// Records observed prompt-cache / input token activity for `(scope_id, session_fp)` to drive
    /// cache-aware [`StickyMode::Auto`] retention using the current UTC time.
    pub fn record_cache_activity(
        &self,
        scope_id: &str,
        session_fp: &str,
        provider_id: &str,
        member_key: &str,
        cache_tokens: u64,
        input_tokens: u64,
    ) {
        self.record_cache_activity_at(
            scope_id,
            session_fp,
            provider_id,
            member_key,
            cache_tokens,
            input_tokens,
            Utc::now(),
        );
    }

    /// Deterministic timestamp variant of [`Self::record_cache_activity`].
    #[allow(clippy::too_many_arguments)]
    pub fn record_cache_activity_at(
        &self,
        scope_id: &str,
        session_fp: &str,
        provider_id: &str,
        member_key: &str,
        cache_tokens: u64,
        input_tokens: u64,
        now: DateTime<Utc>,
    ) {
        let mut sticky = lock_mutex(&self.sticky, "sticky");
        sticky.record_cache_activity(
            scope_id,
            session_fp,
            provider_id,
            member_key,
            cache_tokens,
            input_tokens,
            now,
        );
    }

    /// Enforces a per-client-key sliding-window RPM limit using the current UTC time.
    ///
    /// Returns `Err(retry_after_secs)` if the count in the last 60s is already `>= rpm_limit`,
    /// otherwise records the request timestamp and returns `Ok(())`.
    pub fn check_and_record_client_rpm(
        &self,
        client_key_id: &str,
        rpm_limit: u32,
    ) -> std::result::Result<(), u64> {
        self.check_and_record_client_rpm_at(client_key_id, rpm_limit, Utc::now())
    }

    /// Deterministic timestamp variant of [`Self::check_and_record_client_rpm`].
    pub fn check_and_record_client_rpm_at(
        &self,
        client_key_id: &str,
        rpm_limit: u32,
        now: DateTime<Utc>,
    ) -> std::result::Result<(), u64> {
        let mut health = write_lock(&self.health, "health");
        health.check_and_record_client_rpm(client_key_id, rpm_limit, now)
    }

    /// Returns remaining key-level cooldown seconds for `(provider_id, key_ref)` as of now,
    /// or `None` if the key is healthy.
    pub fn key_cooldown_remaining_secs(&self, provider_id: &str, key_ref: &str) -> Option<u64> {
        self.key_cooldown_remaining_secs_at(provider_id, key_ref, Utc::now())
    }

    /// Deterministic timestamp variant of [`Self::key_cooldown_remaining_secs`].
    pub fn key_cooldown_remaining_secs_at(
        &self,
        provider_id: &str,
        key_ref: &str,
        now: DateTime<Utc>,
    ) -> Option<u64> {
        read_lock(&self.health, "health").key_cooldown_remaining_secs(provider_id, key_ref, now)
    }

    /// Clears any lingering `"retry_after"` quota signal for `member_key`.
    pub fn clear_retry_after(&self, member_key: &str) {
        write_lock(&self.quotas, "quotas").clear_retry_after(member_key);
    }

    /// Prunes sticky bindings, round-robin/weighted cursors, cooldowns, and quota signals for
    /// deleted group IDs and providers across hot reloads.
    pub fn prune_stale_state(&self, config: &AppConfig) {
        self.prune_stale_state_at(config, Utc::now());
    }

    /// Deterministic timestamp variant of [`Self::prune_stale_state`].
    pub fn prune_stale_state_at(&self, config: &AppConfig, now: DateTime<Utc>) {
        let valid_groups: HashSet<&str> = config.groups.iter().map(|g| g.id.as_str()).collect();
        let valid_providers: HashSet<&str> =
            config.providers.iter().map(|p| p.id.as_str()).collect();

        let keep_schedule_key = |key: &str| -> bool {
            if let Some(gid) = key.strip_prefix("group:") {
                valid_groups.contains(gid)
            } else if let Some(rest) = key.strip_prefix("direct:") {
                rest.split_once(':')
                    .is_some_and(|(pid, _)| valid_providers.contains(pid))
            } else {
                false
            }
        };

        {
            let mut sticky = lock_mutex(&self.sticky, "sticky");
            sticky.retain_scopes(
                |scope_id| {
                    if valid_groups.contains(scope_id) {
                        true
                    } else if let Some(rest) = scope_id.strip_prefix("direct:") {
                        rest.split_once(':')
                            .is_some_and(|(pid, _)| valid_providers.contains(pid))
                    } else {
                        false
                    }
                },
                now,
            );
        }
        {
            let mut cursors = lock_mutex(&self.rr_cursors, "rr_cursors");
            cursors.retain(|k, _| keep_schedule_key(k));
        }
        {
            let mut weighted = lock_mutex(&self.weighted_state, "weighted_state");
            weighted.retain(|k, _| keep_schedule_key(k));
        }
        {
            let mut scopes = lock_mutex(&self.multi_key_direct_scopes, "multi_key_direct_scopes");
            scopes.retain(|k| keep_schedule_key(k));
        }
        {
            let mut health = write_lock(&self.health, "health");
            health.retain_providers(|pid| valid_providers.contains(pid), now);
        }
        {
            let mut quotas = write_lock(&self.quotas, "quotas");
            quotas.retain_providers(|pid| valid_providers.contains(pid));
        }
    }

    /// Records a failed attempt, updating exponential backoff cooldown on transient failures
    /// or when an explicit `retry_after_secs` value is provided.
    pub fn record_failure(
        &self,
        candidate: &RouteCandidate,
        status_code: Option<u16>,
        retry_after_secs: Option<u64>,
        now: DateTime<Utc>,
    ) {
        self.record_failure_with_policy(
            candidate,
            status_code,
            retry_after_secs,
            BASE_COOLDOWN_SECS,
            MAX_COOLDOWN_SECS,
            now,
        );
    }

    /// Records a failed attempt with group/key custom cooldown timing (`base_secs`, `max_secs`).
    pub fn record_failure_with_policy(
        &self,
        candidate: &RouteCandidate,
        status_code: Option<u16>,
        retry_after_secs: Option<u64>,
        base_secs: u64,
        max_secs: u64,
        now: DateTime<Utc>,
    ) {
        let provider_key = candidate.provider_key_window_key();
        let mut health = write_lock(&self.health, "health");
        health.record_failure_with_policy(
            &candidate.member_key,
            provider_key.as_deref(),
            status_code,
            retry_after_secs,
            base_secs,
            max_secs,
            now,
        );
    }

    pub fn ingest_quota(&self, signal: QuotaSignal) {
        write_lock(&self.quotas, "quotas").ingest(signal);
    }

    pub fn ingest_quotas(&self, signals: Vec<QuotaSignal>) {
        if signals.is_empty() {
            return;
        }
        let mut quotas = write_lock(&self.quotas, "quotas");
        for signal in signals {
            quotas.ingest(signal);
        }
    }

    pub fn snapshot_quotas(&self) -> Vec<QuotaSignal> {
        read_lock(&self.quotas, "quotas").snapshot()
    }

    pub fn snapshot_health(&self) -> Vec<MemberHealthSnapshot> {
        read_lock(&self.health, "health").snapshot()
    }

    pub fn export_sticky_snapshot(&self, now: DateTime<Utc>) -> Vec<StickySnapshotEntry> {
        lock_mutex(&self.sticky, "sticky").export_snapshot(now)
    }

    pub fn import_sticky_snapshot(&self, entries: Vec<StickySnapshotEntry>, now: DateTime<Utc>) {
        lock_mutex(&self.sticky, "sticky").import_snapshot(entries, now);
    }

    pub fn is_sticky_dirty(&self) -> bool {
        lock_mutex(&self.sticky, "sticky").is_dirty()
    }

    pub fn mark_sticky_clean(&self) {
        lock_mutex(&self.sticky, "sticky").clear_dirty();
    }

    pub fn mark_sticky_dirty(&self) {
        lock_mutex(&self.sticky, "sticky").mark_dirty();
    }

    /// Returns up to `limit` most recent routing decisions, newest first.
    pub fn recent_decisions(&self, limit: usize) -> Vec<RoutingDecisionRecord> {
        if limit == 0 {
            return Vec::new();
        }
        lock_mutex(&self.decisions, "decisions")
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }

    fn record_decision(&self, record: RoutingDecisionRecord) {
        if self.decision_cap == 0 {
            return;
        }
        let mut decisions = lock_mutex(&self.decisions, "decisions");
        decisions.push_back(record);
        while decisions.len() > self.decision_cap {
            decisions.pop_front();
        }
    }
}

fn min_opt(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn push_or_merge_member(
    out: &mut Vec<ExpandedMember>,
    member: ExpandedMember,
) -> Result<()> {
    if let Some(existing) = out.iter_mut().find(|m| m.member_key == member.member_key) {
        existing.weight = existing.weight.saturating_add(member.weight.max(1));
        existing.member_max_rpm = min_opt(existing.member_max_rpm, member.member_max_rpm);
        existing.key_max_rpm = min_opt(existing.key_max_rpm, member.key_max_rpm);
        existing.cooldown_secs = existing.cooldown_secs.or(member.cooldown_secs);
        return Ok(());
    }
    if out.len() >= MAX_EXPANDED_GROUP_MEMBERS {
        return Err(RouterError::InvalidTarget(format!(
            "routing group exceeds max expanded members ({MAX_EXPANDED_GROUP_MEMBERS})"
        )));
    }
    out.push(member);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn expand_group_members(
    config: &AppConfig,
    group: &RoutingGroup,
    weight_mult: u32,
    inherited_max_rpm: Option<u32>,
    depth: usize,
    visits: &mut usize,
    visited: &mut HashSet<String>,
    out: &mut Vec<ExpandedMember>,
) -> Result<()> {
    *visits = visits.saturating_add(1);
    if *visits > MAX_GROUP_EXPAND_VISITS {
        return Err(RouterError::InvalidTarget(format!(
            "routing group expansion exceeds visit budget ({MAX_GROUP_EXPAND_VISITS}): {}",
            group.id
        )));
    }
    for member in &group.members {
        if !member.enabled {
            continue;
        }
        if let Some(child_id) = member.nested_group_id() {
            if visited.contains(child_id) {
                return Err(RouterError::InvalidTarget(format!(
                    "cyclic routing group reference: {child_id}"
                )));
            }
            if depth >= MAX_GROUP_NESTING_DEPTH {
                return Err(RouterError::InvalidTarget(format!(
                    "routing group nesting exceeds max depth ({MAX_GROUP_NESTING_DEPTH}): {child_id}"
                )));
            }
            let Some(child) = config.find_group(child_id).filter(|g| g.enabled) else {
                continue;
            };
            visited.insert(child_id.to_string());
            let next_weight = weight_mult.max(1).saturating_mul(member.weight.max(1));
            let next_max_rpm = min_opt(inherited_max_rpm, member.max_rpm);
            let res = expand_group_members(
                config,
                child,
                next_weight,
                next_max_rpm,
                depth + 1,
                visits,
                visited,
                out,
            );
            visited.remove(child_id);
            res?;
            continue;
        }

        let Some(provider) = config.find_provider(&member.provider_id).filter(|p| p.enabled)
        else {
            continue;
        };
        if provider
            .models
            .iter()
            .any(|m| m.id == member.model_id && !m.enabled)
        {
            continue;
        }

        let base_weight = weight_mult.max(1).saturating_mul(member.weight.max(1));
        let member_max_rpm = min_opt(inherited_max_rpm, member.max_rpm);

        if let Some(explicit_kr) = member
            .key_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(entry) = provider.find_key_entry(explicit_kr) {
                if !entry.enabled {
                    continue;
                }
                let eff_weight = base_weight.saturating_mul(entry.weight.max(1));
                push_or_merge_member(
                    out,
                    ExpandedMember {
                        provider_id: provider.id.clone(),
                        model_id: member.model_id.clone(),
                        key_ref: Some(entry.key_ref.clone()),
                        member_key: format_member_key(
                            &provider.id,
                            &member.model_id,
                            Some(&entry.key_ref),
                        ),
                        weight: eff_weight,
                        member_max_rpm,
                        key_max_rpm: entry.max_rpm,
                        cooldown_secs: entry.cooldown_secs,
                    },
                )?;
            } else {
                push_or_merge_member(
                    out,
                    ExpandedMember {
                        provider_id: provider.id.clone(),
                        model_id: member.model_id.clone(),
                        key_ref: Some(explicit_kr.to_string()),
                        member_key: format_member_key(
                            &provider.id,
                            &member.model_id,
                            Some(explicit_kr),
                        ),
                        weight: base_weight,
                        member_max_rpm,
                        key_max_rpm: None,
                        cooldown_secs: None,
                    },
                )?;
            }
        } else {
            let effective = provider.effective_keys();
            if effective.is_empty() {
                push_or_merge_member(
                    out,
                    ExpandedMember {
                        provider_id: provider.id.clone(),
                        model_id: member.model_id.clone(),
                        key_ref: None,
                        member_key: format_member_key(&provider.id, &member.model_id, None),
                        weight: base_weight,
                        member_max_rpm,
                        key_max_rpm: None,
                        cooldown_secs: None,
                    },
                )?;
            } else {
                let enabled_keys: Vec<ProviderKeyEntry> = effective
                    .into_iter()
                    .filter(|k| k.enabled && !k.key_ref.is_empty())
                    .collect();
                for entry in enabled_keys {
                    let eff_weight = base_weight.saturating_mul(entry.weight.max(1));
                    push_or_merge_member(
                        out,
                        ExpandedMember {
                            provider_id: provider.id.clone(),
                            model_id: member.model_id.clone(),
                            key_ref: Some(entry.key_ref.clone()),
                            member_key: format_member_key(
                                &provider.id,
                                &member.model_id,
                                Some(&entry.key_ref),
                            ),
                            weight: eff_weight,
                            member_max_rpm,
                            key_max_rpm: entry.max_rpm,
                            cooldown_secs: entry.cooldown_secs,
                        },
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn order_deprioritized(deprioritized: &mut [EvaluatedMember], strategy: RoutingStrategy) {
    deprioritized.sort_by(|a, b| {
        a.exhausted
            .cmp(&b.exhausted)
            .then_with(|| a.rpm_limited.cmp(&b.rpm_limited))
            .then_with(|| a.quota_reserve.cmp(&b.quota_reserve))
            .then_with(|| match strategy {
                RoutingStrategy::Smart | RoutingStrategy::Pace => {
                    match (a.quota_recovery, b.quota_recovery) {
                        (Some(ra), Some(rb)) => ra.cmp(&rb),
                        (Some(_), None) => Ordering::Less,
                        (None, Some(_)) => Ordering::Greater,
                        (None, None) => Ordering::Equal,
                    }
                }
                _ => Ordering::Equal,
            })
            .then_with(|| a.idx.cmp(&b.idx))
    });
}

fn smooth_weighted_round_robin(
    state_lock: &Mutex<HashMap<String, HashMap<String, i64>>>,
    schedule_key: String,
    members: &mut [EvaluatedMember],
) {
    if members.is_empty() {
        return;
    }

    let mut state = lock_mutex(state_lock, "weighted_state");
    if !state.contains_key(&schedule_key) {
        evict_one_if_full(&mut state);
    }
    let entry = state.entry(schedule_key).or_default();
    let active_keys: HashSet<&str> = members.iter().map(|m| m.member_key.as_str()).collect();
    entry.retain(|k, _| active_keys.contains(k.as_str()));

    let mut total_weight: i64 = 0;
    let mut winner_idx = 0usize;
    let mut winner_weight: i64 = i64::MIN;
    let mut positions: Vec<(usize, i64)> = Vec::with_capacity(members.len());

    for (i, m) in members.iter().enumerate() {
        let w = i64::from(m.weight.max(1));
        total_weight = total_weight.saturating_add(w);
        let prev = entry.get(&m.member_key).copied().unwrap_or(0);
        let next = prev.saturating_add(w);
        positions.push((i, next));
        if next > winner_weight || (next == winner_weight && m.idx < members[winner_idx].idx) {
            winner_idx = i;
            winner_weight = next;
        }
    }

    // Subtract total weight from the chosen winner and persist all updated weights.
    for (i, m) in members.iter().enumerate() {
        let mut cw = positions[i].1;
        if i == winner_idx {
            cw = cw.saturating_sub(total_weight);
        }
        entry.insert(m.member_key.clone(), cw);
    }

    let winner = members[winner_idx].clone();
    let mut rest: Vec<EvaluatedMember> = Vec::with_capacity(members.len().saturating_sub(1));
    for (i, m) in members.iter().enumerate() {
        if i != winner_idx {
            rest.push(m.clone());
        }
    }
    rest.sort_by(|a, b| {
        let wa = entry.get(&a.member_key).copied().unwrap_or(0);
        let wb = entry.get(&b.member_key).copied().unwrap_or(0);
        wb.cmp(&wa).then_with(|| a.idx.cmp(&b.idx))
    });

    members[0] = winner;
    for (slot, item) in members[1..].iter_mut().zip(rest) {
        *slot = item;
    }
}

/// Orders members into tiers for `Smart` and `Pace`:
/// 0. Healthy quota-windowed members (sorted by score desc, remaining% desc, config index asc).
/// 1. Healthy unmonitored / plain API-key members (sorted by config index asc).
/// 2. Quota-exhausted members (sorted by earliest recovery asc, config index asc).
fn compare_quota_members(
    a: &EvaluatedMember,
    b: &EvaluatedMember,
    score_a: Option<f64>,
    score_b: Option<f64>,
) -> Ordering {
    let tier = |ev: &EvaluatedMember, score: Option<f64>| -> u8 {
        if ev.exhausted {
            2
        } else if score.is_some() {
            0
        } else {
            1
        }
    };

    let ta = tier(a, score_a);
    let tb = tier(b, score_b);
    if ta != tb {
        return ta.cmp(&tb);
    }

    match ta {
        0 => cmp_f64_desc(score_a, score_b)
            .then_with(|| cmp_f64_desc(a.remaining_pct, b.remaining_pct))
            .then_with(|| a.idx.cmp(&b.idx)),
        1 => a.idx.cmp(&b.idx),
        _ => match (a.quota_recovery, b.quota_recovery) {
            (Some(ra), Some(rb)) => ra.cmp(&rb).then_with(|| a.idx.cmp(&b.idx)),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => a.idx.cmp(&b.idx),
        },
    }
}

fn cmp_f64_desc(a: Option<f64>, b: Option<f64>) -> Ordering {
    let va = a.unwrap_or(0.0);
    let vb = b.unwrap_or(0.0);
    vb.total_cmp(&va)
}

fn format_strategy_reason(
    strategy: RoutingStrategy,
    ev: &EvaluatedMember,
    reserve_pct: f64,
    now: DateTime<Utc>,
) -> String {
    match strategy {
        RoutingStrategy::Order => "order".to_string(),
        RoutingStrategy::Rotate => "rotate".to_string(),
        RoutingStrategy::Weighted => format!("weighted: 权重 {} 轮选", ev.weight.max(1)),
        RoutingStrategy::Usage => format!("usage: {} tok, {} req", ev.tokens, ev.requests),
        RoutingStrategy::Smart => {
            if ev.exhausted {
                "smart: 配额已耗尽（兜底）".to_string()
            } else if let Some((win, reset)) = &ev.smart_reset_window {
                let mins = (*reset - now).num_minutes().max(0);
                let rem = ev.remaining_pct.unwrap_or(0.0);
                if ev.quota_reserve {
                    format!("smart: {win} 剩 {rem:.0}% <= 保留 {reserve_pct:.0}%，{mins}m 后重置")
                } else {
                    format!("smart: {win} 剩 {rem:.0}%，{mins}m 后重置")
                }
            } else if let Some(rem) = ev.remaining_pct {
                if ev.quota_reserve {
                    format!("smart: 剩 {rem:.0}% <= 保留 {reserve_pct:.0}%")
                } else {
                    format!("smart: 剩 {rem:.0}%")
                }
            } else {
                "smart: 无配额窗口".to_string()
            }
        }
        RoutingStrategy::Pace => {
            if ev.exhausted {
                "pace: 配额已耗尽（兜底）".to_string()
            } else if let Some(score) = ev.pace {
                let rem = ev.remaining_pct.unwrap_or(0.0);
                if ev.quota_reserve {
                    format!(
                        "pace: 保留区（每小时可消耗 {score:.1}%，剩 {rem:.0}% <= 保留 {reserve_pct:.0}%）"
                    )
                } else {
                    format!("pace: 每小时可消耗 {score:.1}%（剩 {rem:.0}%）")
                }
            } else {
                "pace: 无配额窗口".to_string()
            }
        }
    }
}

fn format_deprioritized_reason(
    strategy: RoutingStrategy,
    ev: &EvaluatedMember,
    reserve_pct: f64,
    now: DateTime<Utc>,
) -> String {
    if ev.rpm_limited {
        match ev.rpm_detail {
            Some((count, limit)) => format!("rpm limit reached ({count}/{limit} RPM)"),
            None => "rpm limit reached".to_string(),
        }
    } else if ev.exhausted {
        match strategy {
            RoutingStrategy::Smart => "smart: 配额已耗尽（兜底）".to_string(),
            RoutingStrategy::Pace => "pace: 配额已耗尽（兜底）".to_string(),
            other => format!("{}: quota exhausted fallback", other.as_str()),
        }
    } else if ev.quota_reserve {
        let win = ev.constraining_window_name.as_deref().unwrap_or("quota");
        let rem = ev.remaining_pct.unwrap_or(0.0);
        format!("quota reserve: {win} 剩 {rem:.0}% <= 保留 {reserve_pct:.0}%")
    } else if ev.pace_held {
        match &ev.pace_hold_detail {
            Some(detail) => format!(
                "pace hold: {} 已用 {:.0}% > 进度 {:.0}%",
                detail.window_name, detail.used_pct, detail.elapsed_pct
            ),
            None => "pace hold: 消耗快于窗口时间进度".to_string(),
        }
    } else {
        format_strategy_reason(strategy, ev, reserve_pct, now)
    }
}

fn evict_one_if_full<T>(map: &mut HashMap<String, T>) {
    if map.len() < MAX_TRACKED_ENTRIES {
        return;
    }
    if let Some(evict_key) = map.keys().min().cloned() {
        map.remove(&evict_key);
    }
}

fn read_lock<'a, T>(lock: &'a RwLock<T>, name: &'static str) -> RwLockReadGuard<'a, T> {
    lock.read().unwrap_or_else(|e: PoisonError<_>| {
        warn!(lock = name, "recovering poisoned rwlock read guard");
        e.into_inner()
    })
}

fn write_lock<'a, T>(lock: &'a RwLock<T>, name: &'static str) -> RwLockWriteGuard<'a, T> {
    lock.write().unwrap_or_else(|e: PoisonError<_>| {
        warn!(lock = name, "recovering poisoned rwlock write guard");
        e.into_inner()
    })
}

fn lock_mutex<'a, T>(lock: &'a Mutex<T>, name: &'static str) -> MutexGuard<'a, T> {
    lock.lock().unwrap_or_else(|e: PoisonError<_>| {
        warn!(lock = name, "recovering poisoned mutex guard");
        e.into_inner()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use pica_types::{ProxyMode, ProviderConfig, ProviderKind, WireProtocol};

    fn direct_engine_config(strategy: RoutingStrategy) -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.upsert_provider(ProviderConfig {
            id: "p".to_string(),
            name: "p".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: "https://p.example.test/v1".to_string(),
            models: Vec::new(),
            key_refs: Vec::new(),
            keys: vec![
                ProviderKeyEntry {
                    key_ref: "k1".to_string(),
                    ..ProviderKeyEntry::default()
                },
                ProviderKeyEntry {
                    key_ref: "k2".to_string(),
                    ..ProviderKeyEntry::default()
                },
            ],
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::Inherit,
            key_strategy: strategy,
            timeout_secs: None,
            icon_url: None,
            extra_headers: BTreeMap::new(),
            extra_query_params: BTreeMap::new(),
            skip_redaction: None,
        });
        cfg
    }

    #[test]
    fn engine_schedule_state_maps_stay_bounded_for_unique_direct_models() {
        let t0 = Utc::now();
        for strategy in [RoutingStrategy::Rotate, RoutingStrategy::Weighted] {
            let cfg = direct_engine_config(strategy);
            let engine = RouterEngine::new();
            for i in 0..5000 {
                let model = format!("p/model-{i}");
                let plan = engine
                    .plan_route(&cfg, &model, None, t0)
                    .expect("direct plan");
                assert_eq!(plan.len(), 2);
            }
            let cursors_len = engine.rr_cursors.lock().expect("rr cursors lock").len();
            let weighted_len = engine.weighted_state.lock().expect("weighted lock").len();
            assert!(
                cursors_len <= MAX_TRACKED_ENTRIES,
                "rr_cursors exceeded cap: {cursors_len}"
            );
            assert!(
                weighted_len <= MAX_TRACKED_ENTRIES,
                "weighted_state exceeded cap: {weighted_len}"
            );
        }
    }

    #[test]
    fn evict_one_if_full_is_deterministic_and_prune_stale_state_cleans_deleted_entities() {
        let mut map: HashMap<String, usize> = HashMap::new();
        for i in 0..MAX_TRACKED_ENTRIES {
            map.insert(format!("k_{i:05}"), i);
        }
        evict_one_if_full(&mut map);
        assert_eq!(map.len(), MAX_TRACKED_ENTRIES - 1);
        assert!(
            !map.contains_key("k_00000"),
            "smallest key should be deterministically evicted"
        );

        let t0 = Utc::now();
        let mut cfg = direct_engine_config(RoutingStrategy::Rotate);
        cfg.upsert_provider(ProviderConfig {
            id: "doomed".to_string(),
            name: "doomed".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: "https://doomed.example.test/v1".to_string(),
            models: Vec::new(),
            key_refs: vec!["kd".to_string()],
            keys: Vec::new(),
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::Inherit,
            key_strategy: RoutingStrategy::Weighted,
            timeout_secs: None,
            icon_url: None,
            extra_headers: BTreeMap::new(),
            extra_query_params: BTreeMap::new(),
            skip_redaction: None,
        });
        cfg.upsert_group(RoutingGroup {
            id: "keep_grp".to_string(),
            name: "keep_grp".to_string(),
            strategy: RoutingStrategy::Rotate,
            members: vec![pica_types::GroupMember {
                provider_id: "p".to_string(),
                model_id: "m".to_string(),
                key_ref: None,
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            }],
            ..RoutingGroup::default()
        });
        cfg.upsert_group(RoutingGroup {
            id: "old_grp".to_string(),
            name: "old_grp".to_string(),
            strategy: RoutingStrategy::Weighted,
            members: vec![pica_types::GroupMember {
                provider_id: "doomed".to_string(),
                model_id: "dm".to_string(),
                key_ref: Some("kd".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            }],
            ..RoutingGroup::default()
        });

        let engine = RouterEngine::new();
        let _ = engine.plan_route(&cfg, "keep_grp", Some("fp1"), t0).expect("keep");
        let old_plan = engine.plan_route(&cfg, "old_grp", Some("fp2"), t0).expect("old");
        let keep_grp = cfg.find_group("keep_grp").expect("keep_grp").clone();
        let old_grp = cfg.find_group("old_grp").expect("old_grp").clone();
        engine.record_success(
            &engine.plan_route(&cfg, "keep_grp", Some("fp1"), t0).expect("keep2")[0],
            Some(&keep_grp),
            Some("fp1"),
            10,
            t0,
        );
        engine.record_success(&old_plan[0], Some(&old_grp), Some("fp2"), 10, t0);
        engine.record_failure(&old_plan[0], Some(401), None, t0);
        engine.ingest_quota(QuotaSignal {
            member_key: old_plan[0].member_key.clone(),
            window_name: "5h".to_string(),
            remaining_pct: 50.0,
            resets_at: Some(t0 + chrono::Duration::hours(2)),
            remaining_usd: None,
            updated_at: t0,
        });
        assert!(engine.key_cooldown_remaining_secs_at("doomed", "kd", t0).is_some());

        // Remove old_grp and doomed provider, then prune stale state.
        cfg.groups.retain(|g| g.id != "old_grp");
        cfg.providers.retain(|p| p.id != "doomed");
        engine.prune_stale_state_at(&cfg, t0);

        assert!(engine.key_cooldown_remaining_secs_at("doomed", "kd", t0).is_none());
        assert!(engine.snapshot_quotas().is_empty());
        assert!(engine
            .snapshot_health()
            .iter()
            .all(|h| !h.member_key.starts_with("doomed:")));
        assert!(engine
            .rr_cursors
            .lock()
            .expect("rr")
            .contains_key("group:keep_grp"));
        assert!(!engine
            .weighted_state
            .lock()
            .expect("weighted")
            .contains_key("group:old_grp"));
        assert_eq!(engine.sticky.lock().expect("sticky").len(), 1);
    }
}
