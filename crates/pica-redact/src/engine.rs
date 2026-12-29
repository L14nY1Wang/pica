use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Utc};
use pica_types::{RedactConfig, RedactMode, RedactionEventRecord};
use serde::{Deserialize, Serialize};

use crate::detectors::CompiledDetectors;
use crate::error::{RedactError, Result};
use crate::session::SessionVault;
use crate::stream::StreamRestorer;

/// Safe, non-sensitive metadata describing one redaction match.
///
/// Never stores raw secret values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactMatchMeta {
    pub kind: String,
    pub action: String,
    pub value_len: usize,
    pub prefix_hint: String,
}

impl RedactMatchMeta {
    /// Converts this metadata item into a persisted [`RedactionEventRecord`].
    pub fn to_event_record(&self, request_id: &str, ts: DateTime<Utc>) -> RedactionEventRecord {
        RedactionEventRecord {
            id: None,
            ts,
            request_id: request_id.to_string(),
            kind: self.kind.clone(),
            action: self.action.clone(),
            value_len: self.value_len.min(u32::MAX as usize) as u32,
            prefix_hint: self.prefix_hint.clone(),
        }
    }
}

/// Converts a slice of [`RedactMatchMeta`] into [`RedactionEventRecord`] items for audit logging.
pub fn to_event_records(
    matches: &[RedactMatchMeta],
    request_id: &str,
    ts: DateTime<Utc>,
) -> Vec<RedactionEventRecord> {
    matches
        .iter()
        .map(|m| m.to_event_record(request_id, ts))
        .collect()
}

/// Output of a single text redaction or dry-run preview pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactOutcome {
    pub text: String,
    pub matches: Vec<RedactMatchMeta>,
    pub blocked: bool,
}

/// Produces a bounded safe hint for auditing: `"***"` when `len <= 8` chars,
/// otherwise the first 4 Unicode scalar values followed by `"..."`.
pub fn safe_prefix_hint(raw: &str) -> String {
    let mut chars = raw.chars();
    let mut prefix = String::with_capacity(7);
    for _ in 0..4 {
        match chars.next() {
            Some(ch) => prefix.push(ch),
            None => return "***".to_string(),
        }
    }
    // Need at least 5 more characters (total > 8) before showing the 4-char prefix.
    if chars.nth(4).is_none() {
        return "***".to_string();
    }
    prefix.push_str("...");
    prefix
}

/// Thread-safe, fail-closed secret & PII redaction and streaming restoration engine.
pub struct RedactionEngine {
    config: RedactConfig,
    detectors: CompiledDetectors,
    vault: Arc<Mutex<SessionVault>>,
}

impl fmt::Debug for RedactionEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedactionEngine")
            .field("enabled", &self.config.enabled)
            .field("mode", &self.config.mode)
            .field("vault", &self.vault)
            .finish()
    }
}

impl RedactionEngine {
    /// Initializes the engine and compiles all enabled rules.
    ///
    /// Returns [`RedactError::EngineFailure`] if any enabled custom regex is invalid.
    pub fn new(config: RedactConfig) -> Result<Self> {
        let detectors = CompiledDetectors::compile(&config)?;
        let vault = Arc::new(Mutex::new(SessionVault::new(config.session_ttl_secs)));
        Ok(Self {
            config,
            detectors,
            vault,
        })
    }

    /// Returns a reference to the active configuration.
    pub fn config(&self) -> &RedactConfig {
        &self.config
    }

    /// Redacts (or warns/blocks) sensitive data in `input` scoped to `session_id`.
    pub fn redact_text(&self, session_id: &str, input: &str) -> Result<RedactOutcome> {
        self.apply(&self.vault, session_id, input)
    }

    /// Dry-run redaction preview using an ephemeral session vault that drops & zeroizes immediately.
    pub fn preview(&self, input: &str) -> Result<RedactOutcome> {
        let ephemeral = Mutex::new(SessionVault::new(self.config.session_ttl_secs));
        self.apply(&ephemeral, "__preview__", input)
    }

