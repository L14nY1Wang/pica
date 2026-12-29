use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::session::{
    is_full_placeholder, SessionVault, MAX_KIND_LEN, MAX_PLACEHOLDER_LEN, PLACEHOLDER_PREFIX,
};

enum PrefixStatus {
    FullMatch,
    PartialPrefix,
    NoMatch,
}

fn classify_placeholder_prefix(s: &str) -> PrefixStatus {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return PrefixStatus::NoMatch;
    }
    if bytes.len() > MAX_PLACEHOLDER_LEN {
        return PrefixStatus::NoMatch;
    }

    let prefix = PLACEHOLDER_PREFIX.as_bytes();
    let check_len = bytes.len().min(prefix.len());
    if bytes[..check_len] != prefix[..check_len] {
        return PrefixStatus::NoMatch;
    }
    if bytes.len() <= prefix.len() {
        return PrefixStatus::PartialPrefix;
    }

    if is_full_placeholder(s) {
        return PrefixStatus::FullMatch;
    }

    let tail = &bytes[prefix.len()..];
    // Case A: still inside `<KIND>` (up to MAX_KIND_LEN bytes of `[A-Z0-9_]`).
    if tail.len() <= MAX_KIND_LEN
        && tail
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return PrefixStatus::PartialPrefix;
    }

    // Case B/C: past the separator `_` into `<8hex>` or single trailing `}`.
    let max_sep = tail.len().min(MAX_KIND_LEN + 1);
    for sep in 1..max_sep {
        if tail[sep] != b'_' {
            continue;
        }
        let kind_part = &tail[..sep];
        if !kind_part
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
        {
            break;
        }
        let after = &tail[sep + 1..];
        if after.len() <= 8
            && after
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        {
            return PrefixStatus::PartialPrefix;
        }
        if after.len() == 9
            && after[..8]
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
            && after[8] == b'}'
        {
            return PrefixStatus::PartialPrefix;
        }
    }

    PrefixStatus::NoMatch
}

fn json_escape_inner(raw: &str) -> String {
    match serde_json::to_string(raw) {
        Ok(quoted) if quoted.len() >= 2 => quoted[1..quoted.len() - 1].to_string(),
        _ => raw
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t"),
    }
}

/// Boundary-safe streaming restorer for `{{PICA_<KIND>_<8hex>}}` placeholders.
///
/// Holds back only a bounded suffix (at most [`MAX_PLACEHOLDER_LEN`] bytes) while it can still form a
/// valid placeholder prefix, flushing non-matching text immediately.
pub struct StreamRestorer {
    vault: Arc<Mutex<SessionVault>>,
    session_id: String,
    pending: String,
}

