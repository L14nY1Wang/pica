//! Read-only discovery and metadata-only parsing of local coding-agent session logs.
//!
//! Scans well-known local session directories across 7 coding agents (`omp`, `agy-cli`, `agy`,
//! `claude-code`, `codex`, `gemini-cli`, and `opencode`) and extracts strictly usage metadata
//! (timestamps, normalized provider/model IDs, token counts, estimated/explicit cost, latency,
//! and session IDs). Never reads, stores, or logs user prompts, message text, or secrets.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::db::{LocalSessionCallRow, LocalSessionFileRow, UsageDb};
use crate::error::Result;
use crate::presets::{estimate_cost_usd, lookup_model_info};
use crate::types::{AppConfig, ModelInfo, ProviderConfig, ProviderKind};

const MAX_WALK_DEPTH: usize = 6;
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_JSON_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_JSONL_FILE_BYTES: u64 = 128 * 1024 * 1024;
const READER_BUF_CAPACITY: usize = 64 * 1024;
const SYNC_BATCH_CHUNK_SIZE: usize = 50;
const MIN_VALID_EPOCH_SECS: i64 = 1_577_836_800; // 2020-01-01T00:00:00Z
const MAX_FUTURE_EPOCH_DRIFT_SECS: i64 = 86_400; // +1 day

const OMP_DURATION_KEYS: &[&str] = &[
    "durationMs",
    "duration_ms",
    "duration",
    "latencyMs",
    "latency_ms",
];
const OMP_TTFT_KEYS: &[&str] = &["ttft", "ttftMs", "ttft_ms"];

/// A discovered local coding-agent session file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSessionFile {
    pub path: PathBuf,
    pub agent_id: String,
    pub mtime_ns: i64,
    pub size_bytes: u64,
}

/// Normalized per-call usage metadata parsed from a local coding-agent session file.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedLocalCall {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub agent_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
    pub latency_ms: u64,
    pub ttft_ms: Option<u64>,
    pub session_id: Option<String>,
    pub via_pica: bool,
}

/// Summary of an incremental local coding-agent session sync pass into [`UsageDb`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSessionSyncReport {
    pub discovered_files: usize,
    pub scanned_files: usize,
    pub skipped_unchanged: usize,
    pub deleted_files: usize,
    pub calls_upserted: usize,
    pub duration_ms: u64,
}

/// Incrementally discovers local coding-agent session files under `home_dir`, parses only
/// files whose `(mtime_ns, size_bytes)` changed since the last scan, prunes deleted files,
/// and commits updates in chunked SQLite batch transactions so concurrent readers/writers
/// are not starved.
pub fn sync_local_sessions_into_db(
    db: &UsageDb,
    home_dir: &Path,
    config: &AppConfig,
) -> Result<LocalSessionSyncReport> {
    let started = Instant::now();
    let discovered = discover_local_session_files(home_dir);
    let existing = db.list_local_session_files()?;

    let retention_cutoff = config
        .gateway
        .usage_retention_days
        .filter(|&days| days > 0)
        .map(|days| Utc::now() - Duration::days(i64::from(days.min(36_500))));

    let mut seen_paths = HashSet::with_capacity(discovered.len());
    let mut updates: Vec<(LocalSessionFileRow, Vec<LocalSessionCallRow>)> =
        Vec::with_capacity(SYNC_BATCH_CHUNK_SIZE);
    let mut skipped_unchanged = 0usize;
    let mut scanned_files = 0usize;
    let mut calls_upserted = 0usize;

    for file in &discovered {
        let path_str = file.path.to_string_lossy().to_string();
        seen_paths.insert(path_str.clone());

        if let Some(&(prev_mtime, prev_size)) = existing.get(&path_str) {
            if prev_mtime == file.mtime_ns && prev_size == file.size_bytes {
                skipped_unchanged += 1;
                continue;
            }
        }

        let parsed = parse_local_session_file(file, config);
        let file_row = LocalSessionFileRow {
            path: path_str.clone(),
            agent_id: file.agent_id.clone(),
            mtime_ns: file.mtime_ns,
            size_bytes: file.size_bytes,
        };
        let call_rows: Vec<LocalSessionCallRow> = parsed
            .into_iter()
            .filter(|c| retention_cutoff.is_none_or(|cutoff| c.ts >= cutoff))
            .map(|c| LocalSessionCallRow {
                id: c.id,
                source_file: path_str.clone(),
                ts: c.ts,
                agent_id: c.agent_id,
                provider_id: c.provider_id,
                model_id: c.model_id,
                input_tokens: c.input_tokens,
                output_tokens: c.output_tokens,
                cache_read_tokens: c.cache_read_tokens,
                cache_write_tokens: c.cache_write_tokens,
                reasoning_tokens: c.reasoning_tokens,
                cost_usd: c.cost_usd,
                latency_ms: c.latency_ms,
                ttft_ms: c.ttft_ms,
                session_id: c.session_id,
                via_pica: c.via_pica,
            })
            .collect();
        scanned_files += 1;
        updates.push((file_row, call_rows));

        if updates.len() >= SYNC_BATCH_CHUNK_SIZE {
            let (written, _) = db.replace_local_files_batch(&updates, &[])?;
            calls_upserted += written;
            updates.clear();
        }
    }

    let mut deleted_paths: Vec<String> = existing
        .keys()
        .filter(|path| !seen_paths.contains(*path))
        .cloned()
        .collect();
    deleted_paths.sort();

    let deleted_files = if updates.is_empty() && deleted_paths.is_empty() {
        0
    } else {
        let (written, deleted) = db.replace_local_files_batch(&updates, &deleted_paths)?;
        calls_upserted += written;
        deleted
    };

    Ok(LocalSessionSyncReport {
        discovered_files: discovered.len(),
        scanned_files,
        skipped_unchanged,
        deleted_files,
        calls_upserted,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

/// Discovers local session files across all 7 supported coding-agent layouts under `home_dir`.
///
/// Traversals are depth-bounded (`<= 6`), skip symlinks to avoid filesystem loops or escapes,
/// avoid double-scanning `transcript.jsonl` when `transcript_full.jsonl` exists for `agy` /
/// `agy-cli`, and return results deterministically sorted by `(agent_id, path)`.
pub fn discover_local_session_files(home_dir: &Path) -> Vec<DiscoveredSessionFile> {
    let mut files = Vec::new();

    // 1. omp: <home>/.omp/agent/sessions/**/*.jsonl
    let omp_root = home_dir.join(".omp").join("agent").join("sessions");
    discover_recursive(&omp_root, "omp", "jsonl", 0, &mut files);

    // 2. agy-cli: <home>/.gemini/antigravity-cli/brain/*/.system_generated/logs/transcript[_full].jsonl
    let agy_cli_root = home_dir
        .join(".gemini")
        .join("antigravity-cli")
        .join("brain");
    discover_agy_brain(&agy_cli_root, "agy-cli", &mut files);

    // 3. agy: <home>/.gemini/antigravity/brain/*/.system_generated/logs/transcript[_full].jsonl
    let agy_root = home_dir.join(".gemini").join("antigravity").join("brain");
    discover_agy_brain(&agy_root, "agy", &mut files);

    // 4. claude-code: <home>/.claude/projects/**/*.jsonl
    let claude_root = home_dir.join(".claude").join("projects");
    discover_recursive(&claude_root, "claude-code", "jsonl", 0, &mut files);

    // 5. codex: <home>/.codex/sessions/**/*.jsonl
    let codex_root = home_dir.join(".codex").join("sessions");
    discover_recursive(&codex_root, "codex", "jsonl", 0, &mut files);

    // 6. gemini-cli: <home>/.gemini/tmp/*/chats/session-*.{json,jsonl}
    let gemini_root = home_dir.join(".gemini").join("tmp");
    discover_gemini_cli(&gemini_root, &mut files);

    // 7. opencode: <home>/.local/share/opencode/storage/message/**/*.json
    let opencode_root = home_dir
        .join(".local")
        .join("share")
        .join("opencode")
        .join("storage")
        .join("message");
    discover_recursive(&opencode_root, "opencode", "json", 0, &mut files);

    files.sort_by(|a, b| {
        a.agent_id
            .cmp(&b.agent_id)
            .then_with(|| a.path.cmp(&b.path))
    });
    files
}

/// Parses usage metadata records from a discovered local coding-agent session file.
///
/// Corrupted JSON lines, oversized lines (> 8 MiB), and unreadable files are skipped gracefully.
pub fn parse_local_session_file(
    file: &DiscoveredSessionFile,
    config: &AppConfig,
) -> Vec<ParsedLocalCall> {
    match file.agent_id.as_str() {
        "omp" => parse_omp_jsonl(file, config),
        "agy-cli" | "agy" => parse_agy_transcript_jsonl(file, config),
        "claude-code" => parse_claude_jsonl(file, config),
        "codex" => parse_codex_jsonl(file, config),
        "gemini-cli" => parse_gemini_session(file, config),
        "opencode" => parse_opencode_json(file, config),
        _ => Vec::new(),
    }
}

/// Resolves USD cost for a parsed local call.
///
/// Uses `explicit_cost` when finite and strictly positive; otherwise looks up configured provider,
/// built-in preset, or offline model catalog pricing after normalizing effort suffixes
/// (`:max`/`:high`/etc. and `-minimal`/`-low`/`-medium`/`-high`/`-xhigh`/`-max`).
#[allow(clippy::too_many_arguments)]
pub fn resolve_call_cost(
    config: &AppConfig,
    provider_id: &str,
    model_id: &str,
    explicit_cost: Option<f64>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
) -> f64 {
    if let Some(cost) = explicit_cost.filter(|c| c.is_finite() && *c > 0.0) {
        return cost;
    }
    if input_tokens == 0 && output_tokens == 0 && cache_read_tokens == 0 && cache_write_tokens == 0
    {
        return 0.0;
    }

    let trimmed_model = model_id.trim();
    if trimmed_model.is_empty() {
        return 0.0;
    }

    // Respect explicit configured local providers or user-configured pricing first
    // (treating "google" and "gemini" as provider ID aliases).
    let configured_provider = find_configured_provider(config, provider_id);
    if let Some(provider) = configured_provider {
        if matches!(provider.kind, ProviderKind::Local) {
            return 0.0;
        }
        if let Some(found) = provider
            .models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(trimmed_model))
        {
            if has_nonzero_pricing(found) || found.user_modified {
                return estimate_cost_usd(
                    found,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                );
            }
        }
    }

    let lookup_provider_id = configured_provider
        .map(|p| p.id.as_str())
        .unwrap_or_else(|| {
            if provider_id.eq_ignore_ascii_case("google") {
                "gemini"
            } else {
                provider_id
            }
        });

    // Try progressively normalized candidates, preferring the first candidate with real pricing
    // so genuine model names ending in `-max` (e.g. `qwen3.8-max`) keep exact catalog pricing,
    // while effort-suffixed names (e.g. `gemini-4-neon-high`, `claude-sonnet-4:max`) resolve
    // cleanly to their base catalog model.
    let base = strip_pica_prefix(trimmed_model);
    let no_colon = strip_colon_effort(base);
    let no_dash_effort = strip_dash_effort(no_colon);

    let mut tried: [&str; 3] = [""; 3];
    let mut tried_len = 0usize;
    let mut fallback_info: Option<ModelInfo> = None;

    for candidate in [base, no_colon, no_dash_effort] {
        if candidate.is_empty() || tried[..tried_len].contains(&candidate) {
            continue;
        }
        if tried_len < tried.len() {
            tried[tried_len] = candidate;
            tried_len += 1;
        }

        if let Some(model_info) = lookup_model_info(config, lookup_provider_id, candidate) {
            if has_nonzero_pricing(&model_info) {
                return estimate_cost_usd(
                    &model_info,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                );
            }
            if fallback_info.is_none() {
                fallback_info = Some(model_info);
            }
        }
    }

    fallback_info
        .as_ref()
        .map(|info| {
            estimate_cost_usd(
                info,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
            )
        })
        .unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Discovery helpers
// ---------------------------------------------------------------------------

fn discover_recursive(
    dir: &Path,
    agent_id: &str,
    expected_ext: &str,
    depth: usize,
    out: &mut Vec<DiscoveredSessionFile>,
) {
    if depth > MAX_WALK_DEPTH || !is_non_symlink_dir(dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() && depth < MAX_WALK_DEPTH {
            discover_recursive(&path, agent_id, expected_ext, depth + 1, out);
        } else if ft.is_file() && has_extension_ci(&path, expected_ext) {
            push_if_regular_file(path, agent_id, out);
        }
    }
}

fn discover_agy_brain(brain_dir: &Path, agent_id: &str, out: &mut Vec<DiscoveredSessionFile>) {
    if !is_non_symlink_dir(brain_dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(brain_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let sys_gen = entry.path().join(".system_generated");
        if !is_non_symlink_dir(&sys_gen) {
            continue;
        }
        let logs_dir = sys_gen.join("logs");
        if !is_non_symlink_dir(&logs_dir) {
            continue;
        }
        let full_path = logs_dir.join("transcript_full.jsonl");
        if !push_if_regular_file(full_path, agent_id, out) {
            let fallback_path = logs_dir.join("transcript.jsonl");
            push_if_regular_file(fallback_path, agent_id, out);
        }
    }
}

fn discover_gemini_cli(tmp_dir: &Path, out: &mut Vec<DiscoveredSessionFile>) {
    if !is_non_symlink_dir(tmp_dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(tmp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let chats_dir = entry.path().join("chats");
        if !is_non_symlink_dir(&chats_dir) {
            continue;
        }
        let Ok(chat_entries) = fs::read_dir(&chats_dir) else {
            continue;
        };
        for chat_entry in chat_entries.flatten() {
            let Ok(cft) = chat_entry.file_type() else {
                continue;
            };
            if cft.is_symlink() || !cft.is_file() {
                continue;
            }
            let path = chat_entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if file_name.starts_with("session-")
                && (has_extension_ci(&path, "json") || has_extension_ci(&path, "jsonl"))
            {
                push_if_regular_file(path, "gemini-cli", out);
            }
        }
    }
}

fn is_non_symlink_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_dir())
        .unwrap_or(false)
}

fn push_if_regular_file(
    path: PathBuf,
    agent_id: &str,
    out: &mut Vec<DiscoveredSessionFile>,
) -> bool {
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    out.push(DiscoveredSessionFile {
        path,
        agent_id: agent_id.to_string(),
        mtime_ns: metadata_mtime_ns(&meta),
        size_bytes: meta.len(),
    });
    true
}

fn has_extension_ci(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
}

fn metadata_mtime_ns(meta: &fs::Metadata) -> i64 {
    match meta.modified() {
        Ok(modified) => match modified.duration_since(UNIX_EPOCH) {
            Ok(dur) => i64::try_from(dur.as_nanos()).unwrap_or(i64::MAX),
            Err(err) => i64::try_from(err.duration().as_nanos())
                .map(|v| -v)
                .unwrap_or(i64::MIN),
        },
        Err(_) => 0,
    }
}

// ---------------------------------------------------------------------------
// Bounded file / line reading
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundedLine {
    Line,
    Oversized,
    Eof,
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    buf.clear();
    let mut oversized = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if oversized {
                BoundedLine::Oversized
            } else if buf.is_empty() {
                BoundedLine::Eof
            } else {
                BoundedLine::Line
            });
        }

        let newline_pos = available.iter().position(|&b| b == b'\n');
        let take = match newline_pos {
            Some(pos) => pos + 1,
            None => available.len(),
        };

        if !oversized {
            if buf.len().saturating_add(take) <= max_bytes {
                buf.extend_from_slice(&available[..take]);
            } else {
                oversized = true;
                buf.clear();
            }
        }

        reader.consume(take);

        if newline_pos.is_some() {
            return Ok(if oversized {
                BoundedLine::Oversized
            } else {
                BoundedLine::Line
            });
        }
    }
}