    /// Read-only inspection returning safe metadata for all matches detected in `input`
    /// using the already-compiled rules on `self`, without recompiling regexes, locking
    /// the session vault, or enforcing `RedactMode::Block`.
    pub fn preview_text(&self, input: &str) -> Vec<RedactMatchMeta> {
        let action = match self.config.mode {
            RedactMode::Block => "block",
            RedactMode::Warn => "warn",
            RedactMode::Redact => "redact",
            RedactMode::Off => "off",
        };
        self.detectors
            .detect(input)
            .into_iter()
            .map(|det| {
                let raw = &input[det.start..det.end];
                RedactMatchMeta {
                    kind: det.kind,
                    action: action.to_string(),
                    value_len: raw.len(),
                    prefix_hint: safe_prefix_hint(raw),
                }
            })
            .collect()
    }

    fn apply(
        &self,
        vault: &Mutex<SessionVault>,
        session_id: &str,
        input: &str,
    ) -> Result<RedactOutcome> {
        if !self.config.enabled || self.config.mode == RedactMode::Off {
            return Ok(RedactOutcome {
                text: input.to_string(),
                matches: Vec::new(),
                blocked: false,
            });
        }

        let now = Instant::now();
        let mut detections = self.detectors.detect(input);

        // Propagate values (len >= 8) already redacted earlier in this session so bare
        // follow-up references without their original label remain consistently masked.
        // Copy needles under the lock, then drop the mutex BEFORE running substring scans.
        let known_needles = {
            let mut guard = vault
                .lock()
                .map_err(|_| RedactError::EngineFailure("session vault lock poisoned".into()))?;
            guard.known_needles(session_id, now)
        };
        let known_spans = if known_needles.is_empty() {
            Vec::new()
        } else {
            let protected = crate::session::find_placeholder_spans(input);
            crate::session::scan_known_spans(&known_needles, input, &protected)
        };
        if !known_spans.is_empty() {
            for (start, end, kind) in known_spans {
                if self.detectors.is_allowed(&input[start..end]) {
                    continue;
                }
                let overlaps = detections
                    .iter()
                    .any(|d| start < d.end && d.start < end);
                if !overlaps {
                    detections.push(crate::detectors::Detection::known(start, end, kind));
                }
            }
            detections.sort_by_key(|d| d.start);
        }

        if detections.is_empty() {
            return Ok(RedactOutcome {
                text: input.to_string(),
                matches: Vec::new(),
                blocked: false,
            });
        }

        match self.config.mode {
            RedactMode::Off => Ok(RedactOutcome {
                text: input.to_string(),
                matches: Vec::new(),
                blocked: false,
            }),
            RedactMode::Warn => {
                let matches = detections
                    .iter()
                    .map(|det| {
                        let raw = &input[det.start..det.end];
                        RedactMatchMeta {
                            kind: det.kind.clone(),
                            action: "warn".to_string(),
                            value_len: raw.len(),
                            prefix_hint: safe_prefix_hint(raw),
                        }
                    })
                    .collect();
                Ok(RedactOutcome {
                    text: input.to_string(),
                    matches,
                    blocked: false,
                })
            }
            RedactMode::Block => Err(RedactError::Blocked {
                kind: detections[0].kind.clone(),
                count: detections.len(),
            }),
            RedactMode::Redact => {
                let mut guard = vault
                    .lock()
                    .map_err(|_| RedactError::EngineFailure("session vault lock poisoned".into()))?;
                let mut out = String::with_capacity(input.len());
                let mut matches = Vec::with_capacity(detections.len());
                let mut cursor = 0usize;

                for det in detections {
                    out.push_str(&input[cursor..det.start]);
                    let raw = &input[det.start..det.end];
                    let placeholder = guard.get_or_insert(session_id, &det.kind, raw, now)?;
                    out.push_str(&placeholder);
                    matches.push(RedactMatchMeta {
                        kind: det.kind,
                        action: "redact".to_string(),
                        value_len: raw.len(),
                        prefix_hint: safe_prefix_hint(raw),
                    });
                    cursor = det.end;
                }
                out.push_str(&input[cursor..]);

                Ok(RedactOutcome {
                    text: out,
                    matches,
                    blocked: false,
                })
            }
        }
    }

