use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::{RedactError, Result};

/// Maximum length (in bytes) of the sanitized `<KIND>` segment inside a placeholder.
pub(crate) const MAX_KIND_LEN: usize = 24;

/// Placeholder prefix literal.
pub(crate) const PLACEHOLDER_PREFIX: &str = "{{PICA_";

/// Maximum total length (in bytes) of a valid `{{PICA_<KIND>_<8hex>}}` placeholder.
/// `7 ("{{PICA_") + 24 (MAX_KIND_LEN) + 1 ("_") + 8 (hex) + 2 ("}}") = 42`.
pub(crate) const MAX_PLACEHOLDER_LEN: usize =
    PLACEHOLDER_PREFIX.len() + MAX_KIND_LEN + 1 + 8 + 2;

/// Maximum number of concurrently tracked sessions retained in memory.
pub const MAX_SESSIONS: usize = 1024;

/// Maximum number of distinct placeholder mappings retained per session.
pub const MAX_MAPPINGS_PER_SESSION: usize = 1024;

/// Minimum interval between full-vault expired-session sweeps.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

const MAX_COLLISION_RETRIES: u32 = 64;

/// Normalizes a detector kind into an uppercase `[A-Z0-9_]` token capped at [`MAX_KIND_LEN`].
pub fn sanitize_kind(kind: &str) -> String {
    let mut out = String::with_capacity(kind.len().min(MAX_KIND_LEN));
    let mut last_was_underscore = false;

    for ch in kind.chars() {
        if out.len() >= MAX_KIND_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
            last_was_underscore = false;
        } else if !out.is_empty() && !last_was_underscore {
            out.push('_');
            last_was_underscore = true;
        }
    }

    while out.ends_with('_') {
        out.pop();
    }

    if out.is_empty() {
        "SECRET".to_string()
    } else {
        out
    }
}

/// Generates 32 random bytes for a per-session salt.
#[cfg(unix)]
fn generate_session_salt() -> Result<Zeroizing<[u8; 32]>> {
    use std::fs::File;
    use std::io::Read;

    let mut salt = Zeroizing::new([0u8; 32]);
    let mut file = File::open("/dev/urandom")
        .map_err(|e| RedactError::EngineFailure(format!("failed to open /dev/urandom: {e}")))?;
    file.read_exact(salt.as_mut())
        .map_err(|e| RedactError::EngineFailure(format!("failed to read /dev/urandom: {e}")))?;
    Ok(salt)
}

#[cfg(not(unix))]
fn generate_session_salt() -> Result<Zeroizing<[u8; 32]>> {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = Sha256::new();
    for _ in 0..4 {
        let state = RandomState::new();
        hasher.update(state.build_hasher().finish().to_be_bytes());
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    hasher.update(nanos.to_be_bytes());
    hasher.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_be_bytes());
    let digest = hasher.finalize();
    let mut salt = Zeroizing::new([0u8; 32]);
    salt.copy_from_slice(&digest);
    Ok(salt)
}

fn compute_digest(salt: &[u8; 32], sanitized_kind: &str, raw_value: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update([0u8]);
    hasher.update(sanitized_kind.as_bytes());
    hasher.update([0u8]);
    hasher.update(raw_value.as_bytes());
    hasher.finalize().into()
}

fn extract_kind_from_placeholder(placeholder: &str) -> String {
    let inner = placeholder
        .strip_prefix(PLACEHOLDER_PREFIX)
        .and_then(|s| s.strip_suffix("}}"))
        .unwrap_or("");
    match inner.rsplit_once('_') {
        Some((kind, _hash)) if !kind.is_empty() => kind.to_string(),
        _ => "SECRET".to_string(),
    }
}

fn compute_placeholder(
    base_digest: &[u8; 32],
    sanitized_kind: &str,
    attempt: u32,
) -> String {
    let hex8 = if attempt == 0 {
        hex::encode(&base_digest[..4])
    } else {
        let mut hasher = Sha256::new();
        hasher.update(base_digest);
        hasher.update([0u8]);
        hasher.update(attempt.to_be_bytes());
        let digest = hasher.finalize();
        hex::encode(&digest[..4])
    };
    format!("{PLACEHOLDER_PREFIX}{sanitized_kind}_{hex8}}}}}")
}