fn for_each_jsonl_value(path: &Path, on_line: impl FnMut(usize, Value)) {
    for_each_jsonl_value_with_max_bytes(path, MAX_JSONL_FILE_BYTES, on_line);
}

fn for_each_jsonl_value_with_max_bytes(
    path: &Path,
    max_file_bytes: u64,
    mut on_line: impl FnMut(usize, Value),
) {
    let Ok(file) = File::open(path) else {
        return;
    };
    if let Ok(meta) = file.metadata() {
        if meta.len() > max_file_bytes {
            tracing::warn!(
                path = %path.display(),
                size_bytes = meta.len(),
                max_bytes = max_file_bytes,
                "skipping oversized local session jsonl file"
            );
            return;
        }
    }
    let mut reader = BufReader::with_capacity(READER_BUF_CAPACITY, file.take(max_file_bytes));
    let mut buf = Vec::with_capacity(4096);
    let mut line_no = 0usize;

    loop {
        match read_bounded_line(&mut reader, &mut buf, MAX_LINE_BYTES) {
            Ok(BoundedLine::Eof) | Err(_) => break,
            Ok(BoundedLine::Oversized) => {
                line_no = line_no.saturating_add(1);
                if buf.capacity() > 256 * 1024 {
                    buf.shrink_to(64 * 1024);
                }
            }
            Ok(BoundedLine::Line) => {
                line_no = line_no.saturating_add(1);
                let Ok(line_str) = std::str::from_utf8(&buf) else {
                    continue;
                };
                let trimmed = line_str.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    on_line(line_no, val);
                }
            }
        }
    }
}

