use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::types::ModelInfo;

const RAW_CATALOG_JSON: &str = include_str!("../data/model_catalog.json");

const NON_CHAT_MARKERS: &[&str] = &[
    "asr",
    "tts",
    "cosyvoice",
    "whisper",
    "embedding",
    "rerank",
    "qwen-image",
    "-image-",
    "seedance",
    "t2v",
    "i2v",
    "wan2",
    "wan3",
    "sora",
    "veo",
    "flux",
    "transcribe",
    "speech",
    "mineru",
    "moderation",
];

const RELAY_ALIAS_SUFFIXES: &[&str] = &["-aliyun", "-latest", "-thinking", "-preview", "-free"];

#[derive(Debug, Clone, Deserialize)]
struct CatalogEntry {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    ctx: u64,
    #[serde(default)]
    out: u64,
    #[serde(rename = "in", default)]
    input_price_per_m: f64,
    #[serde(default)]
    out_p: f64,
    #[serde(default)]
    cr: f64,
    #[serde(default)]
    cw: f64,
    #[serde(default)]
    v: bool,
    #[serde(default)]
    r: bool,
    #[serde(default)]
    t: bool,
    #[serde(default)]
    rl: Vec<String>,
}

static CATALOG: OnceLock<HashMap<String, CatalogEntry>> = OnceLock::new();

fn catalog_map() -> &'static HashMap<String, CatalogEntry> {
    CATALOG.get_or_init(|| {
        let entries: Vec<CatalogEntry> =
            serde_json::from_str(RAW_CATALOG_JSON).unwrap_or_default();
        let mut map = HashMap::with_capacity(entries.len());
        for entry in entries {
            let key = entry.id.trim().to_ascii_lowercase();
            if !key.is_empty() {
                map.entry(key).or_insert(entry);
            }
        }
        map
    })
}

/// Returns `true` for obvious non-chat audio/ASR/TTS/video/image/embedding/reranker models.
pub fn is_non_chat_model_id(model_id: &str) -> bool {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    let bare_lower = trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    NON_CHAT_MARKERS
        .iter()
        .any(|marker| bare_lower.contains(marker))
}

/// Looks up a model identifier in the embedded offline model catalog, normalizing vendor
/// prefixes, relay/alias tags, dot/dash version separators, and trailing date snapshots.
pub fn lookup_catalog_model(model_id: &str) -> Option<ModelInfo> {
    let trimmed = model_id.trim();
    if trimmed.is_empty() || is_non_chat_model_id(trimmed) {
        return None;
    }

    let bare_lower = trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    if bare_lower.is_empty() {
        return None;
    }

    let catalog = catalog_map();
    for candidate in build_candidates(&bare_lower) {
        if let Some(entry) = catalog.get(&candidate) {
            return Some(entry_to_model_info(trimmed, &bare_lower, entry));
        }
    }

    None
}

fn entry_to_model_info(original_id: &str, bare_lower: &str, entry: &CatalogEntry) -> ModelInfo {
    let display_name = if entry.name.trim().is_empty() {
        original_id.to_string()
    } else {
        entry.name.clone()
    };

    let reasoning_levels = if entry.r {
        if !entry.rl.is_empty() {
            entry.rl.clone()
        } else {
            default_reasoning_levels(bare_lower)
        }
    } else {
        Vec::new()
    };

    ModelInfo {
        id: original_id.to_string(),
        display_name,
        context_window: entry.ctx,
        max_output_tokens: entry.out,
        input_price_per_m: entry.input_price_per_m,
        output_price_per_m: entry.out_p,
        cached_input_price_per_m: entry.cr,
        cache_write_price_per_m: entry.cw,
        supports_vision: entry.v,
        supports_reasoning: entry.r,
        supports_tools: entry.t,
        reasoning_levels,
        enabled: true,
        upstream_id: None,
        user_modified: false,
    }
}

fn default_reasoning_levels(bare_lower: &str) -> Vec<String> {
    let levels: &[&str] = if bare_lower.starts_with("claude-") {
        &["low", "medium", "high", "max"]
    } else if bare_lower.starts_with("gemini-")
        || bare_lower.starts_with("gpt-")
        || bare_lower.starts_with("o3")
        || bare_lower.starts_with("o4")
    {
        &["low", "medium", "high", "xhigh"]
    } else {
        &["low", "medium", "high"]
    };
    levels.iter().map(|s| (*s).to_string()).collect()
}

