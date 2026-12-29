use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pica_core::{
    builtin_presets_ref, infer_model_defaults, is_non_chat_model_id, resolve_proxy, ModelInfo,
    ProviderConfig, ProviderKind, ProviderPreset, ResolvedProxy, WireProtocol,
};
pub use pica_proto::models_probe_url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::GatewayError;
use crate::transport::{
    apply_extra_query_params, build_no_redirect_http_client, build_outbound_headers,
    read_response_bytes_capped, sanitize_proxy_text, sanitize_reqwest_error,
};
use crate::GatewayState;

const MAX_MODELS_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_MODEL_DISCOVERY_PAGES: usize = 10;
const DISCOVERY_TIMEOUT_SECS: u64 = 15;
const DEFAULT_DISCOVERED_CONTEXT_WINDOW: u64 = 128_000;
const DEFAULT_DISCOVERED_MAX_OUTPUT_TOKENS: u64 = 8_192;

/// One model descriptor discovered from a live upstream provider API.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FetchedModel {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_price_per_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_price_per_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_price_per_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_price_per_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<String>,
}

/// Fetches the live model catalog from `provider`'s upstream API honoring the resolved
/// proxy for `key_ref` (or the first enabled key when omitted) and `global_default_proxy`.
///
/// Always uses a no-redirect HTTP client so credentials are never leaked across redirects.
pub async fn fetch_upstream_models(
    provider: &ProviderConfig,
    api_key: Option<&str>,
    key_ref: Option<&str>,
    global_default_proxy: Option<&str>,
) -> Result<Vec<FetchedModel>, GatewayError> {
    let (resolved_proxy, timeout_secs) =
        resolve_discovery_transport(provider, key_ref, global_default_proxy)?;
    let http = build_no_redirect_http_client(&resolved_proxy, timeout_secs)?;
    fetch_upstream_models_with_client(&http, &resolved_proxy, provider, api_key, timeout_secs).await
}

/// Compatibility wrapper retaining the legacy `_base_http` parameter for callers that still
/// pass a prebuilt client; delegates to [`fetch_upstream_models`].
pub async fn fetch_upstream_models_with_global_proxy(
    _base_http: &reqwest::Client,
    provider: &ProviderConfig,
    api_key: Option<&str>,
    key_ref: Option<&str>,
    global_default_proxy: Option<&str>,
) -> Result<Vec<FetchedModel>, GatewayError> {
    fetch_upstream_models(provider, api_key, key_ref, global_default_proxy).await
}

pub(crate) async fn fetch_upstream_models_with_state(
    state: &GatewayState,
    provider: &ProviderConfig,
    api_key: Option<&str>,
    key_ref: Option<&str>,
    global_default_proxy: Option<&str>,
) -> Result<Vec<FetchedModel>, GatewayError> {
    let (resolved_proxy, timeout_secs) =
        resolve_discovery_transport(provider, key_ref, global_default_proxy)?;
    let http = state.http_client(&resolved_proxy, timeout_secs)?;
    fetch_upstream_models_with_client(&http, &resolved_proxy, provider, api_key, timeout_secs).await
}

fn resolve_discovery_transport(
    provider: &ProviderConfig,
    key_ref: Option<&str>,
    global_default_proxy: Option<&str>,
) -> Result<(ResolvedProxy, u64), GatewayError> {
    if matches!(provider.kind, ProviderKind::Plugin { .. }) {
        return Err(GatewayError::BadRequest(
            "plugin providers do not support HTTP model discovery; use the plugin models endpoint"
                .to_string(),
        ));
    }

    let key_mode = match key_ref.map(str::trim).filter(|s| !s.is_empty()) {
        Some(kr) => provider
            .find_key_entry(kr)
            .map(|e| e.proxy_mode)
            .unwrap_or_default(),
        None => provider
            .effective_keys()
            .into_iter()
            .find(|e| e.enabled)
            .map(|e| e.proxy_mode)
            .unwrap_or_default(),
    };
    let resolved_proxy = resolve_proxy(
        &key_mode,
        &provider.proxy_mode,
        provider.proxy.as_deref(),
        global_default_proxy,
    );
    let timeout_secs = provider.timeout_secs.unwrap_or(DISCOVERY_TIMEOUT_SECS).max(1);
    Ok((resolved_proxy, timeout_secs))
}

async fn fetch_upstream_models_with_client(
    http: &reqwest::Client,
    resolved_proxy: &ResolvedProxy,
    provider: &ProviderConfig,
    api_key: Option<&str>,
    timeout_secs: u64,
) -> Result<Vec<FetchedModel>, GatewayError> {
    let proxy_hint = resolved_proxy.custom_url().map(str::to_string);
    let base = provider.base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(GatewayError::BadRequest(
            "provider base_url must not be empty".to_string(),
        ));
    }

    let primary_url = models_probe_url(provider.protocol, base);
    let outcome = match fetch_models_url(
        http,
        &primary_url,
        provider,
        provider.protocol,
        api_key,
        timeout_secs,
        proxy_hint.as_deref(),
    )
    .await
    {
        Ok(models) => Ok(models),
        Err(primary_err) => {
            let should_fallback = provider.id.trim().eq_ignore_ascii_case("ollama")
                || is_localhost_url(base);
            if !should_fallback {
                return Err(primary_err);
            }

            match fetch_ollama_tags(
                http,
                base,
                provider,
                api_key,
                timeout_secs,
                proxy_hint.as_deref(),
            )
            .await
            {
                Ok(models) => Ok(models),
                Err(fallback_err) => Err(GatewayError::BadGateway(format!(
                    "{primary_err}; fallback /api/tags also failed: {fallback_err}"
                ))),
            }
        }
    };

    outcome.map_err(|err| match err {
        GatewayError::BadRequest(m) => {
            GatewayError::BadRequest(sanitize_proxy_text(&m, proxy_hint.as_deref()))
        }
        GatewayError::BadGateway(m) => {
            GatewayError::BadGateway(sanitize_proxy_text(&m, proxy_hint.as_deref()))
        }
        other => other,
    })
}