fn read_bounded_json_value(path: &Path, size_hint: u64) -> Option<Value> {
    if size_hint > MAX_JSON_FILE_BYTES {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut bytes = Vec::with_capacity(usize::try_from(size_hint.min(64 * 1024)).unwrap_or(0));
    file.take(MAX_JSON_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if (bytes.len() as u64) > MAX_JSON_FILE_BYTES {
        return None;
    }
    serde_json::from_slice::<Value>(&bytes).ok()
}

// ---------------------------------------------------------------------------
// Per-agent parsers
// ---------------------------------------------------------------------------

fn parse_omp_jsonl(file: &DiscoveredSessionFile, config: &AppConfig) -> Vec<ParsedLocalCall> {
    let mut calls = Vec::new();
    let mut session_id = file_stem_string(&file.path);
    let mut fork_cutoff_ts: Option<DateTime<Utc>> = None;
    let file_key = path_hash_key(&file.path);
    let default_ts = fallback_ts(file);

    for_each_jsonl_value(&file.path, |line_no, val| {
        let Some(rec_type) = val.get("type").and_then(json_str) else {
            return;
        };

        if rec_type == "session" {
            if let Some(id) = val.get("id").and_then(json_str) {
                session_id = Some(id.to_string());
            }
            let has_parent = val.get("parentSession").and_then(json_str).is_some();
            if has_parent {
                fork_cutoff_ts = parse_timestamp(val.get("timestamp"));
            }
            return;
        }

        let (usage_obj, raw_provider, raw_model, ts, entry_id, latency_ms, ttft_ms) =
            if rec_type == "message" {
                let Some(msg) = val.get("message") else {
                    return;
                };
                if !msg
                    .get("role")
                    .and_then(json_str)
                    .is_some_and(|r| r.eq_ignore_ascii_case("assistant"))
                {
                    return;
                }
                let Some(usage) = msg.get("usage") else {
                    return;
                };
                let provider = msg
                    .get("provider")
                    .and_then(json_str)
                    .or_else(|| val.get("provider").and_then(json_str));
                let model = msg
                    .get("model")
                    .and_then(json_str)
                    .or_else(|| val.get("model").and_then(json_str));
                let ts = parse_timestamp(msg.get("timestamp"))
                    .or_else(|| parse_timestamp(val.get("timestamp")))
                    .unwrap_or(default_ts);
                let entry_id = val
                    .get("id")
                    .and_then(json_str)
                    .or_else(|| msg.get("id").and_then(json_str));
                let latency_ms = first_u64(usage, OMP_DURATION_KEYS)
                    .or_else(|| first_u64(msg, OMP_DURATION_KEYS))
                    .or_else(|| first_u64(&val, OMP_DURATION_KEYS))
                    .unwrap_or(0);
                let ttft_ms = first_u64(usage, OMP_TTFT_KEYS)
                    .or_else(|| first_u64(msg, OMP_TTFT_KEYS))
                    .or_else(|| first_u64(&val, OMP_TTFT_KEYS));
                (usage, provider, model, ts, entry_id, latency_ms, ttft_ms)
            } else if rec_type == "model_usage" || rec_type == "usage" {
                let usage = val.get("usage").unwrap_or(&val);
                let provider = val.get("provider").and_then(json_str);
                let model = val.get("model").and_then(json_str);
                let ts = parse_timestamp(val.get("timestamp")).unwrap_or(default_ts);
                let entry_id = val.get("id").and_then(json_str);
                let latency_ms = first_u64(usage, OMP_DURATION_KEYS)
                    .or_else(|| first_u64(&val, OMP_DURATION_KEYS))
                    .unwrap_or(0);
                let ttft_ms = first_u64(usage, OMP_TTFT_KEYS)
                    .or_else(|| first_u64(&val, OMP_TTFT_KEYS));
                (usage, provider, model, ts, entry_id, latency_ms, ttft_ms)
            } else {
                return;
            };

        if fork_cutoff_ts.is_some_and(|cutoff| ts < cutoff) {
            return;
        }

        let input_tokens =
            first_u64(usage_obj, &["input", "inputTokens", "input_tokens"]).unwrap_or(0);
        let output_tokens =
            first_u64(usage_obj, &["output", "outputTokens", "output_tokens"]).unwrap_or(0);
        let cache_read_tokens = first_u64(
            usage_obj,
            &[
                "cacheRead",
                "cache_read",
                "cacheReadTokens",
                "cache_read_tokens",
            ],
        )
        .unwrap_or(0);
        let cache_write_tokens = first_u64(
            usage_obj,
            &[
                "cacheWrite",
                "cache_write",
                "cacheWriteTokens",
                "cache_write_tokens",
            ],
        )
        .unwrap_or(0);
        let reasoning_tokens = first_u64(
            usage_obj,
            &["reasoningTokens", "reasoning", "reasoning_tokens"],
        )
        .unwrap_or(0);

        let explicit_cost = usage_obj
            .get("cost")
            .and_then(|c| c.get("total").and_then(json_f64).or_else(|| json_f64(c)))
            .or_else(|| usage_obj.get("costUsd").and_then(json_f64))
            .or_else(|| usage_obj.get("cost_usd").and_then(json_f64));

        let total_tokens = input_tokens
            .saturating_add(output_tokens)
            .saturating_add(cache_read_tokens)
            .saturating_add(cache_write_tokens)
            .saturating_add(reasoning_tokens);
        if total_tokens == 0 && !explicit_cost.is_some_and(|c| c.is_finite() && c > 0.0) {
            return;
        }

        let model_id = raw_model.unwrap_or("unknown").to_string();
        let via_pica = is_via_pica(raw_provider, &model_id);
        let provider_id = match raw_provider {
            Some(p) => normalize_provider_id(p),
            None => infer_provider_from_model(&model_id, "unknown"),
        };

        let cost_usd = resolve_call_cost(
            config,
            &provider_id,
            &model_id,
            explicit_cost,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
        );

        let entry_ref = match entry_id {
            Some(id) => id.to_string(),
            None => format!("{file_key}:{line_no}"),
        };
        let ts_ms = ts.timestamp_millis().to_string();
        let in_s = input_tokens.to_string();
        let out_s = output_tokens.to_string();
        let id = make_call_id(&[&file.agent_id, &entry_ref, &ts_ms, &model_id, &in_s, &out_s]);

        calls.push(ParsedLocalCall {
            id,
            ts,
            agent_id: file.agent_id.clone(),
            provider_id,
            model_id,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            cost_usd,
            latency_ms,
            ttft_ms,
            session_id: session_id.clone(),
            via_pica,
        });
    });

    calls
}

fn parse_agy_transcript_jsonl(
    file: &DiscoveredSessionFile,
    config: &AppConfig,
) -> Vec<ParsedLocalCall> {
    let mut calls = Vec::new();
    let conv_id_from_path = extract_agy_conv_id(&file.path);
    let file_key = path_hash_key(&file.path);
    let default_ts = fallback_ts(file);

    for_each_jsonl_value(&file.path, |line_no, val| {
        let rec_type = val.get("type").and_then(json_str).unwrap_or("");
        if rec_type.eq_ignore_ascii_case("USER_INPUT") {
            return;
        }

        let source = val.get("source").and_then(json_str).unwrap_or("");
        let usage = val.get("usage");

        let input_tokens = first_u64(&val, &["input_tokens", "inputTokens"])
            .or_else(|| usage.and_then(|u| first_u64(u, &["input_tokens", "inputTokens", "input"])))
            .unwrap_or(0);
        let output_tokens = first_u64(&val, &["output_tokens", "outputTokens"])
            .or_else(|| {
                usage.and_then(|u| first_u64(u, &["output_tokens", "outputTokens", "output"]))
            })
            .unwrap_or(0);
        let cache_read_tokens = first_u64(&val, &["cache_read_tokens", "cacheReadTokens"])
            .or_else(|| {
                usage.and_then(|u| {
                    first_u64(u, &["cache_read_tokens", "cacheReadTokens", "cacheRead"])
                })
            })
            .unwrap_or(0);
        let cache_write_tokens = first_u64(&val, &["cache_write_tokens", "cacheWriteTokens"])
            .or_else(|| {
                usage.and_then(|u| {
                    first_u64(u, &["cache_write_tokens", "cacheWriteTokens", "cacheWrite"])
                })
            })
            .unwrap_or(0);
        let reasoning_tokens = first_u64(
            &val,
            &["reasoning_tokens", "reasoningTokens", "thought_tokens"],
        )
        .or_else(|| {
            usage.and_then(|u| first_u64(u, &["reasoning_tokens", "reasoningTokens", "thoughts"]))
        })
        .unwrap_or(0);

        if !source.eq_ignore_ascii_case("MODEL") && input_tokens == 0 && output_tokens == 0 {
            return;
        }

        let explicit_cost = val
            .get("cost_usd")
            .or_else(|| val.get("costUsd"))
            .or_else(|| val.get("cost"))
            .and_then(json_f64);

        let total_tokens = input_tokens
            .saturating_add(output_tokens)
            .saturating_add(cache_read_tokens)
            .saturating_add(cache_write_tokens)
            .saturating_add(reasoning_tokens);
        if total_tokens == 0 && !explicit_cost.is_some_and(|c| c.is_finite() && c > 0.0) {
            return;
        }

        let model_id = val
            .get("model")
            .and_then(json_str)
            .unwrap_or("antigravity")
            .to_string();

        let via_pica = is_pica_model(&model_id);
        let provider_id = if via_pica {
            "pica".to_string()
        } else {
            infer_provider_from_model(&model_id, "antigravity")
        };

        let created_at_val = val.get("created_at").or_else(|| val.get("timestamp"));
        let ts = parse_timestamp(created_at_val).unwrap_or(default_ts);
        let created_at_key = created_at_val
            .and_then(json_str)
            .map(str::to_string)
            .unwrap_or_else(|| ts.timestamp_millis().to_string());

        let step_index = first_u64(&val, &["step_index", "stepIndex"])
            .map(|n| n.to_string())
            .or_else(|| val.get("step_index").and_then(json_str).map(str::to_string))
            .unwrap_or_else(|| line_no.to_string());

        let session_id = conv_id_from_path.clone().or_else(|| {
            first_str(
                &val,
                &[
                    "conversation_id",
                    "conversationId",
                    "session_id",
                    "sessionId",
                ],
            )
            .map(str::to_string)
        });
        let conv_key = session_id.as_deref().unwrap_or(&file_key);

        let latency_ms = first_u64(&val, &["latency_ms", "duration_ms", "durationMs"]).unwrap_or(0);
        let ttft_ms = first_u64(&val, &["ttft_ms", "ttftMs", "ttft"]);

        let cost_usd = resolve_call_cost(
            config,
            &provider_id,
            &model_id,
            explicit_cost,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
        );

        let id = make_call_id(&[&file.agent_id, conv_key, &step_index, &created_at_key]);

        calls.push(ParsedLocalCall {
            id,
            ts,
            agent_id: file.agent_id.clone(),
            provider_id,
            model_id,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            cost_usd,
            latency_ms,
            ttft_ms,
            session_id,
            via_pica,
        });
    });

    calls
}

fn parse_claude_jsonl(file: &DiscoveredSessionFile, config: &AppConfig) -> Vec<ParsedLocalCall> {
    let mut session_id = file_stem_string(&file.path);
    let file_key = path_hash_key(&file.path);
    let default_ts = fallback_ts(file);

    let mut ordered_calls: Vec<ParsedLocalCall> = Vec::new();
    let mut index_by_dedup: HashMap<String, usize> = HashMap::new();

    for_each_jsonl_value(&file.path, |line_no, val| {
        if let Some(sid) = first_str(&val, &["sessionId", "session_id"]) {
            session_id = Some(sid.to_string());
        }

        if !val
            .get("type")
            .and_then(json_str)
            .is_some_and(|t| t == "assistant")
        {
            return;
        }
        let Some(msg) = val.get("message") else {
            return;
        };
        let Some(usage) = msg.get("usage") else {
            return;
        };

        let input_tokens = first_u64(usage, &["input_tokens", "inputTokens"]).unwrap_or(0);
        let output_tokens = first_u64(usage, &["output_tokens", "outputTokens"]).unwrap_or(0);
        let cache_read_tokens = first_u64(
            usage,
            &["cache_read_input_tokens", "cache_read_tokens", "cacheRead"],
        )
        .unwrap_or(0);
        let cache_write_tokens = first_u64(
            usage,
            &[
                "cache_creation_input_tokens",
                "cache_write_tokens",
                "cacheWrite",
            ],
        )
        .unwrap_or(0);
        let reasoning_tokens =
            first_u64(usage, &["reasoning_tokens", "reasoningTokens"]).unwrap_or(0);

        let explicit_cost = val
            .get("costUSD")
            .or_else(|| val.get("cost_usd"))
            .or_else(|| usage.get("cost_usd"))
            .and_then(json_f64);

        let total_tokens = input_tokens
            .saturating_add(output_tokens)
            .saturating_add(cache_read_tokens)
            .saturating_add(cache_write_tokens)
            .saturating_add(reasoning_tokens);
        if total_tokens == 0 && !explicit_cost.is_some_and(|c| c.is_finite() && c > 0.0) {
            return;
        }

        let model_id = msg
            .get("model")
            .and_then(json_str)
            .or_else(|| val.get("model").and_then(json_str))
            .unwrap_or("claude")
            .to_string();

        let via_pica = is_pica_model(&model_id);
        let provider_id = if via_pica {
            "pica".to_string()
        } else if model_id.to_ascii_lowercase().starts_with("claude") {
            "anthropic".to_string()
        } else {
            infer_provider_from_model(&model_id, "anthropic")
        };

        let ts = parse_timestamp(val.get("timestamp"))
            .or_else(|| parse_timestamp(msg.get("timestamp")))
            .unwrap_or(default_ts);

        let latency_ms = first_u64(&val, &["durationMs", "duration_ms", "latency_ms"]).unwrap_or(0);
        let ttft_ms = first_u64(&val, &["ttftMs", "ttft_ms", "ttft"]);

        let cost_usd = resolve_call_cost(
            config,
            &provider_id,
            &model_id,
            explicit_cost,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
        );

        let msg_id = msg.get("id").and_then(json_str);
        let req_id = first_str(&val, &["requestId", "request_id"]);
        let session_key = session_id.as_deref().unwrap_or(&file_key);

        let (dedup_key, id) = if msg_id.is_some() || req_id.is_some() {
            let dk = format!("{}|{}", msg_id.unwrap_or(""), req_id.unwrap_or(""));
            let id = make_call_id(&[&file.agent_id, session_key, &dk]);
            (Some(dk), id)
        } else {
            let line_s = line_no.to_string();
            let ts_ms = ts.timestamp_millis().to_string();
            let id = make_call_id(&[&file.agent_id, session_key, &line_s, &ts_ms]);
            (None, id)
        };

        let call = ParsedLocalCall {
            id,
            ts,
            agent_id: file.agent_id.clone(),
            provider_id,
            model_id,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            cost_usd,
            latency_ms,
            ttft_ms,
            session_id: session_id.clone(),
            via_pica,
        };

        if let Some(dk) = dedup_key {
            if let Some(existing) = index_by_dedup
                .get(&dk)
                .copied()
                .and_then(|idx| ordered_calls.get_mut(idx))
            {
                let new_score = claude_dedup_score(&call);
                let old_score = claude_dedup_score(existing);
                if new_score > old_score || (new_score == old_score && call.ts >= existing.ts) {
                    *existing = call;
                }
            } else {
                let idx = ordered_calls.len();
                ordered_calls.push(call);
                index_by_dedup.insert(dk, idx);
            }
        } else {
            ordered_calls.push(call);
        }
    });

    ordered_calls
}

fn claude_dedup_score(call: &ParsedLocalCall) -> (u64, u64) {
    (
        call.output_tokens,
        call.input_tokens
            .saturating_add(call.cache_read_tokens)
            .saturating_add(call.cache_write_tokens),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct CodexTokenTuple {
    input: u64,
    cached_input: u64,
    output: u64,
    reasoning_output: u64,
}

fn parse_codex_token_tuple(val: &Value) -> Option<CodexTokenTuple> {
    if !val.is_object() {
        return None;
    }
    let input = first_u64(val, &["input_tokens", "inputTokens"]).unwrap_or(0);
    let cached_input = first_u64(
        val,
        &[
            "cached_input_tokens",
            "cachedInputTokens",
            "cache_read_tokens",
        ],
    )
    .unwrap_or(0);
    let output = first_u64(val, &["output_tokens", "outputTokens"]).unwrap_or(0);
    let reasoning_output = first_u64(
        val,
        &[
            "reasoning_output_tokens",
            "reasoningOutputTokens",
            "reasoning_tokens",
        ],
    )
    .unwrap_or(0);
    Some(CodexTokenTuple {
        input,
        cached_input,
        output,
        reasoning_output,
    })
}

fn parse_codex_jsonl(file: &DiscoveredSessionFile, config: &AppConfig) -> Vec<ParsedLocalCall> {
    let mut calls = Vec::new();
    let mut session_id = file_stem_string(&file.path);
    let mut current_model: Option<String> = None;
    let mut current_provider: Option<String> = None;
    let mut prev_total: Option<CodexTokenTuple> = None;
    let file_key = path_hash_key(&file.path);
    let default_ts = fallback_ts(file);

    for_each_jsonl_value(&file.path, |line_no, val| {
        let Some(rec_type) = val.get("type").and_then(json_str) else {
            return;
        };
        let payload = val.get("payload");

        match rec_type {
            "session_meta" => {
                if let Some(p) = payload {
                    if let Some(id) = first_str(p, &["id", "session_id", "sessionId"]) {
                        session_id = Some(id.to_string());
                    }
                    if let Some(m) = p.get("model").and_then(json_str) {
                        current_model = Some(m.to_string());
                    }
                    if let Some(prov) =
                        first_str(p, &["model_provider", "modelProvider", "provider"])
                    {
                        current_provider = Some(prov.to_string());
                    }
                }
            }
            "turn_context" => {
                if let Some(p) = payload {
                    if let Some(m) = p.get("model").and_then(json_str) {
                        current_model = Some(m.to_string());
                    }
                    if let Some(prov) =
                        first_str(p, &["model_provider", "modelProvider", "provider"])
                    {
                        current_provider = Some(prov.to_string());
                    }
                }
            }
            "event_msg" => {
                let Some(p) = payload else {
                    return;
                };
                if !p
                    .get("type")
                    .and_then(json_str)
                    .is_some_and(|t| t == "token_count")
                {
                    return;
                }
                let Some(info) = p.get("info").filter(|v| v.is_object()) else {
                    return;
                };

                let total_opt = info
                    .get("total_token_usage")
                    .and_then(parse_codex_token_tuple);
                let last_opt = info
                    .get("last_token_usage")
                    .and_then(parse_codex_token_tuple);

                // Skip identical consecutive cumulative snapshots (Codex often emits duplicates).
                if total_opt.is_some_and(|total| prev_total == Some(total)) {
                    return;
                }

                let delta = match (last_opt, total_opt) {
                    (Some(last), Some(total)) => {
                        prev_total = Some(total);
                        last
                    }
                    (Some(last), None) => last,
                    (None, Some(total)) => {
                        let prev = prev_total.unwrap_or_default();
                        prev_total = Some(total);
                        CodexTokenTuple {
                            input: total.input.saturating_sub(prev.input),
                            cached_input: total.cached_input.saturating_sub(prev.cached_input),
                            output: total.output.saturating_sub(prev.output),
                            reasoning_output: total
                                .reasoning_output
                                .saturating_sub(prev.reasoning_output),
                        }
                    }
                    (None, None) => return,
                };

                let cache_read_tokens = delta.cached_input;
                let input_tokens = if delta.cached_input <= delta.input {
                    delta.input.saturating_sub(delta.cached_input)
                } else {
                    delta.input
                };
                let output_tokens = delta.output;
                let reasoning_tokens = delta.reasoning_output;

                let total_delta = input_tokens
                    .saturating_add(cache_read_tokens)
                    .saturating_add(output_tokens)
                    .saturating_add(reasoning_tokens);
                if total_delta == 0 {
                    return;
                }

                let model_id = info
                    .get("model")
                    .and_then(json_str)
                    .or_else(|| p.get("model").and_then(json_str))
                    .or(current_model.as_deref())
                    .unwrap_or("codex")
                    .to_string();

                let raw_provider = current_provider.as_deref();
                let via_pica = is_via_pica(raw_provider, &model_id);
                let provider_id = match raw_provider {
                    Some(prov) => normalize_provider_id(prov),
                    None => infer_provider_from_model(&model_id, "openai"),
                };

                let ts = parse_timestamp(val.get("timestamp"))
                    .or_else(|| parse_timestamp(p.get("timestamp")))
                    .unwrap_or(default_ts);

                let cost_usd = resolve_call_cost(
                    config,
                    &provider_id,
                    &model_id,
                    None,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    0,
                );

                let session_key = session_id.as_deref().unwrap_or(&file_key);
                let line_s = line_no.to_string();
                let ts_ms = ts.timestamp_millis().to_string();
                let in_s = input_tokens.to_string();
                let out_s = output_tokens.to_string();
                let id = make_call_id(&[
                    &file.agent_id,
                    session_key,
                    &line_s,
                    &ts_ms,
                    &model_id,
                    &in_s,
                    &out_s,
                ]);

                calls.push(ParsedLocalCall {
                    id,
                    ts,
                    agent_id: file.agent_id.clone(),
                    provider_id,
                    model_id,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens: 0,
                    reasoning_tokens,
                    cost_usd,
                    latency_ms: 0,
                    ttft_ms: None,
                    session_id: session_id.clone(),
                    via_pica,
                });
            }
            _ => {}
        }
    });

    calls
}

fn parse_gemini_session(file: &DiscoveredSessionFile, config: &AppConfig) -> Vec<ParsedLocalCall> {
    let mut session_id = file_stem_string(&file.path);
    let mut default_model: Option<String> = None;
    let file_key = path_hash_key(&file.path);
    let default_ts = fallback_ts(file);

    let mut ordered_calls: Vec<ParsedLocalCall> = Vec::new();
    let mut index_by_msg_id: HashMap<String, usize> = HashMap::new();
    let mut seq = 0usize;

    let mut handle_message =
        |msg: &Value,
         sid: Option<&str>,
         fallback_model: Option<&str>,
         ordered_calls: &mut Vec<ParsedLocalCall>,
         index_by_msg_id: &mut HashMap<String, usize>| {
            if msg
                .get("type")
                .and_then(json_str)
                .is_some_and(|t| t.eq_ignore_ascii_case("user"))
            {
                return;
            }
            let Some(tokens) = msg.get("tokens").filter(|v| v.is_object()) else {
                return;
            };

            let raw_input = first_u64(
                tokens,
                &["input", "inputTokens", "input_tokens", "promptTokenCount"],
            )
            .unwrap_or(0);
            let output_tokens = first_u64(
                tokens,
                &[
                    "output",
                    "outputTokens",
                    "output_tokens",
                    "candidatesTokenCount",
                ],
            )
            .unwrap_or(0);
            let cache_read_tokens = first_u64(
                tokens,
                &[
                    "cached",
                    "cacheRead",
                    "cachedContentTokenCount",
                    "cache_read_tokens",
                ],
            )
            .unwrap_or(0);
            let reasoning_tokens = first_u64(
                tokens,
                &[
                    "thoughts",
                    "reasoning",
                    "thoughtsTokenCount",
                    "reasoning_tokens",
                ],
            )
            .unwrap_or(0);
            let input_tokens = if cache_read_tokens <= raw_input {
                raw_input.saturating_sub(cache_read_tokens)
            } else {
                raw_input
            };

            let total_tokens = input_tokens
                .saturating_add(output_tokens)
                .saturating_add(cache_read_tokens)
                .saturating_add(reasoning_tokens);
            if total_tokens == 0 {
                return;
            }

            let model_id = msg
                .get("model")
                .and_then(json_str)
                .or(fallback_model)
                .unwrap_or("gemini")
                .to_string();

            let provider_id = "gemini".to_string();
            let via_pica = is_pica_model(&model_id);
            let ts = parse_timestamp(msg.get("timestamp"))
                .or_else(|| parse_timestamp(msg.get("createdAt")))
                .unwrap_or(default_ts);

            let explicit_cost = msg
                .get("cost_usd")
                .or_else(|| msg.get("cost"))
                .and_then(json_f64);
            let billable_output_tokens = output_tokens.saturating_add(reasoning_tokens);
            let cost_usd = resolve_call_cost(
                config,
                &provider_id,
                &model_id,
                explicit_cost,
                input_tokens,
                billable_output_tokens,
                cache_read_tokens,
                0,
            );

            let session_key = sid.unwrap_or(&file_key);
            let msg_id = msg.get("id").and_then(json_str);
            seq = seq.saturating_add(1);

            let id = match msg_id {
                Some(mid) => make_call_id(&[&file.agent_id, session_key, mid]),
                None => {
                    let seq_s = seq.to_string();
                    let ts_ms = ts.timestamp_millis().to_string();
                    make_call_id(&[&file.agent_id, session_key, &seq_s, &ts_ms])
                }
            };

            let call = ParsedLocalCall {
                id,
                ts,
                agent_id: file.agent_id.clone(),
                provider_id,
                model_id,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens: 0,
                reasoning_tokens,
                cost_usd,
                latency_ms: first_u64(msg, &["latency_ms", "duration_ms", "durationMs"])
                    .unwrap_or(0),
                ttft_ms: first_u64(msg, &["ttft_ms", "ttftMs", "ttft"]),
                session_id: sid.map(str::to_string),
                via_pica,
            };

            if let Some(mid) = msg_id {
                if let Some(existing) = index_by_msg_id
                    .get(mid)
                    .copied()
                    .and_then(|idx| ordered_calls.get_mut(idx))
                {
                    let new_score = gemini_dedup_score(&call);
                    let old_score = gemini_dedup_score(existing);
                    if new_score > old_score || (new_score == old_score && call.ts >= existing.ts) {
                        *existing = call;
                    }
                } else {
                    let idx = ordered_calls.len();
                    ordered_calls.push(call);
                    index_by_msg_id.insert(mid.to_string(), idx);
                }
            } else {
                ordered_calls.push(call);
            }
        };

    if has_extension_ci(&file.path, "jsonl") {
        for_each_jsonl_value(&file.path, |_line_no, val| {
            if let Some(sid) = first_str(&val, &["sessionId", "session_id"]) {
                session_id = Some(sid.to_string());
            }
            if val.get("tokens").is_none() {
                if let Some(m) = val.get("model").and_then(json_str) {
                    default_model = Some(m.to_string());
                }
            }
            if let Some(messages) = val.get("messages").and_then(Value::as_array) {
                for msg in messages {
                    handle_message(
                        msg,
                        session_id.as_deref(),
                        default_model.as_deref(),
                        &mut ordered_calls,
                        &mut index_by_msg_id,
                    );
                }
            } else if val.get("tokens").is_some() {
                handle_message(
                    &val,
                    session_id.as_deref(),
                    default_model.as_deref(),
                    &mut ordered_calls,
                    &mut index_by_msg_id,
                );
            }
        });
    } else if let Some(val) = read_bounded_json_value(&file.path, file.size_bytes) {
        if let Some(sid) = first_str(&val, &["sessionId", "session_id"]) {
            session_id = Some(sid.to_string());
        }
        if let Some(m) = val.get("model").and_then(json_str) {
            default_model = Some(m.to_string());
        }
        if let Some(messages) = val.get("messages").and_then(Value::as_array) {
            for msg in messages {
                handle_message(
                    msg,
                    session_id.as_deref(),
                    default_model.as_deref(),
                    &mut ordered_calls,
                    &mut index_by_msg_id,
                );
            }
        } else if val.get("tokens").is_some() {
            handle_message(
                &val,
                session_id.as_deref(),
                default_model.as_deref(),
                &mut ordered_calls,
                &mut index_by_msg_id,
            );
        }
    }

    ordered_calls
}

fn gemini_dedup_score(call: &ParsedLocalCall) -> (u64, u64) {
    (
        call.output_tokens.saturating_add(call.reasoning_tokens),
        call.input_tokens.saturating_add(call.cache_read_tokens),
    )
}

fn parse_opencode_json(file: &DiscoveredSessionFile, config: &AppConfig) -> Vec<ParsedLocalCall> {
    let Some(val) = read_bounded_json_value(&file.path, file.size_bytes) else {
        return Vec::new();
    };

    if !val
        .get("role")
        .and_then(json_str)
        .is_some_and(|r| r.eq_ignore_ascii_case("assistant"))
    {
        return Vec::new();
    }

    let Some(tokens) = val.get("tokens").filter(|v| v.is_object()) else {
        return Vec::new();
    };

    let input_tokens = first_u64(tokens, &["input", "input_tokens"]).unwrap_or(0);
    let output_tokens = first_u64(tokens, &["output", "output_tokens"]).unwrap_or(0);
    let reasoning_tokens = first_u64(tokens, &["reasoning", "reasoning_tokens"]).unwrap_or(0);
    let cache = tokens.get("cache");
    let cache_read_tokens = cache
        .and_then(|c| first_u64(c, &["read"]))
        .or_else(|| first_u64(tokens, &["cacheRead", "cache_read"]))
        .unwrap_or(0);
    let cache_write_tokens = cache
        .and_then(|c| first_u64(c, &["write"]))
        .or_else(|| first_u64(tokens, &["cacheWrite", "cache_write"]))
        .unwrap_or(0);

    let explicit_cost = val
        .get("cost")
        .or_else(|| val.get("cost_usd"))
        .and_then(json_f64);

    let total_tokens = input_tokens
        .saturating_add(output_tokens)
        .saturating_add(reasoning_tokens)
        .saturating_add(cache_read_tokens)
        .saturating_add(cache_write_tokens);
    if total_tokens == 0 && !explicit_cost.is_some_and(|c| c.is_finite() && c > 0.0) {
        return Vec::new();
    }

    let model_id = first_str(&val, &["modelID", "modelId", "model_id", "model"])
        .unwrap_or("unknown")
        .to_string();
    let raw_provider = first_str(
        &val,
        &["providerID", "providerId", "provider_id", "provider"],
    );
    let via_pica = is_via_pica(raw_provider, &model_id);
    let provider_id = match raw_provider {
        Some(p) => normalize_provider_id(p),
        None => infer_provider_from_model(&model_id, "opencode"),
    };

    let time = val.get("time");
    let created_ms = time.and_then(|t| first_u64(t, &["created"]));
    let completed_ms = time.and_then(|t| first_u64(t, &["completed"]));
    let latency_ms = match (created_ms, completed_ms) {
        (Some(created), Some(completed)) => completed.saturating_sub(created),
        _ => 0,
    };

    let ts = time
        .and_then(|t| {
            parse_timestamp(t.get("completed")).or_else(|| parse_timestamp(t.get("created")))
        })
        .or_else(|| parse_timestamp(val.get("timestamp")))
        .unwrap_or_else(|| fallback_ts(file));

    let session_id = first_str(&val, &["sessionID", "sessionId", "session_id"]).map(str::to_string);
    let msg_id = val
        .get("id")
        .and_then(json_str)
        .map(str::to_string)
        .or_else(|| file_stem_string(&file.path))
        .unwrap_or_else(|| path_hash_key(&file.path));

    let cost_usd = resolve_call_cost(
        config,
        &provider_id,
        &model_id,
        explicit_cost,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    );

    let id = make_call_id(&[&file.agent_id, &msg_id, session_id.as_deref().unwrap_or("")]);

    vec![ParsedLocalCall {
        id,
        ts,
        agent_id: file.agent_id.clone(),
        provider_id,
        model_id,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens,
        cost_usd,
        latency_ms,
        ttft_ms: None,
        session_id,
        via_pica,
    }]
}

// ---------------------------------------------------------------------------
// Normalization, timestamp, JSON, and ID helpers
// ---------------------------------------------------------------------------

fn make_call_id(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            hasher.update([0x1f]);
        }
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let prefix = digest.get(..12).unwrap_or(digest.as_slice());
    format!("loc_{}", hex::encode(prefix))
}

fn path_hash_key(path: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let prefix = digest.get(..8).unwrap_or(digest.as_slice());
    hex::encode(prefix)
}

fn file_stem_string(path: &Path) -> Option<String> {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_agy_conv_id(path: &Path) -> Option<String> {
    let mut saw_brain = false;
    for comp in path.components() {
        if let Component::Normal(part) = comp {
            let text = part.to_string_lossy();
            if saw_brain {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
                return None;
            }
            if text == "brain" {
                saw_brain = true;
            }
        }
    }
    None
}

fn fallback_ts(file: &DiscoveredSessionFile) -> DateTime<Utc> {
    if file.mtime_ns > 0 {
        DateTime::from_timestamp_nanos(file.mtime_ns)
    } else {
        DateTime::UNIX_EPOCH
    }
}

fn parse_timestamp(val: Option<&Value>) -> Option<DateTime<Utc>> {
    let v = val?;
    match v {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                return Some(dt.with_timezone(&Utc));
            }
            if let Ok(num) = trimmed.parse::<i64>() {
                return parse_epoch_i64(num);
            }
            if let Ok(f) = trimmed.parse::<f64>() {
                return parse_epoch_f64(f);
            }
            None
        }
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                parse_epoch_i64(i)
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u).ok().and_then(parse_epoch_i64)
            } else {
                n.as_f64().and_then(parse_epoch_f64)
            }
        }
        _ => None,
    }
}