fn build_candidates(bare_lower: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(12);

    // 1. Exact bare lowercase.
    push_unique(&mut out, bare_lower.to_string());

    // 2. Strip `:...` or `@...` suffix.
    let no_tag = strip_tag_suffix(bare_lower);
    push_unique(&mut out, no_tag.to_string());

    // 3. Strip relay/alias suffixes (`-aliyun`, `-latest`, `-thinking`, `-preview`, `-free`).
    let no_relay = strip_relay_suffixes(no_tag);
    push_unique(&mut out, no_relay.to_string());

    // 4. Version dot/dash swap (`.` <-> `-`).
    push_dot_dash_variants(&mut out, no_tag);
    push_dot_dash_variants(&mut out, no_relay);

    // 5. Strip trailing `-YYYYMMDD` or `-YYYY-MM-DD` date snapshot.
    for base in [no_tag, no_relay] {
        if let Some(no_date) = strip_date_suffix(base) {
            push_unique(&mut out, no_date.to_string());
            let no_date_no_relay = strip_relay_suffixes(no_date);
            push_unique(&mut out, no_date_no_relay.to_string());
            push_dot_dash_variants(&mut out, no_date);
            push_dot_dash_variants(&mut out, no_date_no_relay);
        }
    }

    out
}

fn push_unique(out: &mut Vec<String>, candidate: String) {
    if !candidate.is_empty() && !out.iter().any(|existing| existing == &candidate) {
        out.push(candidate);
    }
}

fn push_dot_dash_variants(out: &mut Vec<String>, s: &str) {
    if let Some(dashed) = swap_version_dots_to_dashes(s) {
        push_unique(out, dashed);
    }
    if let Some(dotted) = swap_version_dashes_to_dots(s) {
        push_unique(out, dotted);
    }
}

fn strip_tag_suffix(s: &str) -> &str {
    let mut end = s.len();
    if let Some(idx) = s.find(':') {
        end = end.min(idx);
    }
    if let Some(idx) = s.find('@') {
        end = end.min(idx);
    }
    s.get(..end).unwrap_or(s)
}

