use chrono::Utc;
use pica_types::{ModelInfo, WireProtocol};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{ProtoError, Result};

/// Model catalog entry rendered by `/v1/models` and `/v1/models?format=antigravity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogModel {
    pub id: String,
    pub display_name: String,
    pub owned_by: String,
    pub created: i64,
    pub context_window: u64,
    pub max_output_tokens: u64,
    #[serde(default)]
    pub supports_vision: bool,
    pub supports_reasoning: bool,
    pub supports_tools: bool,
}

impl CatalogModel {
    /// Builds a `CatalogModel` from a `pica_types::ModelInfo` and provider/owner label.
    pub fn from_model_info(info: &ModelInfo, owned_by: impl Into<String>) -> Self {
        Self {
            id: info.id.clone(),
            display_name: if info.display_name.is_empty() {
                info.id.clone()
            } else {
                info.display_name.clone()
            },
            owned_by: owned_by.into(),
            created: Utc::now().timestamp(),
            context_window: info.context_window,
            max_output_tokens: info.max_output_tokens,
            supports_vision: info.supports_vision,
            supports_reasoning: info.supports_reasoning,
            supports_tools: info.supports_tools,
        }
    }
}

/// Encodes a model catalog in standard OpenAI `/v1/models` list format.
pub fn encode_models_openai(models: &[CatalogModel]) -> Value {
    let data: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "created": m.created,
                "owned_by": m.owned_by,
            })
        })
        .collect();
    json!({
        "object": "list",
        "data": data,
    })
}

/// Encodes a model catalog in Antigravity extended `/v1/models?format=antigravity` format.
pub fn encode_models_antigravity(models: &[CatalogModel]) -> Value {
    let data: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "created": m.created,
                "owned_by": m.owned_by,
                "displayName": m.display_name,
                "maxTokens": m.context_window,
                "contextWindow": m.context_window,
                "maxOutputTokens": m.max_output_tokens,
                "supportsImages": m.supports_vision,
                "supportsReasoning": m.supports_reasoning,
                "supportsThinking": m.supports_reasoning,
                "supportsTools": m.supports_tools,
            })
        })
        .collect();
    json!({
        "object": "list",
        "data": data,
    })
}

/// Validates a Gemini model identifier for safe URL path interpolation.
///
/// Rejects empty strings, path traversal (`..`), path/query/fragment delimiters
/// (`/`, `?`, `#`), whitespace, control characters, and any character outside
/// `[A-Za-z0-9._-]`.
pub fn validate_gemini_model_id(model: &str) -> Result<()> {
    if model.is_empty() {
        return Err(ProtoError::InvalidRequest(
            "Gemini model id must not be empty".to_string(),
        ));
    }
    if model.contains("..") {
        return Err(ProtoError::InvalidRequest(format!(
            "invalid Gemini model id `{model}`: path traversal is not allowed"
        )));
    }
    if !model
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ProtoError::InvalidRequest(format!(
            "invalid Gemini model id `{model}`: only [A-Za-z0-9._-] characters are allowed"
        )));
    }
    Ok(())
}

/// Constructs the full upstream HTTP endpoint URL for a given wire protocol,
/// base URL, model identifier, and streaming mode without creating duplicate
/// version prefixes (`/v1/v1`, `/v1beta/v1beta`) or duplicate `models/` segments.
pub fn upstream_path(
    protocol: WireProtocol,
    base_url: &str,
    model: &str,
    stream: bool,
) -> Result<String> {
    let base = base_url.trim().trim_end_matches('/');
    match protocol {
        WireProtocol::OpenAiChat => {
            if base.ends_with("/chat/completions") {
                return Ok(base.to_string());
            }
            if ends_with_version_segment(base) {
                Ok(format!("{base}/chat/completions"))
            } else {
                Ok(format!("{base}/v1/chat/completions"))
            }
        }
        WireProtocol::OpenAiResponses => {
            if base.ends_with("/responses") {
                return Ok(base.to_string());
            }
            if ends_with_version_segment(base) {
                Ok(format!("{base}/responses"))
            } else {
                Ok(format!("{base}/v1/responses"))
            }
        }
        WireProtocol::Anthropic => {
            if base.ends_with("/messages") {
                return Ok(base.to_string());
            }
            if ends_with_version_segment(base) {
                Ok(format!("{base}/messages"))
            } else {
                Ok(format!("{base}/v1/messages"))
            }
        }
        WireProtocol::Gemini => {
            let trimmed = model.trim();
            let clean_model = trimmed.strip_prefix("models/").unwrap_or(trimmed);
            validate_gemini_model_id(clean_model)?;
            let action = if stream {
                format!("models/{clean_model}:streamGenerateContent?alt=sse")
            } else {
                format!("models/{clean_model}:generateContent")
            };
            if ends_with_version_segment(base) {
                Ok(format!("{base}/{action}"))
            } else {
                Ok(format!("{base}/v1beta/{action}"))
            }
        }
    }
}

/// Builds the models discovery/probe URL for a provider `base_url` and `protocol`.
///
/// Trims trailing `/` and `/models`. If the remaining path already ends with a version
/// segment (e.g. `/v1`, `/v1beta`, `/v4`), appends `/models`; otherwise appends
/// `/v1beta/models` for Gemini and `/v1/models` for all other protocols.
pub fn models_probe_url(protocol: WireProtocol, base_url: &str) -> String {
    let mut base = base_url.trim().trim_end_matches('/');
    if let Some(stripped) = base.strip_suffix("/models") {
        base = stripped.trim_end_matches('/');
    }
    if ends_with_version_segment(base) {
        return format!("{base}/models");
    }
    match protocol {
        WireProtocol::Gemini => format!("{base}/v1beta/models"),
        _ => format!("{base}/v1/models"),
    }
}

/// Returns true if the URL's final path segment is an API version segment such as
/// `v1`, `v2`, `v4`, `v1beta`, or `v1alpha`.
pub fn ends_with_version_segment(base_no_trailing_slash: &str) -> bool {
    let after_scheme = match base_no_trailing_slash.split_once("://") {
        Some((_, rest)) => rest,
        None => base_no_trailing_slash,
    };
    let Some((_, path)) = after_scheme.split_once('/') else {
        return false;
    };
    let last = path.rsplit('/').next().unwrap_or("");
    let mut chars = last.chars();
    matches!(chars.next(), Some('v' | 'V')) && matches!(chars.next(), Some(c) if c.is_ascii_digit())
}