fn is_sane_timestamp(dt: DateTime<Utc>) -> bool {
    let ts = dt.timestamp();
    let max_secs = Utc::now()
        .timestamp()
        .saturating_add(MAX_FUTURE_EPOCH_DRIFT_SECS);
    ts >= MIN_VALID_EPOCH_SECS && ts <= max_secs
}

fn parse_epoch_i64(n: i64) -> Option<DateTime<Utc>> {
    if n <= 0 {
        return None;
    }
    let dt = if n >= 1_000_000_000_000_000_000 {
        Some(DateTime::from_timestamp_nanos(n))
    } else if n >= 1_000_000_000_000_000 {
        DateTime::from_timestamp_micros(n)
    } else if n >= 1_000_000_000_000 {
        DateTime::from_timestamp_millis(n)
    } else {
        DateTime::from_timestamp(n, 0)
    }?;
    is_sane_timestamp(dt).then_some(dt)
}

fn parse_epoch_f64(f: f64) -> Option<DateTime<Utc>> {
    if !f.is_finite() || f <= 0.0 || f > (i64::MAX as f64) {
        return None;
    }
    if f >= 1e12 {
        return parse_epoch_i64(f.round() as i64);
    }
    let secs = f.trunc() as i64;
    let nanos = (f.fract() * 1_000_000_000.0).round() as u32;
    let dt = DateTime::from_timestamp(secs, nanos.min(999_999_999))?;
    is_sane_timestamp(dt).then_some(dt)
}

