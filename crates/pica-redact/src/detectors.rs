use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use pica_types::RedactConfig;
use regex::Regex;

use crate::error::{RedactError, Result};
use crate::session::{sanitize_kind, MAX_KIND_LEN};

/// A single non-overlapping sensitive span detected in input text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub start: usize,
    pub end: usize,
    pub kind: String,
    priority: u8,
}

impl Detection {
    pub(crate) fn known(start: usize, end: usize, kind: String) -> Self {
        Self {
            start,
            end,
            kind,
            priority: 20,
        }
    }
}

#[derive(Clone, Copy)]
enum Validator {
    None,
    HighEntropySecret,
    BearerToken,
    EmailDomain,
    LuhnCard,
    CnId,
    E164Phone,
    CnPhone,
    PrivateIp,
    FilePath,
    InternalDomain,
}

enum AllowlistPattern {
    ExactInsensitive(String),
    Domain(String),
    DomainGlob { pattern_lower: String },
    Glob { pattern: String, lowercase: bool },
}

struct CompiledRule {
    kind: String,
    regex: Regex,
    capture_group: usize,
    use_all_groups_fallback: bool,
    priority: u8,
    validator: Validator,
}

/// Pre-compiled linear-time regex detector suite built from [`RedactConfig`].
pub struct CompiledDetectors {
    placeholder_re: Regex,
    rules: Vec<CompiledRule>,
    exact_never_redact: HashSet<String>,
    never_redact_patterns: Vec<AllowlistPattern>,
}

impl CompiledDetectors {
    /// Compiles all enabled built-in and custom detectors.
    ///
    /// Returns [`RedactError::EngineFailure`] if any enabled custom regex is invalid
    /// (fail-closed).
    pub fn compile(config: &RedactConfig) -> Result<Self> {
        let placeholder_pattern = format!(
            r"\{{\{{PICA_[A-Z0-9_]{{1,{MAX_KIND_LEN}}}_[0-9a-f]{{8}}\}}\}}"
        );
        let placeholder_re = Regex::new(&placeholder_pattern)
            .map_err(|e| RedactError::EngineFailure(format!("placeholder regex error: {e}")))?;

        let mut rules = Vec::new();

        if config.detect_secrets {
            push_rule(
                &mut rules,
                "PRIVATE_KEY",
                r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]+?-----END [A-Z0-9 ]*PRIVATE KEY-----",
                0,
                false,
                0,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "SSH_PUBLIC_KEY",
                r"(?-u:\b)ssh-(?:ed25519|rsa|ecdsa)\s+[A-Za-z0-9+/]{32,}={0,2}",
                0,
                false,
                1,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "PICA_KEY",
                r"(?-u:\b)pica-(?:local|ck)-[0-9a-f]{32,}(?-u:\b)",
                0,
                false,
                1,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "ANTHROPIC_KEY",
                r"(?-u:\b)sk-ant-[A-Za-z0-9_-]{20,}(?-u:\b)",
                0,
                false,
                1,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "OPENROUTER_KEY",
                r"(?-u:\b)sk-or-v1-[A-Za-z0-9]{20,}(?-u:\b)",
                0,
                false,
                1,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "OPENAI_KEY",
                r"(?-u:\b)sk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,}(?-u:\b)",
                0,
                false,
                2,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "HF_TOKEN",
                r"(?-u:\b)hf_[A-Za-z0-9]{20,}(?-u:\b)",
                0,
                false,
                4,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "GOOGLE_KEY",
                r"(?-u:\b)AIza[0-9A-Za-z_-]{35}(?-u:\b)",
                0,
                false,
                3,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "GITHUB_TOKEN",
                r"(?-u:\b)(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{22,})(?-u:\b)",
                0,
                false,
                4,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "AWS_KEY",
                r"(?-u:\b)(?:AKIA|ASIA)[0-9A-Z]{16}(?-u:\b)",
                0,
                false,
                5,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "SLACK_TOKEN",
                r"(?-u:\b)xox[baprs]-[0-9A-Za-z-]{10,}(?-u:\b)",
                0,
                false,
                6,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "STRIPE_KEY",
                r"(?-u:\b)[sr]k_(?:live|test)_[A-Za-z0-9]{16,}(?-u:\b)",
                0,
                false,
                7,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "JWT",
                r"(?-u:\b)eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}(?-u:\b)",
                0,
                false,
                8,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "URL_CREDENTIAL",
                r"(?:https?|postgres(?:ql)?|mysql|mariadb|mongodb(?:\+srv)?|rediss?|amqps?|s?ftp)://([^\s:/?#]*:[^\s@/?#]+)@[^\s/?#]+",
                1,
                false,
                9,
                Validator::None,
            )?;
            push_rule(
                &mut rules,
                "BEARER_TOKEN",
                r"(?i)(?-u:\b)Authorization\s*:\s*Bearer\s+([A-Za-z0-9._~+/=-]{16,})",
                1,
                false,
                11,
                Validator::BearerToken,
            )?;
            push_rule(
                &mut rules,
                "BEARER_TOKEN",
                r"(?i)(?-u:\b)Bearer\s+([A-Za-z0-9._~+/=-]{24,})",
                1,
                false,
                11,
                Validator::BearerToken,
            )?;
            push_rule(
                &mut rules,
                "SECRET_ASSIGNMENT",
                r#"(?i)(?:(?-u:\b)(?:password|passwd|pwd|secret|api[_-]?key|apikey|access[_-]?token|refresh[_-]?token|client[_-]?secret|app[_-]?secret|db[_-]?pass(?:word)?|private[_-]?key|token)(?-u:\b)|(?:密码|口令|密钥|秘钥|令牌|私钥))["']?\s*[:=：]\s*(?:"([^"\r\n]{6,})"|'([^'\r\n]{6,})'|([^\s"';,&，。；！？)\]\}>）】》]{6,}))"#,
                1,
                true,
                12,
                Validator::HighEntropySecret,
            )?;
        }

        // Always compile and validate enabled custom regex/prefix rules (fail-closed!).
        for rule in &config.custom_regexes {
            if !rule.enabled {
                continue;
            }
            let regex = match rule.prefix.as_deref().map(str::trim) {
                Some(prefix) if !prefix.is_empty() => {
                    if !(3..=64).contains(&prefix.len()) {
                        return Err(RedactError::EngineFailure(format!(
                            "invalid custom prefix '{}' in rule '{}': length must be 3..=64",
                            prefix, rule.name
                        )));
                    }
                    let pattern = format!("{}{}", regex::escape(prefix), r"[A-Za-z0-9_\-]{6,}");
                    Regex::new(&pattern).map_err(|e| {
                        RedactError::EngineFailure(format!(
                            "invalid custom prefix '{}' in rule '{}': {e}",
                            prefix, rule.name
                        ))
                    })?
                }
                _ => {
                    if rule.pattern.trim().is_empty() {
                        return Err(RedactError::EngineFailure(format!(
                            "empty custom regex pattern in rule '{}'",
                            rule.name
                        )));
                    }
                    Regex::new(&rule.pattern).map_err(|e| {
                        RedactError::EngineFailure(format!(
                            "invalid custom regex '{}': {e}",
                            rule.name
                        ))
                    })?
                }
            };
            let kind = normalize_custom_kind(&rule.kind);
            rules.push(CompiledRule {
                kind,
                regex,
                capture_group: 0,
                use_all_groups_fallback: false,
                priority: 10,
                validator: Validator::None,
            });
        }

        // Custom literal terms (longest first so more specific phrases match first).
        let mut terms: Vec<&str> = config
            .custom_terms
            .iter()
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        terms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        terms.dedup();
        if !terms.is_empty() {
            let pattern = terms
                .into_iter()
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join("|");
            push_rule(
                &mut rules,
                "CUSTOM_TERM",
                &format!("(?:{pattern})"),
                0,
                false,
                10,
                Validator::None,
            )?;
        }

