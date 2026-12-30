use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use pica_types::{StickyMode, WireProtocol};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_STICKY_ENTRIES: usize = 10_000;
pub const MAX_STICKY_TTL_SECS: u64 = 86_400 * 7;

/// Minimum cache or input tokens for long-lived prompt-cache affinity in [`StickyMode::Auto`].
pub const AUTO_CACHE_TOKEN_THRESHOLD: u64 = 1024;

/// Short-window sticky TTL (in seconds) in [`StickyMode::Auto`] for small prompts, preserving
/// immediate tool-call continuations without locking low-cache turns.
pub const AUTO_SHORT_STICKY_TTL_SECS: u64 = 60;

/// Cold prompt-cache TTL (in seconds) for providers with ~1-hour cache retention
/// (`deepseek`, `codex`, `openai_responses`).
pub const VENDOR_LONG_CACHE_TTL_SECS: u64 = 3600;

/// Default minimum cold prompt-cache TTL (in seconds) in [`StickyMode::Auto`].
pub const DEFAULT_AUTO_CACHE_TTL_SECS: u64 = 300;

#[derive(Debug, Clone)]
struct StickyEntry {
    member_key: String,
    expires_at: DateTime<Utc>,
    last_activity_at: DateTime<Utc>,
    provider_id: Option<String>,
    model_id: Option<String>,
    cache_worth_tokens: Option<u64>,
}

/// Serializable snapshot record for persisting sticky session affinity across restarts.
///
/// Stores only privacy-preserving SHA-256 session fingerprints and routing target metadata
/// (never raw prompts or secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickySnapshotEntry {
    pub scope_id: String,
    pub session_fingerprint: String,
    pub member_key: String,
    pub expires_at: DateTime<Utc>,
    pub last_activity_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_worth_tokens: Option<u64>,
}

/// Computes a privacy-preserving SHA-256 hex fingerprint for sticky session affinity.
///
/// Fields are length-prefixed so distinct tuples cannot collide across boundaries.
/// Raw prompt prefixes are never stored or returned.
pub fn compute_session_fingerprint(client_id: &str, model_ref: &str, prefix_hint: &str) -> String {
    let mut hasher = Sha256::new();
    for field in [client_id, model_ref, prefix_hint] {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Computes a header-first, privacy-preserving SHA-256 session fingerprint.
///
/// - When `explicit_affinity_header` is non-empty (e.g. `x-session-affinity` / `x-session-id`),
///   hashes `(client_id, explicit_affinity_header)` so affinity survives model switches and
///   multi-turn appends.
/// - Otherwise hashes `(client_id, model_or_group, system_hint, first_user_hint)`.
pub fn compute_stable_session_fingerprint(
    explicit_affinity_header: Option<&str>,
    client_id: &str,
    model_or_group: &str,
    system_hint: Option<&str>,
    first_user_hint: &str,
) -> String {
    let mut hasher = Sha256::new();
    if let Some(header) = explicit_affinity_header
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for field in ["header", client_id, header] {
            hasher.update((field.len() as u64).to_be_bytes());
            hasher.update(field.as_bytes());
        }
    } else {
        let sys = system_hint.unwrap_or("");
        for field in ["content", client_id, model_or_group, sys, first_user_hint] {
            hasher.update((field.len() as u64).to_be_bytes());
            hasher.update(field.as_bytes());
        }
    }
    hex::encode(hasher.finalize())
}

/// Returns the vendor-aware cold prompt-cache TTL in seconds for [`StickyMode::Auto`].
///
/// - `deepseek`, `codex`, or `openai_responses` (by provider id, model id, or wire protocol):
///   3600s (1 hour).
/// - All other providers (`anthropic`, `openai`, `gemini`, etc.): `sticky_ttl_secs.max(300)`.
pub fn vendor_cache_ttl_secs_for_model(
    provider_id: &str,
    model_id: Option<&str>,
    protocol: Option<WireProtocol>,
    sticky_ttl_secs: u64,
) -> u64 {
    let pid = provider_id.trim().to_ascii_lowercase();
    let mid = model_id.unwrap_or("").trim().to_ascii_lowercase();
    let is_long_cache_vendor = pid.contains("deepseek")
        || pid.contains("codex")
        || pid.contains("openai_responses")
        || pid.contains("openai-responses")
        || mid.contains("deepseek")
        || mid.contains("codex")
        || matches!(protocol, Some(WireProtocol::OpenAiResponses));
    if is_long_cache_vendor {
        VENDOR_LONG_CACHE_TTL_SECS
    } else {
        sticky_ttl_secs.max(DEFAULT_AUTO_CACHE_TTL_SECS)
    }
}

/// Returns the vendor-aware cold prompt-cache TTL in seconds for [`StickyMode::Auto`].
///
/// Equivalent to [`vendor_cache_ttl_secs_for_model`] with `model_id = None`.
pub fn vendor_cache_ttl_secs(
    provider_id: &str,
    protocol: Option<WireProtocol>,
    sticky_ttl_secs: u64,
) -> u64 {
    vendor_cache_ttl_secs_for_model(provider_id, None, protocol, sticky_ttl_secs)
}

fn infer_model_from_member_key<'a>(member_key: &'a str, provider_id: &str) -> Option<&'a str> {
    let rest = if !provider_id.is_empty() {
        member_key
            .strip_prefix(provider_id)
            .and_then(|s| s.strip_prefix(':'))
    } else {
        member_key.split_once(':').map(|(_, rest)| rest)
    }?;
    let trimmed = rest.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Maps `(scope_id, session_fingerprint)` to a pinned `(member_key, expires_at)` with TTL and