struct SessionState {
    salt: Zeroizing<[u8; 32]>,
    last_used: Instant,
    /// Maps salted `SHA-256(salt || 0x00 || kind || 0x00 || raw_value)` to its placeholder
    /// so raw secret strings are stored only once (inside `placeholder_to_raw`).
    digest_to_placeholder: HashMap<[u8; 32], String>,
    placeholder_to_raw: HashMap<String, Zeroizing<String>>,
    /// FIFO insertion order `(placeholder, base_digest)` for bounded per-session eviction.
    insertion_order: VecDeque<(String, [u8; 32])>,
}

impl SessionState {
    fn new(now: Instant) -> Result<Self> {
        Ok(Self {
            salt: generate_session_salt()?,
            last_used: now,
            digest_to_placeholder: HashMap::new(),
            placeholder_to_raw: HashMap::new(),
            insertion_order: VecDeque::new(),
        })
    }

    fn evict_oldest_if_full(&mut self) {
        while self.placeholder_to_raw.len() >= MAX_MAPPINGS_PER_SESSION {
            let Some((old_ph, old_digest)) = self.insertion_order.pop_front() else {
                break;
            };
            self.placeholder_to_raw.remove(&old_ph);
            if self
                .digest_to_placeholder
                .get(&old_digest)
                .is_some_and(|ph| ph == &old_ph)
            {
                self.digest_to_placeholder.remove(&old_digest);
            }
        }
    }
}

impl fmt::Debug for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionState")
            .field("mapping_count", &self.placeholder_to_raw.len())
            .finish_non_exhaustive()
    }
}

/// In-memory, per-session bidirectional secret placeholder vault with TTL eviction.
///
/// Raw secrets are stored exclusively inside [`Zeroizing<String>`] and are never
/// persisted to disk or emitted by [`fmt::Debug`].
pub struct SessionVault {
    ttl: Duration,
    sessions: HashMap<String, SessionState>,
    last_sweep: Instant,
}

impl fmt::Debug for SessionVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mapping_count: usize = self
            .sessions
            .values()
            .map(|s| s.placeholder_to_raw.len())
            .sum();
        f.debug_struct("SessionVault")
            .field("ttl", &self.ttl)
            .field("session_count", &self.sessions.len())
            .field("mapping_count", &mapping_count)
            .finish()
    }
}

impl SessionVault {
    /// Creates an empty vault whose idle sessions expire after `session_ttl_secs`.
    pub fn new(session_ttl_secs: u64) -> Self {
        Self {
            ttl: Duration::from_secs(session_ttl_secs),
            sessions: HashMap::new(),
            last_sweep: Instant::now(),
        }
    }

    fn sweep_if_due(&mut self, now: Instant) {
        if self.sessions.len() >= MAX_SESSIONS
            || now.saturating_duration_since(self.last_sweep) >= SWEEP_INTERVAL
        {
            self.clear_expired(now);
            self.last_sweep = now;
        }
    }

    fn evict_if_expired(&mut self, session_id: &str, now: Instant) {
        let expired = self
            .sessions
            .get(session_id)
            .is_some_and(|state| now.saturating_duration_since(state.last_used) >= self.ttl);
        if expired {
            self.sessions.remove(session_id);
        }
    }

    fn evict_oldest_if_full(&mut self) {
        if self.sessions.len() < MAX_SESSIONS {
            return;
        }
        if let Some(oldest_key) = self
            .sessions
            .iter()
            .min_by_key(|(_, state)| state.last_used)
            .map(|(key, _)| key.clone())
        {
            self.sessions.remove(&oldest_key);
        }
    }

    /// Returns the deterministic placeholder for `(session_id, kind, raw_value)`,
    /// inserting a new salted mapping if not already present.
    pub fn get_or_insert(
        &mut self,
        session_id: &str,
        kind: &str,
        raw_value: &str,
        now: Instant,
    ) -> Result<String> {
        self.sweep_if_due(now);
        self.evict_if_expired(session_id, now);

        if !self.sessions.contains_key(session_id) {
            self.evict_oldest_if_full();
            let state = SessionState::new(now)?;
            self.sessions.insert(session_id.to_string(), state);
        }

        let state = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| RedactError::EngineFailure("failed to initialize session".into()))?;
        state.last_used = now;