/// Merges discovered models into `provider.models`, preserving customized existing models and
/// resolving new models with priority:
/// live upstream explicit value > exact/vendor-stripped preset > `infer_model_defaults(id)` >
/// generic fallback (`context_window: 128000`, `max_output_tokens: 8192`).
///
/// Existing models that still hold untouched generic defaults are safely backfilled when richer
/// metadata is resolved. Returns `(merged_provider, added_count, updated_count)`.
pub fn merge_fetched_models(
    provider: &ProviderConfig,
    fetched: &[FetchedModel],
) -> (ProviderConfig, usize, usize) {
    let mut merged = provider.clone();
    let mut existing_indices: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, m) in merged.models.iter().enumerate() {
        existing_indices.entry(m.id.clone()).or_insert(idx);
    }
    let mut processed: BTreeSet<String> = BTreeSet::new();
    let mut added = 0usize;
    let mut updated = 0usize;

    let presets = builtin_presets_ref();
    for item in fetched {
        let id = item.id.trim();
        if id.is_empty() || !processed.insert(id.to_string()) {
            continue;
        }

        let resolved = resolve_fetched_model(presets, provider, item, id);

        if let Some(&idx) = existing_indices.get(id) {
            let target = &mut merged.models[idx];
            if target.user_modified {
                continue;
            }
            let non_chat = is_non_chat_model_id(id);
            if is_unpriced(target)
                && is_standard_autofill_context(target.context_window)
                && (has_richer_metadata(&resolved) || non_chat)
            {
                let before = target.clone();
                if non_chat {
                    target.supports_reasoning = false;
                    target.reasoning_levels.clear();
                } else {
                    if target.display_name.trim().is_empty() || target.display_name == target.id {
                        target.display_name = resolved.display_name;
                    }
                    if target.context_window == 0
                        || resolved.context_window != DEFAULT_DISCOVERED_CONTEXT_WINDOW
                    {
                        target.context_window = resolved.context_window;
                    }
                    if target.max_output_tokens == 0
                        || resolved.max_output_tokens != DEFAULT_DISCOVERED_MAX_OUTPUT_TOKENS
                    {
                        target.max_output_tokens = resolved.max_output_tokens;
                    }
                    if resolved.input_price_per_m > 0.0
                        || resolved.output_price_per_m > 0.0
                        || resolved.cached_input_price_per_m > 0.0
                        || resolved.cache_write_price_per_m > 0.0
                    {
                        target.input_price_per_m = resolved.input_price_per_m;
                        target.output_price_per_m = resolved.output_price_per_m;
                        target.cached_input_price_per_m = resolved.cached_input_price_per_m;
                        target.cache_write_price_per_m = resolved.cache_write_price_per_m;
                    }
                    target.supports_vision = resolved.supports_vision;
                    target.supports_reasoning = resolved.supports_reasoning;
                    target.supports_tools = resolved.supports_tools;
                    target.reasoning_levels = resolved.reasoning_levels;
                }
                if *target != before {
                    updated += 1;
                }
            } else if !non_chat {
                let before = target.clone();
                if !item.reasoning_levels.is_empty()
                    && target.reasoning_levels != item.reasoning_levels
                {
                    target.supports_reasoning = true;
                    target.reasoning_levels = item.reasoning_levels.clone();
                } else if target.supports_reasoning
                    && !resolved.reasoning_levels.is_empty()
                    && (target.reasoning_levels.is_empty()
                        || is_generic_default_reasoning_levels(&target.reasoning_levels))
                    && target.reasoning_levels != resolved.reasoning_levels
                {
                    target.reasoning_levels = resolved.reasoning_levels.clone();
                }
                if *target != before {
                    updated += 1;
                }
            }
            continue;
        }

        let new_idx = merged.models.len();
        merged.models.push(resolved);
        existing_indices.insert(id.to_string(), new_idx);
        added += 1;
    }

    (merged, added, updated)
}

/// Authoritative merge for plugin-backed providers: live plugin models replace unmodified
/// existing catalog entries (including metadata and obsolete IDs), while user-modified models
/// are preserved and per-model `enabled` / `upstream_id` settings are retained.
pub fn merge_plugin_fetched_models(
    provider: &ProviderConfig,
    fetched: &[FetchedModel],
) -> (ProviderConfig, usize, usize) {
    let live_ids: BTreeSet<String> = fetched
        .iter()
        .map(|m| m.id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    if live_ids.is_empty() {
        return (provider.clone(), 0, 0);
    }

    let mut merged = provider.clone();
    merged
        .models
        .retain(|m| m.user_modified || live_ids.contains(m.id.as_str()));

    let mut existing_indices: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, m) in merged.models.iter().enumerate() {
        existing_indices.entry(m.id.clone()).or_insert(idx);
    }
    let mut processed: BTreeSet<String> = BTreeSet::new();
    let mut added = 0usize;
    let mut updated = 0usize;

    let presets = builtin_presets_ref();
    for item in fetched {
        let id = item.id.trim();
        if id.is_empty() || !processed.insert(id.to_string()) {
            continue;
        }
        let mut resolved = resolve_fetched_model(presets, provider, item, id);
        if let Some(&idx) = existing_indices.get(id) {
            let target = &mut merged.models[idx];
            if target.user_modified {
                continue;
            }
            resolved.enabled = target.enabled;
            resolved.upstream_id = target.upstream_id.clone();
            if *target != resolved {
                *target = resolved;
                updated += 1;
            }
            continue;
        }
        let new_idx = merged.models.len();
        merged.models.push(resolved);
        existing_indices.insert(id.to_string(), new_idx);
        added += 1;
    }

    (merged, added, updated)
}

fn is_unpriced(m: &ModelInfo) -> bool {
    m.input_price_per_m == 0.0
        && m.output_price_per_m == 0.0
        && m.cached_input_price_per_m == 0.0
        && m.cache_write_price_per_m == 0.0
}

fn is_generic_default_reasoning_levels(levels: &[String]) -> bool {
    levels.len() == 3
        && levels[0].eq_ignore_ascii_case("low")
        && levels[1].eq_ignore_ascii_case("medium")
        && levels[2].eq_ignore_ascii_case("high")
}

fn is_standard_autofill_context(ctx: u64) -> bool {
    matches!(ctx, 0 | 128_000 | 131_072 | 200_000 | 262_144 | 1_048_576)
}

fn has_richer_metadata(resolved: &ModelInfo) -> bool {
    resolved.context_window != DEFAULT_DISCOVERED_CONTEXT_WINDOW
        || resolved.max_output_tokens != DEFAULT_DISCOVERED_MAX_OUTPUT_TOKENS
        || resolved.input_price_per_m > 0.0
        || resolved.output_price_per_m > 0.0
        || resolved.cached_input_price_per_m > 0.0
        || resolved.cache_write_price_per_m > 0.0
        || resolved.supports_vision
        || resolved.supports_reasoning
        || !resolved.reasoning_levels.is_empty()
}

