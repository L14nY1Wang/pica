use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use pica_types::QuotaSignal;

use crate::health::MAX_TRACKED_ENTRIES;

/// Members at or below this remaining percentage in any active window are treated as exhausted.
pub const EXHAUSTED_THRESHOLD_PCT: f64 = 1.0;

/// Lower bound on hours-until-reset when computing [`pace_score`] to prevent near-reset spikes.
pub const MIN_HOURS_FLOOR: f64 = 0.25;

/// Start-of-window grace percentage for pace hold (`used_pct < 5.0` never triggers pace hold).
pub const PACE_HOLD_ROOM_PCT: f64 = 5.0;

/// End-of-window release percentage for pace hold (`elapsed_pct >= 95.0` releases pace hold so
/// expiring quota can be spent before reset).
pub const PACE_HOLD_LAST_PCT: f64 = 5.0;

/// Hysteresis step percentage above linear time progress before pace hold triggers.
pub const PACE_HOLD_STEP_PCT: f64 = 2.0;

const MAX_DURATION_SECS: f64 = 365.0 * 86_400.0 * 10.0;
const UNIX_EPOCH_THRESHOLD: i64 = 1_000_000_000;
const UNIX_EPOCH_MILLIS_THRESHOLD: i64 = 1_000_000_000_000;

fn is_plausible_reset_timestamp(dt: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let min = now - Duration::days(1);
    let max = now + Duration::seconds(MAX_DURATION_SECS as i64);
    dt >= min && dt <= max
}

fn provider_prefix(key: &str) -> &str {
    key.split(':').next().unwrap_or("")
}