fn strip_relay_suffixes(mut s: &str) -> &str {
    loop {
        let mut changed = false;
        for suffix in RELAY_ALIAS_SUFFIXES {
            if let Some(stripped) = s.strip_suffix(suffix) {
                if !stripped.is_empty() {
                    s = stripped;
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
    s
}

fn strip_date_suffix(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    // `-YYYY-MM-DD` (11 bytes)
    if bytes.len() > 11
        && bytes[bytes.len() - 11] == b'-'
        && bytes[bytes.len() - 6] == b'-'
        && bytes[bytes.len() - 3] == b'-'
        && bytes[bytes.len() - 10..bytes.len() - 6]
            .iter()
            .all(u8::is_ascii_digit)
        && bytes[bytes.len() - 5..bytes.len() - 3]
            .iter()
            .all(u8::is_ascii_digit)
        && bytes[bytes.len() - 2..].iter().all(u8::is_ascii_digit)
    {
        return s.get(..bytes.len() - 11);
    }
    // `-YYYYMMDD` (9 bytes)
    if bytes.len() > 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..].iter().all(u8::is_ascii_digit)
    {
        return s.get(..bytes.len() - 9);
    }
    None
}

fn swap_version_dots_to_dashes(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut changed = false;
    for i in 0..bytes.len() {
        if bytes[i] == b'.'
            && i > 0
            && i + 1 < bytes.len()
            && bytes[i - 1].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
        {
            out.push(b'-');
            changed = true;
        } else {
            out.push(bytes[i]);
        }
    }
    if changed {
        String::from_utf8(out).ok()
    } else {
        None
    }
}

fn swap_version_dashes_to_dots(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut changed = false;
    for i in 0..bytes.len() {
        if bytes[i] == b'-' && i > 0 && bytes[i - 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let digit_len = j - (i + 1);
            let ends_cleanly = j == bytes.len() || bytes[j] == b'-';
            if (1..=2).contains(&digit_len) && ends_cleanly {
                out.push(b'.');
                changed = true;
                continue;
            }
        }
        out.push(bytes[i]);
    }
    if changed {
        String::from_utf8(out).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_loads_all_models_without_non_chat_false_positives() {
        let map = catalog_map();
        assert!(
            map.len() >= 500,
            "expected compact offline catalog to contain 500+ models, got {}",
            map.len()
        );
        for key in map.keys() {
            assert!(
                !is_non_chat_model_id(key),
                "catalog chat model '{key}' must not be flagged as non-chat"
            );
        }
    }

    #[test]
    fn lookup_catalog_model_resolves_frontier_models_with_real_windows_and_pricing() {
        let cases = [
            (
                "deepseek/deepseek-v4.1-flash",
                1_000_000,
                384_000,
                true,
                true,
                vec!["low", "high", "max"],
            ),
            (
                "moonshotai/kimi-k3.1-pro",
                1_048_576,
                1_048_576,
                true,
                true,
                vec!["low", "high", "max"],
            ),
            (
                "z-ai/glm-5.3",
                1_000_000,
                131_072,
                false,
                true,
                vec!["low", "high", "max"],
            ),
            (
                "Anthropic/Claude-Fable-5.2",
                1_000_000,
                128_000,
                true,
                true,
                vec!["low", "medium", "high", "xhigh", "max"],
            ),
            (
                "OpenAI/GPT-6-Astra",
                1_050_000,
                128_000,
                true,
                true,
                vec!["low", "medium", "high", "xhigh", "max"],
            ),
            (
                "Google/Gemini-4-Neon",
                1_048_576,
                65_536,
                true,
                true,
                vec!["low", "medium", "high", "xhigh"],
            ),
            (
                "Qwen/Qwen3.8-Max",
                1_000_000,
                131_072,
                true,
                true,
                vec!["low", "medium", "xhigh"],
            ),
        ];

        for (id, expected_ctx, expected_out, expected_vision, expected_reasoning, expected_levels) in
            cases
        {
            let info = lookup_catalog_model(id)
                .unwrap_or_else(|| panic!("expected catalog hit for '{id}'"));
            assert_eq!(info.id, id);
            assert_eq!(info.context_window, expected_ctx, "ctx for '{id}'");
            assert_eq!(info.max_output_tokens, expected_out, "out for '{id}'");
            assert!(
                info.input_price_per_m > 0.0 && info.output_price_per_m > 0.0,
                "expected non-zero pricing for '{id}', got in={} out={}",
                info.input_price_per_m,
                info.output_price_per_m
            );
            assert_eq!(info.supports_vision, expected_vision, "vision for '{id}'");
            assert_eq!(
                info.supports_reasoning, expected_reasoning,
                "reasoning for '{id}'"
            );
            assert!(info.supports_tools, "tools for '{id}'");
            assert_eq!(info.reasoning_levels, expected_levels, "levels for '{id}'");
            assert!(info.enabled);
        }
    }

    #[test]
    fn lookup_catalog_model_normalizes_tags_suffixes_dot_dash_and_dates() {
        // `:free` tag suffix
        let tagged = lookup_catalog_model("deepseek/deepseek-v4.1-flash:free").expect("tag");
        assert_eq!(tagged.id, "deepseek/deepseek-v4.1-flash:free");
        assert!(tagged.input_price_per_m > 0.0);

        // `@date` suffix
        let at_dated = lookup_catalog_model("anthropic/claude-sonnet-4-5@20250929").expect("@date");
        assert_eq!(at_dated.context_window, 1_000_000);
        assert!((at_dated.input_price_per_m - 3.0).abs() < 1e-9);

        // Relay suffix `-aliyun` + dot/dash swap
        let ali = lookup_catalog_model("z-ai/glm-5-3-aliyun").expect("aliyun");
        assert_eq!(ali.id, "z-ai/glm-5-3-aliyun");
        assert!(ali.input_price_per_m > 0.0);

        // Date snapshot `-YYYYMMDD` + dot/dash swap (`claude-sonnet-4-5-20250929` -> `claude-sonnet-4.5`)
        let snap = lookup_catalog_model("claude-sonnet-4-5-20250929").expect("snap");
        assert_eq!(snap.context_window, 1_000_000);
        assert!((snap.input_price_per_m - 3.0).abs() < 1e-9);

        // Date snapshot `-YYYY-MM-DD`
        let dashed_date = lookup_catalog_model("gpt-4o-2026-01-15").expect("dashed date");
        assert_eq!(dashed_date.context_window, 128_000);
        assert!((dashed_date.input_price_per_m - 2.5).abs() < 1e-9);
    }

    #[test]
    fn non_chat_models_are_detected_and_excluded() {
        for id in [
            "qwen3-asr-flash",
            "Qwen/Qwen3-VL-Embedding-8B",
            "openai/whisper-large-v3",
            "bge-reranker-v2-m3",
            "qwen-image-plus",
            "gpt-image-1",
            "wan2.6-t2v-14b",
            "flux-1.1-pro",
            "omni-moderation-latest",
            "cosyvoice-v2",
            "gpt-4o-transcribe",
            "fish-speech-1.5",
            "mineru-2.5",
        ] {
            assert!(is_non_chat_model_id(id), "expected '{id}' to be non-chat");
            assert!(
                lookup_catalog_model(id).is_none(),
                "expected '{id}' not to match catalog"
            );
        }
    }
}
