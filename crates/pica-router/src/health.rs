use std::collections::{HashMap, VecDeque};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// Initial exponential backoff cooldown duration in seconds.
pub const BASE_COOLDOWN_SECS: u64 = 15;

/// Maximum exponential backoff cooldown duration in seconds.
pub const MAX_COOLDOWN_SECS: u64 = 300;

/// Sliding window duration for per-minute request throttling (`max_rpm`).
pub const RPM_WINDOW_SECS: u64 = 60;

/// Hard upper cap when honoring an explicit upstream `Retry-After` duration.
const MAX_RETRY_AFTER_SECS: u64 = 3600;

/// Maximum number of timestamps retained in any single sliding-window deque.
const MAX_RPM_WINDOW_ENTRIES: usize = 10_000;

/// Maximum number of distinct member keys / provider key windows tracked in memory.
pub const MAX_TRACKED_ENTRIES: usize = 4096;

/// Returns `true` for transient upstream failures that should trigger backoff cooldown
/// (timeouts / transport errors, HTTP 408, HTTP 429, and HTTP 5xx).
pub fn is_transient_failure(status_code: Option<u16>) -> bool {
    matches!(status_code, None | Some(408) | Some(429) | Some(500..=599))
}

/// Returns `true` for HTTP statuses that indicate a broken or rate-limited API key
/// (`401`, `403`, `429`) and should cool down the entire `provider_id:key_ref` across all models.
pub fn is_key_level_cooldown_status(status_code: Option<u16>) -> bool {
    matches!(status_code, Some(401 | 403 | 429))
}

fn should_member_cooldown(status_code: Option<u16>, retry_after_secs: Option<u64>) -> bool {
    is_transient_failure(status_code)
        || matches!(status_code, Some(401 | 403 | 404))
        || retry_after_secs.is_some()
}

fn remaining_secs_until(until: DateTime<Utc>, now: DateTime<Utc>) -> Option<u64> {
    let rem_ms = (until - now).num_milliseconds();
    if rem_ms <= 0 {
        None
    } else {
        Some((rem_ms.saturating_add(999) / 1000).max(1) as u64)
    }
}

fn provider_prefix(key: &str) -> &str {
    key.split(':').next().unwrap_or("")
}

/// Returns `true` when a candidate failure should trigger failover to the next candidate.
///
/// Transport errors (`None`) always fail over; HTTP status codes fail over iff they appear
/// in `failover_on_statuses`.
pub fn should_failover(status: Option<u16>, failover_on_statuses: &[u16]) -> bool {
    match status {
        None => true,
        Some(code) => failover_on_statuses.contains(&code),
    }
}

fn backoff_secs_with_policy(consecutive_failures: u32, base_secs: u64, max_secs: u64) -> u64 {
    let shift = consecutive_failures.saturating_sub(1).min(10);
    let factor = 1_u64.checked_shl(shift).unwrap_or(u64::MAX);
    let ceiling = max_secs.max(base_secs);
    base_secs.saturating_mul(factor).min(ceiling)
}

fn prune_rpm_window(deque: &mut VecDeque<DateTime<Utc>>, now: DateTime<Utc>) {
    let cutoff = now - Duration::seconds(RPM_WINDOW_SECS as i64);
    while deque.front().is_some_and(|&ts| ts <= cutoff) {
        deque.pop_front();
    }
    while deque.len() >= MAX_RPM_WINDOW_ENTRIES {
        deque.pop_front();
    }
}

fn push_rpm_timestamp(deque: &mut VecDeque<DateTime<Utc>>, now: DateTime<Utc>) {
    prune_rpm_window(deque, now);
    if deque.back().is_none_or(|&last| now >= last) {
        deque.push_back(now);
    } else {
        // Rare clock regression or out-of-order test timestamp: preserve sorted invariant
        // so `prune_rpm_window` stays amortized O(1) and `count_rpm_window` stays O(log N).
        let (front, back) = deque.as_slices();
        let p1 = front.partition_point(|&ts| ts <= now);
        let pos = if p1 < front.len() {
            p1
        } else {
            front.len() + back.partition_point(|&ts| ts <= now)
        };
        deque.insert(pos, now);
    }
}