        let sanitized_kind = sanitize_kind(kind);
        let base_digest = compute_digest(&state.salt, &sanitized_kind, raw_value);
        if let Some(existing) = state.digest_to_placeholder.get(&base_digest) {
            if state
                .placeholder_to_raw
                .get(existing)
                .is_some_and(|stored| stored.as_str() == raw_value)
            {
                return Ok(existing.clone());
            }
        }

        for attempt in 0..MAX_COLLISION_RETRIES {
            let candidate = compute_placeholder(&base_digest, &sanitized_kind, attempt);
            match state.placeholder_to_raw.get(&candidate) {
                Some(existing_raw) if existing_raw.as_str() == raw_value => {
                    state
                        .digest_to_placeholder
                        .insert(base_digest, candidate.clone());
                    return Ok(candidate);
                }
                Some(_) => continue,
                None => {
                    state.evict_oldest_if_full();
                    let raw = Zeroizing::new(raw_value.to_string());
                    state.placeholder_to_raw.insert(candidate.clone(), raw);
                    state
                        .digest_to_placeholder
                        .insert(base_digest, candidate.clone());
                    state.insertion_order.push_back((candidate.clone(), base_digest));
                    return Ok(candidate);
                }
            }
        }

        Err(RedactError::EngineFailure(
            "failed to allocate collision-free placeholder".into(),
        ))
    }

    /// Looks up a single placeholder within `session_id`, returning a zeroizing copy if present.
    pub fn lookup(&mut self, session_id: &str, placeholder: &str, now: Instant) -> Option<Zeroizing<String>> {
        self.sweep_if_due(now);
        self.evict_if_expired(session_id, now);
        let state = self.sessions.get_mut(session_id)?;
        state.last_used = now;
        state.placeholder_to_raw.get(placeholder).cloned()
    }

    /// Copies out zeroizing `(raw_value, kind)` needles (`len >= 8`) sorted longest-first
    /// for `session_id` so callers can release the vault mutex before scanning input text.
    pub fn known_needles(
        &mut self,
        session_id: &str,
        now: Instant,
    ) -> Vec<(Zeroizing<String>, String)> {
        self.sweep_if_due(now);
        self.evict_if_expired(session_id, now);
        let Some(state) = self.sessions.get_mut(session_id) else {
            return Vec::new();
        };
        if state.placeholder_to_raw.is_empty() {
            return Vec::new();
        }
        state.last_used = now;

        let mut known: Vec<(Zeroizing<String>, String)> = state
            .placeholder_to_raw
            .iter()
            .filter(|(_, raw)| raw.len() >= 8)
            .map(|(ph, raw)| (raw.clone(), extract_kind_from_placeholder(ph)))
            .collect();
        known.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
        known
    }

    /// Finds bare occurrences in `input` of values (`len >= 8`) already redacted earlier in
    /// `session_id`, returning `(start, end, kind)` spans so repeated occurrences keep the
    /// exact same placeholder even without their original context label.
    ///
    /// Enforces ASCII word boundaries when a needle starts/ends with ASCII alphanumeric or `_`,
    /// and skips any span overlapping an existing `{{PICA_...}}` placeholder.
    pub fn find_known_spans(
        &mut self,
        session_id: &str,
        input: &str,
        now: Instant,
    ) -> Vec<(usize, usize, String)> {
        if input.len() < 8 {
            return Vec::new();
        }
        let needles = self.known_needles(session_id, now);
        if needles.is_empty() {
            return Vec::new();
        }
        let protected = find_placeholder_spans(input);
        scan_known_spans(&needles, input, &protected)
    }

    /// Restores all known placeholders for `session_id` found in `input`.
    pub fn restore(&mut self, session_id: &str, input: &str, now: Instant) -> String {
        if !input.contains(PLACEHOLDER_PREFIX) {
            return input.to_string();
        }
        self.sweep_if_due(now);
        self.evict_if_expired(session_id, now);
        let Some(state) = self.sessions.get_mut(session_id) else {
            return input.to_string();
        };
        state.last_used = now;

        let mut out = String::with_capacity(input.len());
        let mut cursor = 0;
        while let Some(rel) = input[cursor..].find(PLACEHOLDER_PREFIX) {
            let start = cursor + rel;
            out.push_str(&input[cursor..start]);

            let rest = &input[start..];
            let window = &rest.as_bytes()[..rest.len().min(MAX_PLACEHOLDER_LEN)];
            if let Some(end_rel) = window.windows(2).position(|w| w == b"}}") {
                let end = start + end_rel + 2;
                let candidate = &input[start..end];
                if let Some(raw) = state.placeholder_to_raw.get(candidate) {
                    out.push_str(raw.as_str());
                    cursor = end;
                    continue;
                }
            }

            // Not a known placeholder; advance past the prefix start so nested matches still work.
            out.push('{');
            cursor = start + 1;
        }
        out.push_str(&input[cursor..]);
        out
    }

    /// Evicts (and zeroizes) all sessions idle for at least `ttl`.
    pub fn clear_expired(&mut self, now: Instant) {
        let ttl = self.ttl;
        self.sessions
            .retain(|_, state| now.saturating_duration_since(state.last_used) < ttl);
    }

    /// Removes (and zeroizes) all stored sessions immediately.
    pub fn clear_all(&mut self) {
        self.sessions.clear();
    }

    /// Returns the number of active sessions currently stored.
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }
}