        if config.detect_pii {
            push_rule(
                &mut rules,
                "CN_ID",
                r"[1-9]\d{5}(?:18|19|20)\d{2}(?:0[1-9]|1[0-2])(?:0[1-9]|[12]\d|3[01])\d{3}[\dXx]",
                0,
                false,
                13,
                Validator::CnId,
            )?;
            push_rule(
                &mut rules,
                "EMAIL",
                r"(?i)(?-u:\b)[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})(?-u:\b)",
                0,
                false,
                14,
                Validator::EmailDomain,
            )?;
            push_rule(
                &mut rules,
                "CREDIT_CARD",
                r"\d(?:[ -]?\d){12,18}",
                0,
                false,
                15,
                Validator::LuhnCard,
            )?;
            push_rule(
                &mut rules,
                "PHONE",
                r"(?:(?:\+|00)86[ -]?)?1[3-9]\d(?:[ -]?\d{4}){2}",
                0,
                false,
                16,
                Validator::CnPhone,
            )?;
            push_rule(
                &mut rules,
                "PHONE",
                r"\+[1-9](?:[ -]?\d){6,14}",
                0,
                false,
                17,
                Validator::E164Phone,
            )?;
        }

        if config.detect_pii || config.detect_private_ips {
            push_rule(
                &mut rules,
                "INTERNAL_DOMAIN",
                r"(?i)(?-u:\b)(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+(?:internal|corp|lan|home\.arpa)(?-u:\b)",
                0,
                false,
                17,
                Validator::InternalDomain,
            )?;
        }

        if config.detect_private_ips {
            push_rule(
                &mut rules,
                "PRIVATE_IP",
                r"(?-u:\b)[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}(?-u:\b)",
                0,
                false,
                18,
                Validator::PrivateIp,
            )?;
        }

        if config.detect_file_paths {
            push_rule(
                &mut rules,
                "FILE_PATH",
                r#"(?:/Users/|/home/|(?-u:\b)[A-Za-z]:[\\/]+[Uu]sers[\\/]+)[A-Za-z0-9_](?:[A-Za-z0-9._-]*[A-Za-z0-9_])?(?:[\\/][^\s"'<>|,;!?]*)?"#,
                0,
                false,
                19,
                Validator::FilePath,
            )?;
        }

        let (exact_never_redact, never_redact_patterns) =
            compile_allowlist(&config.never_redact);

        Ok(Self {
            placeholder_re,
            rules,
            exact_never_redact,
            never_redact_patterns,
        })
    }

    /// Returns true when `raw` matches any configured `never_redact` rule
    /// (exact match, email/domain exemption, or simple `*` glob).
    pub(crate) fn is_allowed(&self, raw: &str) -> bool {
        if self.exact_never_redact.is_empty() && self.never_redact_patterns.is_empty() {
            return false;
        }
        if self.exact_never_redact.contains(raw) {
            return true;
        }
        if self.never_redact_patterns.is_empty() {
            return false;
        }

        let lower = raw.to_ascii_lowercase();
        let email_domain = raw.rsplit_once('@').map(|(_, d)| d.to_ascii_lowercase());
        let candidate_is_domain = !raw.contains('@') && is_domain_like(raw);

        for rule in &self.never_redact_patterns {
            let matched = match rule {
                AllowlistPattern::ExactInsensitive(s_lower) => lower == *s_lower,
                AllowlistPattern::Domain(dom_lower) => {
                    lower == *dom_lower
                        || email_domain
                            .as_deref()
                            .is_some_and(|d| domain_matches_suffix(d, dom_lower))
                        || (candidate_is_domain && domain_matches_suffix(&lower, dom_lower))
                }
                AllowlistPattern::DomainGlob { pattern_lower } => {
                    glob_matches(pattern_lower, &lower)
                        || email_domain
                            .as_deref()
                            .is_some_and(|d| glob_matches(pattern_lower, d))
                }
                AllowlistPattern::Glob {
                    pattern,
                    lowercase,
                } => {
                    if *lowercase {
                        glob_matches(pattern, &lower)
                    } else {
                        glob_matches(pattern, raw)
                    }
                }
            };
            if matched {
                return true;
            }
        }
        false
    }

    /// Returns sorted, non-overlapping sensitive spans found in `input`.
    pub fn detect(&self, input: &str) -> Vec<Detection> {
        if input.is_empty() || self.rules.is_empty() {
            return Vec::new();
        }

        let protected_spans: Vec<(usize, usize)> = self
            .placeholder_re
            .find_iter(input)
            .map(|m| (m.start(), m.end()))
            .collect();

        let mut candidates = Vec::new();

        for rule in &self.rules {
            if rule.capture_group == 0 && !rule.use_all_groups_fallback {
                for m in rule.regex.find_iter(input) {
                    self.consider_candidate(
                        input,
                        m.start(),
                        m.end(),
                        rule,
                        &protected_spans,
                        &mut candidates,
                    );
                }
            } else {
                for caps in rule.regex.captures_iter(input) {
                    let target = if rule.use_all_groups_fallback {
                        (1..caps.len()).find_map(|idx| caps.get(idx))
                    } else {
                        caps.get(rule.capture_group)
                    };
                    let Some(m) = target else {
                        continue;
                    };
                    self.consider_candidate(
                        input,
                        m.start(),
                        m.end(),
                        rule,
                        &protected_spans,
                        &mut candidates,
                    );
                }
            }
        }

        resolve_overlaps(candidates)
    }

    fn consider_candidate(
        &self,
        input: &str,
        start: usize,
        end: usize,
        rule: &CompiledRule,
        protected_spans: &[(usize, usize)],
        out: &mut Vec<Detection>,
    ) {
        if start >= end {
            return;
        }
        // Never overlap or corrupt an already-redacted placeholder.
        if overlaps_any(start, end, protected_spans) {
            return;
        }

        let raw = &input[start..end];
        if self.is_allowed(raw) {
            return;
        }

        let valid = match rule.validator {
            Validator::None => true,
            Validator::HighEntropySecret => is_high_entropy_secret(raw),
            Validator::BearerToken => is_plausible_bearer_token(raw),
            Validator::EmailDomain => {
                let domain = raw.rsplit_once('@').map(|(_, d)| d).unwrap_or("");
                !is_rfc2606_or_local_domain(domain)
            }
            Validator::LuhnCard => {
                has_non_digit_boundaries(input, start, end) && is_valid_credit_card(raw)
            }
            Validator::CnId => has_ascii_word_boundaries(input, start, end) && is_valid_cn_id(raw),
            Validator::CnPhone => {
                has_ascii_word_boundaries(input, start, end) && is_valid_cn_phone(raw)
            }
            Validator::E164Phone => {
                has_ascii_word_boundaries(input, start, end) && is_valid_e164_phone(raw)
            }
            Validator::PrivateIp => is_private_ipv4(input, start, end, raw),
            Validator::FilePath => is_personal_home_path(input, start, raw),
            Validator::InternalDomain => {
                has_internal_domain_boundaries(input, end)
                    && !is_rfc2606_or_local_domain(raw)
                    && is_domain_like(raw)
            }
        };

        if valid {
            out.push(Detection {
                start,
                end,
                kind: rule.kind.clone(),
                priority: rule.priority,
            });
        }
    }
}

fn push_rule(
    rules: &mut Vec<CompiledRule>,
    kind: &str,
    pattern: &str,
    capture_group: usize,
    use_all_groups_fallback: bool,
    priority: u8,
    validator: Validator,
) -> Result<()> {
    let regex = Regex::new(pattern).map_err(|e| {
        RedactError::EngineFailure(format!("failed to compile built-in rule '{kind}': {e}"))
    })?;
    rules.push(CompiledRule {
        kind: kind.to_string(),
        regex,
        capture_group,
        use_all_groups_fallback,
        priority,
        validator,
    });
    Ok(())
}