    /// Restores all known `{{PICA_<KIND>_<8hex>}}` placeholders in `input` for `session_id`.
    pub fn restore_text(&self, session_id: &str, input: &str) -> String {
        if !input.contains("{{PICA_") {
            return input.to_string();
        }
        let Ok(mut vault) = self.vault.lock() else {
            return input.to_string();
        };
        vault.restore(session_id, input, Instant::now())
    }

    /// Creates a boundary-safe streaming restorer scoped to `session_id`.
    pub fn new_stream_restorer(&self, session_id: &str) -> StreamRestorer {
        StreamRestorer::new(Arc::clone(&self.vault), session_id.to_string())
    }

    /// Evicts (and zeroizes) all expired sessions from the internal vault.
    pub fn clear_expired_sessions(&self) -> Result<()> {
        let mut vault = self
            .vault
            .lock()
            .map_err(|_| RedactError::EngineFailure("session vault lock poisoned".into()))?;
        vault.clear_expired(Instant::now());
        Ok(())
    }

    /// Clears (and zeroizes) all sessions from the internal vault.
    pub fn clear_all_sessions(&self) -> Result<()> {
        let mut vault = self
            .vault
            .lock()
            .map_err(|_| RedactError::EngineFailure("session vault lock poisoned".into()))?;
        vault.clear_all();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_types::CustomRule;

    #[test]
    fn modes_off_warn_redact_and_block() {
        let secret = "sk-proj-AbCdEf1234567890GhIjKlMnOp";
        let prompt = format!("use key {secret}");

        // Off mode passes through untouched.
        let off_engine = RedactionEngine::new(RedactConfig {
            mode: RedactMode::Off,
            ..RedactConfig::default()
        })
        .expect("off engine");
        let off_out = off_engine.redact_text("s1", &prompt).expect("off");
        assert_eq!(off_out.text, prompt);
        assert!(off_out.matches.is_empty());
        assert!(!off_out.blocked);

        // Warn mode emits metadata without replacing.
        let warn_engine = RedactionEngine::new(RedactConfig {
            mode: RedactMode::Warn,
            ..RedactConfig::default()
        })
        .expect("warn engine");
        let warn_out = warn_engine.redact_text("s1", &prompt).expect("warn");
        assert_eq!(warn_out.text, prompt);
        assert_eq!(warn_out.matches.len(), 1);
        assert_eq!(warn_out.matches[0].action, "warn");
        assert_eq!(warn_out.matches[0].prefix_hint, "sk-p...");
        assert!(!format!("{:?}", warn_out.matches).contains(secret));

        // Redact mode replaces consistently across turns and restores.
        let redact_engine = RedactionEngine::new(RedactConfig::default()).expect("redact engine");
        let r1 = redact_engine.redact_text("s1", &prompt).expect("r1");
        let r2 = redact_engine.redact_text("s1", &prompt).expect("r2");
        let r_other = redact_engine.redact_text("s2", &prompt).expect("r_other");
        assert_eq!(r1.text, r2.text);
        assert_ne!(r1.text, r_other.text);
        assert!(!r1.text.contains(secret));
        assert_eq!(redact_engine.restore_text("s1", &r1.text), prompt);
        assert_eq!(redact_engine.restore_text("s2", &r1.text), r1.text);

        // Already-redacted text is not re-redacted.
        let re_redacted = redact_engine.redact_text("s1", &r1.text).expect("re-redact");
        assert_eq!(re_redacted.text, r1.text);
        assert!(re_redacted.matches.is_empty());

        // Block mode returns RedactError::Blocked without leaking raw secret.
        let block_engine = RedactionEngine::new(RedactConfig {
            mode: RedactMode::Block,
            ..RedactConfig::default()
        })
        .expect("block engine");
        let err = block_engine
            .redact_text("s1", &prompt)
            .expect_err("must block");
        match err {
            RedactError::Blocked { kind, count } => {
                assert_eq!(kind, "OPENAI_KEY");
                assert_eq!(count, 1);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(!block_engine
            .redact_text("s1", &prompt)
            .expect_err("must block")
            .to_string()
            .contains(secret));
    }

    #[test]
    fn prefix_hint_preview_audit_records_and_debug_never_leak() {
        assert_eq!(safe_prefix_hint(""), "***");
        assert_eq!(safe_prefix_hint("12345678"), "***");
        assert_eq!(safe_prefix_hint("123456789"), "1234...");
        assert_eq!(safe_prefix_hint("一二三四五六七八"), "***");
        assert_eq!(safe_prefix_hint("一二三四五六七八九"), "一二三四...");

        let engine = RedactionEngine::new(RedactConfig {
            custom_terms: vec!["TOPSECRE".into(), "VERY_SECRET_VALUE".into()],
            ..RedactConfig::default()
        })
        .expect("engine");

        let out = engine
            .preview("short=TOPSECRE long=VERY_SECRET_VALUE")
            .expect("preview");
        assert_eq!(out.matches.len(), 2);
        assert_eq!(out.matches[0].prefix_hint, "***");
        assert_eq!(out.matches[1].prefix_hint, "VERY...");

        // Preview uses ephemeral vault and leaves engine vault empty.
        assert_eq!(engine.restore_text("__preview__", &out.text), out.text);
        let dbg = format!("{engine:?}");
        assert!(!dbg.contains("TOPSECRE"));
        assert!(!dbg.contains("VERY_SECRET_VALUE"));

        let now = Utc::now();
        let records = to_event_records(&out.matches, "req-123", now);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].request_id, "req-123");
        assert_eq!(records[0].value_len, 8);
        assert_eq!(records[0].prefix_hint, "***");
        assert_eq!(records[1].value_len, "VERY_SECRET_VALUE".len() as u32);
        assert_eq!(records[1].prefix_hint, "VERY...");
    }

    #[test]
    fn invalid_custom_regex_fails_engine_init() {
        let cfg = RedactConfig {
            custom_regexes: vec![CustomRule {
                name: "bad".into(),
                pattern: r"[unterminated".into(),
                prefix: None,
                kind: "custom".into(),
                enabled: true,
            }],
            ..RedactConfig::default()
        };
        assert!(matches!(
            RedactionEngine::new(cfg),
            Err(RedactError::EngineFailure(_))
        ));
    }

    #[test]
    fn chinese_password_label_and_known_value_propagation_across_turns() {
        let engine = RedactionEngine::new(RedactConfig::default()).expect("init");
        // Turn 1: Chinese password assignment is caught & redacted.
        let turn1 = engine
            .redact_text("sess-zh", "数据库密码：demoPass21233123，请保密")
            .expect("turn1");
        assert_eq!(turn1.matches.len(), 1);
        assert!(!turn1.text.contains("demoPass21233123"));
        assert_eq!(
            engine.restore_text("sess-zh", &turn1.text),
            "数据库密码：demoPass21233123，请保密"
        );

        // Turn 2: bare mention of the same secret in the same session reuses the exact placeholder.
        let turn2 = engine
            .redact_text("sess-zh", "刚才说的 demoPass21233123 能正常登录吗")
            .expect("turn2");
        assert_eq!(turn2.matches.len(), 1);
        assert!(!turn2.text.contains("demoPass21233123"));
        assert_eq!(
            engine.restore_text("sess-zh", &turn2.text),
            "刚才说的 demoPass21233123 能正常登录吗"
        );

        // Extra built-in prefixes: pica-local, sk-or-v1, hf_
        let extra = engine
            .redact_text(
                "sess-keys",
                "a=pica-local-0123456789abcdef0123456789abcdef0123456789abcdef b=sk-or-v1-abcdefghijklmnopqrstuvwxyz1234 c=hf_abcdefghijklmnopqrstuvwxyz1234",
            )
            .expect("extra");
        assert_eq!(extra.matches.len(), 3);
        assert!(!extra.text.contains("pica-local-"));
        assert!(!extra.text.contains("sk-or-v1-"));
        assert!(!extra.text.contains("hf_"));
    }

    #[test]
    fn never_redact_prevents_re_redaction_via_known_spans() {
        let engine = RedactionEngine::new(RedactConfig {
            never_redact: vec!["192.168.1.*".into(), "@acme.com".into()],
            ..RedactConfig::default()
        })
        .expect("init");

        // Seed the session vault with allowlisted values AND a non-allowlisted known secret.
        {
            let mut guard = engine.vault.lock().expect("lock");
            let now = Instant::now();
            guard
                .get_or_insert("sess-allow", "PRIVATE_IP", "192.168.1.10", now)
                .expect("seed private ip");
            guard
                .get_or_insert("sess-allow", "EMAIL", "alice@acme.com", now)
                .expect("seed email");
            guard
                .get_or_insert(
                    "sess-allow",
                    "SECRET_ASSIGNMENT",
                    "KnownS3cretValue42",
                    now,
                )
                .expect("seed secret");
        }

        let input = "bare 192.168.1.10, alice@acme.com, and KnownS3cretValue42";
        let out = engine.redact_text("sess-allow", input).expect("redact");
        assert_eq!(out.matches.len(), 1);
        assert_eq!(out.matches[0].kind, "SECRET_ASSIGNMENT");
        assert!(out.text.contains("192.168.1.10"));
        assert!(out.text.contains("alice@acme.com"));
        assert!(!out.text.contains("KnownS3cretValue42"));
        assert!(out.text.contains("{{PICA_SECRET_ASSIGNMENT_"));

        // The known non-allowlisted secret still restores cleanly.
        assert_eq!(engine.restore_text("sess-allow", &out.text), input);
    }

    #[test]
    fn preview_text_audits_block_mode_without_recompiling_or_mutating_vault() {
        let secret = "sk-proj-AbCdEf1234567890GhIjKlMnOp";
        let engine = RedactionEngine::new(RedactConfig {
            mode: RedactMode::Block,
            ..RedactConfig::default()
        })
        .expect("block engine");

        let input = format!("k1={secret} and db=postgres://app:DbPass99!@db.example.org/prod");
        let matches = engine.preview_text(&input);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].kind, "OPENAI_KEY");
        assert_eq!(matches[0].action, "block");
        assert_eq!(matches[1].kind, "URL_CREDENTIAL");
        assert_eq!(matches[1].action, "block");
        assert!(!format!("{matches:?}").contains(secret));
        assert!(!format!("{matches:?}").contains("DbPass99!"));