impl fmt::Debug for StreamRestorer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamRestorer")
            .field("pending_len", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl StreamRestorer {
    pub(crate) fn new(vault: Arc<Mutex<SessionVault>>, session_id: String) -> Self {
        Self {
            vault,
            session_id,
            pending: String::new(),
        }
    }

    /// Processes a plain-text streaming chunk, restoring any completed placeholders.
    pub fn push_chunk(&mut self, chunk: &str) -> String {
        self.process(chunk, false)
    }

    /// Processes a raw JSON string delta (e.g. OpenAI tool-call `arguments`),
    /// JSON-escaping only restored secret values while leaving surrounding delta bytes untouched.
    pub fn push_json_string_delta(&mut self, delta: &str) -> String {
        self.process(delta, true)
    }

    /// Flushes any buffered trailing bytes at end-of-stream.
    pub fn finish(&mut self) -> String {
        std::mem::take(&mut self.pending)
    }

    /// Returns `true` when partial placeholder bytes are currently held back
    /// and require flushing (e.g. via [`Self::finish`]).
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Returns `true` when no partial placeholder bytes are currently buffered.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn process(&mut self, chunk: &str, json_escape: bool) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        // Fast path: nothing buffered and no potential placeholder start.
        if self.pending.is_empty() && !chunk.contains('{') {
            return chunk.to_string();
        }

        let mut out = String::with_capacity(chunk.len() + self.pending.len());
        let mut remaining = chunk;

        while !remaining.is_empty() {
            if self.pending.is_empty() {
                match remaining.find('{') {
                    None => {
                        out.push_str(remaining);
                        break;
                    }
                    Some(idx) => {
                        out.push_str(&remaining[..idx]);
                        remaining = &remaining[idx..];
                    }
                }
            }

            let Some(ch) = remaining.chars().next() else {
                break;
            };
            self.pending.push(ch);
            remaining = &remaining[ch.len_utf8()..];

            match classify_placeholder_prefix(&self.pending) {
                PrefixStatus::PartialPrefix => {}
                PrefixStatus::FullMatch => {
                    let placeholder = std::mem::take(&mut self.pending);
                    if let Some(raw) = self.lookup_secret(&placeholder) {
                        if json_escape {
                            out.push_str(&json_escape_inner(raw.as_str()));
                        } else {
                            out.push_str(raw.as_str());
                        }
                    } else {
                        out.push_str(&placeholder);
                    }
                }
                PrefixStatus::NoMatch => {
                    self.flush_non_matching(&mut out);
                }
            }
        }

        out
    }

    fn flush_non_matching(&mut self, out: &mut String) {
        while !self.pending.is_empty() {
            let Some(first) = self.pending.chars().next() else {
                break;
            };
            out.push(first);
            self.pending.drain(..first.len_utf8());

            // Advance straight to the next '{' since only '{' can start a placeholder.
            match self.pending.find('{') {
                None => {
                    out.push_str(&self.pending);
                    self.pending.clear();
                    return;
                }
                Some(idx) if idx > 0 => {
                    out.push_str(&self.pending[..idx]);
                    self.pending.drain(..idx);
                }
                Some(_) => {}
            }

            if matches!(
                classify_placeholder_prefix(&self.pending),
                PrefixStatus::PartialPrefix
            ) {
                return;
            }
        }
    }

    fn lookup_secret(&self, placeholder: &str) -> Option<zeroize::Zeroizing<String>> {
        let mut vault = self.vault.lock().ok()?;
        vault.lookup(&self.session_id, placeholder, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::RedactionEngine;
    use pica_types::RedactConfig;

    fn run_chunked(restorer: &mut StreamRestorer, text: &str, chunk_size: usize) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        for piece in chars.chunks(chunk_size) {
            let s: String = piece.iter().collect();
            out.push_str(&restorer.push_chunk(&s));
        }
        out.push_str(&restorer.finish());
        out
    }

    fn run_deterministic_random_splits(restorer: &mut StreamRestorer, text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut idx = 0usize;
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        while idx < chars.len() {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let step = ((seed >> 33) as usize % 7) + 1;
            let end = (idx + step).min(chars.len());
            let s: String = chars[idx..end].iter().collect();
            out.push_str(&restorer.push_chunk(&s));
            idx = end;
        }
        out.push_str(&restorer.finish());
        out
    }

    #[test]
    fn restores_across_1char_2char_and_pseudo_random_splits() {
        let engine = RedactionEngine::new(RedactConfig::default()).expect("engine");
        let secret = "sk-proj-AbCdEf1234567890GhIjKlMnOp";
        let placeholder = engine.redact_text("s1", secret).expect("redact").text;
        assert!(!placeholder.contains(secret));

        // Covers: false alarm {{not_pica}}, triple braces {{{placeholder}}}, and
        // overlapping partial prefix {{PICA_FO directly adjacent to placeholder.
        let redacted = format!(
            "prefix {{{{not_pica}}}} {{{placeholder}}} {{{{PICA_FO{placeholder} 中文结尾"
        );
        let expected = format!(
            "prefix {{{{not_pica}}}} {{{secret}}} {{{{PICA_FO{secret} 中文结尾"
        );

        for chunk_size in [1, 2, 3, 5] {
            let mut restorer = engine.new_stream_restorer("s1");
            assert_eq!(run_chunked(&mut restorer, &redacted, chunk_size), expected);
        }

        let mut restorer = engine.new_stream_restorer("s1");
        assert_eq!(
            run_deterministic_random_splits(&mut restorer, &redacted),
            expected
        );
    }

    #[test]
    fn flushes_false_alarms_immediately_and_bounds_holdback() {
        let engine = RedactionEngine::new(RedactConfig::default()).expect("engine");
        let mut restorer = engine.new_stream_restorer("s1");

        // Plain text and non-PICA braces flush immediately without waiting for finish().
        assert_eq!(restorer.push_chunk("hello world"), "hello world");
        assert_eq!(restorer.push_chunk("{{not_pica}}!"), "{{not_pica}}!");
        assert_eq!(restorer.finish(), "");

        // Overlong bogus PICA token stops holding back once past max kind length.
        let bogus = "{{PICA_ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890}}";
        let emitted = restorer.push_chunk(bogus);
        let tail = restorer.finish();
        assert_eq!(format!("{emitted}{tail}"), bogus);
        assert!(tail.is_empty());

        // Unknown well-formed placeholder passes through untouched.
        let unknown = "{{PICA_OPENAI_KEY_deadbeef}}";
        assert_eq!(restorer.push_chunk(unknown), unknown);
        assert_eq!(restorer.finish(), "");
    }

    #[test]
    fn push_json_string_delta_escapes_restored_secrets_for_valid_json() {
        let vault = Arc::new(Mutex::new(SessionVault::new(3600)));
        let secret = "line1 \"quoted\"\nline2\\end\t!";
        let placeholder = {
            let mut guard = vault.lock().expect("lock");
            guard
                .get_or_insert("s-json", "SECRET_ASSIGNMENT", secret, Instant::now())
                .expect("insert")
        };

        let json_stream = format!(r#"{{"cmd":"echo","secret":"{placeholder}","ok":true}}"#);
        let mut restorer = StreamRestorer::new(vault, "s-json".to_string());

        let mut assembled = String::new();
        for ch in json_stream.chars() {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            assembled.push_str(&restorer.push_json_string_delta(s));
        }
        assembled.push_str(&restorer.finish());

        let parsed: serde_json::Value =
            serde_json::from_str(&assembled).expect("restored tool JSON must parse cleanly");
        assert_eq!(parsed["cmd"], "echo");
        assert_eq!(parsed["secret"], secret);
        assert_eq!(parsed["ok"], true);
    }

    #[test]
    fn handles_incomplete_placeholder_at_eof_and_cross_session_isolation() {
        let engine = RedactionEngine::new(RedactConfig::default()).expect("engine");
        let secret = "AKIAIOSFODNN7EXAMPLE";
        let redacted = engine.redact_text("sess-owner", secret).expect("redact");

        // Other session must not restore.
        let mut other = engine.new_stream_restorer("sess-other");
        assert_eq!(other.push_chunk(&redacted.text), redacted.text);
        assert_eq!(other.finish(), "");

        // Incomplete prefix at EOF flushes verbatim.
        let mut partial = engine.new_stream_restorer("sess-owner");
        assert_eq!(partial.push_chunk("hi {{PICA_API"), "hi ");
        assert_eq!(partial.finish(), "{{PICA_API");
    }

    #[test]
    fn independent_thinking_and_text_restorers_handle_split_placeholders_without_cross_contamination() {
        let engine = RedactionEngine::new(RedactConfig::default()).expect("engine");
        let secret = format!("sk-proj-{}", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789");
        let placeholder = engine
            .redact_text("sess-stream", &secret)
            .expect("redact")
            .text;
        assert!(placeholder.starts_with("{{PICA_OPENAI_KEY_"));
        assert!(placeholder.ends_with("}}"));

        let split_at = PLACEHOLDER_PREFIX.len();
        let first_half = &placeholder[..split_at];
        let second_half = &placeholder[split_at..];
        assert_eq!(first_half, "{{PICA_");
        assert!(second_half.starts_with("OPENAI_KEY_"));
        assert!(second_half.ends_with("}}"));

        let mut thinking = engine.new_stream_restorer("sess-stream");
        let mut text = engine.new_stream_restorer("sess-stream");

        assert!(thinking.is_empty());
        assert!(!thinking.has_pending());
        assert!(text.is_empty());
        assert!(!text.has_pending());

        // Feed `{{PICA_` to thinking while feeding `OPENAI_KEY_...}}` to text:
        // independent restorer instances must not cross-contaminate pending state.
        assert_eq!(thinking.push_chunk(first_half), "");
        assert!(thinking.has_pending());
        assert!(!thinking.is_empty());

        assert_eq!(text.push_chunk(second_half), second_half);
        assert!(text.is_empty());
        assert!(!text.has_pending());

        // Completing thinking's pending buffer with its own second half restores the secret.
        assert_eq!(thinking.push_chunk(second_half), secret);
        assert!(thinking.is_empty());
        assert!(!thinking.has_pending());

        // Text stream restores its own split placeholder while thinking holds a dangling prefix.
        assert_eq!(thinking.push_chunk(first_half), "");
        assert!(thinking.has_pending());

        assert_eq!(text.push_chunk(first_half), "");
        assert!(text.has_pending());
        assert_eq!(text.push_chunk(second_half), secret);
        assert!(text.is_empty());
        assert!(!text.has_pending());

        // Interleaved delivery of split placeholders across both restorers.
        assert_eq!(thinking.push_chunk(second_half), secret);
        assert!(thinking.is_empty());

        assert_eq!(thinking.push_chunk(first_half), "");
        assert_eq!(text.push_chunk(first_half), "");
        assert!(thinking.has_pending());
        assert!(text.has_pending());
        assert_eq!(thinking.push_chunk(second_half), secret);
        assert_eq!(text.push_chunk(second_half), secret);

        // Dangling partial prefix in thinking flushes verbatim on finish().
        assert_eq!(thinking.push_chunk(first_half), "");
        assert!(thinking.has_pending());
        assert_eq!(thinking.finish(), first_half);
        assert!(thinking.is_empty());
        assert!(!thinking.has_pending());
        assert_eq!(text.finish(), "");
    }
}