fn normalize_custom_kind(raw: &str) -> String {
    if !raw.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return "CUSTOM".to_string();
    }
    sanitize_kind(raw)
}

fn compile_allowlist(entries: &[String]) -> (HashSet<String>, Vec<AllowlistPattern>) {
    let mut exact = HashSet::new();
    let mut patterns = Vec::new();

    for entry in entries {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Explicit `@domain` exemption (e.g. `@acme.com`).
        if let Some(rest) = trimmed.strip_prefix('@') {
            if !rest.is_empty()
                && !rest.contains('@')
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'*')
            {
                let normalized = rest.to_ascii_lowercase();
                if normalized.contains('*') {
                    patterns.push(AllowlistPattern::DomainGlob {
                        pattern_lower: normalized,
                    });
                } else {
                    patterns.push(AllowlistPattern::Domain(normalized));
                }
                continue;
            }
        }

        // Email entry or email glob (e.g. `alice@acme.com`, `*@acme.com`):
        // case-insensitive because email domains are case-insensitive.
        if trimmed.contains('@') {
            let normalized = trimmed.to_ascii_lowercase();
            if normalized.contains('*') {
                patterns.push(AllowlistPattern::Glob {
                    pattern: normalized,
                    lowercase: true,
                });
            } else {
                patterns.push(AllowlistPattern::ExactInsensitive(normalized));
            }
            continue;
        }

        // Domain / domain-glob exemption (e.g. `acme.com`, `*.acme.com`).
        if is_domain_like(trimmed) {
            let normalized = trimmed.to_ascii_lowercase();
            if normalized.contains('*') {
                patterns.push(AllowlistPattern::DomainGlob {
                    pattern_lower: normalized,
                });
            } else {
                patterns.push(AllowlistPattern::Domain(normalized));
            }
            continue;
        }

        // Case-sensitive glob (`192.168.1.*`, `sk-test-*`) or exact match.
        if trimmed.contains('*') {
            patterns.push(AllowlistPattern::Glob {
                pattern: trimmed.to_string(),
                lowercase: false,
            });
        } else {
            exact.insert(trimmed.to_string());
        }
    }

    (exact, patterns)
}

fn is_domain_like(raw: &str) -> bool {
    let candidate = raw.strip_prefix('@').unwrap_or(raw);
    if candidate.is_empty()
        || candidate.len() > 253
        || !candidate.contains('.')
        || candidate.starts_with('.')
        || candidate.ends_with('.')
        || candidate.contains("..")
    {
        return false;
    }

    let mut last_label = "";
    for label in candidate.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'*')
        {
            return false;
        }
        last_label = label;
    }

    last_label.len() >= 2
        && !last_label.contains('*')
        && last_label.bytes().all(|b| b.is_ascii_alphabetic())
}

fn domain_matches_suffix(domain_lower: &str, rule_lower: &str) -> bool {
    domain_lower == rule_lower
        || (domain_lower.len() > rule_lower.len()
            && domain_lower.ends_with(rule_lower)
            && domain_lower.as_bytes()[domain_lower.len() - rule_lower.len() - 1] == b'.')
}

/// Simple linear-time glob matcher supporting `*` (matches zero or more characters).
fn glob_matches(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn overlaps_any(start: usize, end: usize, spans: &[(usize, usize)]) -> bool {
    spans.iter().any(|&(ps, pe)| start < pe && ps < end)
}

fn resolve_overlaps(mut candidates: Vec<Detection>) -> Vec<Detection> {
    candidates.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then_with(|| (b.end - b.start).cmp(&(a.end - a.start)))
            .then_with(|| a.priority.cmp(&b.priority))
    });

    let mut resolved = Vec::with_capacity(candidates.len());
    let mut last_end = 0usize;
    for cand in candidates {
        if cand.start >= last_end {
            last_end = cand.end;
            resolved.push(cand);
        }
    }
    resolved
}