        // Must not mutate the session vault.
        assert_eq!(engine.vault.lock().expect("lock").session_count(), 0);
    }

    #[test]
    fn known_value_propagation_respects_boundaries_end_to_end() {
        let engine = RedactionEngine::new(RedactConfig {
            detect_file_paths: true,
            ..RedactConfig::default()
        })
        .expect("engine");

        // Turn 1 redacts 10.0.0.1 and /Users/alice.
        let t1 = engine
            .redact_text("s-bound", "host 10.0.0.1 path /Users/alice")
            .expect("t1");
        assert_eq!(t1.matches.len(), 2);

        // Turn 2 must NOT reuse turn 1's placeholders on longer tokens / version strings.
        let t2_input = "release v10.0.0.1 ip 10.0.0.123 dir /Users/alice2/app";
        let t2 = engine.redact_text("s-bound", t2_input).expect("t2");
        assert!(t2.text.contains("v10.0.0.1"));
        assert!(!t2.text.contains("}}23"));
        assert!(!t2.text.contains("}}2/app"));
        // 10.0.0.123 and /Users/alice2/app are matched only as full distinct values, not prefixes.
        assert_eq!(t2.matches.len(), 2);
        assert_eq!(t2.matches[0].kind, "PRIVATE_IP");
        assert_eq!(t2.matches[0].value_len, "10.0.0.123".len());
        assert_eq!(t2.matches[1].kind, "FILE_PATH");
        assert_eq!(t2.matches[1].value_len, "/Users/alice2/app".len());
        assert_eq!(engine.restore_text("s-bound", &t2.text), t2_input);
    }
}