fn resolve_fetched_model(
    presets: &[ProviderPreset],
    provider: &ProviderConfig,
    item: &FetchedModel,
    id: &str,
) -> ModelInfo {
    let non_chat = is_non_chat_model_id(id);
    let base = if non_chat {
        None
    } else {
        find_preset_model(presets, provider, id).or_else(|| infer_model_defaults(id))
    };

    let fetched_display = item.display_name.trim();
    let display_name = if !fetched_display.is_empty() && fetched_display != id {
        fetched_display.to_string()
    } else if let Some(base_name) = base
        .as_ref()
        .map(|b| b.display_name.trim())
        .filter(|s| !s.is_empty())
    {
        base_name.to_string()
    } else {
        id.to_string()
    };

    let context_window = item
        .context_window
        .filter(|v| *v > 0)
        .or_else(|| base.as_ref().map(|b| b.context_window).filter(|v| *v > 0))
        .unwrap_or(DEFAULT_DISCOVERED_CONTEXT_WINDOW);

    let max_output_tokens = item
        .max_output_tokens
        .filter(|v| *v > 0)
        .or_else(|| {
            base.as_ref()
                .map(|b| b.max_output_tokens)
                .filter(|v| *v > 0)
        })
        .unwrap_or(DEFAULT_DISCOVERED_MAX_OUTPUT_TOKENS);

    let input_price_per_m = item
        .input_price_per_m
        .or_else(|| base.as_ref().map(|b| b.input_price_per_m))
        .unwrap_or(0.0);
    let output_price_per_m = item
        .output_price_per_m
        .or_else(|| base.as_ref().map(|b| b.output_price_per_m))
        .unwrap_or(0.0);
    let cached_input_price_per_m = item
        .cached_input_price_per_m
        .or_else(|| base.as_ref().map(|b| b.cached_input_price_per_m))
        .unwrap_or(0.0);
    let cache_write_price_per_m = item
        .cache_write_price_per_m
        .or_else(|| base.as_ref().map(|b| b.cache_write_price_per_m))
        .unwrap_or(0.0);

    let supports_vision = item
        .supports_vision
        .or_else(|| base.as_ref().map(|b| b.supports_vision))
        .unwrap_or(false);
    let supports_reasoning = if non_chat {
        false
    } else {
        item.supports_reasoning
            .or_else(|| base.as_ref().map(|b| b.supports_reasoning))
            .unwrap_or(false)
    };
    let supports_tools = item
        .supports_tools
        .or_else(|| base.as_ref().map(|b| b.supports_tools))
        .unwrap_or(true);
    let reasoning_levels = if non_chat {
        Vec::new()
    } else if !item.reasoning_levels.is_empty() {
        item.reasoning_levels.clone()
    } else if supports_reasoning {
        base.as_ref()
            .map(|b| b.reasoning_levels.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    ModelInfo {
        id: id.to_string(),
        display_name,
        context_window,
        max_output_tokens,
        input_price_per_m,
        output_price_per_m,
        cached_input_price_per_m,
        cache_write_price_per_m,
        supports_vision,
        supports_reasoning,
        supports_tools,
        reasoning_levels,
        enabled: true,
        upstream_id: None,
        user_modified: false,
    }
}

// ---------- Internal helpers ----------

fn append_query_param(raw_url: &str, key: &str, value: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    parsed.query_pairs_mut().append_pair(key, value);
    parsed.into()
}

fn next_models_page_cursor(
    protocol: WireProtocol,
    json: &Value,
    page_models: &[FetchedModel],
) -> Option<String> {
    match protocol {
        WireProtocol::Anthropic => {
            if json.get("has_more").and_then(Value::as_bool) != Some(true) {
                return None;
            }
            json.get("last_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    page_models
                        .last()
                        .map(|m| m.id.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
        }
        WireProtocol::Gemini => json
            .get("nextPageToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses => None,
    }
}

async fn fetch_models_url(
    http: &reqwest::Client,
    url: &str,
    provider: &ProviderConfig,
    protocol: WireProtocol,
    api_key: Option<&str>,
    timeout_secs: u64,
    proxy_hint: Option<&str>,
) -> Result<Vec<FetchedModel>, GatewayError> {
    let base_url = apply_extra_query_params(url, &provider.extra_query_params);
    let headers = build_outbound_headers(provider, api_key, &[]);
    let mut all_models: Vec<FetchedModel> = Vec::new();
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut seen_cursors: BTreeSet<String> = BTreeSet::new();
    let mut cursor: Option<String> = None;

    for _page in 0..MAX_MODEL_DISCOVERY_PAGES {
        let page_url = match (&cursor, protocol) {
            (Some(token), WireProtocol::Anthropic) => {
                append_query_param(&base_url, "after_id", token)
            }
            (Some(token), WireProtocol::Gemini) => {
                append_query_param(&base_url, "pageToken", token)
            }
            _ => base_url.clone(),
        };

        let resp = http
            .get(&page_url)
            .timeout(Duration::from_secs(timeout_secs.max(1)))
            .headers(headers.clone())
            .send()
            .await
            .map_err(|e| {
                GatewayError::BadGateway(format!(
                    "model discovery request failed: {}",
                    sanitize_reqwest_error(e, proxy_hint)
                ))
            })?;
        let status = resp.status();
        if !status.is_success() {
            return Err(GatewayError::BadGateway(format!(
                "upstream returned HTTP {}",
                status.as_u16()
            )));
        }

        let bytes = read_response_bytes_capped(resp, MAX_MODELS_RESPONSE_BYTES)
            .await
            .map_err(|e| {
                GatewayError::BadGateway(format!("failed reading model discovery response: {e}"))
            })?;
        let json: Value = serde_json::from_slice(&bytes).map_err(|e| {
            GatewayError::BadGateway(format!("invalid JSON in model discovery response: {e}"))
        })?;

        let parsed = match protocol {
            WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses => parse_openai_models(&json),
            WireProtocol::Anthropic => parse_anthropic_models(&json),
            WireProtocol::Gemini => parse_gemini_models(&json),
        }
        .map_err(GatewayError::BadGateway)?;

        let next_cursor = next_models_page_cursor(protocol, &json, &parsed);
        for item in parsed {
            if seen_ids.insert(item.id.clone()) {
                all_models.push(item);
            }
        }

        match next_cursor {
            Some(next) if seen_cursors.insert(next.clone()) => {
                cursor = Some(next);
            }
            _ => break,
        }
    }

    Ok(all_models)
}

async fn fetch_ollama_tags(
    http: &reqwest::Client,
    base_no_slash: &str,
    provider: &ProviderConfig,
    api_key: Option<&str>,
    timeout_secs: u64,
    proxy_hint: Option<&str>,
) -> Result<Vec<FetchedModel>, GatewayError> {
    let origin = origin_from_url(base_no_slash).ok_or_else(|| {
        GatewayError::BadGateway("unable to derive local origin for /api/tags fallback".to_string())
    })?;
    let url = apply_extra_query_params(&format!("{origin}/api/tags"), &provider.extra_query_params);

    let headers = build_outbound_headers(provider, api_key, &[]);
    let resp = http
        .get(&url)
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .headers(headers)
        .send()
        .await
        .map_err(|e| {
            GatewayError::BadGateway(format!(
                "local /api/tags request failed: {}",
                sanitize_reqwest_error(e, proxy_hint)
            ))
        })?;
    let status = resp.status();
    if !status.is_success() {
        return Err(GatewayError::BadGateway(format!(
            "local /api/tags returned HTTP {}",
            status.as_u16()
        )));
    }

    let bytes = read_response_bytes_capped(resp, MAX_MODELS_RESPONSE_BYTES)
        .await
        .map_err(|e| {
            GatewayError::BadGateway(format!("failed reading /api/tags response: {e}"))
        })?;
    let json: Value = serde_json::from_slice(&bytes).map_err(|e| {
        GatewayError::BadGateway(format!("invalid JSON in /api/tags response: {e}"))
    })?;

    parse_ollama_tags(&json).map_err(GatewayError::BadGateway)
}

fn parse_u64_positive(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                (u > 0).then_some(u)
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f >= 1.0 && f <= u64::MAX as f64 {
                    Some(f as u64)
                } else {
                    None
                }
            } else {
                None
            }
        }
        Value::String(s) => {
            let t = s.trim();
            if let Ok(u) = t.parse::<u64>() {
                (u > 0).then_some(u)
            } else if let Ok(f) = t.parse::<f64>() {
                if f.is_finite() && f >= 1.0 && f <= u64::MAX as f64 {
                    Some(f as u64)
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_nonneg_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite() && *f >= 0.0),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite() && *f >= 0.0),
        _ => None,
    }
}

fn parse_bool_value(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn round_price_4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn first_u64(candidates: &[Option<&Value>]) -> Option<u64> {
    candidates.iter().flatten().find_map(|v| parse_u64_positive(v))
}

fn first_bool(candidates: &[Option<&Value>]) -> Option<bool> {
    candidates.iter().flatten().find_map(|v| parse_bool_value(v))
}

fn extract_context_window(item: &Value) -> Option<u64> {
    first_u64(&[
        item.get("context_length"),
        item.get("context_window"),
        item.get("max_input_tokens"),
        item.get("max_context_length"),
        item.get("max_context_window"),
        item.get("max_model_len"),
        item.get("input_token_limit"),
        item.get("inputTokenLimit"),
        item.get("n_ctx"),
        item.get("top_provider").and_then(|v| v.get("context_length")),
        item.get("limits").and_then(|v| v.get("context")),
        item.get("limit").and_then(|v| v.get("context")),
    ])
}

fn extract_max_output_tokens(item: &Value) -> Option<u64> {
    first_u64(&[
        item.get("max_output_tokens"),
        item.get("max_completion_tokens"),
        item.get("max_output_length"),
        item.get("output_token_limit"),
        item.get("outputTokenLimit"),
        item.get("top_provider")
            .and_then(|v| v.get("max_completion_tokens")),
        item.get("limits").and_then(|v| v.get("output")),
        item.get("limit").and_then(|v| v.get("output")),
        item.get("max_tokens"),
    ])
}

fn parse_reasoning_level_array(val: &Value) -> Vec<String> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in arr {
        let raw = match entry {
            Value::String(s) => Some(s.as_str()),
            Value::Object(map) => map
                .get("effort")
                .or_else(|| map.get("id"))
                .or_else(|| map.get("name"))
                .and_then(Value::as_str),
            _ => None,
        };
        if let Some(level) = raw.map(str::trim).filter(|s| !s.is_empty()) {
            let key = level.to_ascii_lowercase();
            if seen.insert(key) {
                out.push(level.to_string());
            }
        }
    }
    out
}

fn extract_reasoning_levels(item: &Value) -> Vec<String> {
    // 1. Structured `reasoning_options`: e.g. `[{"type":"effort","values":["low","high","max"]}]`
    if let Some(opts) = item.get("reasoning_options").and_then(Value::as_array) {
        for opt in opts {
            if let Some(map) = opt.as_object() {
                let is_effort = map
                    .get("type")
                    .and_then(Value::as_str)
                    .map(|t| t.eq_ignore_ascii_case("effort"))
                    .unwrap_or(false);
                if is_effort || map.contains_key("values") || map.contains_key("efforts") {
                    for key in ["values", "efforts", "levels"] {
                        if let Some(arr) = map.get(key) {
                            let levels = parse_reasoning_level_array(arr);
                            if !levels.is_empty() {
                                return levels;
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Direct & nested upstream array schemas across OpenRouter, NewAPI, LiteLLM, Magpie, etc.
    let candidates = [
        item.get("supported_reasoning_levels"),
        item.get("reasoning_levels"),
        item.get("reasoning_efforts"),
        item.get("effort_levels"),
        item.get("supported_efforts"),
        item.get("thinking_levels"),
        item.get("thinking_efforts"),
        item.get("think_efforts")
            .and_then(|v| v.get("supported_efforts").or(Some(v))),
        item.get("thinking")
            .and_then(|v| v.get("efforts").or_else(|| v.get("levels")).or_else(|| v.get("supported_efforts"))),
        item.get("reasoning")
            .and_then(|v| v.get("efforts").or_else(|| v.get("levels")).or_else(|| v.get("supported_efforts")).or_else(|| v.get("values"))),
        item.get("capabilities").and_then(|c| {
            c.get("reasoning_levels")
                .or_else(|| c.get("reasoning_efforts"))
                .or_else(|| c.get("thinking_levels"))
                .or_else(|| c.get("efforts"))
        }),
    ];
    for candidate in candidates.into_iter().flatten() {
        let levels = parse_reasoning_level_array(candidate);
        if !levels.is_empty() {
            return levels;
        }
    }
    Vec::new()
}

fn array_contains_ci(val: Option<&Value>, needle: &str) -> bool {
    val.and_then(Value::as_array).is_some_and(|arr| {
        arr.iter().any(|entry| {
            entry
                .as_str()
                .map(str::trim)
                .is_some_and(|s| s.eq_ignore_ascii_case(needle))
        })
    })
}

fn extract_supports_vision(item: &Value) -> Option<bool> {
    if let Some(flag) = first_bool(&[
        item.get("supports_vision"),
        item.get("supports_images"),
        item.get("vision"),
        item.get("capabilities").and_then(|c| c.get("vision")),
    ]) {
        return Some(flag);
    }

    let modality_arrays = [
        item.get("architecture")
            .and_then(|a| a.get("input_modalities")),
        item.get("input_modalities"),
        item.get("modalities")
            .and_then(|m| m.get("input").or(Some(m))),
    ];
    for arr_opt in modality_arrays {
        if let Some(arr) = arr_opt.and_then(Value::as_array) {
            if arr.is_empty() {
                continue;
            }
            let has_image = arr.iter().any(|entry| {
                entry
                    .as_str()
                    .map(str::trim)
                    .is_some_and(|s| s.eq_ignore_ascii_case("image"))
            });
            return Some(has_image);
        }
    }
    None
}

fn extract_supports_reasoning(item: &Value, reasoning_levels: &[String]) -> Option<bool> {
    if let Some(flag) = first_bool(&[
        item.get("supports_reasoning"),
        item.get("supports_thinking"),
        item.get("reasoning"),
        item.get("capabilities").and_then(|c| c.get("reasoning")),
    ]) {
        return Some(flag);
    }
    if !reasoning_levels.is_empty() {
        return Some(true);
    }
    let supported_params = item.get("supported_parameters");
    if array_contains_ci(supported_params, "reasoning")
        || array_contains_ci(supported_params, "include_reasoning")
    {
        return Some(true);
    }
    None
}

fn extract_supports_tools(item: &Value) -> Option<bool> {
    if let Some(flag) = first_bool(&[
        item.get("supports_tools"),
        item.get("tools"),
        item.get("capabilities").and_then(|c| c.get("tools")),
        item.get("capabilities").and_then(|c| c.get("tool_call")),
    ]) {
        return Some(flag);
    }
    if array_contains_ci(item.get("supported_parameters"), "tools") {
        return Some(true);
    }
    None
}

fn parse_pricing_field(obj: &Value, keys: &[&str], scale_per_token: bool) -> Option<f64> {
    for key in keys {
        if let Some(val) = obj.get(*key).and_then(parse_nonneg_f64) {
            let scaled = if scale_per_token && val > 0.0 && val < 0.01 {
                val * 1_000_000.0
            } else {
                val
            };
            return Some(round_price_4(scaled));
        }
    }
    None
}

fn extract_pricing(item: &Value) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
    let mut input = item
        .get("input_price_per_m")
        .and_then(parse_nonneg_f64)
        .map(round_price_4);
    let mut output = item
        .get("output_price_per_m")
        .and_then(parse_nonneg_f64)
        .map(round_price_4);
    let mut cache_read = item
        .get("cached_input_price_per_m")
        .and_then(parse_nonneg_f64)
        .map(round_price_4);
    let mut cache_write = item
        .get("cache_write_price_per_m")
        .and_then(parse_nonneg_f64)
        .map(round_price_4);

    if let Some(pricing) = item.get("pricing").filter(|v| v.is_object()) {
        input = input
            .or_else(|| parse_pricing_field(pricing, &["input_per_m", "prompt_per_m"], false))
            .or_else(|| parse_pricing_field(pricing, &["prompt", "input"], true));
        output = output
            .or_else(|| parse_pricing_field(pricing, &["output_per_m", "completion_per_m"], false))
            .or_else(|| parse_pricing_field(pricing, &["completion", "output"], true));
        cache_read = cache_read
            .or_else(|| {
                parse_pricing_field(
                    pricing,
                    &["cached_input_per_m", "cache_read_per_m"],
                    false,
                )
            })
            .or_else(|| {
                parse_pricing_field(
                    pricing,
                    &["input_cache_read", "cache_read", "cached_input"],
                    true,
                )
            });
        cache_write = cache_write
            .or_else(|| parse_pricing_field(pricing, &["cache_write_per_m"], false))
            .or_else(|| {
                parse_pricing_field(pricing, &["input_cache_write", "cache_write"], true)
            });
    }

    for per_m_obj in [item.get("price"), item.get("magpie_price")]
        .into_iter()
        .flatten()
        .filter(|v| v.is_object())
    {
        input = input.or_else(|| {
            parse_pricing_field(
                per_m_obj,
                &["input_per_m", "prompt_per_m", "input", "prompt"],
                false,
            )
        });
        output = output.or_else(|| {
            parse_pricing_field(
                per_m_obj,
                &["output_per_m", "completion_per_m", "output", "completion"],
                false,
            )
        });
        cache_read = cache_read.or_else(|| {
            parse_pricing_field(
                per_m_obj,
                &[
                    "cached_input_per_m",
                    "cache_read_per_m",
                    "input_cache_read",
                    "cache_read",
                    "cached_input",
                ],
                false,
            )
        });
        cache_write = cache_write.or_else(|| {
            parse_pricing_field(
                per_m_obj,
                &["cache_write_per_m", "input_cache_write", "cache_write"],
                false,
            )
        });
    }

    (input, output, cache_read, cache_write)
}

fn extract_fetched_model(id: &str, display_name: String, item: &Value) -> FetchedModel {
    let reasoning_levels = extract_reasoning_levels(item);
    let (input_price_per_m, output_price_per_m, cached_input_price_per_m, cache_write_price_per_m) =
        extract_pricing(item);
    FetchedModel {
        id: id.to_string(),
        display_name,
        context_window: extract_context_window(item),
        max_output_tokens: extract_max_output_tokens(item),
        input_price_per_m,
        output_price_per_m,
        cached_input_price_per_m,
        cache_write_price_per_m,
        supports_vision: extract_supports_vision(item),
        supports_reasoning: extract_supports_reasoning(item, &reasoning_levels),
        supports_tools: extract_supports_tools(item),
        reasoning_levels,
    }
}

fn parse_openai_models(root: &Value) -> Result<Vec<FetchedModel>, String> {
    let data = root
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` array in models response".to_string())?;

    let mut out = Vec::new();
    for item in data {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display_name = item
            .get("display_name")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        out.push(extract_fetched_model(id, display_name, item));
    }
    Ok(out)
}

fn parse_anthropic_models(root: &Value) -> Result<Vec<FetchedModel>, String> {
    let data = root
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` array in Anthropic models response".to_string())?;

    let mut out = Vec::new();
    for item in data {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display_name = item
            .get("display_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        out.push(extract_fetched_model(id, display_name, item));
    }
    Ok(out)
}

fn parse_gemini_models(root: &Value) -> Result<Vec<FetchedModel>, String> {
    let models = root
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `models` array in Gemini models response".to_string())?;

    let mut out = Vec::new();
    for item in models {
        let Some(raw_name) = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let id = raw_name.strip_prefix("models/").unwrap_or(raw_name).trim();
        if id.is_empty() {
            continue;
        }
        let display_name = item
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        out.push(extract_fetched_model(id, display_name, item));
    }
    Ok(out)
}

fn parse_ollama_tags(root: &Value) -> Result<Vec<FetchedModel>, String> {
    let models = root
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `models` array in Ollama /api/tags response".to_string())?;

    let mut out = Vec::new();
    for item in models {
        let Some(name) = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        out.push(extract_fetched_model(name, name.to_string(), item));
    }
    Ok(out)
}

fn match_preset_models(models: &[ModelInfo], model_id: &str) -> Option<ModelInfo> {
    if let Some(found) = models.iter().find(|m| m.id.eq_ignore_ascii_case(model_id)) {
        return Some(found.clone());
    }
    let bare = model_id.rsplit('/').next().unwrap_or(model_id).trim();
    if !bare.is_empty() {
        if let Some(found) = models.iter().find(|m| {
            m.id.rsplit('/')
                .next()
                .unwrap_or(&m.id)
                .eq_ignore_ascii_case(bare)
        }) {
            return Some(found.clone());
        }
    }
    None
}

fn find_preset_model(
    presets: &[ProviderPreset],
    provider: &ProviderConfig,
    model_id: &str,
) -> Option<ModelInfo> {
    let provider_id = provider.id.trim();
    let provider_base = provider.base_url.trim().trim_end_matches('/');

    // 1) Preset keyed by the provider's own id.
    if let Some(preset) = presets
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(provider_id))
    {
        if let Some(found) = match_preset_models(&preset.models, model_id) {
            return Some(found);
        }
    }

    // 2) Preset matching both default base URL and wire protocol (e.g. custom provider id
    // created from a built-in preset).
    for preset in presets {
        if preset.protocol == provider.protocol
            && preset.default_base_url.trim().trim_end_matches('/') == provider_base
        {
            if let Some(found) = match_preset_models(&preset.models, model_id) {
                return Some(found);
            }
        }
    }

    // 3) Any non-plugin preset for the same wire protocol containing this model id.
    // Plugin presets (e.g. WorkBuddy) carry $0 pricing and platform-specific caps and must
    // never shadow catalog metadata for ordinary API-key relays.
    for preset in presets {
        if preset.protocol == provider.protocol
            && !matches!(preset.kind, ProviderKind::Plugin { .. })
        {
            if let Some(found) = match_preset_models(&preset.models, model_id) {
                return Some(found);
            }
        }
    }

    None
}

fn is_localhost_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some((_, rest)) = trimmed.split_once("://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "0.0.0.0"
    )
}

fn origin_from_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    if scheme.is_empty() {
        return None;
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_core::{ProxyMode, RoutingStrategy};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn sample_provider(id: &str, protocol: WireProtocol, base_url: &str) -> ProviderConfig {
        ProviderConfig {
            id: id.to_string(),
            name: id.to_string(),
            kind: ProviderKind::ApiKey,
            protocol,
            base_url: base_url.to_string(),
            models: Vec::new(),
            key_refs: Vec::new(),
            keys: Vec::new(),
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::default(),
            key_strategy: RoutingStrategy::default(),
            timeout_secs: None,
            extra_headers: BTreeMap::new(),
            extra_query_params: BTreeMap::new(),
            skip_redaction: None,
            icon_url: None,
        }
    }

    #[test]
    fn models_probe_url_respects_protocol_and_existing_version_segment() {
        assert_eq!(
            models_probe_url(WireProtocol::OpenAiChat, "https://api.openai.com/v1"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            models_probe_url(WireProtocol::OpenAiChat, "https://api.openai.com"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            models_probe_url(WireProtocol::OpenAiChat, "https://api.openai.com/v1/models/"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            models_probe_url(WireProtocol::OpenAiChat, "http://127.0.0.1:11434/v1"),
            "http://127.0.0.1:11434/v1/models"
        );
        assert_eq!(
            models_probe_url(WireProtocol::Anthropic, "https://api.anthropic.com"),
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            models_probe_url(WireProtocol::Anthropic, "https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            models_probe_url(
                WireProtocol::Gemini,
                "https://generativelanguage.googleapis.com"
            ),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
        assert_eq!(
            models_probe_url(
                WireProtocol::Gemini,
                "https://generativelanguage.googleapis.com/v1beta"
            ),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
        assert_eq!(
            models_probe_url(WireProtocol::OpenAiChat, "https://open.bigmodel.cn/api/paas/v4"),
            "https://open.bigmodel.cn/api/paas/v4/models"
        );
    }

    #[test]
    fn parsers_extract_expected_fields_for_all_protocols() {
        let openai = json!({
            "data": [
                {"id": "gpt-4o", "name": "GPT-4o"},
                {"id": "custom-model", "context_length": 65536, "max_output_tokens": 4096}
            ]
        });
        let parsed = parse_openai_models(&openai).expect("openai parse");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "gpt-4o");
        assert_eq!(parsed[1].context_window, Some(65_536));
        assert_eq!(parsed[1].max_output_tokens, Some(4_096));

        let anthropic = json!({
            "data": [
                {"id": "claude-sonnet-4-20250514", "display_name": "Claude Sonnet 4"}
            ]
        });
        let parsed = parse_anthropic_models(&anthropic).expect("anthropic parse");
        assert_eq!(parsed[0].id, "claude-sonnet-4-20250514");
        assert_eq!(parsed[0].display_name, "Claude Sonnet 4");

        let gemini = json!({
            "models": [
                {
                    "name": "models/gemini-2.5-pro",
                    "displayName": "Gemini 2.5 Pro",
                    "inputTokenLimit": 1048576,
                    "outputTokenLimit": 65536
                }
            ]
        });
        let parsed = parse_gemini_models(&gemini).expect("gemini parse");
        assert_eq!(parsed[0].id, "gemini-2.5-pro");
        assert_eq!(parsed[0].display_name, "Gemini 2.5 Pro");
        assert_eq!(parsed[0].context_window, Some(1_048_576));
        assert_eq!(parsed[0].max_output_tokens, Some(65_536));

        let ollama = json!({"models": [{"name": "llama3.2:latest"}]});
        let parsed = parse_ollama_tags(&ollama).expect("ollama tags parse");
        assert_eq!(parsed[0].id, "llama3.2:latest");
    }

    #[test]
    fn merge_preserves_existing_and_preset_pricing_and_sets_defaults() {
        let mut provider = sample_provider("openai-work", WireProtocol::OpenAiChat, "https://api.openai.com/v1");
        let existing = ModelInfo {
            id: "gpt-4o".to_string(),
            display_name: "My Custom GPT-4o".to_string(),
            context_window: 99_999,
            max_output_tokens: 4_096,
            input_price_per_m: 7.5,
            output_price_per_m: 8.5,
            cached_input_price_per_m: 0.5,
            cache_write_price_per_m: 0.0,
            supports_vision: true,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: true,
            upstream_id: None,
            user_modified: false,
        };
        provider.models.push(existing.clone());

        let fetched = vec![
            FetchedModel {
                id: "gpt-4o".to_string(),
                display_name: "Ignored Display".to_string(),
                context_window: Some(1_000),
                max_output_tokens: Some(1_000),
                ..FetchedModel::default()
            },
            FetchedModel {
                id: "gpt-4.1".to_string(),
                display_name: "GPT-4.1".to_string(),
                ..FetchedModel::default()
            },
            FetchedModel {
                id: "brand-new-model".to_string(),
                ..FetchedModel::default()
            },
        ];

        let (merged, added, updated) = merge_fetched_models(&provider, &fetched);
        assert_eq!(added, 2);
        assert_eq!(updated, 0);
        assert_eq!(merged.models.len(), 3);

        // Existing configured model untouched and not duplicated.
        assert_eq!(merged.models[0], existing);

        // Known model from preset keeps preset pricing/context/vision.
        let gpt41 = &merged.models[1];
        assert_eq!(gpt41.id, "gpt-4.1");
        assert_eq!(gpt41.context_window, 1_047_576);
        assert!(gpt41.supports_vision);
        assert!((gpt41.input_price_per_m - 2.0).abs() < 1e-9);

        // Unknown model gets sensible defaults and falls back to id as display name.
        let new_model = &merged.models[2];
        assert_eq!(new_model.id, "brand-new-model");
        assert_eq!(new_model.display_name, "brand-new-model");
        assert_eq!(new_model.context_window, 128_000);
        assert_eq!(new_model.max_output_tokens, 8_192);
        assert!(new_model.supports_tools);
        assert!(!new_model.supports_vision);
    }

    #[test]
    fn openrouter_schema_extracts_pricing_limits_modalities_and_parameters() {
        let payload = json!({
            "data": [
                {
                    "id": "anthropic/claude-sonnet-4-5",
                    "name": "Anthropic: Claude Sonnet 4.5",
                    "context_length": 200000,
                    "top_provider": {
                        "context_length": 200000,
                        "max_completion_tokens": 64000
                    },
                    "architecture": {
                        "input_modalities": ["text", "image"]
                    },
                    "supported_parameters": ["tools", "reasoning", "temperature"],
                    "pricing": {
                        "prompt": "0.000003",
                        "completion": "0.000015",
                        "input_cache_read": "0.0000003",
                        "input_cache_write": "0.00000375"
                    }
                },
                {
                    "id": "custom/dynamic-price",
                    "pricing": {
                        "prompt": "-1",
                        "completion": "NaN"
                    },
                    "architecture": {
                        "input_modalities": ["text"]
                    }
                }
            ]
        });

        let parsed = parse_openai_models(&payload).expect("openrouter parse");
        assert_eq!(parsed.len(), 2);

        let claude = &parsed[0];
        assert_eq!(claude.context_window, Some(200_000));
        assert_eq!(claude.max_output_tokens, Some(64_000));
        assert_eq!(claude.supports_vision, Some(true));
        assert_eq!(claude.supports_reasoning, Some(true));
        assert_eq!(claude.supports_tools, Some(true));
        assert_eq!(claude.input_price_per_m, Some(3.0));
        assert_eq!(claude.output_price_per_m, Some(15.0));
        assert_eq!(claude.cached_input_price_per_m, Some(0.3));
        assert_eq!(claude.cache_write_price_per_m, Some(3.75));

        let dyn_m = &parsed[1];
        assert_eq!(dyn_m.input_price_per_m, None);
        assert_eq!(dyn_m.output_price_per_m, None);
        assert_eq!(dyn_m.supports_vision, Some(false));
    }

    #[test]
    fn litellm_vllm_and_magpie_schemas_extract_limits_levels_vision_and_per_m_prices() {
        let payload = json!({
            "data": [
                {
                    "id": "DeepSeek/DeepSeek-V4.1-Flash",
                    "max_input_tokens": "131072",
                    "max_tokens": "65536",
                    "supports_images": false,
                    "supported_reasoning_levels": ["low", "medium", "high"],
                    "magpie_price": {
                        "input": 0.25,
                        "output": 1.0,
                        "cache_read": 0.05
                    }
                },
                {
                    "id": "local/vllm-vision-think",
                    "max_model_len": 262144,
                    "limits": {
                        "output": 32768
                    },
                    "capabilities": {
                        "vision": true,
                        "tool_call": true
                    },
                    "think_efforts": {
                        "supported_efforts": [
                            {"effort": "low"},
                            {"effort": "high"},
                            {"id": "max"}
                        ]
                    },
                    "price": {
                        "prompt": "1.5",
                        "completion": "6.0"
                    }
                }
            ]
        });

        let parsed = parse_openai_models(&payload).expect("litellm/vllm parse");
        assert_eq!(parsed.len(), 2);

        let ds = &parsed[0];
        assert_eq!(ds.context_window, Some(131_072));
        assert_eq!(ds.max_output_tokens, Some(65_536));
        assert_eq!(ds.supports_vision, Some(false));
        assert_eq!(ds.supports_reasoning, Some(true));
        assert_eq!(ds.reasoning_levels, vec!["low", "medium", "high"]);
        assert_eq!(ds.input_price_per_m, Some(0.25));
        assert_eq!(ds.output_price_per_m, Some(1.0));
        assert_eq!(ds.cached_input_price_per_m, Some(0.05));

        let vllm = &parsed[1];
        assert_eq!(vllm.context_window, Some(262_144));
        assert_eq!(vllm.max_output_tokens, Some(32_768));
        assert_eq!(vllm.supports_vision, Some(true));
        assert_eq!(vllm.supports_reasoning, Some(true));
        assert_eq!(vllm.supports_tools, Some(true));
        assert_eq!(vllm.reasoning_levels, vec!["low", "high", "max"]);
        assert_eq!(vllm.input_price_per_m, Some(1.5));
        assert_eq!(vllm.output_price_per_m, Some(6.0));
    }

    #[test]
    fn merge_safely_backfills_untouched_defaults_and_never_clobbers_customized_models() {
        let mut provider = sample_provider(
            "custom-agg",
            WireProtocol::OpenAiChat,
            "https://aggregator.example/v1",
        );

        let untouched_gemini = ModelInfo {
            id: "Google/Gemini-4-Neon".to_string(),
            display_name: "Google/Gemini-4-Neon".to_string(),
            context_window: 128_000,
            max_output_tokens: 8_192,
            input_price_per_m: 0.0,
            output_price_per_m: 0.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: false,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: false, // user disabled this model; backfill must preserve enabled flag
            upstream_id: None,
            user_modified: false,
        };
        let customized_claude = ModelInfo {
            id: "Anthropic/Claude-Fable-5".to_string(),
            display_name: "Pinned Claude".to_string(),
            context_window: 99_999,
            max_output_tokens: 8_192,
            input_price_per_m: 7.5,
            output_price_per_m: 22.5,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: false,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: true,
            upstream_id: None,
            user_modified: false,
        };
        let untouched_unknown = ModelInfo {
            id: "totally-unknown-model".to_string(),
            display_name: "totally-unknown-model".to_string(),
            context_window: 128_000,
            max_output_tokens: 8_192,
            input_price_per_m: 0.0,
            output_price_per_m: 0.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: false,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: true,
            upstream_id: None,
            user_modified: false,
        };
        provider.models = vec![
            untouched_gemini,
            customized_claude.clone(),
            untouched_unknown.clone(),
        ];

        let fetched = vec![
            FetchedModel {
                id: "Google/Gemini-4-Neon".to_string(),
                display_name: "Gemini 4 Neon".to_string(),
                ..FetchedModel::default()
            },
            FetchedModel {
                id: "Anthropic/Claude-Fable-5".to_string(),
                display_name: "Upstream Claude".to_string(),
                context_window: Some(200_000),
                max_output_tokens: Some(64_000),
                input_price_per_m: Some(3.0),
                ..FetchedModel::default()
            },
            FetchedModel {
                id: "totally-unknown-model".to_string(),
                display_name: "totally-unknown-model".to_string(),
                ..FetchedModel::default()
            },
        ];

        let (merged, added, updated) = merge_fetched_models(&provider, &fetched);
        assert_eq!(added, 0);
        assert_eq!(updated, 1);
        assert_eq!(merged.models.len(), 3);

        // Untouched default model backfilled via infer_model_defaults while preserving `enabled`.
        let gem = &merged.models[0];
        assert_eq!(gem.display_name, "Gemini 4 Neon");
        assert_eq!(gem.context_window, 1_048_576);
        assert_eq!(gem.max_output_tokens, 65_536);
        assert!(gem.supports_vision);
        assert!(gem.supports_reasoning);
        assert_eq!(gem.reasoning_levels, vec!["low", "medium", "high", "xhigh"]);
        assert!(!gem.enabled);

        // Customized model completely untouched.
        assert_eq!(merged.models[1], customized_claude);

        // Unknown model with no richer metadata stays untouched and not counted as updated.
        assert_eq!(merged.models[2], untouched_unknown);
    }

    #[test]
    fn merge_backfills_previously_unpriced_family_and_upstream_models_and_guards_non_chat() {
        let mut provider = sample_provider(
            "custom-relay",
            WireProtocol::OpenAiChat,
            "https://relay.example/v1",
        );

        // Previously family-backfilled DeepSeek model with 131072/65536 and $0 pricing.
        let old_deepseek = ModelInfo {
            id: "DeepSeek/DeepSeek-V4.1-Flash".to_string(),
            display_name: "DeepSeek/DeepSeek-V4.1-Flash".to_string(),
            context_window: 131_072,
            max_output_tokens: 65_536,
            input_price_per_m: 0.0,
            output_price_per_m: 0.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: vec!["low".into(), "medium".into(), "high".into()],
            enabled: true,
            upstream_id: None,
            user_modified: false,
        };
        // Previously discovered GLM-5.3 with 128000/131072, $0 pricing, reasoning=false.
        let old_glm = ModelInfo {
            id: "z-ai/glm-5.3".to_string(),
            display_name: "z-ai/glm-5.3".to_string(),
            context_window: 128_000,
            max_output_tokens: 131_072,
            input_price_per_m: 0.0,
            output_price_per_m: 0.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: false,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: false,
            upstream_id: None,
            user_modified: false,
        };
        // Customized model with custom context window and price must remain completely untouched.
        let custom_model = ModelInfo {
            id: "OpenAI/GPT-6-Astra".to_string(),
            display_name: "My Pinned Astra".to_string(),
            context_window: 99_999,
            max_output_tokens: 16_384,
            input_price_per_m: 7.5,
            output_price_per_m: 30.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: true,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: vec!["high".into()],
            enabled: true,
            upstream_id: None,
            user_modified: false,
        };
        provider.models = vec![old_deepseek, old_glm, custom_model.clone()];

        let fetched = vec![
            FetchedModel {
                id: "DeepSeek/DeepSeek-V4.1-Flash".to_string(),
                ..FetchedModel::default()
            },
            FetchedModel {
                id: "z-ai/glm-5.3".to_string(),
                max_output_tokens: Some(131_072),
                ..FetchedModel::default()
            },
            FetchedModel {
                id: "OpenAI/GPT-6-Astra".to_string(),
                ..FetchedModel::default()
            },
            FetchedModel {
                id: "qwen3-asr-flash".to_string(),
                supports_reasoning: Some(true),
                ..FetchedModel::default()
            },
        ];

        let (merged, added, updated) = merge_fetched_models(&provider, &fetched);
        assert_eq!(added, 1);
        assert_eq!(updated, 2);

        let ds = &merged.models[0];
        assert_eq!(ds.display_name, "DeepSeek V4.1 Flash");
        assert_eq!(ds.context_window, 1_000_000);
        assert_eq!(ds.max_output_tokens, 384_000);
        assert!(ds.input_price_per_m > 0.0 && ds.output_price_per_m > 0.0);
        assert!(ds.supports_vision);
        assert!(ds.supports_reasoning);

        let glm = &merged.models[1];
        assert_eq!(glm.display_name, "GLM-5.3");
        assert_eq!(glm.context_window, 1_000_000);
        assert_eq!(glm.max_output_tokens, 131_072);
        assert!(glm.input_price_per_m > 0.0 && glm.output_price_per_m > 0.0);
        assert!(glm.supports_reasoning);
        assert_eq!(glm.reasoning_levels, vec!["low", "high", "max"]);
        assert!(!glm.enabled); // preserves disabled flag

        assert_eq!(merged.models[2], custom_model);

        // Non-chat model must never be marked supports_reasoning = true.
        let asr = &merged.models[3];
        assert_eq!(asr.id, "qwen3-asr-flash");
        assert!(!asr.supports_reasoning);
        assert!(asr.reasoning_levels.is_empty());
    }

    #[test]
    fn origin_and_localhost_helpers() {
        assert_eq!(
            origin_from_url("http://127.0.0.1:11434/v1"),
            Some("http://127.0.0.1:11434".to_string())
        );
        assert_eq!(
            origin_from_url("https://api.example.com/v1/models"),
            Some("https://api.example.com".to_string())
        );
        assert!(origin_from_url("not-a-url").is_none());
        assert!(is_localhost_url("http://127.0.0.1:11434/v1"));
        assert!(is_localhost_url("http://localhost:1234/v1"));
        assert!(is_localhost_url("http://[::1]:8080/v1"));
        assert!(!is_localhost_url("https://api.openai.com/v1"));
    }

    #[test]
    fn merge_skips_overwriting_when_user_modified_is_true() {
        let mut provider = sample_provider(
            "custom-user",
            WireProtocol::OpenAiChat,
            "https://relay.example/v1",
        );
        let pinned = ModelInfo {
            id: "Google/Gemini-4-Neon".to_string(),
            display_name: "Google/Gemini-4-Neon".to_string(),
            context_window: 128_000,
            max_output_tokens: 8_192,
            input_price_per_m: 0.0,
            output_price_per_m: 0.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: false,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: true,
            upstream_id: Some("custom-upstream-gemini".to_string()),
            user_modified: true,
        };
        provider.models.push(pinned.clone());

        let fetched = vec![FetchedModel {
            id: "Google/Gemini-4-Neon".to_string(),
            display_name: "Gemini 4 Neon".to_string(),
            context_window: Some(1_048_576),
            max_output_tokens: Some(65_536),
            input_price_per_m: Some(1.25),
            output_price_per_m: Some(10.0),
            supports_vision: Some(true),
            supports_reasoning: Some(true),
            ..FetchedModel::default()
        }];

        let (merged, added, updated) = merge_fetched_models(&provider, &fetched);
        assert_eq!(added, 0);
        assert_eq!(updated, 0);
        assert_eq!(merged.models[0], pinned);
    }

    #[test]
    fn pagination_cursor_extracts_anthropic_and_gemini_tokens() {
        let anth_more = json!({
            "data": [{"id": "claude-1"}],
            "has_more": true,
            "last_id": "claude-1"
        });
        let anth_models = parse_anthropic_models(&anth_more).expect("anth");
        assert_eq!(
            next_models_page_cursor(WireProtocol::Anthropic, &anth_more, &anth_models),
            Some("claude-1".to_string())
        );

        let anth_done = json!({
            "data": [{"id": "claude-2"}],
            "has_more": false,
            "last_id": "claude-2"
        });
        assert_eq!(
            next_models_page_cursor(WireProtocol::Anthropic, &anth_done, &anth_models),
            None
        );

        let gem_more = json!({
            "models": [{"name": "models/gemini-2.5-pro"}],
            "nextPageToken": "tok-page-2"
        });
        let gem_models = parse_gemini_models(&gem_more).expect("gem");
        assert_eq!(
            next_models_page_cursor(WireProtocol::Gemini, &gem_more, &gem_models),
            Some("tok-page-2".to_string())
        );

        let gem_done = json!({
            "models": [{"name": "models/gemini-2.5-flash"}]
        });
        assert_eq!(
            next_models_page_cursor(WireProtocol::Gemini, &gem_done, &gem_models),
            None
        );
    }

    #[test]
    fn extract_reasoning_levels_parses_reasoning_options_thinking_and_merges_priced_models() {
        let payload = json!({
            "data": [
                {
                    "id": "custom/effort-opt-model",
                    "reasoning_options": [
                        { "type": "effort", "values": ["none", "low", "high", "max", "ultra"] }
                    ]
                },
                {
                    "id": "custom/thinking-obj-model",
                    "thinking": { "mode": "effort", "efforts": ["minimal", "medium", "xhigh"] }
                },
                {
                    "id": "deepseek/deepseek-v4.1-flash"
                }
            ]
        });
        let fetched = parse_openai_models(&payload).expect("parse");
        assert_eq!(
            fetched[0].reasoning_levels,
            vec!["none", "low", "high", "max", "ultra"]
        );
        assert_eq!(
            fetched[1].reasoning_levels,
            vec!["minimal", "medium", "xhigh"]
        );
        assert!(fetched[2].reasoning_levels.is_empty());

        // Existing priced model carrying legacy default ["low","medium","high"] with user_modified=false
        // should be upgraded to consensus ["low","high","max"] on merge, and explicit upstream levels
        // should always replace untouched levels.
        let mut provider = sample_provider(
            "tokencake",
            WireProtocol::OpenAiChat,
            "https://api.test.tokenca.ke/v1",
        );
        provider.models.push(ModelInfo {
            id: "deepseek/deepseek-v4.1-flash".to_string(),
            display_name: "DeepSeek V4.1 Flash".to_string(),
            context_window: 1_000_000,
            max_output_tokens: 384_000,
            input_price_per_m: 0.2975,
            output_price_per_m: 1.1902,
            cached_input_price_per_m: 0.0149,
            cache_write_price_per_m: 0.0,
            supports_vision: true,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: vec!["low".into(), "medium".into(), "high".into()],
            enabled: true,
            upstream_id: None,
            user_modified: false,
        });

        let (merged, added, updated) = merge_fetched_models(&provider, &fetched);
        assert_eq!(added, 2);
        assert_eq!(updated, 1);
        let ds = merged
            .models
            .iter()
            .find(|m| m.id == "deepseek/deepseek-v4.1-flash")
            .expect("deepseek");
        assert_eq!(ds.reasoning_levels, vec!["low", "high", "max"]);
        let opt = merged
            .models
            .iter()
            .find(|m| m.id == "custom/effort-opt-model")
            .expect("effort-opt");
        assert_eq!(
            opt.reasoning_levels,
            vec!["none", "low", "high", "max", "ultra"]
        );
    }

    #[test]
    fn plugin_merge_replaces_untouched_metadata_prunes_stale_and_preserves_user_modified() {
        let mut provider = sample_provider(
            "workbuddy",
            WireProtocol::OpenAiChat,
            "http://plugin.local",
        );
        provider.kind = ProviderKind::Plugin {
            plugin_id: "pica-workbuddy".to_string(),
        };
        provider.models = vec![
            ModelInfo {
                id: "default-model".to_string(),
                display_name: "Old Default".to_string(),
                context_window: 128_000,
                max_output_tokens: 16_384,
                input_price_per_m: 0.0,
                output_price_per_m: 0.0,
                cached_input_price_per_m: 0.0,
                cache_write_price_per_m: 0.0,
                supports_vision: false,
                supports_reasoning: false,
                supports_tools: true,
                reasoning_levels: Vec::new(),
                enabled: true,
                upstream_id: None,
                user_modified: false,
            },
            ModelInfo {
                id: "glm-5.3".to_string(),
                display_name: "Old GLM 5.3".to_string(),
                context_window: 128_000,
                max_output_tokens: 16_384,
                input_price_per_m: 0.0,
                output_price_per_m: 0.0,
                cached_input_price_per_m: 0.0,
                cache_write_price_per_m: 0.0,
                supports_vision: true,
                supports_reasoning: false,
                supports_tools: true,
                reasoning_levels: vec!["low".into(), "medium".into(), "high".into()],
                enabled: false,
                upstream_id: Some("glm-legacy".to_string()),
                user_modified: false,
            },
            ModelInfo {
                id: "custom-old".to_string(),
                display_name: "My Custom".to_string(),
                context_window: 65_536,
                max_output_tokens: 4_096,
                input_price_per_m: 0.0,
                output_price_per_m: 0.0,
                cached_input_price_per_m: 0.0,
                cache_write_price_per_m: 0.0,
                supports_vision: false,
                supports_reasoning: false,
                supports_tools: true,
                reasoning_levels: Vec::new(),
                enabled: true,
                upstream_id: None,
                user_modified: true,
            },
        ];
        let fetched = vec![
            FetchedModel {
                id: "glm-5.3".to_string(),
                display_name: "GLM-5.3".to_string(),
                context_window: Some(1_000_000),
                max_output_tokens: Some(64_000),
                supports_vision: Some(false),
                supports_reasoning: Some(true),
                reasoning_levels: vec!["low".into(), "high".into(), "max".into()],
                ..Default::default()
            },
            FetchedModel {
                id: "new-live".to_string(),
                display_name: "New Live".to_string(),
                context_window: Some(1_000_000),
                max_output_tokens: Some(128_000),
                supports_vision: Some(true),
                supports_reasoning: Some(true),
                reasoning_levels: vec!["none".into(), "high".into()],
                ..Default::default()
            },
        ];

        let (merged, added, updated) = merge_plugin_fetched_models(&provider, &fetched);
        assert_eq!(added, 1);
        assert_eq!(updated, 1);
        assert_eq!(merged.models.len(), 3);
        assert!(!merged.models.iter().any(|m| m.id == "default-model"));

        let glm = merged
            .models
            .iter()
            .find(|m| m.id == "glm-5.3")
            .expect("glm-5.3");
        assert_eq!(glm.display_name, "GLM-5.3");
        assert_eq!(glm.context_window, 1_000_000);
        assert_eq!(glm.max_output_tokens, 64_000);
        assert!(!glm.supports_vision);
        assert!(glm.supports_reasoning);
        assert_eq!(glm.reasoning_levels, vec!["low", "high", "max"]);
        assert!(!glm.enabled);
        assert_eq!(glm.upstream_id.as_deref(), Some("glm-legacy"));
        assert!(!glm.user_modified);

        let custom = merged
            .models
            .iter()
            .find(|m| m.id == "custom-old")
            .expect("custom-old");
        assert_eq!(custom.display_name, "My Custom");
        assert_eq!(custom.max_output_tokens, 4_096);
        assert!(custom.user_modified);

        let new_live = merged
            .models
            .iter()
            .find(|m| m.id == "new-live")
            .expect("new-live");
        assert_eq!(new_live.context_window, 1_000_000);
        assert_eq!(new_live.reasoning_levels, vec!["none", "high"]);

        let (unchanged, empty_added, empty_updated) =
            merge_plugin_fetched_models(&provider, &[]);
        assert_eq!(empty_added, 0);
        assert_eq!(empty_updated, 0);
        assert_eq!(unchanged.models, provider.models);
    }
}