fn json_str(val: &Value) -> Option<&str> {
    val.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn json_u64(val: &Value) -> Option<u64> {
    if let Some(u) = val.as_u64() {
        return Some(u);
    }
    if let Some(i) = val.as_i64() {
        return u64::try_from(i).ok();
    }
    val.as_f64()
        .filter(|f| f.is_finite() && *f >= 0.0 && *f <= (u64::MAX as f64))
        .map(|f| f.round() as u64)
}

fn json_f64(val: &Value) -> Option<f64> {
    val.as_f64().filter(|f| f.is_finite())
}

fn first_u64(obj: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(v) = obj.get(*key).and_then(json_u64) {
            return Some(v);
        }
    }
    None
}

fn first_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(json_str) {
            return Some(s);
        }
    }
    None
}

fn is_pica_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.starts_with("pica/") || lower.starts_with("pica-group-")
}

fn is_via_pica(provider: Option<&str>, model: &str) -> bool {
    provider.is_some_and(|p| p.trim().eq_ignore_ascii_case("pica")) || is_pica_model(model)
}

fn find_configured_provider<'a>(
    config: &'a AppConfig,
    provider_id: &str,
) -> Option<&'a ProviderConfig> {
    config.find_provider(provider_id).or_else(|| {
        if provider_id.eq_ignore_ascii_case("gemini") {
            config.find_provider("google")
        } else if provider_id.eq_ignore_ascii_case("google") {
            config.find_provider("gemini")
        } else {
            None
        }
    })
}

fn normalize_provider_id(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "google" | "google-gemini" | "google_gemini" | "google-ai" | "google_ai" => {
            "gemini".to_string()
        }
        _ => lower,
    }
}

fn infer_provider_from_model(model: &str, default_provider: &str) -> String {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return default_provider.to_string();
    }
    if lower.starts_with("pica/") || lower.starts_with("pica-group-") {
        return "pica".to_string();
    }
    if let Some((prefix, _rest)) = lower.split_once('/') {
        match prefix {
            "anthropic" | "openai" | "gemini" | "deepseek" | "qwen" | "minimax" | "mistral"
            | "xai" | "moonshot" | "zhipu" | "openrouter" | "local" | "ollama" | "magpie" => {
                return prefix.to_string();
            }
            "google" => return "gemini".to_string(),
            "x-ai" => return "xai".to_string(),
            "moonshotai" => return "moonshot".to_string(),
            "z-ai" => return "zhipu".to_string(),
            "mistralai" => return "mistral".to_string(),
            _ => {}
        }
    }

    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    if bare.starts_with("gemini") || bare.starts_with("gemma") {
        "gemini".to_string()
    } else if bare.starts_with("claude") {
        "anthropic".to_string()
    } else if bare.starts_with("gpt-")
        || bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.starts_with("codex")
        || bare.starts_with("chatgpt")
    {
        "openai".to_string()
    } else if bare.starts_with("deepseek") {
        "deepseek".to_string()
    } else if bare.starts_with("qwen") || bare.starts_with("qwq") {
        "qwen".to_string()
    } else if bare.starts_with("glm-") {
        "zhipu".to_string()
    } else if bare.starts_with("kimi") || bare.starts_with("moonshot") {
        "moonshot".to_string()
    } else if bare.starts_with("minimax") {
        "minimax".to_string()
    } else if bare.starts_with("grok") {
        "xai".to_string()
    } else if bare.starts_with("mistral") || bare.starts_with("codestral") {
        "mistral".to_string()
    } else {
        default_provider.to_string()
    }
}