fn count_rpm_window(deque: &VecDeque<DateTime<Utc>>, now: DateTime<Utc>) -> usize {
    let cutoff = now - Duration::seconds(RPM_WINDOW_SECS as i64);
    let (front, back) = deque.as_slices();
    let expired_front = front.partition_point(|&ts| ts <= cutoff);
    if expired_front < front.len() {
        (front.len() - expired_front) + back.len()
    } else {
        let expired_back = back.partition_point(|&ts| ts <= cutoff);
        back.len() - expired_back
    }
}

fn ensure_rpm_map_capacity(
    map: &mut HashMap<String, VecDeque<DateTime<Utc>>>,
    key: &str,
    now: DateTime<Utc>,
) {
    if map.contains_key(key) || map.len() < MAX_TRACKED_ENTRIES {
        return;
    }
    map.retain(|_, deque| count_rpm_window(deque, now) > 0);
    while map.len() >= MAX_TRACKED_ENTRIES {
        let Some(evict_key) = map
            .iter()
            .min_by(|(ka, da), (kb, db)| {
                da.back()
                    .copied()
                    .cmp(&db.back().copied())
                    .then_with(|| ka.cmp(kb))
            })
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&evict_key);
    }
}

fn member_last_activity(state: &MemberHealthState) -> Option<DateTime<Utc>> {
    match (state.last_success_at, state.last_failure_at) {
        (Some(success), Some(failure)) => Some(success.max(failure)),
        (success, failure) => success.or(failure),
    }
}

#[derive(Debug, Default)]
struct MemberHealthState {
    consecutive_failures: u32,
    total_requests: u64,
    total_failures: u64,
    total_tokens: u64,
    cooldown_until: Option<DateTime<Utc>>,
    last_status_code: Option<u16>,
    last_success_at: Option<DateTime<Utc>>,
    last_failure_at: Option<DateTime<Utc>>,
    recent_requests: VecDeque<DateTime<Utc>>,
}

#[derive(Debug, Default)]
struct KeyHealthState {
    consecutive_failures: u32,
    total_failures: u64,
    cooldown_until: Option<DateTime<Utc>>,
    last_status_code: Option<u16>,
    last_failure_at: Option<DateTime<Utc>>,
}

/// Serializable snapshot of a member's health and usage counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberHealthSnapshot {
    pub member_key: String,
    pub consecutive_failures: u32,
    pub total_requests: u64,
    pub total_failures: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_at: Option<DateTime<Utc>>,
}

/// Tracks transient failure streaks, cooldown windows (member-level and key-level),
/// usage counters, and sliding-window per-minute request timestamps per `member_key`,
/// `provider_id:key_ref`, and `client_key_id`.
#[derive(Debug, Default)]
pub struct HealthTracker {
    members: HashMap<String, MemberHealthState>,
    key_cooldowns: HashMap<String, KeyHealthState>,
    provider_key_requests: HashMap<String, VecDeque<DateTime<Utc>>>,
    client_key_requests: HashMap<String, VecDeque<DateTime<Utc>>>,
}