/// Finds byte spans of all syntactically valid `{{PICA_<KIND>_<8hex>}}` placeholders in `input`.
pub(crate) fn find_placeholder_spans(input: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = input[cursor..].find(PLACEHOLDER_PREFIX) {
        let start = cursor + rel;
        let rest = &input[start..];
        let window = &rest.as_bytes()[..rest.len().min(MAX_PLACEHOLDER_LEN)];
        if let Some(end_rel) = window.windows(2).position(|w| w == b"}}") {
            let end = start + end_rel + 2;
            if input.get(start..end).is_some_and(is_full_placeholder) {
                spans.push((start, end));
                cursor = end;
                continue;
            }
        }
        cursor = start + PLACEHOLDER_PREFIX.len();
    }
    spans
}

/// Scans `input` for bare occurrences of `needles` without holding any lock.
///
/// Enforces ASCII word boundaries on edges that start/end with `[A-Za-z0-9_]`
/// and ignores spans overlapping `protected_spans`.
pub(crate) fn scan_known_spans(
    needles: &[(Zeroizing<String>, String)],
    input: &str,
    protected_spans: &[(usize, usize)],
) -> Vec<(usize, usize, String)> {
    if input.len() < 8 || needles.is_empty() {
        return Vec::new();
    }

    let mut spans = Vec::new();
    for (needle, kind) in needles {
        let s = needle.as_str();
        let start_is_word = s
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
        let end_is_word = s
            .as_bytes()
            .last()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
        let mut offset = 0usize;
        while let Some(rel) = input[offset..].find(s) {
            let start = offset + rel;
            let end = start + s.len();
            let prev_ok = !start_is_word
                || input[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
            let next_ok = !end_is_word
                || input[end..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
            let overlaps_protected = protected_spans
                .iter()
                .any(|&(ps, pe)| start < pe && ps < end);
            if prev_ok && next_ok && !overlaps_protected {
                spans.push((start, end, kind.clone()));
            }
            offset = end;
        }
    }
    spans
}

/// Validates whether `s` is a complete `{{PICA_<KIND>_<8hex>}}` placeholder.
pub(crate) fn is_full_placeholder(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() > MAX_PLACEHOLDER_LEN
        || !bytes.starts_with(PLACEHOLDER_PREFIX.as_bytes())
        || !bytes.ends_with(b"}}")
    {
        return false;
    }
    let tail = &bytes[PLACEHOLDER_PREFIX.len()..bytes.len() - 2];
    // Minimum tail: 1-char kind + '_' + 8 hex chars = 10 bytes.
    if tail.len() < 10 {
        return false;
    }
    let sep_pos = tail.len() - 9;
    if sep_pos == 0 || sep_pos > MAX_KIND_LEN || tail[sep_pos] != b'_' {
        return false;
    }
    let kind_part = &tail[..sep_pos];
    let hex_part = &tail[sep_pos + 1..];
    kind_part
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
        && hex_part
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_is_deterministic_within_session_and_isolated_across_sessions() {
        let mut vault = SessionVault::new(3600);
        let now = Instant::now();
        let secret = "sk-proj-supersecretvalue1234567890";

        let p1 = vault
            .get_or_insert("sess-a", "openai_key", secret, now)
            .expect("insert");
        let p2 = vault
            .get_or_insert("sess-a", "openai_key", secret, now + Duration::from_secs(10))
            .expect("insert again");
        let p_other = vault
            .get_or_insert("sess-b", "openai_key", secret, now)
            .expect("insert other session");

        assert_eq!(p1, p2);
        assert!(is_full_placeholder(&p1));
        assert!(p1.starts_with("{{PICA_OPENAI_KEY_"));
        assert!(p1.ends_with("}}"));
        assert_ne!(p1, p_other);

        // Cross-session restoration must NOT leak secrets.
        assert_eq!(vault.restore("sess-b", &p1, now), p1);
        assert_eq!(vault.restore("sess-a", &p1, now), secret);
    }

    #[test]
    fn ttl_eviction_and_debug_safety() {
        let mut vault = SessionVault::new(60);
        let t0 = Instant::now();
        let secret = "AKIAIOSFODNN7EXAMPLE";

        let p = vault
            .get_or_insert("sess-1", "aws_key", secret, t0)
            .expect("insert");

        let debug_str = format!("{vault:?}");
        assert!(!debug_str.contains(secret));
        assert!(!debug_str.contains("sess-1"));
        assert!(!debug_str.contains(&p));
        assert!(debug_str.contains("session_count"));

        vault.clear_expired(t0 + Duration::from_secs(59));
        assert_eq!(vault.session_count(), 1);

        vault.clear_expired(t0 + Duration::from_secs(60));
        assert_eq!(vault.session_count(), 0);
        assert_eq!(vault.restore("sess-1", &p, t0 + Duration::from_secs(60)), p);

        vault.get_or_insert("sess-2", "aws_key", secret, t0).expect("reinsert");
        assert_eq!(vault.session_count(), 1);
        vault.clear_all();
        assert_eq!(vault.session_count(), 0);
    }

    #[test]
    fn sanitize_kind_normalizes_and_bounds() {
        assert_eq!(sanitize_kind("openai-key"), "OPENAI_KEY");
        assert_eq!(sanitize_kind("  my custom! rule  "), "MY_CUSTOM_RULE");
        assert_eq!(sanitize_kind("---"), "SECRET");
        let long = "a_very_long_custom_kind_name_that_exceeds_limit";
        let sanitized = sanitize_kind(long);
        assert!(sanitized.len() <= MAX_KIND_LEN);
        assert!(!sanitized.ends_with('_'));
    }

    #[test]
    fn session_cap_evicts_oldest_session() {
        let mut vault = SessionVault::new(3600);
        let t0 = Instant::now();
        let secret = "AKIAIOSFODNN7EXAMPLE";

        let mut placeholders = Vec::with_capacity(MAX_SESSIONS + 1);
        for i in 0..=MAX_SESSIONS {
            let sid = format!("sess-{i}");
            let now = t0 + Duration::from_millis(i as u64);
            let ph = vault
                .get_or_insert(&sid, "aws_key", secret, now)
                .expect("insert");
            placeholders.push((sid, ph));
        }

        assert_eq!(vault.session_count(), MAX_SESSIONS);
        let t_last = t0 + Duration::from_millis((MAX_SESSIONS + 1) as u64);
        let (oldest_sid, oldest_ph) = &placeholders[0];
        assert_eq!(vault.restore(oldest_sid, oldest_ph, t_last), *oldest_ph);
        let (newest_sid, newest_ph) = &placeholders[MAX_SESSIONS];
        assert_eq!(vault.restore(newest_sid, newest_ph, t_last), secret);
    }

    #[test]
    fn session_cap_evicts_expired_sessions_before_oldest_live() {
        let mut vault = SessionVault::new(60);
        let t0 = Instant::now();
        let secret = "AKIAIOSFODNN7EXAMPLE";

        for i in 0..MAX_SESSIONS {
            let sid = format!("expired-{i}");
            vault
                .get_or_insert(&sid, "aws_key", secret, t0)
                .expect("insert");
        }
        assert_eq!(vault.session_count(), MAX_SESSIONS);

        let fresh_now = t0 + Duration::from_secs(120);
        let ph = vault
            .get_or_insert("fresh", "aws_key", secret, fresh_now)
            .expect("insert fresh");
        assert_eq!(vault.session_count(), 1);
        assert_eq!(vault.restore("fresh", &ph, fresh_now), secret);
    }

    #[test]
    fn restore_bounds_unclosed_prefix_scanning() {
        let mut vault = SessionVault::new(3600);
        let now = Instant::now();
        let secret = "sk-proj-supersecretvalue1234567890";
        let ph = vault
            .get_or_insert("s", "openai_key", secret, now)
            .expect("insert");
        let input = format!("{}{ph}", PLACEHOLDER_PREFIX.repeat(2000));
        let expected = format!("{}{secret}", PLACEHOLDER_PREFIX.repeat(2000));
        assert_eq!(vault.restore("s", &input, now), expected);
    }

    #[test]
    fn max_placeholder_len_derived_from_max_kind_len() {
        assert_eq!(MAX_PLACEHOLDER_LEN, 42);
        let kind_24 = "A".repeat(MAX_KIND_LEN);
        let kind_25 = "A".repeat(MAX_KIND_LEN + 1);
        assert!(is_full_placeholder(&format!("{{{{PICA_{kind_24}_0123abcd}}}}")));
        assert!(!is_full_placeholder(&format!("{{{{PICA_{kind_25}_0123abcd}}}}")));
    }

    #[test]
    fn find_known_spans_enforces_word_boundaries_and_skips_placeholders() {
        let mut vault = SessionVault::new(3600);
        let now = Instant::now();
        vault
            .get_or_insert("s", "PRIVATE_IP", "10.0.0.1", now)
            .expect("seed ip");
        vault
            .get_or_insert("s", "FILE_PATH", "/Users/alice", now)
            .expect("seed path");
        vault
            .get_or_insert("s", "SECRET", "12345678", now)
            .expect("seed hex");

        let input = "v10.0.0.1 10.0.0.123 10.0.0.1 /Users/alice2/app /Users/alice/app {{PICA_SECRET_12345678}}";
        let spans = vault.find_known_spans("s", input, now);
        let matched: Vec<(&str, &str)> = spans
            .iter()
            .map(|(s, e, k)| (&input[*s..*e], k.as_str()))
            .collect();
        assert_eq!(
            matched,
            vec![
                ("/Users/alice", "FILE_PATH"),
                ("10.0.0.1", "PRIVATE_IP"),
            ]
        );
    }

    #[test]
    fn session_mappings_cap_evicts_oldest_entries() {
        let mut vault = SessionVault::new(3600);
        let now = Instant::now();

        let first_val = "secret-value-0000";
        let first_ph = vault
            .get_or_insert("s", "SECRET", first_val, now)
            .expect("insert first");

        let mut last_ph = String::new();
        let mut last_val = String::new();
        for i in 1..=MAX_MAPPINGS_PER_SESSION {
            last_val = format!("secret-value-{i:04}");
            last_ph = vault
                .get_or_insert("s", "SECRET", &last_val, now)
                .expect("insert");
        }

        let state = vault.sessions.get("s").expect("session exists");
        assert_eq!(state.placeholder_to_raw.len(), MAX_MAPPINGS_PER_SESSION);
        assert_eq!(state.digest_to_placeholder.len(), MAX_MAPPINGS_PER_SESSION);
        assert_eq!(state.insertion_order.len(), MAX_MAPPINGS_PER_SESSION);

        // Oldest entry evicted; newest retained.
        assert!(vault.lookup("s", &first_ph, now).is_none());
        assert_eq!(
            vault.lookup("s", &last_ph, now).as_deref().map(|z| z.as_str()),
            Some(last_val.as_str())
        );

        // Re-inserting the evicted value allocates cleanly without exceeding cap.
        let reinserted = vault
            .get_or_insert("s", "SECRET", first_val, now)
            .expect("reinsert");
        assert_eq!(reinserted, first_ph);
        let state = vault.sessions.get("s").expect("session exists");
        assert_eq!(state.placeholder_to_raw.len(), MAX_MAPPINGS_PER_SESSION);
    }
}