fn strip_pica_prefix(model: &str) -> &str {
    let trimmed = model.trim();
    if trimmed.len() > 5
        && trimmed
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("pica/"))
    {
        trimmed.get(5..).unwrap_or(trimmed)
    } else {
        trimmed
    }
}

fn strip_colon_effort(model: &str) -> &str {
    if let Some((prefix, suffix)) = model.rsplit_once(':') {
        let lower_suffix = suffix.trim().to_ascii_lowercase();
        if !prefix.is_empty()
            && matches!(
                lower_suffix.as_str(),
                "minimal"
                    | "low"
                    | "medium"
                    | "med"
                    | "high"
                    | "xhigh"
                    | "max"
                    | "none"
                    | "off"
                    | "thinking"
            )
        {
            return prefix;
        }
    }
    model
}

fn strip_dash_effort(model: &str) -> &str {
    const EFFORT_SUFFIXES: &[&str] = &["-minimal", "-low", "-medium", "-high", "-xhigh", "-max"];
    let lower = model.to_ascii_lowercase();
    for suffix in EFFORT_SUFFIXES {
        if lower.ends_with(suffix) && model.len() > suffix.len() {
            if let Some(stripped) = model.get(..model.len() - suffix.len()) {
                return stripped;
            }
        }
    }
    model
}