impl HealthTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a single request attempt timestamp in both the `member_key` window and
    /// (optionally) the `provider_id:key_ref` window for `max_rpm` throttling.
    pub fn record_request(
        &mut self,
        member_key: &str,
        provider_key: Option<&str>,
        now: DateTime<Utc>,
    ) {
        self.ensure_member_capacity(member_key, now);
        let state = self.members.entry(member_key.to_string()).or_default();
        push_rpm_timestamp(&mut state.recent_requests, now);

        if let Some(pk) = provider_key.filter(|s| !s.is_empty()) {
            ensure_rpm_map_capacity(&mut self.provider_key_requests, pk, now);
            let deque = self
                .provider_key_requests
                .entry(pk.to_string())
                .or_default();
            push_rpm_timestamp(deque, now);
        }
    }

    /// Atomically checks both `member_max_rpm` and `key_max_rpm` against the 60-second
    /// sliding window and records `now` only if both limits permit.
    ///
    /// Returns `false` (without recording) if either limit is already reached.
    pub fn try_acquire_rpm(
        &mut self,
        member_key: &str,
        provider_key: Option<&str>,
        member_max_rpm: Option<u32>,
        key_max_rpm: Option<u32>,
        now: DateTime<Utc>,
    ) -> bool {
        if let Some(limit) = member_max_rpm.filter(|&l| l > 0) {
            if self.member_rpm(member_key, now) >= limit as usize {
                return false;
            }
        }
        if let Some(limit) = key_max_rpm.filter(|&l| l > 0) {
            let count = match provider_key.filter(|s| !s.is_empty()) {
                Some(pk) => self.provider_key_rpm(pk, now),
                None => self.member_rpm(member_key, now),
            };
            if count >= limit as usize {
                return false;
            }
        }
        self.record_request(member_key, provider_key, now);
        true
    }

    /// Enforces a sliding-window per-minute request cap for a downstream client key.
    ///
    /// Returns `Err(retry_after_secs)` if the count in the last 60 seconds is already `>= rpm_limit`,
    /// otherwise records `now` and returns `Ok(())`. `rpm_limit == 0` is treated as unlimited.
    pub fn check_and_record_client_rpm(
        &mut self,
        client_key_id: &str,
        rpm_limit: u32,
        now: DateTime<Utc>,
    ) -> std::result::Result<(), u64> {
        if rpm_limit == 0 || client_key_id.is_empty() {
            return Ok(());
        }

        if let Some(deque) = self.client_key_requests.get_mut(client_key_id) {
            prune_rpm_window(deque, now);
            if deque.len() >= rpm_limit as usize {
                let retry_after = deque
                    .front()
                    .and_then(|&oldest| {
                        oldest
                            .checked_add_signed(Duration::seconds(RPM_WINDOW_SECS as i64))
                            .and_then(|expires| remaining_secs_until(expires, now))
                    })
                    .unwrap_or(1);
                return Err(retry_after);
            }
            push_rpm_timestamp(deque, now);
            return Ok(());
        }

        ensure_rpm_map_capacity(&mut self.client_key_requests, client_key_id, now);
        let deque = self
            .client_key_requests
            .entry(client_key_id.to_string())
            .or_default();
        deque.push_back(now);
        Ok(())
    }

    fn ensure_member_capacity(&mut self, member_key: &str, now: DateTime<Utc>) {
        if self.members.contains_key(member_key) || self.members.len() < MAX_TRACKED_ENTRIES {
            return;
        }
        // Prune idle members (no active cooldown and zero requests in the last 60 seconds).
        self.members.retain(|_, state| {
            state.cooldown_until.is_some_and(|until| until > now)
                || count_rpm_window(&state.recent_requests, now) > 0
        });
        while self.members.len() >= MAX_TRACKED_ENTRIES {
            let Some(evict_key) = self
                .members
                .iter()
                .min_by(|(ka, a), (kb, b)| {
                    member_last_activity(a)
                        .cmp(&member_last_activity(b))
                        .then_with(|| ka.cmp(kb))
                })
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.members.remove(&evict_key);
        }
    }

    fn ensure_key_cooldown_capacity(&mut self, provider_key: &str, now: DateTime<Utc>) {
        if self.key_cooldowns.contains_key(provider_key)
            || self.key_cooldowns.len() < MAX_TRACKED_ENTRIES
        {
            return;
        }
        self.key_cooldowns
            .retain(|_, state| state.cooldown_until.is_some_and(|until| until > now));
        while self.key_cooldowns.len() >= MAX_TRACKED_ENTRIES {
            let Some(evict_key) = self
                .key_cooldowns
                .iter()
                .min_by(|(ka, a), (kb, b)| {
                    a.last_failure_at
                        .cmp(&b.last_failure_at)
                        .then_with(|| ka.cmp(kb))
                })
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.key_cooldowns.remove(&evict_key);
        }
    }

    /// Returns the number of requests recorded for `member_key` within the last 60 seconds.
    pub fn member_rpm(&self, member_key: &str, now: DateTime<Utc>) -> usize {
        self.members
            .get(member_key)
            .map(|s| count_rpm_window(&s.recent_requests, now))
            .unwrap_or(0)
    }

    /// Returns the number of requests recorded for `provider_id:key_ref` within the last 60 seconds.
    pub fn provider_key_rpm(&self, provider_key: &str, now: DateTime<Utc>) -> usize {
        self.provider_key_requests
            .get(provider_key)
            .map(|d| count_rpm_window(d, now))
            .unwrap_or(0)
    }

    /// Records a successful request, clearing any failure streak and active cooldown immediately.
    pub fn record_success(&mut self, member_key: &str, tokens_used: u64, now: DateTime<Utc>) {
        self.record_success_with_provider_key(member_key, None, tokens_used, now);
    }

    /// Records a successful request along with its optional `provider_id:key_ref` window key,
    /// clearing both member-level and key-level cooldowns immediately.
    pub fn record_success_with_provider_key(
        &mut self,
        member_key: &str,
        provider_key: Option<&str>,
        tokens_used: u64,
        now: DateTime<Utc>,
    ) {
        self.ensure_member_capacity(member_key, now);
        let state = self.members.entry(member_key.to_string()).or_default();
        state.consecutive_failures = 0;
        state.cooldown_until = None;
        state.total_requests = state.total_requests.saturating_add(1);
        state.total_tokens = state.total_tokens.saturating_add(tokens_used);
        state.last_success_at = Some(now);

        if let Some(pk) = provider_key.filter(|s| !s.is_empty()) {
            if let Some(key_state) = self.key_cooldowns.get_mut(pk) {
                key_state.consecutive_failures = 0;
                key_state.cooldown_until = None;
            }
        }
    }

    /// Records a request failure. Transient failures, auth/rate-limit failures (`401`/`403`/`429`),
    /// model-not-found (`404`), or explicit `retry_after_secs` advance exponential backoff cooldown
    /// (`15s -> 30s -> 60s -> 120s -> max 300s`).
    pub fn record_failure(
        &mut self,
        member_key: &str,
        status_code: Option<u16>,
        retry_after_secs: Option<u64>,
        now: DateTime<Utc>,
    ) {
        self.record_failure_with_policy(
            member_key,
            None,
            status_code,
            retry_after_secs,
            BASE_COOLDOWN_SECS,
            MAX_COOLDOWN_SECS,
            now,
        );
    }

    /// Records a request failure using custom exponential backoff bounds (`base_secs`, `max_secs`).
    ///
    /// - `401`, `403`, and `429` trigger BOTH key-level (`provider_id:key_ref`) and member-level
    ///   cooldowns, even without `retry_after_secs`.
    /// - `404`, `408`, `5xx`, transport errors (`None`), or explicit `retry_after_secs` cool down
    ///   only the specific `member_key`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_failure_with_policy(
        &mut self,
        member_key: &str,
        provider_key: Option<&str>,
        status_code: Option<u16>,
        retry_after_secs: Option<u64>,
        base_secs: u64,
        max_secs: u64,
        now: DateTime<Utc>,
    ) {
        self.ensure_member_capacity(member_key, now);
        let state = self.members.entry(member_key.to_string()).or_default();
        state.total_failures = state.total_failures.saturating_add(1);
        state.last_status_code = status_code;
        state.last_failure_at = Some(now);

        let effective_retry_after = retry_after_secs.filter(|&ra| ra > 0);

        if should_member_cooldown(status_code, effective_retry_after) {
            state.consecutive_failures = state.consecutive_failures.saturating_add(1);
            let secs = match effective_retry_after {
                Some(ra) => ra.min(MAX_RETRY_AFTER_SECS),
                None => backoff_secs_with_policy(state.consecutive_failures, base_secs, max_secs),
            };
            state.cooldown_until = now.checked_add_signed(Duration::seconds(secs as i64));
        }

        if is_key_level_cooldown_status(status_code) {
            if let Some(pk) = provider_key.filter(|s| !s.is_empty()) {
                self.ensure_key_cooldown_capacity(pk, now);
                let key_state = self.key_cooldowns.entry(pk.to_string()).or_default();
                key_state.total_failures = key_state.total_failures.saturating_add(1);
                key_state.last_status_code = status_code;
                key_state.last_failure_at = Some(now);
                key_state.consecutive_failures = key_state.consecutive_failures.saturating_add(1);
                let secs = match effective_retry_after {
                    Some(ra) => ra.min(MAX_RETRY_AFTER_SECS),
                    None => backoff_secs_with_policy(
                        key_state.consecutive_failures,
                        base_secs,
                        max_secs,
                    ),
                };
                key_state.cooldown_until =
                    now.checked_add_signed(Duration::seconds(secs as i64));
            }
        }
    }

    /// Returns the active cooldown deadline if `member_key` is currently cooling down.
    pub fn cooldown_until(&self, member_key: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.members
            .get(member_key)
            .and_then(|s| s.cooldown_until)
            .filter(|&until| until > now)
    }

    /// Returns the latest active cooldown deadline across both `member_key` and `provider_key`
    /// (`provider_id:key_ref`).
    pub fn cooldown_until_for(
        &self,
        member_key: &str,
        provider_key: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let member_until = self.cooldown_until(member_key, now);
        let key_until = provider_key
            .filter(|s| !s.is_empty())
            .and_then(|pk| self.key_cooldowns.get(pk))
            .and_then(|s| s.cooldown_until)
            .filter(|&until| until > now);
        match (member_until, key_until) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// Returns `true` if `member_key` is currently in active cooldown.
    pub fn is_cooling_down(&self, member_key: &str, now: DateTime<Utc>) -> bool {
        self.cooldown_until(member_key, now).is_some()
    }

    /// Returns `true` if either `member_key` or `provider_key` (`provider_id:key_ref`) is in
    /// active cooldown.
    pub fn is_cooling_down_for(
        &self,
        member_key: &str,
        provider_key: Option<&str>,
        now: DateTime<Utc>,
    ) -> bool {
        self.cooldown_until_for(member_key, provider_key, now)
            .is_some()
    }

    /// Returns the max remaining cooldown seconds across `member_key` and `provider_key`
    /// (`provider_id:key_ref`), or `None` if neither is cooling down.
    pub fn cooldown_remaining_secs(
        &self,
        member_key: &str,
        provider_key: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<u64> {
        self.cooldown_until_for(member_key, provider_key, now)
            .and_then(|until| remaining_secs_until(until, now))
    }

    /// Returns the active key-level cooldown deadline for `(provider_id, key_ref)`.
    pub fn key_cooldown_until(
        &self,
        provider_id: &str,
        key_ref: &str,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        if provider_id.is_empty() || key_ref.is_empty() {
            return None;
        }
        let pk = format!("{provider_id}:{key_ref}");
        self.key_cooldowns
            .get(&pk)
            .and_then(|s| s.cooldown_until)
            .filter(|&until| until > now)
    }

    /// Returns remaining key-level cooldown seconds for `(provider_id, key_ref)` if active.
    pub fn key_cooldown_remaining_secs(
        &self,
        provider_id: &str,
        key_ref: &str,
        now: DateTime<Utc>,
    ) -> Option<u64> {
        self.key_cooldown_until(provider_id, key_ref, now)
            .and_then(|until| remaining_secs_until(until, now))
    }

    /// Removes tracked member, key-cooldown, and provider-key RPM state for deleted providers,
    /// and prunes idle client-key RPM windows.
    pub fn retain_providers(&mut self, keep_provider: impl Fn(&str) -> bool, now: DateTime<Utc>) {
        self.members
            .retain(|member_key, _| keep_provider(provider_prefix(member_key)));
        self.key_cooldowns
            .retain(|pk, _| keep_provider(provider_prefix(pk)));
        self.provider_key_requests
            .retain(|pk, _| keep_provider(provider_prefix(pk)));
        self.client_key_requests
            .retain(|_, deque| count_rpm_window(deque, now) > 0);
    }

    /// Returns `(total_requests, total_tokens)` recorded for `member_key`.
    pub fn usage(&self, member_key: &str) -> (u64, u64) {
        self.members
            .get(member_key)
            .map(|s| (s.total_requests, s.total_tokens))
            .unwrap_or((0, 0))
    }

    /// Returns a deterministically sorted snapshot of all tracked members.
    pub fn snapshot(&self) -> Vec<MemberHealthSnapshot> {
        let mut out: Vec<MemberHealthSnapshot> = self
            .members
            .iter()
            .map(|(member_key, state)| MemberHealthSnapshot {
                member_key: member_key.clone(),
                consecutive_failures: state.consecutive_failures,
                total_requests: state.total_requests,
                total_failures: state.total_failures,
                total_tokens: state.total_tokens,
                cooldown_until: state.cooldown_until,
                last_status_code: state.last_status_code,
                last_success_at: state.last_success_at,
                last_failure_at: state.last_failure_at,
            })
            .collect();
        out.sort_by(|a, b| a.member_key.cmp(&b.member_key));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_window_handles_out_of_order_timestamps_and_cap() {
        let mut tracker = HealthTracker::new();
        let base = Utc::now();
        // Insert out-of-order timestamps within a 60s window.
        tracker.record_request("m:1", Some("p:k"), base + Duration::seconds(20));
        tracker.record_request("m:1", Some("p:k"), base + Duration::seconds(5));
        tracker.record_request("m:1", Some("p:k"), base + Duration::seconds(15));
        tracker.record_request("m:1", Some("p:k"), base + Duration::seconds(10));

        assert_eq!(tracker.member_rpm("m:1", base + Duration::seconds(20)), 4);
        assert_eq!(
            tracker.member_rpm("m:1", base + Duration::seconds(65)),
            3,
            "t+5 must expire at t+65 while t+10/15/20 remain"
        );
        assert_eq!(
            tracker.member_rpm("m:1", base + Duration::seconds(75)),
            1,
            "only t+20 must remain at t+75"
        );
        assert_eq!(
            tracker.provider_key_rpm("p:k", base + Duration::seconds(75)),
            1
        );

        // Force the VecDeque ring buffer to wrap across both slices by pushing a first wave,
        // expiring all of them, and pushing a second wave that wraps past the buffer end.
        for i in 0..10i64 {
            tracker.record_request("m:wrap", None, base + Duration::seconds(i));
        }
        for i in 0..11i64 {
            tracker.record_request("m:wrap", None, base + Duration::seconds(100 + i * 2));
        }
        {
            let deque = &tracker.members.get("m:wrap").expect("m:wrap").recent_requests;
            assert!(
                !deque.as_slices().1.is_empty(),
                "expected wrapped VecDeque with non-empty back slice"
            );
        }

        // Insert out-of-order timestamps into BOTH the front and back ring-buffer slices.
        tracker.record_request("m:wrap", None, base + Duration::seconds(103));
        tracker.record_request("m:wrap", None, base + Duration::seconds(115));
        {
            let deque = &tracker.members.get("m:wrap").expect("m:wrap").recent_requests;
            assert!(
                !deque.as_slices().1.is_empty(),
                "deque must remain wrapped after out-of-order inserts"
            );
            let ordered: Vec<DateTime<Utc>> = deque.iter().copied().collect();
            assert!(
                ordered.windows(2).all(|w| w[0] <= w[1]),
                "out-of-order inserts across wrapped slices must preserve sorted order"
            );
            assert_eq!(ordered.len(), 13);
        }

        // Verify count_rpm_window across both slices (all active, cutoff in front, cutoff in back).
        assert_eq!(tracker.member_rpm("m:wrap", base + Duration::seconds(120)), 13);
        assert_eq!(
            tracker.member_rpm("m:wrap", base + Duration::seconds(163)),
            10,
            "cutoff in front slice (t+103) must exclude t+100/102/103 and keep 10"
        );
        assert_eq!(
            tracker.member_rpm("m:wrap", base + Duration::seconds(175)),
            3,
            "cutoff in back slice (t+115) must keep only t+116/118/120"
        );

        // Verify hitting MAX_RPM_WINDOW_ENTRIES cap evicts oldest entries cleanly.
        let cap_base = base + Duration::seconds(1_000);
        let overflow = 25usize;
        for i in 0..(MAX_RPM_WINDOW_ENTRIES + overflow) {
            tracker.record_request(
                "m:cap",
                None,
                cap_base + Duration::milliseconds(i as i64),
            );
        }
        {
            let deque = &tracker.members.get("m:cap").expect("m:cap").recent_requests;
            assert_eq!(deque.len(), MAX_RPM_WINDOW_ENTRIES);
            assert_eq!(
                deque.front(),
                Some(&(cap_base + Duration::milliseconds(overflow as i64)))
            );
            assert_eq!(
                deque.back(),
                Some(&(cap_base + Duration::milliseconds((MAX_RPM_WINDOW_ENTRIES + overflow - 1) as i64)))
            );
        }
        // Out-of-order insert at cap must also maintain exact cap and sorted order.
        tracker.record_request("m:cap", None, cap_base + Duration::milliseconds(500));
        {
            let deque = &tracker.members.get("m:cap").expect("m:cap").recent_requests;
            assert_eq!(deque.len(), MAX_RPM_WINDOW_ENTRIES);
            let ordered: Vec<DateTime<Utc>> = deque.iter().copied().collect();
            assert!(ordered.windows(2).all(|w| w[0] <= w[1]));
        }
    }
}