fn has_ascii_word_boundaries(input: &str, start: usize, end: usize) -> bool {
    let prev_ok = input[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
    let next_ok = input[end..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
    prev_ok && next_ok
}

fn has_non_digit_boundaries(input: &str, start: usize, end: usize) -> bool {
    let prev_ok = input[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_ascii_digit());
    let next_ok = input[end..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_ascii_digit());
    prev_ok && next_ok
}

fn has_ipv4_boundaries(input: &str, start: usize, end: usize) -> bool {
    let prev_ok = match input[..start].chars().next_back() {
        None => true,
        Some('.') => {
            let before_dot = input[..start - 1].chars().next_back();
            !before_dot.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        Some(c) => !c.is_ascii_alphanumeric() && c != '_',
    };
    if !prev_ok {
        return false;
    }

    match input[end..].chars().next() {
        None => true,
        Some('.') => {
            let after_dot = input[end + 1..].chars().next();
            !after_dot.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        Some(c) => !c.is_ascii_alphanumeric() && c != '_',
    }
}

fn private_ipv4_octets(octets: &[u8; 4]) -> bool {
    let [a, b, c, d] = *octets;
    // Explicitly skip unspecified, broadcast, loopback, and documentation ranges.
    if (a == 0 && b == 0 && c == 0 && d == 0)
        || (a == 255 && b == 255 && c == 255 && d == 255)
        || a == 127
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
    {
        return false;
    }
    // RFC 1918 (10/8, 172.16/12, 192.168/16) and RFC 6598 CGNAT (100.64/10).
    a == 10
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 100 && (64..=127).contains(&b))
}

fn is_private_ipv4(input: &str, start: usize, end: usize, raw: &str) -> bool {
    if !has_ipv4_boundaries(input, start, end) {
        return false;
    }
    let mut octets = [0u8; 4];
    let mut parts = raw.split('.');
    for octet in &mut octets {
        let Some(part) = parts.next() else {
            return false;
        };
        if part.is_empty() || part.len() > 3 || (part.len() > 1 && part.starts_with('0')) {
            return false;
        }
        let Ok(val) = part.parse::<u8>() else {
            return false;
        };
        *octet = val;
    }
    if parts.next().is_some() {
        return false;
    }
    private_ipv4_octets(&octets)
}

fn personal_path_username_start(raw: &str) -> Option<usize> {
    if raw.starts_with("/Users/") {
        return Some("/Users/".len());
    }
    if raw.starts_with("/home/") {
        return Some("/home/".len());
    }
    let bytes = raw.as_bytes();
    if bytes.len() > 8 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let mut idx = 2;
        while idx < bytes.len() && (bytes[idx] == b'\\' || bytes[idx] == b'/') {
            idx += 1;
        }
        if idx == 2 {
            return None;
        }
        if bytes.len() >= idx + 5
            && bytes[idx..idx + 5]
                .iter()
                .zip(b"users")
                .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        {
            idx += 5;
            let sep_start = idx;
            while idx < bytes.len() && (bytes[idx] == b'\\' || bytes[idx] == b'/') {
                idx += 1;
            }
            if idx > sep_start {
                return Some(idx);
            }
        }
    }
    None
}

fn is_personal_home_path(input: &str, start: usize, raw: &str) -> bool {
    if let Some(prev) = input[..start].chars().next_back() {
        if prev.is_ascii_alphanumeric() || prev == '_' || prev == '.' {
            return false;
        }
        if prev == '/' || prev == '\\' {
            let is_file_uri = prev == '/' && input[..start].ends_with("file://");
            if !is_file_uri {
                return false;
            }
        }
    }

    let Some(username_start) = personal_path_username_start(raw) else {
        return false;
    };
    let after_prefix = &raw[username_start..];
    let Some(username) = after_prefix.split(['/', '\\']).next() else {
        return false;
    };
    if username.is_empty() {
        return false;
    }
    let first_ok = username
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let last_ok = username
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    if !first_ok
        || !last_ok
        || !username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
    {
        return false;
    }
    if username.eq_ignore_ascii_case("shared") {
        return false;
    }
    let after_username = &after_prefix[username.len()..];
    if let Some(next) = after_username.chars().next() {
        if next.is_ascii_alphanumeric() || next == '_' || next == '.' || next == '-' {
            return false;
        }
    }
    true
}

fn has_internal_domain_boundaries(input: &str, end: usize) -> bool {
    match input[end..].chars().next() {
        None => true,
        Some('.') => {
            let after_dot = input[end + 1..].chars().next();
            !after_dot.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        Some(c) => !c.is_ascii_alphanumeric() && c != '_',
    }
}

fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = HashMap::<char, usize>::new();
    let mut total = 0usize;
    for ch in s.chars() {
        *counts.entry(ch).or_insert(0) += 1;
        total += 1;
    }
    let total_f = total as f64;
    counts
        .values()
        .map(|&c| {
            let p = c as f64 / total_f;
            -p * p.log2()
        })
        .sum()
}

fn is_placeholder_value(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.starts_with("${")
        || trimmed.starts_with('$')
        || trimmed.starts_with("{{")
        || (trimmed.starts_with('<') && trimmed.ends_with('>'))
    {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "password" | "passwd" | "changeme" | "placeholder" | "redacted" | "example" | "undefined"
    ) || lower.starts_with("your_")
        || lower.starts_with("your-")
        || lower.starts_with("xxx")
        || lower.starts_with("***")
        || lower.starts_with("os.getenv")
        || lower.starts_with("process.env")
        || lower.starts_with("env(")
}

fn is_high_entropy_secret(val: &str) -> bool {
    let char_count = val.chars().count();
    if char_count < 6 || is_placeholder_value(val) {
        return false;
    }
    let mut has_lower = false;
    let mut has_upper = false;
    let mut has_digit = false;
    let mut has_unicode_letter = false;
    let mut has_symbol = false;
    for ch in val.chars() {
        if ch.is_ascii_lowercase() {
            has_lower = true;
        } else if ch.is_ascii_uppercase() {
            has_upper = true;
        } else if ch.is_ascii_digit() {
            has_digit = true;
        } else if ch.is_ascii() {
            if !matches!(ch, '_' | '-' | '.') {
                has_symbol = true;
            }
        } else if ch.is_alphabetic() {
            has_unicode_letter = true;
        } else if !ch.is_whitespace() {
            has_symbol = true;
        }
    }
    let classes = usize::from(has_lower)
        + usize::from(has_upper)
        + usize::from(has_digit)
        + usize::from(has_symbol);
    shannon_entropy(val) >= 2.2 && (classes >= 2 || (has_unicode_letter && char_count >= 6))
}

fn is_plausible_bearer_token(val: &str) -> bool {
    if val.len() < 16 || is_placeholder_value(val) {
        return false;
    }
    let lower = val.to_ascii_lowercase();
    if lower.contains("example") || lower.contains("placeholder") || lower.contains("redacted") {
        return false;
    }
    shannon_entropy(val) >= 3.0
}

/// Validates a single custom redaction regex pattern using the same non-empty
/// and syntax checks enforced by [`CompiledDetectors::compile`].
pub fn validate_custom_regex(pattern: &str) -> std::result::Result<(), String> {
    if pattern.trim().is_empty() {
        return Err("empty custom regex pattern".to_string());
    }
    Regex::new(pattern)
        .map(|_| ())
        .map_err(|e| format!("invalid custom regex: {e}"))
}

/// Returns true for RFC 2606 reserved example domains and local-only domains.
pub fn is_rfc2606_or_local_domain(domain: &str) -> bool {
    let d = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    matches!(
        d.as_str(),
        "example.com" | "example.org" | "example.net" | "example" | "test" | "invalid" | "localhost"
    ) || d.ends_with(".example.com")
        || d.ends_with(".example.org")
        || d.ends_with(".example.net")
        || d.ends_with(".example")
        || d.ends_with(".test")
        || d.ends_with(".invalid")
        || d.ends_with(".localhost")
}

/// Validates a credit card number candidate (13-19 digits, optional spaces/dashes) using Luhn.
pub fn is_valid_credit_card(candidate: &str) -> bool {
    let mut digits = Vec::with_capacity(19);
    for b in candidate.bytes() {
        match b {
            b'0'..=b'9' => digits.push(b - b'0'),
            b' ' | b'-' => continue,
            _ => return false,
        }
    }
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    // Reject trivial all-identical digit strings (e.g. all zeros pass Luhn).
    if digits.iter().all(|&d| d == digits[0]) {
        return false;
    }
    luhn_checksum_valid(&digits)
}

fn luhn_checksum_valid(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    for (idx, &d) in digits.iter().rev().enumerate() {
        let v = if idx % 2 == 1 {
            let doubled = d * 2;
            if doubled > 9 {
                doubled - 9
            } else {
                doubled
            }
        } else {
            d
        };
        sum += u32::from(v);
    }
    sum.is_multiple_of(10)
}

/// Validates a China 18-digit resident ID number per GB 11643-1999 (ISO 7064 Mod 11-2).
pub fn is_valid_cn_id(candidate: &str) -> bool {
    let bytes = candidate.as_bytes();
    if bytes.len() != 18 {
        return false;
    }
    if !bytes[..17].iter().all(|b| b.is_ascii_digit()) {
        return false;
    }
    // Validate birth date YYYYMMDD.
    let year = candidate[6..10].parse::<i32>().ok();
    let month = candidate[10..12].parse::<u32>().ok();
    let day = candidate[12..14].parse::<u32>().ok();
    match (year, month, day) {
        (Some(y), Some(m), Some(d)) if NaiveDate::from_ymd_opt(y, m, d).is_some() => {}
        _ => return false,
    }

    const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CHECK_CODES: [u8; 11] = *b"10X98765432";

    let sum: u32 = bytes[..17]
        .iter()
        .zip(WEIGHTS.iter())
        .map(|(&b, &w)| u32::from(b - b'0') * w)
        .sum();
    let expected = CHECK_CODES[(sum % 11) as usize];
    bytes[17].to_ascii_uppercase() == expected
}

fn count_digits(s: &str) -> usize {
    s.bytes().filter(|b| b.is_ascii_digit()).count()
}

fn is_valid_cn_phone(s: &str) -> bool {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    match digits.len() {
        11 => digits.starts_with('1'),
        13 => digits.starts_with("861"),
        15 => digits.starts_with("00861"),
        _ => false,
    }
}

fn is_valid_e164_phone(s: &str) -> bool {
    s.starts_with('+') && (7..=15).contains(&count_digits(s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_types::CustomRule;

    fn detect_kinds(cfg: &RedactConfig, text: &str) -> Vec<(String, String)> {
        let det = CompiledDetectors::compile(cfg).expect("compile");
        det.detect(text)
            .into_iter()
            .map(|d| (d.kind, text[d.start..d.end].to_string()))
            .collect()
    }

    #[test]
    fn detects_all_builtin_secret_types() {
        let cfg = RedactConfig::default();

        let openai_proj = "sk-proj-AbCdEf1234567890GhIjKlMnOp";
        let openai_legacy = "sk-1234567890abcdefghij1234567890";
        let anthropic = "sk-ant-api03-AbCdEf1234567890GhIjKlMnOpQrSt";
        let google = format!("AIza{}", "0123456789AbCdEfGhIjKlMnOpQrStUvWx_");
        let gh_classic = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6");
        let gh_pat = format!("github_pat_{}", "11ABCDEFG0_aBcDeFgHiJkLmNoPqRsTuVwXyZ");
        let aws = "AKIAIOSFODNN7EXAMPLE";
        let slack = format!("xoxb-{}", "1234567890-1234567890-AbCdEfGhIjKl");
        let stripe = format!("sk_live_{}", "51AbCdEfGhIjKlMnOpQrStUv");
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4ifQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAtest\n-----END RSA PRIVATE KEY-----";
        let url_cred = "https://admin:s3cr3tPass@db.example.org:5432/app";
        let bearer = "Authorization: Bearer opaqueToken9876543210xyz";
        let pwd = "password=MyS3cr3t!P@ssw0rd";

        let cases = vec![
            (openai_proj, "OPENAI_KEY", openai_proj),
            (openai_legacy, "OPENAI_KEY", openai_legacy),
            (anthropic, "ANTHROPIC_KEY", anthropic),
            (google.as_str(), "GOOGLE_KEY", google.as_str()),
            (gh_classic.as_str(), "GITHUB_TOKEN", gh_classic.as_str()),
            (gh_pat.as_str(), "GITHUB_TOKEN", gh_pat.as_str()),
            (aws, "AWS_KEY", aws),
            (slack.as_str(), "SLACK_TOKEN", slack.as_str()),
            (stripe.as_str(), "STRIPE_KEY", stripe.as_str()),
            (jwt, "JWT", jwt),
            (pem, "PRIVATE_KEY", pem),
            (url_cred, "URL_CREDENTIAL", "admin:s3cr3tPass"),
            (bearer, "BEARER_TOKEN", "opaqueToken9876543210xyz"),
            (pwd, "SECRET_ASSIGNMENT", "MyS3cr3t!P@ssw0rd"),
        ];

        for (input, expected_kind, expected_raw) in cases {
            let found = detect_kinds(&cfg, input);
            assert_eq!(
                found,
                vec![(expected_kind.to_string(), expected_raw.to_string())],
                "failed for input: {input}"
            );
        }

        // Priority checks: specific token types beat generic Bearer/assignment wrappers.
        let bearer_openai = format!("Authorization: Bearer {openai_proj}");
        assert_eq!(
            detect_kinds(&cfg, &bearer_openai),
            vec![("OPENAI_KEY".to_string(), openai_proj.to_string())]
        );
        let assign_anthropic = format!("api_key={anthropic}");
        assert_eq!(
            detect_kinds(&cfg, &assign_anthropic),
            vec![("ANTHROPIC_KEY".to_string(), anthropic.to_string())]
        );

        // Quoted assignment and low-entropy non-secrets.
        assert_eq!(
            detect_kinds(&cfg, r#"password="Tr0ub4dor!99""#),
            vec![("SECRET_ASSIGNMENT".to_string(), "Tr0ub4dor!99".to_string())]
        );
        assert!(detect_kinds(&cfg, "password=changeme").is_empty());
        assert!(detect_kinds(&cfg, "password=aaaaaaaaaaaa").is_empty());
        assert!(detect_kinds(&cfg, "password=${DB_PASSWORD}").is_empty());
        assert!(detect_kinds(&cfg, "password=my_secret_var").is_empty());
        assert!(detect_kinds(&cfg, "https://user@example.com/path").is_empty());
        assert!(detect_kinds(&cfg, "https://example.com/a:b@c").is_empty());
    }

    #[test]
    fn cjk_adjacent_ascii_tokens_and_emails_and_pure_cjk_passwords() {
        let cfg = RedactConfig::default();

        let anthropic = "sk-ant-api03-AbCdEf1234567890GhIjKlMnOpQrSt";
        let email = "alice@acme.com";
        assert_eq!(
            detect_kinds(&cfg, &format!("请把{anthropic}放在这里")),
            vec![("ANTHROPIC_KEY".to_string(), anthropic.to_string())]
        );
        assert_eq!(
            detect_kinds(&cfg, &format!("联系{email}谢谢")),
            vec![("EMAIL".to_string(), email.to_string())]
        );

        // Pure-CJK password assignment has zero ASCII character classes but is still redacted.
        assert_eq!(
            detect_kinds(&cfg, "密码：机密口令测试"),
            vec![(
                "SECRET_ASSIGNMENT".to_string(),
                "机密口令测试".to_string()
            )]
        );

        // Unquoted assignment values stop before closing delimiters.
        assert_eq!(
            detect_kinds(&cfg, "f(PASSWORD=Abcd1234)"),
            vec![(
                "SECRET_ASSIGNMENT".to_string(),
                "Abcd1234".to_string()
            )]
        );
    }

    #[test]
    fn detects_pii_with_strict_validation_and_rfc2606_skips() {
        let cfg = RedactConfig::default();

        // Emails: real vs RFC 2606 / local domains.
        let email_text = "Real: alice@acme.co, Skip: bob@example.com carol@sub.example.org \
                          dave@example.net eve@foo.test frank@bar.invalid grace@app.localhost pkg@1.2.3";
        assert_eq!(
            detect_kinds(&cfg, email_text),
            vec![("EMAIL".to_string(), "alice@acme.co".to_string())]
        );

        // Credit cards: Luhn-valid vs Luhn-invalid vs all zeros vs embedded in longer number.
        let valid_card = "4532 0151 1283 0366";
        let valid_card_dash = "4111-1111-1111-1111";
        let invalid_card = "4532 0151 1283 0367";
        let all_zeros = "0000 0000 0000 0000";
        let twenty_digits = "12345678901234567890";
        assert_eq!(
            detect_kinds(&cfg, &format!("card {valid_card} ok")),
            vec![("CREDIT_CARD".to_string(), valid_card.to_string())]
        );
        assert_eq!(
            detect_kinds(&cfg, &format!("card {valid_card_dash} ok")),
            vec![("CREDIT_CARD".to_string(), valid_card_dash.to_string())]
        );
        assert!(detect_kinds(&cfg, invalid_card).is_empty());
        assert!(detect_kinds(&cfg, all_zeros).is_empty());
        assert!(detect_kinds(&cfg, twenty_digits).is_empty());

        // CN 18-digit ID: valid GB 11643-1999 checksum vs bad checksum vs bad calendar date.
        let valid_cn_id = "11010519491231002X";
        let valid_cn_id_lower = "11010519491231002x";
        let invalid_cn_id = "110105194912310021";
        let invalid_date_cn_id = "110105199902300028";
        assert_eq!(
            detect_kinds(&cfg, &format!("身份证{valid_cn_id}结束")),
            vec![("CN_ID".to_string(), valid_cn_id.to_string())]
        );
        assert_eq!(
            detect_kinds(&cfg, &format!("id={valid_cn_id_lower}")),
            vec![("CN_ID".to_string(), valid_cn_id_lower.to_string())]
        );
        assert!(detect_kinds(&cfg, invalid_cn_id).is_empty());
        assert!(detect_kinds(&cfg, invalid_date_cn_id).is_empty());

        // Phones: CN mobile (with CJK context) and E.164 international.
        assert_eq!(
            detect_kinds(&cfg, "手机13800138000"),
            vec![("PHONE".to_string(), "13800138000".to_string())]
        );
        assert_eq!(
            detect_kinds(&cfg, "call +86 138 0013 8000 now"),
            vec![("PHONE".to_string(), "+86 138 0013 8000".to_string())]
        );
        assert_eq!(
            detect_kinds(&cfg, "tel:+1-415-555-2671"),
            vec![("PHONE".to_string(), "+1-415-555-2671".to_string())]
        );
        // Word/math boundaries prevent false positives.
        assert!(detect_kinds(&cfg, "order_13800138000").is_empty());
        assert!(detect_kinds(&cfg, "1+4155552671").is_empty());
        assert!(detect_kinds(&cfg, "2026-12-28").is_empty());
    }

    #[test]
    fn custom_rules_terms_allowlist_and_placeholder_skip() {
        let cfg = RedactConfig {
            custom_terms: vec!["ProjectApollo".into(), "ProjectApollo X".into()],
            custom_regexes: vec![
                CustomRule {
                    name: "internal_id".into(),
                    pattern: r"INT-[0-9]{6}".into(),
                    prefix: None,
                    kind: "internal_id".into(),
                    enabled: true,
                },
                CustomRule {
                    name: "disabled_bad".into(),
                    pattern: r"([unclosed".into(),
                    prefix: None,
                    kind: "bad".into(),
                    enabled: false,
                },
            ],
            never_redact: vec!["allow@corp.io".into()],
            ..RedactConfig::default()
        };

        let text = "ProjectApollo X uses INT-123456, allow@corp.io, \
                    and Authorization: Bearer {{PICA_OPENAI_KEY_deadbeef}}";
        assert_eq!(
            detect_kinds(&cfg, text),
            vec![
                ("CUSTOM_TERM".to_string(), "ProjectApollo X".to_string()),
                ("INTERNAL_ID".to_string(), "INT-123456".to_string()),
            ]
        );
    }

    #[test]
    fn invalid_enabled_custom_regex_fails_closed() {
        let cfg = RedactConfig {
            custom_regexes: vec![CustomRule {
                name: "broken".into(),
                pattern: r"(unclosed".into(),
                prefix: None,
                kind: "secret".into(),
                enabled: true,
            }],
            ..RedactConfig::default()
        };
        let err = match CompiledDetectors::compile(&cfg) {
            Ok(_) => panic!("expected invalid custom regex error"),
            Err(e) => e,
        };
        assert!(matches!(err, RedactError::EngineFailure(_)));
    }

    #[test]
    fn detects_private_ips_and_skips_loopback_docs_and_false_positives() {
        let cfg = RedactConfig::default();

        // RFC1918, CGNAT, and context boundaries.
        let positives = [
            ("10.0.0.1", "10.0.0.1"),
            ("host=10.255.255.254 port=22", "10.255.255.254"),
            ("172.16.0.1", "172.16.0.1"),
            ("172.31.255.254", "172.31.255.254"),
            ("http://192.168.1.42/api", "192.168.1.42"),
            ("192.168.1.42:8080", "192.168.1.42"),
            ("100.64.0.1", "100.64.0.1"),
            ("100.127.255.254", "100.127.255.254"),
            ("192.168.1.10.", "192.168.1.10"),
            ("10.0.1.10/24", "10.0.1.10"),
        ];
        for (input, expected) in positives {
            assert_eq!(
                detect_kinds(&cfg, input),
                vec![("PRIVATE_IP".to_string(), expected.to_string())],
                "expected private IP for input: {input}"
            );
        }

        // Explicit skips: loopback, documentation, unspecified/broadcast, public,
        // non-RFC1918 ranges, version numbers, dotted continuations, invalid octets.
        let negatives = [
            "127.0.0.1",
            "127.255.255.254",
            "192.0.2.1",
            "198.51.100.20",
            "203.0.113.5",
            "0.0.0.0",
            "255.255.255.255",
            "8.8.8.8",
            "1.1.1.1",
            "10.0.1",
            "1.192.168.1.1",
            "192.168.1.1.2",
            "172.15.255.255",
            "172.32.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "198.18.0.1",
            "10.0.1.256",
            "10.0.01.1",
            "v10.0.1.1",
            "10.0.1.1a",
            "10.0.1.1_net",
        ];
        for input in negatives {
            assert!(
                detect_kinds(&cfg, input).is_empty(),
                "unexpected detection for input: {input}"
            );
        }

        // Disabled when detect_private_ips is false.
        let disabled = RedactConfig {
            detect_private_ips: false,
            ..RedactConfig::default()
        };
        assert!(detect_kinds(&disabled, "192.168.1.1").is_empty());
    }

    #[test]
    fn detects_personal_file_paths_and_skips_system_paths() {
        // Off by default in RedactConfig::default().
        assert!(detect_kinds(
            &RedactConfig::default(),
            "/Users/alice/Documents/passwords.txt"
        )
        .is_empty());

        let cfg = RedactConfig {
            detect_file_paths: true,
            ..RedactConfig::default()
        };

        let positives = [
            (
                "cat /Users/alice/Documents/passwords.txt",
                "/Users/alice/Documents/passwords.txt",
            ),
            ("read /home/bob/.ssh/id_rsa now", "/home/bob/.ssh/id_rsa"),
            (
                r"C:\Users\carol\Desktop\notes.txt",
                r"C:\Users\carol\Desktop\notes.txt",
            ),
            (
                "file:///Users/dave/Desktop/a.txt",
                "/Users/dave/Desktop/a.txt",
            ),
            ("C:/Users/erin/work/secret.env", "C:/Users/erin/work/secret.env"),
            ("info: /Users/alice.", "/Users/alice"),
            ("info: /home/bob!", "/home/bob"),
            ("path=/Users/john.doe/app", "/Users/john.doe/app"),
        ];
        for (input, expected) in positives {
            assert_eq!(
                detect_kinds(&cfg, input),
                vec![("FILE_PATH".to_string(), expected.to_string())],
                "expected file path for input: {input}"
            );
        }

        let negatives = [
            "/usr/bin/python3",
            "/tmp/secret.txt",
            "/var/log/app.log",
            "/etc/passwd",
            "/Users/",
            "/Users/./foo",
            "/Users/../foo",
            "/Users/Shared/notes.txt",
            "/Users/$USER/secret",
            "/Users/<username>/secret",
            "https://example.com/Users/alice/file",
            "foo/Users/alice/file",
            "fooC:\\Users\\alice\\file",
        ];
        for input in negatives {
            assert!(
                detect_kinds(&cfg, input).is_empty(),
                "unexpected detection for input: {input}"
            );
        }
    }

    #[test]
    fn detects_internal_domains_and_excludes_rfc2606() {
        let cfg = RedactConfig::default();

        let positives = [
            ("db.internal", "db.internal"),
            ("api.corp", "api.corp"),
            ("nas.lan", "nas.lan"),
            ("router.home.arpa", "router.home.arpa"),
            ("printer.lab.home.arpa", "printer.lab.home.arpa"),
            ("connect to db.internal.", "db.internal"),
            ("host: API.INTERNAL", "API.INTERNAL"),
            ("foo-bar.corp:443", "foo-bar.corp"),
        ];
        for (input, expected) in positives {
            assert_eq!(
                detect_kinds(&cfg, input),
                vec![("INTERNAL_DOMAIN".to_string(), expected.to_string())],
                "expected internal domain for input: {input}"
            );
        }

        let negatives = [
            "foo.localhost",
            "bar.test",
            "baz.example",
            "qux.invalid",
            "sub.example.com",
            "alice@example.com",
            "foo.internal.example.com",
            "db.internal.com",
            "internal",
            "corp",
            "lan",
            "home.arpa",
            "google.com",
        ];
        for input in negatives {
            assert!(
                detect_kinds(&cfg, input).is_empty(),
                "unexpected detection for input: {input}"
            );
        }

        // Active when either detect_pii or detect_private_ips is true.
        let private_only = RedactConfig {
            detect_pii: false,
            detect_private_ips: true,
            ..RedactConfig::default()
        };
        assert_eq!(
            detect_kinds(&private_only, "db.internal"),
            vec![("INTERNAL_DOMAIN".to_string(), "db.internal".to_string())]
        );

        let both_off = RedactConfig {
            detect_pii: false,
            detect_private_ips: false,
            ..RedactConfig::default()
        };
        assert!(detect_kinds(&both_off, "db.internal").is_empty());
    }

    #[test]
    fn detects_ssh_public_keys_and_standalone_bearer_tokens() {
        let cfg = RedactConfig::default();

        let ed25519 =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
        let rsa = format!(
            "ssh-rsa {}{}",
            "AAAAB3NzaC1yc2EAAAADAQABAAABAQDD",
            "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"
        );
        let ecdsa = format!(
            "ssh-ecdsa {}{}=",
            "AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBB",
            "Qabcdefghijklmnopqrstuvwxyz0123456789"
        );
        for key in [ed25519, rsa.as_str(), ecdsa.as_str()] {
            let input = format!("key: {key} alice@example.com");
            assert_eq!(
                detect_kinds(&cfg, &input),
                vec![("SSH_PUBLIC_KEY".to_string(), key.to_string())],
                "failed for key: {key}"
            );
        }
        assert!(detect_kinds(&cfg, "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5").is_empty());

        // Standalone Bearer token without Authorization prefix.
        let standalone_token = "opaqueToken9876543210xyz";
        assert_eq!(
            detect_kinds(&cfg, &format!("use Bearer {standalone_token} now")),
            vec![(
                "BEARER_TOKEN".to_string(),
                standalone_token.to_string()
            )]
        );
        assert_eq!(
            detect_kinds(&cfg, &format!("Authorization: Bearer {standalone_token}")),
            vec![(
                "BEARER_TOKEN".to_string(),
                standalone_token.to_string()
            )]
        );

        // Reject short, low-entropy, and placeholder/example Bearer tokens.
        assert!(detect_kinds(&cfg, "Bearer shortToken123").is_empty());
        assert!(detect_kinds(&cfg, "Bearer aaaaaaaaaaaaaaaaaaaaaaaaaaaa").is_empty());
        assert!(detect_kinds(&cfg, "Bearer example_token_1234567890abcd").is_empty());
        assert!(detect_kinds(&cfg, "Bearer your_api_token_1234567890abc").is_empty());
        assert!(detect_kinds(&cfg, "Bearer {{PICA_BEARER_deadbeef}}").is_empty());

        // Disabled when detect_secrets is false.
        let disabled = RedactConfig {
            detect_secrets: false,
            ..RedactConfig::default()
        };
        assert!(detect_kinds(&disabled, ed25519).is_empty());
        assert!(detect_kinds(&disabled, &format!("Bearer {standalone_token}")).is_empty());
    }

    #[test]
    fn custom_rule_prefix_validation_and_kind_normalization() {
        let cfg = RedactConfig {
            custom_regexes: vec![
                CustomRule {
                    name: "acme_prefix".into(),
                    pattern: String::new(),
                    prefix: Some("ACME-".into()),
                    kind: "acme-key!".into(),
                    enabled: true,
                },
                CustomRule {
                    name: "empty_kind".into(),
                    pattern: String::new(),
                    prefix: Some("BETA_".into()),
                    kind: "---".into(),
                    enabled: true,
                },
                CustomRule {
                    name: "blank_kind".into(),
                    pattern: String::new(),
                    prefix: Some("GAMMA:".into()),
                    kind: String::new(),
                    enabled: true,
                },
            ],
            ..RedactConfig::default()
        };

        let text = "a=ACME-key_123456 b=ACME-1234567890abcdef c=ACME-abc \
                    d=BETA_1234567890 e=GAMMA:abcdefgh12345";
        assert_eq!(
            detect_kinds(&cfg, text),
            vec![
                ("ACME_KEY".to_string(), "ACME-key_123456".to_string()),
                (
                    "ACME_KEY".to_string(),
                    "ACME-1234567890abcdef".to_string()
                ),
                ("CUSTOM".to_string(), "BETA_1234567890".to_string()),
                ("CUSTOM".to_string(), "GAMMA:abcdefgh12345".to_string()),
            ]
        );

        // Prefix length bounds: < 3 or > 64 must fail closed.
        for bad_prefix in ["ab", "a", &"x".repeat(65)] {
            let bad_cfg = RedactConfig {
                custom_regexes: vec![CustomRule {
                    name: "bad_prefix".into(),
                    pattern: String::new(),
                    prefix: Some(bad_prefix.to_string()),
                    kind: "custom".into(),
                    enabled: true,
                }],
                ..RedactConfig::default()
            };
            assert!(matches!(
                CompiledDetectors::compile(&bad_cfg),
                Err(RedactError::EngineFailure(_))
            ));
        }

        // Empty/whitespace-only pattern with no effective prefix fails closed.
        for empty_pattern in ["", "   "] {
            let bad_cfg = RedactConfig {
                custom_regexes: vec![CustomRule {
                    name: "empty_pattern".into(),
                    pattern: empty_pattern.into(),
                    prefix: None,
                    kind: "custom".into(),
                    enabled: true,
                }],
                ..RedactConfig::default()
            };
            assert!(matches!(
                CompiledDetectors::compile(&bad_cfg),
                Err(RedactError::EngineFailure(_))
            ));
        }

        // Whitespace-only prefix falls back to pattern; empty pattern fails closed.
        let whitespace_prefix_cfg = RedactConfig {
            custom_regexes: vec![CustomRule {
                name: "ws_prefix".into(),
                pattern: String::new(),
                prefix: Some("   ".into()),
                kind: "custom".into(),
                enabled: true,
            }],
            ..RedactConfig::default()
        };
        assert!(matches!(
            CompiledDetectors::compile(&whitespace_prefix_cfg),
            Err(RedactError::EngineFailure(_))
        ));

        // Disabled invalid rule is ignored.
        let disabled_cfg = RedactConfig {
            custom_regexes: vec![CustomRule {
                name: "disabled".into(),
                pattern: String::new(),
                prefix: Some("ab".into()),
                kind: "custom".into(),
                enabled: false,
            }],
            ..RedactConfig::default()
        };
        assert!(CompiledDetectors::compile(&disabled_cfg).is_ok());
    }

    #[test]
    fn never_redact_supports_exact_domain_and_glob_allowlists() {
        // Domain exemption with `acme.com` and `@acme.com`.
        let domain_cfg = RedactConfig {
            never_redact: vec!["acme.com".into()],
            ..RedactConfig::default()
        };
        assert!(detect_kinds(&domain_cfg, "alice@acme.com").is_empty());
        assert!(detect_kinds(&domain_cfg, "bob@sub.acme.com").is_empty());
        assert!(detect_kinds(&domain_cfg, "ALICE@ACME.COM").is_empty());
        assert_eq!(
            detect_kinds(&domain_cfg, "alice@notacme.com"),
            vec![("EMAIL".to_string(), "alice@notacme.com".to_string())]
        );
        assert_eq!(
            detect_kinds(&domain_cfg, "alice@acme.org"),
            vec![("EMAIL".to_string(), "alice@acme.org".to_string())]
        );

        // Domain exemption and email matching are case-insensitive.
        let upper_acme_email = format!("{}{}{}", "ALICE", "@", "ACME.COM");
        assert!(detect_kinds(&domain_cfg, &upper_acme_email).is_empty());
        let upper_other_email = format!("{}{}{}", "ALICE", "@", "NOTACME.COM");
        assert_eq!(
            detect_kinds(&domain_cfg, &upper_other_email),
            vec![("EMAIL".to_string(), upper_other_email.clone())]
        );

        let at_domain_cfg = RedactConfig {
            never_redact: vec!["@acme.com".into()],
            ..RedactConfig::default()
        };
        assert!(detect_kinds(&at_domain_cfg, "alice@acme.com").is_empty());
        assert!(detect_kinds(&at_domain_cfg, "alice@ACME.com").is_empty());
        assert_eq!(
            detect_kinds(&at_domain_cfg, "alice@other.org"),
            vec![("EMAIL".to_string(), "alice@other.org".to_string())]
        );

        // Subdomain exemption for internal domains via domain rule.
        let internal_cfg = RedactConfig {
            never_redact: vec!["sub.internal".into(), "@corp.lan".into()],
            ..RedactConfig::default()
        };
        assert!(detect_kinds(&internal_cfg, "api.sub.internal").is_empty());
        assert!(detect_kinds(&internal_cfg, "db.corp.lan").is_empty());
        assert_eq!(
            detect_kinds(&internal_cfg, "other.internal"),
            vec![(
                "INTERNAL_DOMAIN".to_string(),
                "other.internal".to_string()
            )]
        );

        // Email glob exemption.
        let email_glob_cfg = RedactConfig {
            never_redact: vec!["*@acme.com".into()],
            ..RedactConfig::default()
        };
        assert!(detect_kinds(&email_glob_cfg, "alice@acme.com").is_empty());
        assert!(detect_kinds(&email_glob_cfg, "ALICE@ACME.COM").is_empty());
        assert_eq!(
            detect_kinds(&email_glob_cfg, "alice@badacme.com"),
            vec![("EMAIL".to_string(), "alice@badacme.com".to_string())]
        );

        // Precision glob wildcards: `192.168.1.*` and `sk-test-*`.
        let glob_cfg = RedactConfig {
            never_redact: vec!["192.168.1.*".into(), "sk-test-*".into()],
            ..RedactConfig::default()
        };
        assert!(detect_kinds(&glob_cfg, "192.168.1.1").is_empty());
        assert!(detect_kinds(&glob_cfg, "host 192.168.1.254 up").is_empty());
        assert_eq!(
            detect_kinds(&glob_cfg, "192.168.10.1"),
            vec![("PRIVATE_IP".to_string(), "192.168.10.1".to_string())]
        );
        assert_eq!(
            detect_kinds(&glob_cfg, "10.0.0.1"),
            vec![("PRIVATE_IP".to_string(), "10.0.0.1".to_string())]
        );
        let test_key = format!("sk-test-{}", "abcdefghij1234567890");
        let prod_key = format!("sk-proj-{}", "abcdefghij1234567890");
        assert!(detect_kinds(&glob_cfg, &test_key).is_empty());
        assert_eq!(
            detect_kinds(&glob_cfg, &prod_key),
            vec![("OPENAI_KEY".to_string(), prod_key.clone())]
        );

        // Exact case-sensitive match for non-email/domain terms.
        let exact_cfg = RedactConfig {
            custom_terms: vec!["ProjectApollo".into(), "projectapollo".into()],
            never_redact: vec!["ProjectApollo".into()],
            ..RedactConfig::default()
        };
        assert_eq!(
            detect_kinds(&exact_cfg, "ProjectApollo and projectapollo"),
            vec![("CUSTOM_TERM".to_string(), "projectapollo".to_string())]
        );

        // Exact case-insensitive match for emails/domains.
        let exact_email_cfg = RedactConfig {
            never_redact: vec!["Alice@Acme.com".into()],
            ..RedactConfig::default()
        };
        assert!(detect_kinds(&exact_email_cfg, "alice@acme.com").is_empty());
        assert!(detect_kinds(&exact_email_cfg, "ALICE@ACME.COM").is_empty());
        assert_eq!(
            detect_kinds(&exact_email_cfg, "bob@acme.com"),
            vec![("EMAIL".to_string(), "bob@acme.com".to_string())]
        );
    }

    #[test]
    fn json_quoted_keys_short_auth_bearer_and_db_url_credentials() {
        let cfg = RedactConfig::default();

        // JSON / object quoted-key secret assignments.
        let json_cases = [
            (r#"{"password": "MyS3cr3t!P@ssw0rd"}"#, "MyS3cr3t!P@ssw0rd"),
            (r#"{"api_key":"AbCdEfGh12345678"}"#, "AbCdEfGh12345678"),
            (r#"{'client_secret': 'S3cr3tVal!9876'}"#, "S3cr3tVal!9876"),
            (r#"{"access_token": "Tok3nValue!56789"}"#, "Tok3nValue!56789"),
        ];
        for (input, expected) in json_cases {
            assert_eq!(
                detect_kinds(&cfg, input),
                vec![("SECRET_ASSIGNMENT".to_string(), expected.to_string())],
                "failed for json input: {input}"
            );
        }

        // Authorization: Bearer accepts 16..=23 char high-entropy tokens.
        let tok16 = "AbCd1234EfGh5678";
        assert_eq!(tok16.len(), 16);
        assert_eq!(
            detect_kinds(&cfg, &format!("Authorization: Bearer {tok16}")),
            vec![("BEARER_TOKEN".to_string(), tok16.to_string())]
        );
        let tok23 = "AbCd1234EfGh5678IjKl90X";
        assert_eq!(tok23.len(), 23);
        assert_eq!(
            detect_kinds(&cfg, &format!("Authorization: Bearer {tok23}")),
            vec![("BEARER_TOKEN".to_string(), tok23.to_string())]
        );
        // Standalone Bearer still enforces >= 24 chars.
        assert!(detect_kinds(&cfg, &format!("Bearer {tok16}")).is_empty());

        // Database / message-broker / FTP URL credentials, including empty username.
        let url_cases = [
            ("postgres://app:DbPass99!@db.example.org:5432/prod", "app:DbPass99!"),
            ("postgresql://svc:S3cr3t!1@pg.example.org/app", "svc:S3cr3t!1"),
            ("mysql://root:R00tPass!@mysql.example.org:3306/db", "root:R00tPass!"),
            ("mariadb://user:M4riaPass@db.example.org/db", "user:M4riaPass"),
            ("mongodb://admin:M0ngoPass@mongo.example.org/app", "admin:M0ngoPass"),
            ("mongodb+srv://admin:SrvPass99@cluster.example.org/app", "admin:SrvPass99"),
            ("redis://:MyR3disPass@10.0.0.5:6379/0", ":MyR3disPass"),
            ("rediss://default:TlsRedis9@cache.example.org:6380", "default:TlsRedis9"),
            ("amqp://mq:BrokerPass@mq.example.org:5672/vh", "mq:BrokerPass"),
            ("amqps://mq:TlsBroker9@mq.example.org:5671/vh", "mq:TlsBroker9"),
            ("ftp://alice:FtpPass99@files.example.org/pub", "alice:FtpPass99"),
            ("sftp://deploy:SftpPass9@files.example.org/var", "deploy:SftpPass9"),
        ];
        for (input, expected_cred) in url_cases {
            let found = detect_kinds(&cfg, input);
            assert!(
                found.iter().any(|(k, v)| k == "URL_CREDENTIAL" && v == expected_cred),
                "expected URL_CREDENTIAL '{expected_cred}' for '{input}', got {found:?}"
            );
        }
    }

    #[test]
    fn validate_custom_regex_and_placeholder_max_kind_len() {
        assert!(validate_custom_regex(r"INT-[0-9]{6}").is_ok());
        assert!(validate_custom_regex("").is_err());
        assert!(validate_custom_regex("   ").is_err());
        assert!(validate_custom_regex(r"[unclosed").is_err());

        // Placeholder with exact MAX_KIND_LEN (24) is protected; 25 is NOT treated as placeholder.
        let kind_24 = "A".repeat(MAX_KIND_LEN);
        let kind_25 = "A".repeat(MAX_KIND_LEN + 1);
        let secret = "sk-proj-AbCdEf1234567890GhIjKlMnOp";
        let valid_ph = format!("{{{{PICA_{kind_24}_deadbeef}}}}");
        assert_eq!(valid_ph.len(), crate::session::MAX_PLACEHOLDER_LEN);
        let det = CompiledDetectors::compile(&RedactConfig::default()).expect("compile");
        assert!(det.placeholder_re.is_match(&valid_ph));
        let overlong_ph = format!("{{{{PICA_{kind_25}_deadbeef}}}}");
        assert!(!det.placeholder_re.is_match(&overlong_ph));
        assert!(det.detect(&format!("Bearer {valid_ph}")).is_empty());
        assert_eq!(
            detect_kinds(&RedactConfig::default(), &format!("key={secret}")),
            vec![("OPENAI_KEY".to_string(), secret.to_string())]
        );
    }
}