fn has_nonzero_pricing(info: &ModelInfo) -> bool {
    info.input_price_per_m > 0.0
        || info.output_price_per_m > 0.0
        || info.cached_input_price_per_m > 0.0
        || info.cache_write_price_per_m > 0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::TempDir;

    fn write_file_with_parents(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(path, content).expect("write file");
    }

    fn make_discovered(path: PathBuf, agent_id: &str) -> DiscoveredSessionFile {
        let meta = fs::metadata(&path).expect("metadata");
        DiscoveredSessionFile {
            path,
            agent_id: agent_id.to_string(),
            mtime_ns: metadata_mtime_ns(&meta),
            size_bytes: meta.len(),
        }
    }

    #[test]
    fn discover_all_seven_agent_layouts_and_agy_dedup() {
        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path();

        // 1. omp
        let omp_file = home.join(".omp/agent/sessions/workspace/sess-1.jsonl");
        write_file_with_parents(&omp_file, "{}\n");

        // 2. agy-cli: conv-full has BOTH transcript_full.jsonl and transcript.jsonl (must pick ONLY full!)
        let agy_cli_full = home.join(
            ".gemini/antigravity-cli/brain/conv-full/.system_generated/logs/transcript_full.jsonl",
        );
        let agy_cli_dup = home.join(
            ".gemini/antigravity-cli/brain/conv-full/.system_generated/logs/transcript.jsonl",
        );
        write_file_with_parents(&agy_cli_full, "{}\n");
        write_file_with_parents(&agy_cli_dup, "{}\n");
        // conv-fallback has ONLY transcript.jsonl
        let agy_cli_fallback = home.join(
            ".gemini/antigravity-cli/brain/conv-fallback/.system_generated/logs/transcript.jsonl",
        );
        write_file_with_parents(&agy_cli_fallback, "{}\n");

        // 3. agy: conv-a has BOTH (pick ONLY full!), conv-b has ONLY transcript.jsonl
        let agy_full = home
            .join(".gemini/antigravity/brain/conv-a/.system_generated/logs/transcript_full.jsonl");
        let agy_dup =
            home.join(".gemini/antigravity/brain/conv-a/.system_generated/logs/transcript.jsonl");
        let agy_fallback =
            home.join(".gemini/antigravity/brain/conv-b/.system_generated/logs/transcript.jsonl");
        write_file_with_parents(&agy_full, "{}\n");
        write_file_with_parents(&agy_dup, "{}\n");
        write_file_with_parents(&agy_fallback, "{}\n");

        // 4. claude-code
        let claude_file = home.join(".claude/projects/my-repo/session-abc.jsonl");
        write_file_with_parents(&claude_file, "{}\n");

        // 5. codex
        let codex_file = home.join(".codex/sessions/2026/03/15/rollout-001.jsonl");
        write_file_with_parents(&codex_file, "{}\n");

        // 6. gemini-cli (both .json and .jsonl; non-session file must be ignored)
        let gemini_json = home.join(".gemini/tmp/projhash/chats/session-1.json");
        let gemini_jsonl = home.join(".gemini/tmp/projhash/chats/session-2.jsonl");
        let gemini_ignored = home.join(".gemini/tmp/projhash/chats/notes.json");
        write_file_with_parents(&gemini_json, "{}");
        write_file_with_parents(&gemini_jsonl, "{}\n");
        write_file_with_parents(&gemini_ignored, "{}");

        // 7. opencode
        let opencode_file = home.join(".local/share/opencode/storage/message/ses_01/msg_01.json");
        write_file_with_parents(&opencode_file, "{}");

        // Depth > 6 file under omp must be skipped
        let too_deep = home.join(".omp/agent/sessions/d1/d2/d3/d4/d5/d6/d7/deep.jsonl");
        write_file_with_parents(&too_deep, "{}\n");

        // Symlink loop/file must be skipped on Unix
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_file = home.join(".claude/projects/my-repo/link.jsonl");
            let _ = symlink(&claude_file, &sym_file);
        }

        let discovered = discover_local_session_files(home);
        let pairs: Vec<(&str, &Path)> = discovered
            .iter()
            .map(|f| (f.agent_id.as_str(), f.path.as_path()))
            .collect();

        assert!(pairs.contains(&("omp", omp_file.as_path())));
        assert!(pairs.contains(&("agy-cli", agy_cli_full.as_path())));
        assert!(!pairs.contains(&("agy-cli", agy_cli_dup.as_path())));
        assert!(pairs.contains(&("agy-cli", agy_cli_fallback.as_path())));
        assert!(pairs.contains(&("agy", agy_full.as_path())));
        assert!(!pairs.contains(&("agy", agy_dup.as_path())));
        assert!(pairs.contains(&("agy", agy_fallback.as_path())));
        assert!(pairs.contains(&("claude-code", claude_file.as_path())));
        assert!(pairs.contains(&("codex", codex_file.as_path())));
        assert!(pairs.contains(&("gemini-cli", gemini_json.as_path())));
        assert!(pairs.contains(&("gemini-cli", gemini_jsonl.as_path())));
        assert!(!pairs.contains(&("gemini-cli", gemini_ignored.as_path())));
        assert!(pairs.contains(&("opencode", opencode_file.as_path())));
        assert!(!pairs.contains(&("omp", too_deep.as_path())));
        assert_eq!(discovered.len(), 10);

        // Verify deterministic sorting by (agent_id, path) and populated metadata.
        for window in discovered.windows(2) {
            let a = (&window[0].agent_id, &window[0].path);
            let b = (&window[1].agent_id, &window[1].path);
            assert!(a <= b, "expected deterministic sort order");
        }
        for item in &discovered {
            assert!(item.size_bytes > 0);
            assert!(item.mtime_ns > 0);
        }
    }

    #[test]
    fn parse_omp_handles_fork_dedup_message_model_usage_pica_and_costs() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("forked.jsonl");
        let content = concat!(
            r#"{"type":"session","id":"omp-sess-2","parentSession":"omp-sess-1","timestamp":"2026-03-15T12:00:00Z"}"#,
            "\n",
            // Copied from parent before fork header timestamp -> must be skipped!
            r#"{"type":"message","id":"m-old","timestamp":"2026-03-15T11:55:00Z","message":{"role":"assistant","provider":"anthropic","model":"claude-sonnet-4-20250514","usage":{"input":1000,"output":200,"cost":{"total":0.5}}}}"#,
            "\n",
            // Corrupted JSON line -> must be skipped cleanly
            "{not valid json\n",
            // Valid post-fork assistant message with explicit cost & duration/ttft
            r#"{"type":"message","id":"m-new","timestamp":"2026-03-15T12:01:00Z","message":{"role":"assistant","provider":"anthropic","model":"claude-sonnet-4-20250514","timestamp":1773576060000,"usage":{"input":2000,"output":500,"cacheRead":1000,"cacheWrite":250,"reasoningTokens":100,"cost":{"total":0.042},"durationMs":1850,"ttft":320}}}"#,
            "\n",
            // Valid model_usage routed via pica without explicit cost -> falls back to catalog pricing
            r#"{"type":"model_usage","id":"u-pica","timestamp":"2026-03-15T12:02:00Z","provider":"pica","model":"openai/gpt-4o","usage":{"input":1000000,"output":500000,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.0}}}"#,
            "\n",
        );
        fs::write(&path, content).expect("write omp");

        let file = make_discovered(path, "omp");
        let cfg = AppConfig::default();
        let calls = parse_local_session_file(&file, &cfg);

        assert_eq!(calls.len(), 2);

        let first = &calls[0];
        assert!(first.id.starts_with("loc_"));
        assert_eq!(first.id.len(), 28);
        assert_eq!(first.agent_id, "omp");
        assert_eq!(first.provider_id, "anthropic");
        assert_eq!(first.model_id, "claude-sonnet-4-20250514");
        assert_eq!(first.input_tokens, 2000);
        assert_eq!(first.output_tokens, 500);
        assert_eq!(first.cache_read_tokens, 1000);
        assert_eq!(first.cache_write_tokens, 250);
        assert_eq!(first.reasoning_tokens, 100);
        assert!((first.cost_usd - 0.042).abs() < 1e-9);
        assert_eq!(first.latency_ms, 1850);
        assert_eq!(first.ttft_ms, Some(320));
        assert_eq!(first.session_id.as_deref(), Some("omp-sess-2"));
        assert!(!first.via_pica);

        let second = &calls[1];
        assert_eq!(second.provider_id, "pica");
        assert_eq!(second.model_id, "openai/gpt-4o");
        assert!(second.via_pica);
        // 1M input ($2.50) + 500k output ($5.00) = $7.50 from preset/catalog pricing
        assert!((second.cost_usd - 7.50).abs() < 1e-9);

        // Deterministic IDs across repeated parses
        let calls_again = parse_local_session_file(&file, &cfg);
        assert_eq!(calls[0].id, calls_again[0].id);
        assert_eq!(calls[1].id, calls_again[1].id);
    }

    #[test]
    fn parse_agy_transcript_handles_planner_response_and_neon_high_pricing() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join(
            ".gemini/antigravity-cli/brain/conv-uuid-99/.system_generated/logs/transcript_full.jsonl",
        );
        let content = concat!(
            r#"{"type":"USER_INPUT","source":"USER","step_index":0,"created_at":"2026-03-15T12:00:00Z","input_tokens":500}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","step_index":1,"created_at":"2026-03-15T12:00:05Z","model":"gemini-4-neon-high","input_tokens":100000,"output_tokens":20000,"cache_read_tokens":50000,"reasoning_tokens":4000}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","step_index":2,"created_at":"2026-03-15T12:00:15Z","model":"pica-group-coding","input_tokens":5000,"output_tokens":1000}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","step_index":3,"created_at":"2026-03-15T12:00:25Z","input_tokens":300,"output_tokens":100}"#,
            "\n",
        );
        write_file_with_parents(&path, content);

        let file = make_discovered(path, "agy-cli");
        let cfg = AppConfig::default();
        let calls = parse_local_session_file(&file, &cfg);

        assert_eq!(calls.len(), 3);

        let neon = &calls[0];
        assert_eq!(neon.agent_id, "agy-cli");
        assert_eq!(neon.session_id.as_deref(), Some("conv-uuid-99"));
        assert_eq!(neon.provider_id, "gemini");
        assert_eq!(neon.model_id, "gemini-4-neon-high");
        assert_eq!(neon.input_tokens, 100_000);
        assert_eq!(neon.output_tokens, 20_000);
        assert_eq!(neon.cache_read_tokens, 50_000);
        assert_eq!(neon.reasoning_tokens, 4_000);
        assert!(!neon.via_pica);
        assert!(
            neon.cost_usd > 0.0,
            "expected gemini-4-neon-high to normalize to gemini-4-neon catalog pricing"
        );

        let pica_group = &calls[1];
        assert_eq!(pica_group.provider_id, "pica");
        assert!(pica_group.via_pica);

        let default_model = &calls[2];
        assert_eq!(default_model.model_id, "antigravity");
        assert_eq!(default_model.provider_id, "antigravity");
        assert!(!default_model.via_pica);
    }

    #[test]
    fn parse_claude_code_deduplicates_streaming_chunks() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("claude-session.jsonl");
        let content = concat!(
            r#"{"type":"user","sessionId":"cc-sess-1","timestamp":"2026-03-15T12:00:00Z","message":{"role":"user"}}"#,
            "\n",
            // Partial streaming chunk 1
            r#"{"type":"assistant","sessionId":"cc-sess-1","requestId":"req_1","timestamp":"2026-03-15T12:00:01Z","message":{"id":"msg_1","model":"claude-sonnet-4-20250514","usage":{"input_tokens":1000,"output_tokens":12,"cache_read_input_tokens":5000,"cache_creation_input_tokens":500}}}"#,
            "\n",
            // Partial streaming chunk 2
            r#"{"type":"assistant","sessionId":"cc-sess-1","requestId":"req_1","timestamp":"2026-03-15T12:00:02Z","message":{"id":"msg_1","model":"claude-sonnet-4-20250514","usage":{"input_tokens":1000,"output_tokens":80,"cache_read_input_tokens":5000,"cache_creation_input_tokens":500}}}"#,
            "\n",
            // Final streaming chunk 3 (highest output_tokens)
            r#"{"type":"assistant","sessionId":"cc-sess-1","requestId":"req_1","timestamp":"2026-03-15T12:00:03Z","message":{"id":"msg_1","model":"claude-sonnet-4-20250514","usage":{"input_tokens":1000,"output_tokens":240,"cache_read_input_tokens":5000,"cache_creation_input_tokens":500}}}"#,
            "\n",
            // Distinct request via pica
            r#"{"type":"assistant","sessionId":"cc-sess-1","requestId":"req_2","timestamp":"2026-03-15T12:01:00Z","message":{"id":"msg_2","model":"pica/claude-sonnet-4-20250514","usage":{"input_tokens":500,"output_tokens":100,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#,
            "\n",
        );
        fs::write(&path, content).expect("write claude");

        let file = make_discovered(path, "claude-code");
        let cfg = AppConfig::default();
        let calls = parse_local_session_file(&file, &cfg);

        assert_eq!(calls.len(), 2);

        let first = &calls[0];
        assert_eq!(first.session_id.as_deref(), Some("cc-sess-1"));
        assert_eq!(first.provider_id, "anthropic");
        assert_eq!(first.input_tokens, 1000);
        assert_eq!(first.output_tokens, 240);
        assert_eq!(first.cache_read_tokens, 5000);
        assert_eq!(first.cache_write_tokens, 500);
        assert!(!first.via_pica);
        assert!(first.cost_usd > 0.0);

        let second = &calls[1];
        assert_eq!(second.provider_id, "pica");
        assert!(second.via_pica);
        assert!(second.cost_usd > 0.0);
    }

    #[test]
    fn parse_codex_uses_deltas_and_skips_duplicate_snapshots() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("rollout-2026.jsonl");
        let content = concat!(
            r#"{"type":"session_meta","timestamp":"2026-03-15T12:00:00Z","payload":{"id":"cdx-1","model_provider":"openai"}}"#,
            "\n",
            r#"{"type":"turn_context","timestamp":"2026-03-15T12:00:01Z","payload":{"model":"o3-mini"}}"#,
            "\n",
            // Call 1 with last_token_usage + total_token_usage (input includes cached_input)
            r#"{"type":"event_msg","timestamp":"2026-03-15T12:00:05Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":200,"reasoning_output_tokens":50},"total_token_usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":200,"reasoning_output_tokens":50}}}}"#,
            "\n",
            // Duplicate snapshot with identical total_token_usage -> must be skipped!
            r#"{"type":"event_msg","timestamp":"2026-03-15T12:00:06Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":200,"reasoning_output_tokens":50},"total_token_usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":200,"reasoning_output_tokens":50}}}}"#,
            "\n",
            // Call 2 with only cumulative total_token_usage updated -> compute delta without double-counting!
            r#"{"type":"event_msg","timestamp":"2026-03-15T12:00:15Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":2500,"cached_input_tokens":1000,"output_tokens":500,"reasoning_output_tokens":90}}}}"#,
            "\n",
            // Turn switching provider to pica
            r#"{"type":"turn_context","timestamp":"2026-03-15T12:00:20Z","payload":{"model":"gpt-4.1","model_provider":"pica"}}"#,
            "\n",
            r#"{"type":"event_msg","timestamp":"2026-03-15T12:00:25Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":500,"cached_input_tokens":0,"output_tokens":100,"reasoning_output_tokens":0},"total_token_usage":{"input_tokens":3000,"cached_input_tokens":1000,"output_tokens":600,"reasoning_output_tokens":90}}}}"#,
            "\n",
        );
        fs::write(&path, content).expect("write codex");

        let file = make_discovered(path, "codex");
        let cfg = AppConfig::default();
        let calls = parse_local_session_file(&file, &cfg);

        assert_eq!(calls.len(), 3);

        // Call 1: 1000 - 400 = 600 uncached input, 400 cached, 200 output, 50 reasoning
        assert_eq!(calls[0].session_id.as_deref(), Some("cdx-1"));
        assert_eq!(calls[0].provider_id, "openai");
        assert_eq!(calls[0].model_id, "o3-mini");
        assert_eq!(calls[0].input_tokens, 600);
        assert_eq!(calls[0].cache_read_tokens, 400);
        assert_eq!(calls[0].output_tokens, 200);
        assert_eq!(calls[0].reasoning_tokens, 50);
        assert!(!calls[0].via_pica);
        assert!(calls[0].cost_usd > 0.0);

        // Call 2 delta: input delta 1500, cached delta 600 -> uncached 900, output delta 300, reasoning delta 40
        assert_eq!(calls[1].input_tokens, 900);
        assert_eq!(calls[1].cache_read_tokens, 600);
        assert_eq!(calls[1].output_tokens, 300);
        assert_eq!(calls[1].reasoning_tokens, 40);

        // Call 3 via pica
        assert_eq!(calls[2].provider_id, "pica");
        assert_eq!(calls[2].model_id, "gpt-4.1");
        assert!(calls[2].via_pica);
        assert_eq!(calls[2].input_tokens, 500);
        assert_eq!(calls[2].output_tokens, 100);
    }

    #[test]
    fn parse_gemini_cli_snapshot_and_jsonl_with_thoughts_and_cached() {
        let tmp = TempDir::new().expect("tempdir");

        // JSON snapshot with duplicate message id update
        let json_path = tmp.path().join("session-1.json");
        let snapshot = r#"{
            "sessionId": "gem-sess-1",
            "messages": [
                {"id": "u1", "type": "user", "timestamp": "2026-03-15T12:00:00Z"},
                {"id": "g1", "type": "gemini", "model": "gemini-2.5-pro", "timestamp": "2026-03-15T12:00:02Z", "tokens": {"input": 1000, "output": 50, "cached": 200, "thoughts": 30}},
                {"id": "g1", "type": "gemini", "model": "gemini-2.5-pro", "timestamp": "2026-03-15T12:00:05Z", "tokens": {"input": 1000, "output": 400, "cached": 200, "thoughts": 150}}
            ]
        }"#;
        fs::write(&json_path, snapshot).expect("write gemini json");

        let cfg = AppConfig::default();
        let calls = parse_local_session_file(&make_discovered(json_path, "gemini-cli"), &cfg);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].session_id.as_deref(), Some("gem-sess-1"));
        assert_eq!(calls[0].provider_id, "gemini");
        assert_eq!(calls[0].model_id, "gemini-2.5-pro");
        // Prompt tokens (1000) include cached (200) -> uncached input = 800, cache_read = 200.
        assert_eq!(calls[0].input_tokens, 800);
        assert_eq!(calls[0].output_tokens, 400);
        assert_eq!(calls[0].cache_read_tokens, 200);
        assert_eq!(calls[0].reasoning_tokens, 150);
        assert!(!calls[0].via_pica);
        // Gemini 2.5 Pro preset: $1.25/M input, $10.00/M output (+thoughts), $0.3125/M cached:
        // (800 * 1.25 + (400 + 150) * 10.0 + 200 * 0.3125) / 1_000_000 = 0.0065625
        let expected_cost =
            (800.0 * 1.25 + 550.0 * 10.0 + 200.0 * 0.3125) / 1_000_000.0;
        assert!(
            (calls[0].cost_usd - expected_cost).abs() < 1e-12,
            "expected {expected_cost}, got {}",
            calls[0].cost_usd
        );

        // JSONL append-only log with pica/ model and cached > raw_input defensive guard
        let jsonl_path = tmp.path().join("session-2.jsonl");
        let lines = concat!(
            r#"{"sessionId":"gem-sess-2","type":"gemini","id":"g2","model":"pica/gemini-2.5-flash","timestamp":"2026-03-15T12:10:00Z","tokens":{"input":2000,"output":300,"cached":1000,"thoughts":80}}"#,
            "\n",
            r#"{"sessionId":"gem-sess-2","type":"gemini","id":"g3","model":"gemini-2.5-flash","timestamp":"2026-03-15T12:11:00Z","tokens":{"input":100,"output":50,"cached":500,"thoughts":0}}"#,
            "\n",
        );
        fs::write(&jsonl_path, lines).expect("write gemini jsonl");
        let calls2 = parse_local_session_file(&make_discovered(jsonl_path, "gemini-cli"), &cfg);
        assert_eq!(calls2.len(), 2);
        assert_eq!(calls2[0].provider_id, "gemini");
        assert!(calls2[0].via_pica);
        assert_eq!(calls2[0].input_tokens, 1000);
        assert_eq!(calls2[0].cache_read_tokens, 1000);
        assert_eq!(calls2[0].reasoning_tokens, 80);
        let expected_flash =
            (1000.0 * 0.15 + 380.0 * 0.6 + 1000.0 * 0.0375) / 1_000_000.0;
        assert!((calls2[0].cost_usd - expected_flash).abs() < 1e-12);
        // When cached > raw_input, keep raw_input instead of clamping to 0.
        assert_eq!(calls2[1].input_tokens, 100);
        assert_eq!(calls2[1].cache_read_tokens, 500);
    }

    #[test]
    fn parse_opencode_json_tracks_pica_and_latency() {
        let tmp = TempDir::new().expect("tempdir");
        let cfg = AppConfig::default();

        let assistant_path = tmp.path().join("msg_01.json");
        let payload = r#"{
            "id": "msg_01",
            "sessionID": "ses_42",
            "role": "assistant",
            "providerID": "pica",
            "modelID": "claude-sonnet-4-20250514",
            "tokens": {
                "input": 2000,
                "output": 400,
                "reasoning": 120,
                "cache": { "read": 3000, "write": 500 }
            },
            "cost": 0,
            "time": { "created": 1773576000000, "completed": 1773576002345 }
        }"#;
        fs::write(&assistant_path, payload).expect("write opencode");

        let calls = parse_local_session_file(&make_discovered(assistant_path, "opencode"), &cfg);
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.agent_id, "opencode");
        assert_eq!(call.session_id.as_deref(), Some("ses_42"));
        assert_eq!(call.provider_id, "pica");
        assert_eq!(call.model_id, "claude-sonnet-4-20250514");
        assert!(call.via_pica);
        assert_eq!(call.input_tokens, 2000);
        assert_eq!(call.output_tokens, 400);
        assert_eq!(call.reasoning_tokens, 120);
        assert_eq!(call.cache_read_tokens, 3000);
        assert_eq!(call.cache_write_tokens, 500);
        assert_eq!(call.latency_ms, 2345);
        assert!(call.cost_usd > 0.0);

        // User role message should produce no call
        let user_path = tmp.path().join("msg_00.json");
        fs::write(
            &user_path,
            r#"{"id":"msg_00","role":"user","tokens":{"input":100}}"#,
        )
        .expect("write user");
        assert!(parse_local_session_file(&make_discovered(user_path, "opencode"), &cfg).is_empty());
    }

    #[test]
    fn resolve_call_cost_normalizes_effort_suffixes_without_breaking_qwen_max() {
        let cfg = AppConfig::default();

        // Explicit positive cost always wins
        assert!(
            (resolve_call_cost(&cfg, "openai", "gpt-4o", Some(1.23), 1000, 1000, 0, 0) - 1.23)
                .abs()
                < 1e-9
        );

        // Non-finite or zero explicit cost falls back to pricing lookup
        assert!(
            resolve_call_cost(&cfg, "openai", "gpt-4o", Some(f64::NAN), 100_000, 0, 0, 0) > 0.0
        );

        // Effort suffix `-high` stripped to hit `gemini-4-neon` catalog entry
        let neon_cost = resolve_call_cost(
            &cfg,
            "google",
            "gemini-4-neon-high",
            None,
            100_000,
            20_000,
            0,
            0,
        );
        assert!(neon_cost > 0.0);

        // Colon effort suffix `:max` stripped cleanly
        let claude_cost = resolve_call_cost(
            &cfg,
            "anthropic",
            "claude-sonnet-4-20250514:max",
            None,
            1_000_000,
            0,
            0,
            0,
        );
        assert!((claude_cost - 3.0).abs() < 1e-9);

        // Real model name ending in `-Max` keeps exact catalog pricing
        let qwen_max_cost = resolve_call_cost(
            &cfg,
            "qwen",
            "Qwen/Qwen3.8-Max",
            None,
            100_000,
            20_000,
            0,
            0,
        );
        assert!(qwen_max_cost > 0.0);
    }

    #[test]
    fn bounded_line_reader_skips_oversized_lines_and_keeps_neighbors() {
        let big_line = "x".repeat(500);
        let data = format!("first\n{big_line}\nthird\n");
        let mut cursor = Cursor::new(data.into_bytes());
        let mut buf = Vec::new();

        assert_eq!(
            read_bounded_line(&mut cursor, &mut buf, 128).expect("line 1"),
            BoundedLine::Line
        );
        assert_eq!(std::str::from_utf8(&buf).expect("utf8").trim(), "first");

        assert_eq!(
            read_bounded_line(&mut cursor, &mut buf, 128).expect("line 2"),
            BoundedLine::Oversized
        );

        assert_eq!(
            read_bounded_line(&mut cursor, &mut buf, 128).expect("line 3"),
            BoundedLine::Line
        );
        assert_eq!(std::str::from_utf8(&buf).expect("utf8").trim(), "third");

        assert_eq!(
            read_bounded_line(&mut cursor, &mut buf, 128).expect("eof"),
            BoundedLine::Eof
        );
    }

    #[test]
    fn resolve_call_cost_aliases_google_and_gemini_configured_providers() {
        use crate::presets::provider_from_preset;

        let mut cfg = AppConfig::default();
        let mut custom = provider_from_preset("gemini", Some("google".into()), None, vec![])
            .expect("gemini preset");
        custom.models[0].input_price_per_m = 42.0;
        custom.models[0].output_price_per_m = 84.0;
        custom.models[0].user_modified = true;
        let model_id = custom.models[0].id.clone();
        cfg.upsert_provider(custom);

        // Looking up via normalized "gemini" finds configured provider "google".
        let cost_via_gemini =
            resolve_call_cost(&cfg, "gemini", &model_id, None, 1_000_000, 0, 0, 0);
        assert!((cost_via_gemini - 42.0).abs() < 1e-9);

        // Looking up via "google" against a configured "gemini" provider works symmetrically.
        let mut cfg2 = AppConfig::default();
        let mut custom2 = provider_from_preset("gemini", None, None, vec![]).expect("preset");
        custom2.models[0].input_price_per_m = 17.5;
        custom2.models[0].user_modified = true;
        cfg2.upsert_provider(custom2);
        let cost_via_google =
            resolve_call_cost(&cfg2, "google", &model_id, None, 1_000_000, 0, 0, 0);
        assert!((cost_via_google - 17.5).abs() < 1e-9);
    }

    #[test]
    fn epoch_timestamp_sanity_bounds_reject_corrupted_values_and_fallback_to_mtime() {
        // Pre-2020 rejected (both i64 and f64)
        assert!(parse_epoch_i64(1_577_836_799).is_none()); // 2019-12-31T23:59:59Z
        assert!(parse_epoch_f64(1_577_836_799.5).is_none());
        // Exact 2020-01-01T00:00:00Z accepted
        let min_dt = parse_epoch_i64(MIN_VALID_EPOCH_SECS).expect("2020-01-01 accepted");
        assert_eq!(min_dt.to_rfc3339(), "2020-01-01T00:00:00+00:00");

        // > Utc::now() + 1 day rejected
        let too_far_future = Utc::now().timestamp() + 86_400 * 3;
        assert!(parse_epoch_i64(too_far_future).is_none());
        assert!(parse_epoch_i64(too_far_future * 1000).is_none());
        assert!(parse_epoch_f64(too_far_future as f64 + 0.25).is_none());

        // Corrupted epoch inside session file falls back to file mtime
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("bad-ts.jsonl");
        let line = format!(
            r#"{{"type":"model_usage","id":"u1","timestamp":{},"provider":"openai","model":"gpt-4o","usage":{{"input":100,"output":50}}}}"#,
            too_far_future
        );
        fs::write(&path, format!("{line}\n")).expect("write");
        let file = make_discovered(path, "omp");
        let calls = parse_local_session_file(&file, &AppConfig::default());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].ts, fallback_ts(&file));
    }

    #[test]
    fn sync_local_sessions_chunks_batches_respects_retention_and_caps_oversized_jsonl() {
        use crate::db::{UsageFilter, UsageScope};

        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path();
        let db = UsageDb::open_in_memory().expect("mem db");

        let now = Utc::now();
        let recent_ts = (now - Duration::hours(2)).to_rfc3339();
        let old_ts = (now - Duration::days(60)).to_rfc3339();

        // Write 55 recent files (> SYNC_BATCH_CHUNK_SIZE=50) plus 1 old file outside 30-day retention.
        for i in 0..55 {
            let p = home.join(format!(".omp/agent/sessions/ws/recent-{i:03}.jsonl"));
            let body = format!(
                r#"{{"type":"model_usage","id":"r-{i}","timestamp":"{recent_ts}","provider":"openai","model":"gpt-4o","usage":{{"input":100,"output":50}}}}"#
            );
            write_file_with_parents(&p, &format!("{body}\n"));
        }
        let old_path = home.join(".omp/agent/sessions/ws/ancient.jsonl");
        let old_body = format!(
            r#"{{"type":"model_usage","id":"old-1","timestamp":"{old_ts}","provider":"openai","model":"gpt-4o","usage":{{"input":500,"output":200}}}}"#
        );
        write_file_with_parents(&old_path, &format!("{old_body}\n"));

        let mut cfg = AppConfig::default();
        cfg.gateway.usage_retention_days = Some(30);

        let report1 = sync_local_sessions_into_db(&db, home, &cfg).expect("sync 1");
        assert_eq!(report1.discovered_files, 56);
        assert_eq!(report1.scanned_files, 56);
        assert_eq!(report1.calls_upserted, 55, "old call filtered by retention");

        // Second sync skips ALL 56 unchanged files (including the old file whose mtime was saved).
        let report2 = sync_local_sessions_into_db(&db, home, &cfg).expect("sync 2");
        assert_eq!(report2.scanned_files, 0);
        assert_eq!(report2.skipped_unchanged, 56);
        assert_eq!(report2.calls_upserted, 0);

        let combined = db
            .usage_combined(
                DateTime::<Utc>::UNIX_EPOCH,
                24,
                100,
                UsageScope::Local,
                &UsageFilter::default(),
            )
            .expect("combined");
        assert_eq!(combined.summary.total_requests, 55);

        // Oversized jsonl file check (using bounded helper with small cap).
        let big_path = tmp.path().join("oversized.jsonl");
        fs::write(&big_path, format!("{}\n", "a".repeat(256))).expect("write big");
        let mut seen = 0usize;
        for_each_jsonl_value_with_max_bytes(&big_path, 64, |_, _| seen += 1);
        assert_eq!(seen, 0, "oversized jsonl file must be skipped");
    }
}