/// cache-aware affinity tracking to preserve upstream prompt-cache hits across multi-turn
/// conversations.
#[derive(Debug, Default)]
pub struct StickyCache {
    entries: HashMap<(String, String), StickyEntry>,
    dirty: bool,
}

impl StickyCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn ensure_capacity(&mut self, key: &(String, String), now: DateTime<Utc>) {
        if self.entries.len() < MAX_STICKY_ENTRIES || self.entries.contains_key(key) {
            return;
        }
        self.purge_expired(now);
        if self.entries.len() >= MAX_STICKY_ENTRIES {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by(|(ka, a), (kb, b)| a.expires_at.cmp(&b.expires_at).then_with(|| ka.cmp(kb)))
                .map(|(k, _)| k.clone())
            {
                if self.entries.remove(&oldest_key).is_some() {
                    self.dirty = true;
                }
            }
        }
    }

    /// Returns the pinned `member_key` if present and unexpired, evicting stale entries lazily.
    pub fn get(
        &mut self,
        group_id: &str,
        session_fingerprint: &str,
        now: DateTime<Utc>,
    ) -> Option<String> {
        let key = (group_id.to_string(), session_fingerprint.to_string());
        match self.entries.get(&key) {
            Some(entry) if entry.expires_at > now => Some(entry.member_key.clone()),
            Some(_) => {
                if self.entries.remove(&key).is_some() {
                    self.dirty = true;
                }
                None
            }
            None => None,
        }
    }

    /// Evaluates sticky affinity under the specified [`StickyMode`].
    ///
    /// - [`StickyMode::Off`]: always returns `None`.
    /// - [`StickyMode::On`]: active within `sticky_ttl_secs` from the last pin/activity.
    /// - [`StickyMode::Auto`]:
    ///   - If cache activity was recorded (`cache_worth_tokens` present):
    ///     - `>= 1024` tokens: active within the vendor-aware cold TTL (`3600s` for
    ///       `deepseek`/`codex`/`openai_responses`, else `sticky_ttl_secs.max(300)`).
    ///     - `< 1024` tokens: active only within the short 60s continuation window
    ///       (capped by `sticky_ttl_secs`).
    ///   - Otherwise (legacy `put`-only path): active while `expires_at > now`.
    pub fn get_for_mode(
        &mut self,
        scope_id: &str,
        session_fingerprint: &str,
        mode: StickyMode,
        sticky_ttl_secs: u64,
        resolve_protocol: impl FnOnce(&str) -> Option<WireProtocol>,
        now: DateTime<Utc>,
    ) -> Option<String> {
        if mode == StickyMode::Off || sticky_ttl_secs == 0 {
            return None;
        }
        let key = (scope_id.to_string(), session_fingerprint.to_string());
        let entry = self.entries.get(&key)?;

        let active = match mode {
            StickyMode::Off => false,
            StickyMode::On => {
                let ttl = sticky_ttl_secs.min(MAX_STICKY_TTL_SECS) as i64;
                entry
                    .last_activity_at
                    .checked_add_signed(Duration::seconds(ttl))
                    .is_some_and(|deadline| deadline > now)
            }
            StickyMode::Auto => match entry.cache_worth_tokens {
                Some(tokens) => {
                    let ttl_secs = if tokens >= AUTO_CACHE_TOKEN_THRESHOLD {
                        let pid = entry.provider_id.as_deref().unwrap_or("");
                        let mid = entry
                            .model_id
                            .as_deref()
                            .or_else(|| infer_model_from_member_key(&entry.member_key, pid));
                        let protocol = if pid.is_empty() {
                            None
                        } else {
                            resolve_protocol(pid)
                        };
                        vendor_cache_ttl_secs_for_model(pid, mid, protocol, sticky_ttl_secs)
                    } else {
                        AUTO_SHORT_STICKY_TTL_SECS.min(sticky_ttl_secs)
                    };
                    let ttl = ttl_secs.min(MAX_STICKY_TTL_SECS) as i64;
                    entry
                        .last_activity_at
                        .checked_add_signed(Duration::seconds(ttl))
                        .is_some_and(|deadline| deadline > now)
                }
                None => entry.expires_at > now,
            },
        };

        if active {
            Some(entry.member_key.clone())
        } else {
            if self.entries.remove(&key).is_some() {
                self.dirty = true;
            }
            None
        }
    }

    /// Pins `(group_id, session_fingerprint)` to `member_key` for `ttl_secs`.
    /// Passing `ttl_secs == 0` removes any existing binding instead of caching.
    pub fn put(
        &mut self,
        group_id: &str,
        session_fingerprint: &str,
        member_key: &str,
        ttl_secs: u64,
        now: DateTime<Utc>,
    ) {
        self.put_internal(group_id, session_fingerprint, None, None, member_key, ttl_secs, now);
    }

    /// Pins `(group_id, session_fingerprint)` to `member_key` with explicit `provider_id` and
    /// `model_id` metadata so vendor/model-aware prompt-cache TTLs remain accurate for aggregator
    /// and plugin providers.
    #[allow(clippy::too_many_arguments)]
    pub fn put_target(
        &mut self,
        group_id: &str,
        session_fingerprint: &str,
        provider_id: &str,
        model_id: &str,
        member_key: &str,
        ttl_secs: u64,
        now: DateTime<Utc>,
    ) {
        self.put_internal(
            group_id,
            session_fingerprint,
            Some(provider_id),
            Some(model_id),
            member_key,
            ttl_secs,
            now,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn put_internal(
        &mut self,
        group_id: &str,
        session_fingerprint: &str,
        provider_id: Option<&str>,
        model_id: Option<&str>,
        member_key: &str,
        ttl_secs: u64,
        now: DateTime<Utc>,
    ) {
        let key = (group_id.to_string(), session_fingerprint.to_string());
        if ttl_secs == 0 {
            if self.entries.remove(&key).is_some() {
                self.dirty = true;
            }
            return;
        }

        self.ensure_capacity(&key, now);

        let (prev_provider_id, prev_model_id, prev_cache_worth) = match self.entries.get(&key) {
            Some(existing) if existing.member_key == member_key => (
                existing.provider_id.clone(),
                existing.model_id.clone(),
                existing.cache_worth_tokens,
            ),
            _ => (None, None, None),
        };

        let clamped_ttl = ttl_secs.min(MAX_STICKY_TTL_SECS) as i64;
        if let Some(expires_at) = now.checked_add_signed(Duration::seconds(clamped_ttl)) {
            self.entries.insert(
                key,
                StickyEntry {
                    member_key: member_key.to_string(),
                    expires_at,
                    last_activity_at: now,
                    provider_id: provider_id.map(str::to_string).or(prev_provider_id),
                    model_id: model_id.map(str::to_string).or(prev_model_id),
                    cache_worth_tokens: prev_cache_worth,
                },
            );
            self.dirty = true;
        }
    }

    /// Records observed prompt-cache / input token activity for `(scope_id, session_fingerprint)`
    /// to drive cache-aware [`StickyMode::Auto`] retention.
    ///
    /// Only refreshes an existing sticky entry matching `member_key` so unpinned members
    /// (e.g. removed due to quota reserve or exhaustion) are never re-inserted.
    #[allow(clippy::too_many_arguments)]
    pub fn record_cache_activity(
        &mut self,
        scope_id: &str,
        session_fingerprint: &str,
        provider_id: &str,
        member_key: &str,
        cache_tokens: u64,
        input_tokens: u64,
        now: DateTime<Utc>,
    ) {
        if scope_id.is_empty() || session_fingerprint.is_empty() || member_key.is_empty() {
            return;
        }
        let key = (scope_id.to_string(), session_fingerprint.to_string());
        let Some(existing) = self.entries.get_mut(&key) else {
            return;
        };
        if existing.member_key != member_key {
            return;
        }

        // `input_tokens` counts uncached input tokens only; total prompt tokens eligible for
        // prompt caching is the sum of cached + uncached input tokens.
        let observed_worth = cache_tokens.saturating_add(input_tokens);
        let effective_worth = if observed_worth > 0 {
            existing.cache_worth_tokens = Some(observed_worth);
            observed_worth
        } else {
            match existing.cache_worth_tokens {
                Some(prev) => prev,
                None => {
                    // Upstream omitted usage metadata; refresh activity timestamp without
                    // clamping StickyMode::Auto down to the 60s small-prompt window.
                    existing.last_activity_at = now;
                    existing.provider_id = Some(provider_id.to_string());
                    self.dirty = true;
                    return;
                }
            }
        };

        // Retain cache-worth entries up to the max vendor cold TTL so `purge_expired` never
        // prematurely drops providers whose `WireProtocol::OpenAiResponses` is resolved at lookup;
        // `get_for_mode` enforces the exact mode/vendor TTL against `last_activity_at`.
        let retention_secs = if effective_worth >= AUTO_CACHE_TOKEN_THRESHOLD {
            VENDOR_LONG_CACHE_TTL_SECS
        } else {
            AUTO_SHORT_STICKY_TTL_SECS
        };
        let clamped_ttl = retention_secs.min(MAX_STICKY_TTL_SECS) as i64;
        let Some(new_expires_at) = now.checked_add_signed(Duration::seconds(clamped_ttl)) else {
            return;
        };

        existing.expires_at = existing.expires_at.max(new_expires_at);
        existing.last_activity_at = now;
        existing.provider_id = Some(provider_id.to_string());
        self.dirty = true;
    }

    /// Removes a sticky binding immediately (e.g. when its pinned member degrades or runs out of quota).
    pub fn remove(&mut self, group_id: &str, session_fingerprint: &str) {
        let key = (group_id.to_string(), session_fingerprint.to_string());
        if self.entries.remove(&key).is_some() {
            self.dirty = true;
        }
    }

    /// Drops all expired entries as of `now`.
    pub fn purge_expired(&mut self, now: DateTime<Utc>) {
        let before = self.entries.len();
        self.entries.retain(|_, entry| entry.expires_at > now);
        if self.entries.len() != before {
            self.dirty = true;
        }
    }

    /// Retains only entries whose `scope_id` satisfies `keep` and are not expired as of `now`.
    pub fn retain_scopes(&mut self, keep: impl Fn(&str) -> bool, now: DateTime<Utc>) {
        let before = self.entries.len();
        self.entries
            .retain(|(scope_id, _), entry| entry.expires_at > now && keep(scope_id));
        if self.entries.len() != before {
            self.dirty = true;
        }
    }

    /// Exports all unexpired sticky entries as a deterministic snapshot vector.
    pub fn export_snapshot(&self, now: DateTime<Utc>) -> Vec<StickySnapshotEntry> {
        let mut out: Vec<StickySnapshotEntry> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.expires_at > now)
            .map(|((scope_id, session_fingerprint), entry)| StickySnapshotEntry {
                scope_id: scope_id.clone(),
                session_fingerprint: session_fingerprint.clone(),
                member_key: entry.member_key.clone(),
                expires_at: entry.expires_at,
                last_activity_at: entry.last_activity_at,
                provider_id: entry.provider_id.clone(),
                model_id: entry.model_id.clone(),
                cache_worth_tokens: entry.cache_worth_tokens,
            })
            .collect();
        out.sort_by(|a, b| {
            a.scope_id
                .cmp(&b.scope_id)
                .then_with(|| a.session_fingerprint.cmp(&b.session_fingerprint))
        });
        out
    }

    /// Replaces cache state with entries from a snapshot, dropping expired records, clamping
    /// future timestamps, capping at `MAX_STICKY_ENTRIES`, and leaving `dirty = false`.
    pub fn import_snapshot(&mut self, entries: Vec<StickySnapshotEntry>, now: DateTime<Utc>) {
        self.entries.clear();

        let max_expires_at = now.checked_add_signed(Duration::seconds(MAX_STICKY_TTL_SECS as i64));
        let mut deduped: HashMap<(String, String), StickyEntry> = HashMap::new();
        for item in entries {
            if item.expires_at <= now
                || item.scope_id.is_empty()
                || item.session_fingerprint.is_empty()
                || item.member_key.is_empty()
            {
                continue;
            }
            let key = (item.scope_id, item.session_fingerprint);
            let clamped_expires_at =
                max_expires_at.map_or(item.expires_at, |cap| item.expires_at.min(cap));
            let candidate = StickyEntry {
                member_key: item.member_key,
                expires_at: clamped_expires_at,
                last_activity_at: item.last_activity_at.min(now),
                provider_id: item.provider_id,
                model_id: item.model_id,
                cache_worth_tokens: item.cache_worth_tokens,
            };
            match deduped.get(&key) {
                Some(existing) if existing.last_activity_at >= candidate.last_activity_at => {}
                _ => {
                    deduped.insert(key, candidate);
                }
            }
        }

        if deduped.len() <= MAX_STICKY_ENTRIES {
            self.entries = deduped;
        } else {
            let mut items: Vec<((String, String), StickyEntry)> = deduped.into_iter().collect();
            items.sort_by(|(ka, a), (kb, b)| {
                b.expires_at
                    .cmp(&a.expires_at)
                    .then_with(|| b.last_activity_at.cmp(&a.last_activity_at))
                    .then_with(|| ka.cmp(kb))
            });
            items.truncate(MAX_STICKY_ENTRIES);
            self.entries = items.into_iter().collect();
        }

        self.dirty = false;
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