fn normalize_pct(pct: f64) -> f64 {
    if pct.is_finite() {
        pct.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn is_active(signal: &QuotaSignal, now: DateTime<Utc>) -> bool {
    signal.resets_at.is_none_or(|reset| reset > now)
}

fn is_signal_exhausted(signal: &QuotaSignal) -> bool {
    normalize_pct(signal.remaining_pct) <= EXHAUSTED_THRESHOLD_PCT
}

/// Tracks the latest [`QuotaSignal`] per `(member_key, window_name)`.
#[derive(Debug, Default)]
pub struct QuotaTracker {
    windows: HashMap<String, BTreeMap<String, QuotaSignal>>,
}

impl QuotaTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a quota signal unless a strictly newer signal already exists for the same window.
    pub fn ingest(&mut self, mut signal: QuotaSignal) {
        signal.remaining_pct = normalize_pct(signal.remaining_pct);
        if !self.windows.contains_key(&signal.member_key) {
            self.ensure_capacity(signal.updated_at);
        }
        let member_windows = self.windows.entry(signal.member_key.clone()).or_default();
        match member_windows.get(&signal.window_name) {
            Some(existing) if existing.updated_at > signal.updated_at => {}
            _ => {
                member_windows.insert(signal.window_name.clone(), signal);
            }
        }
    }

    fn ensure_capacity(&mut self, now: DateTime<Utc>) {
        if self.windows.len() < MAX_TRACKED_ENTRIES {
            return;
        }
        self.windows
            .retain(|_, signals| signals.values().any(|s| is_active(s, now)));
        while self.windows.len() >= MAX_TRACKED_ENTRIES {
            let Some(oldest_key) = self
                .windows
                .iter()
                .min_by(|(ka, sa), (kb, sb)| {
                    sa.values()
                        .map(|s| s.updated_at)
                        .max()
                        .cmp(&sb.values().map(|s| s.updated_at).max())
                        .then_with(|| ka.cmp(kb))
                })
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.windows.remove(&oldest_key);
        }
    }

    /// Removes any lingering `"retry_after"` exhaustion signal for `member_key`
    /// (e.g. immediately after a healthy `200 OK` response).
    pub fn clear_retry_after(&mut self, member_key: &str) {
        let should_prune_member = match self.windows.get_mut(member_key) {
            Some(member_windows) => {
                member_windows.remove("retry_after");
                member_windows.is_empty()
            }
            None => false,
        };
        if should_prune_member {
            self.windows.remove(member_key);
        }
    }

    /// Drops tracked quota windows for providers that no longer exist in configuration.
    pub fn retain_providers(&mut self, keep_provider: impl Fn(&str) -> bool) {
        self.windows
            .retain(|member_key, _| keep_provider(provider_prefix(member_key)));
    }

    /// Returns all active (non-reset) quota windows for `member_key`.
    pub fn active_signals_for(&self, member_key: &str, now: DateTime<Utc>) -> Vec<QuotaSignal> {
        self.windows
            .get(member_key)
            .map(|m| {
                m.values()
                    .filter(|s| is_active(s, now))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns all stored quota windows for `member_key`, including elapsed ones.
    pub fn signals_for(&self, member_key: &str) -> Vec<QuotaSignal> {
        self.windows
            .get(member_key)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns `true` if any active window for `member_key` is at or below [`EXHAUSTED_THRESHOLD_PCT`].
    pub fn is_exhausted(&self, member_key: &str, now: DateTime<Utc>) -> bool {
        self.windows
            .get(member_key)
            .is_some_and(|m| m.values().any(|s| is_active(s, now) && is_signal_exhausted(s)))
    }

    /// If `member_key` has exhausted active windows with reset timestamps, returns the latest
    /// reset timestamp among those exhausted windows (when all exhausted windows recover).
    pub fn earliest_recovery(&self, member_key: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.windows.get(member_key).and_then(|m| {
            m.values()
                .filter(|s| is_active(s, now) && is_signal_exhausted(s))
                .filter_map(|s| s.resets_at)
                .max()
        })
    }

    /// Returns a deterministically sorted snapshot of all tracked quota signals.
    pub fn snapshot(&self) -> Vec<QuotaSignal> {
        let mut out: Vec<QuotaSignal> = self
            .windows
            .values()
            .flat_map(|m| m.values().cloned())
            .collect();
        out.sort_by(|a, b| {
            a.member_key
                .cmp(&b.member_key)
                .then_with(|| a.window_name.cmp(&b.window_name))
        });
        out
    }
}

/// **Fastest-Reset-First** score (higher is better).
///
/// - Returns `None` when no active quota signals carry a reset timestamp (e.g. plain API-key members).
/// - Returns `Some(0.0)` when any active window is exhausted (`remaining_pct <= 1.0`).
/// - Otherwise returns `1.0 / (1.0 + hours_until_soonest_reset)` in `(0.0, 1.0]`, so windows
///   resetting sooner score strictly higher and remaining allowance is spent before reset.
pub fn smart_score(signals: &[QuotaSignal], now: DateTime<Utc>) -> Option<f64> {
    let active: Vec<&QuotaSignal> = signals.iter().filter(|s| is_active(s, now)).collect();
    if active.is_empty() {
        return None;
    }
    if active.iter().any(|s| is_signal_exhausted(s)) {
        return Some(0.0);
    }
    let soonest_hours = active
        .iter()
        .filter_map(|s| s.resets_at)
        .map(|reset| (reset - now).num_milliseconds().max(0) as f64 / 3_600_000.0)
        .reduce(f64::min)?;
    Some(1.0 / (1.0 + soonest_hours))
}

/// **Balanced Pace** score (higher is better).
///
/// - Returns `None` when no active quota signals carry a reset timestamp (e.g. plain API-key members).
/// - Returns `Some(0.0)` when any active window is exhausted (`remaining_pct <= 1.0`).
/// - Otherwise computes `remaining_pct / hours_until_reset.max(0.25)` for each time-bounded
///   active window and returns the minimum (most constraining window's sustainable burn rate).
pub fn pace_score(signals: &[QuotaSignal], now: DateTime<Utc>) -> Option<f64> {
    let active: Vec<&QuotaSignal> = signals.iter().filter(|s| is_active(s, now)).collect();
    if active.is_empty() {
        return None;
    }
    if active.iter().any(|s| is_signal_exhausted(s)) {
        return Some(0.0);
    }
    active
        .iter()
        .filter_map(|s| {
            let reset = s.resets_at?;
            let hours = ((reset - now).num_milliseconds().max(0) as f64 / 3_600_000.0)
                .max(MIN_HOURS_FLOOR);
            Some(normalize_pct(s.remaining_pct) / hours)
        })
        .reduce(f64::min)
}

/// Minimum remaining percentage across active windows (used as tie-breaker and display detail).
pub(crate) fn constraining_remaining_pct(signals: &[QuotaSignal], now: DateTime<Utc>) -> Option<f64> {
    signals
        .iter()
        .filter(|s| is_active(s, now))
        .map(|s| normalize_pct(s.remaining_pct))
        .reduce(f64::min)
}

/// Most constraining active quota window (lowest remaining %, tie-break by window name).
#[derive(Debug, Clone)]
pub(crate) struct ConstrainingWindow {
    pub window_name: String,
    pub remaining_pct: f64,
    pub resets_at: Option<DateTime<Utc>>,
}

pub(crate) fn constraining_window(
    signals: &[QuotaSignal],
    now: DateTime<Utc>,
) -> Option<ConstrainingWindow> {
    signals
        .iter()
        .filter(|s| is_active(s, now))
        .min_by(|a, b| {
            let pa = normalize_pct(a.remaining_pct);
            let pb = normalize_pct(b.remaining_pct);
            pa.total_cmp(&pb)
                .then_with(|| a.window_name.cmp(&b.window_name))
        })
        .map(|s| ConstrainingWindow {
            window_name: s.window_name.clone(),
            remaining_pct: normalize_pct(s.remaining_pct),
            resets_at: s.resets_at,
        })
}

/// Soonest reset timestamp across active time-bounded windows (used for decision reasons).
pub(crate) fn soonest_reset(signals: &[QuotaSignal], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    signals
        .iter()
        .filter(|s| is_active(s, now))
        .filter_map(|s| s.resets_at)
        .min()
}

/// Soonest-resetting active time-bounded window and its window name.
pub(crate) fn soonest_window_reset(
    signals: &[QuotaSignal],
    now: DateTime<Utc>,
) -> Option<(String, DateTime<Utc>)> {
    signals
        .iter()
        .filter(|s| is_active(s, now))
        .filter_map(|s| s.resets_at.map(|r| (s.window_name.clone(), r)))
        .min_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
}

/// Details of the most over-paced active window when `pace_hold` triggers.
#[derive(Debug, Clone)]
pub(crate) struct PaceHoldDetail {
    pub window_name: String,
    pub used_pct: f64,
    pub elapsed_pct: f64,
}

/// Infers the total window duration in seconds for named multi-hour/multi-day quota windows
/// (`5h`, `24h`, `7d`, `30d`, etc.). Short per-minute rate-limit windows (`requests`, `tokens`,
/// `retry_after`) return `None`.
pub(crate) fn infer_window_duration_secs(window_name: &str) -> Option<f64> {
    let lower = window_name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "5h" | "5hour" | "5hours" | "5_hour" | "five_hour" => Some(5.0 * 3600.0),
        "24h" | "1d" | "daily" | "day" | "24_hour" => Some(24.0 * 3600.0),
        "7d" | "weekly" | "week" | "7_day" | "seven_day" => Some(7.0 * 86_400.0),
        "30d" | "monthly" | "month" | "30_day" => Some(30.0 * 86_400.0),
        other => {
            if let Some(hours_str) = other.strip_suffix('h') {
                let hours: u64 = hours_str.parse().ok()?;
                if (1..=720).contains(&hours) {
                    return Some(hours as f64 * 3600.0);
                }
            } else if let Some(days_str) = other.strip_suffix('d') {
                let days: u64 = days_str.parse().ok()?;
                if (1..=365).contains(&days) {
                    return Some(days as f64 * 86_400.0);
                }
            }
            None
        }
    }
}

/// Evaluates Magpie-style pace hold safeguards across active time-bounded quota windows.
///
/// For each active window with a known `resets_at` and inferred duration (`5h` / `24h` / `7d` / `30d`):
/// - Start grace (`PACE_HOLD_ROOM_PCT = 5.0%`): never pace-hold when `used_pct < 5.0`.
/// - End-of-window release (`PACE_HOLD_LAST_PCT = 5.0%`): never pace-hold when `elapsed_pct >= 95.0`.
/// - Hysteresis step (`PACE_HOLD_STEP_PCT = 2.0%`): triggers when `used_pct > elapsed_pct + 2.0`.
pub(crate) fn pace_hold_trigger(
    signals: &[QuotaSignal],
    now: DateTime<Utc>,
) -> Option<PaceHoldDetail> {
    let mut worst: Option<(f64, PaceHoldDetail)> = None;
    for s in signals.iter().filter(|s| is_active(s, now)) {
        let Some(reset) = s.resets_at else {
            continue;
        };
        let Some(window_secs) = infer_window_duration_secs(&s.window_name) else {
            continue;
        };
        let remaining_secs = (reset - now).num_milliseconds().max(0) as f64 / 1000.0;
        let elapsed_pct = ((window_secs - remaining_secs) / window_secs * 100.0).clamp(0.0, 100.0);
        let used_pct = (100.0 - normalize_pct(s.remaining_pct)).clamp(0.0, 100.0);

        if used_pct < PACE_HOLD_ROOM_PCT {
            continue;
        }
        if elapsed_pct >= (100.0 - PACE_HOLD_LAST_PCT) {
            continue;
        }
        let excess = used_pct - elapsed_pct;
        if excess > PACE_HOLD_STEP_PCT {
            let replace = match &worst {
                None => true,
                Some((prev_excess, prev_detail)) => {
                    excess > *prev_excess
                        || ((excess - *prev_excess).abs() < f64::EPSILON
                            && s.window_name < prev_detail.window_name)
                }
            };
            if replace {
                worst = Some((
                    excess,
                    PaceHoldDetail {
                        window_name: s.window_name.clone(),
                        used_pct,
                        elapsed_pct,
                    },
                ));
            }
        }
    }
    worst.map(|(_, detail)| detail)
}

fn parse_remaining_limit_signal(
    map: &HashMap<String, &str>,
    member_key: &str,
    window_name: &str,
    rem_hdr: &str,
    lim_hdr: &str,
    rst_hdr: &str,
    now: DateTime<Utc>,
) -> Option<QuotaSignal> {
    let remaining = map.get(rem_hdr).and_then(|v| parse_non_negative_f64(v))?;
    let remaining_pct = match map.get(lim_hdr).and_then(|v| parse_non_negative_f64(v)) {
        Some(limit) if limit > 0.0 => Some(((remaining / limit) * 100.0).clamp(0.0, 100.0)),
        _ if remaining <= 0.0 => Some(0.0),
        _ => None,
    }?;
    let resets_at = map.get(rst_hdr).and_then(|v| parse_reset_value(v, now));
    Some(QuotaSignal {
        member_key: member_key.to_string(),
        window_name: window_name.to_string(),
        remaining_pct,
        resets_at,
        remaining_usd: None,
        updated_at: now,
    })
}

/// Parses standard upstream rate-limit HTTP headers into normalized [`QuotaSignal`] entries.
///
/// Supported headers (case-insensitive):
/// - OpenAI-style: `x-ratelimit-remaining-requests` / `x-ratelimit-limit-requests` / `x-ratelimit-reset-requests`
/// - OpenAI-style: `x-ratelimit-remaining-tokens` / `x-ratelimit-limit-tokens` / `x-ratelimit-reset-tokens`
/// - Anthropic standard: `anthropic-ratelimit-requests-*`, `anthropic-ratelimit-tokens-*`,
///   `anthropic-ratelimit-input-tokens-*`, `anthropic-ratelimit-output-tokens-*`
/// - IETF standard: `ratelimit-remaining` / `ratelimit-limit` / `ratelimit-reset`
/// - Anthropic unified windows: `anthropic-ratelimit-unified-5h-*`, `anthropic-ratelimit-unified-7d-*`
/// - `retry-after`
pub fn parse_ratelimit_headers(
    member_key: &str,
    headers: &[(String, String)],
    now: DateTime<Utc>,
) -> Vec<QuotaSignal> {
    let mut map: HashMap<String, &str> = HashMap::with_capacity(headers.len());
    for (k, v) in headers {
        map.insert(k.trim().to_ascii_lowercase(), v.trim());
    }

    let mut signals = Vec::new();

    // "requests" window: prefer x-ratelimit-*-requests, then Anthropic standard, then IETF ratelimit-*.
    if let Some(sig) = [
        (
            "x-ratelimit-remaining-requests",
            "x-ratelimit-limit-requests",
            "x-ratelimit-reset-requests",
        ),
        (
            "anthropic-ratelimit-requests-remaining",
            "anthropic-ratelimit-requests-limit",
            "anthropic-ratelimit-requests-reset",
        ),
        ("ratelimit-remaining", "ratelimit-limit", "ratelimit-reset"),
    ]
    .into_iter()
    .find_map(|(rem, lim, rst)| {
        parse_remaining_limit_signal(&map, member_key, "requests", rem, lim, rst, now)
    }) {
        signals.push(sig);
    }

    // "tokens" window: prefer x-ratelimit-*-tokens, then Anthropic standard.
    if let Some(sig) = [
        (
            "x-ratelimit-remaining-tokens",
            "x-ratelimit-limit-tokens",
            "x-ratelimit-reset-tokens",
        ),
        (
            "anthropic-ratelimit-tokens-remaining",
            "anthropic-ratelimit-tokens-limit",
            "anthropic-ratelimit-tokens-reset",
        ),
    ]
    .into_iter()
    .find_map(|(rem, lim, rst)| {
        parse_remaining_limit_signal(&map, member_key, "tokens", rem, lim, rst, now)
    }) {
        signals.push(sig);
    }

    // Anthropic split input/output token windows.
    for (window_name, rem_hdr, lim_hdr, rst_hdr) in [
        (
            "input_tokens",
            "anthropic-ratelimit-input-tokens-remaining",
            "anthropic-ratelimit-input-tokens-limit",
            "anthropic-ratelimit-input-tokens-reset",
        ),
        (
            "output_tokens",
            "anthropic-ratelimit-output-tokens-remaining",
            "anthropic-ratelimit-output-tokens-limit",
            "anthropic-ratelimit-output-tokens-reset",
        ),
    ] {
        if let Some(sig) =
            parse_remaining_limit_signal(&map, member_key, window_name, rem_hdr, lim_hdr, rst_hdr, now)
        {
            signals.push(sig);
        }
    }

    for (window_name, util_hdr, rst_hdr) in [
        (
            "5h",
            "anthropic-ratelimit-unified-5h-utilization",
            "anthropic-ratelimit-unified-5h-reset",
        ),
        (
            "7d",
            "anthropic-ratelimit-unified-7d-utilization",
            "anthropic-ratelimit-unified-7d-reset",
        ),
    ] {
        if let Some(util) = map.get(util_hdr).and_then(|v| parse_non_negative_f64(v)) {
            let remaining_pct = (1.0 - util).clamp(0.0, 1.0) * 100.0;
            let resets_at = map.get(rst_hdr).and_then(|v| parse_reset_value(v, now));
            signals.push(QuotaSignal {
                member_key: member_key.to_string(),
                window_name: window_name.to_string(),
                remaining_pct,
                resets_at,
                remaining_usd: None,
                updated_at: now,
            });
        }
    }

    if let Some(raw_retry) = map.get("retry-after") {
        if let Some(retry_at) = parse_retry_after(raw_retry, now) {
            if retry_at > now {
                signals.push(QuotaSignal {
                    member_key: member_key.to_string(),
                    window_name: "retry_after".to_string(),
                    remaining_pct: 0.0,
                    resets_at: Some(retry_at),
                    remaining_usd: None,
                    updated_at: now,
                });
            }
        }
    }

    signals
}

fn parse_non_negative_f64(raw: &str) -> Option<f64> {
    let v: f64 = raw.trim().parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// Parses a `Retry-After` header value into a positive delay in seconds (ceiling-rounded).
///
/// Returns `None` for invalid values, `0`, or HTTP dates at/before `now`.
pub fn parse_retry_after_secs(raw: &str, now: DateTime<Utc>) -> Option<u64> {
    let retry_at = parse_retry_after(raw, now)?;
    let rem_ms = (retry_at - now).num_milliseconds();
    if rem_ms <= 0 {
        return None;
    }
    Some(((rem_ms.saturating_add(999)) / 1000) as u64)
}

fn parse_retry_after(raw: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if let Some(secs) = parse_non_negative_f64(trimmed) {
        return secs_from_now(secs, now);
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn parse_reset_value(raw: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(epoch) = trimmed.parse::<i64>() {
        if epoch >= UNIX_EPOCH_MILLIS_THRESHOLD {
            return DateTime::from_timestamp_millis(epoch)
                .filter(|&dt| is_plausible_reset_timestamp(dt, now));
        }
        if epoch >= UNIX_EPOCH_THRESHOLD {
            return DateTime::from_timestamp(epoch, 0)
                .filter(|&dt| is_plausible_reset_timestamp(dt, now));
        }
        if epoch >= 0 {
            return secs_from_now(epoch as f64, now);
        }
        return None;
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Some(secs) = parse_non_negative_f64(trimmed) {
        return secs_from_now(secs, now);
    }

    parse_duration_secs(trimmed).and_then(|secs| secs_from_now(secs, now))
}

fn secs_from_now(secs: f64, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if !secs.is_finite() || !(0.0..=MAX_DURATION_SECS).contains(&secs) {
        return None;
    }
    let millis = (secs * 1000.0).round() as i64;
    now.checked_add_signed(Duration::milliseconds(millis))
}

/// Parses compound duration strings like `"6m0s"`, `"1h2m3s"`, `"250ms"`, or `"1.5s"`.
fn parse_duration_secs(input: &str) -> Option<f64> {
    let mut rest = input.trim();
    if rest.is_empty() {
        return None;
    }

    let mut total = 0.0_f64;
    let mut matched_any = false;

    while !rest.is_empty() {
        let num_end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if num_end == 0 {
            return None;
        }
        let num: f64 = rest[..num_end].parse().ok()?;
        if !num.is_finite() || num < 0.0 {
            return None;
        }
        rest = &rest[num_end..];

        let unit_end = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let multiplier = match &rest[..unit_end] {
            "ms" => 0.001,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            "d" => 86_400.0,
            _ => return None,
        };
        total += num * multiplier;
        matched_any = true;
        rest = &rest[unit_end..];
    }

    (matched_any && total.is_finite() && total <= MAX_DURATION_SECS).then_some(total)
}
