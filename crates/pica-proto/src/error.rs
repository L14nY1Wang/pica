use pica_types::WireProtocol;
use serde_json::{json, Value};
use thiserror::Error;

const MAX_ERROR_BODY_BYTES: usize = 256 * 1024;
const MAX_ERROR_MESSAGE_CHARS: usize = 512;
const MAX_ERROR_META_CHARS: usize = 128;

/// Errors produced while decoding, validating, or encoding LLM wire protocols.
#[derive(Debug, Error)]
pub enum ProtoError {
    #[error("invalid JSON payload: {0}")]
    InvalidJson(#[from] serde_json::Error),

    #[error("invalid UTF-8 payload: {0}")]
    InvalidUtf8(#[from] std::str::Utf8Error),

    #[error("missing required field: {0}")]
    MissingField(&'static str),

    #[error("invalid field `{field}`: {message}")]
    InvalidField { field: &'static str, message: String },

    #[error("unsupported wire format feature: {0}")]
    Unsupported(String),

    #[error("protocol translation error: {0}")]
    Protocol(String),

    #[error("invalid request: {0}")]
    InvalidRequest(String),
}

pub type Result<T> = std::result::Result<T, ProtoError>;

/// Encodes an HTTP error response body in the wire format native to `protocol`.
pub fn encode_protocol_error(
    protocol: WireProtocol,
    status_code: u16,
    message: &str,
    error_type: Option<&str>,
    error_code: Option<&str>,
) -> Value {
    let clean_type = error_type.map(str::trim).filter(|s| !s.is_empty());
    let clean_code = error_code.map(str::trim).filter(|s| !s.is_empty());

    match protocol {
        WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses => {
            let err_type = clean_type
                .filter(|s| !is_grpc_status(s))
                .unwrap_or_else(|| default_openai_error_type(status_code));
            let err_code = clean_code.or_else(|| default_openai_error_code(status_code));
            json!({
                "error": {
                    "message": message,
                    "type": err_type,
                    "code": err_code,
                    "param": Value::Null,
                }
            })
        }
        WireProtocol::Anthropic => {
            let anthropic_type = clean_type
                .filter(|s| !is_grpc_status(s))
                .unwrap_or_else(|| default_anthropic_error_type(status_code));
            json!({
                "type": "error",
                "error": {
                    "type": anthropic_type,
                    "message": message,
                }
            })
        }
        WireProtocol::Gemini => {
            let grpc_status = clean_code
                .filter(|s| is_grpc_status(s))
                .or_else(|| clean_type.filter(|s| is_grpc_status(s)))
                .unwrap_or_else(|| default_gemini_grpc_status(status_code));
            json!({
                "error": {
                    "code": status_code,
                    "message": message,
                    "status": grpc_status,
                }
            })
        }
    }
}

/// Extracts `(message, error_type, error_code)` from an upstream JSON error body
/// across OpenAI, Anthropic, Gemini, or flat `{"error": "..."}` payloads.
///
/// Validates UTF-8 safely, bounds input size, and trims the extracted message to
/// at most 512 Unicode scalar values.
pub fn extract_upstream_error_details(
    body: &[u8],
) -> Option<(String, Option<String>, Option<String>)> {
    if body.is_empty() || body.len() > MAX_ERROR_BODY_BYTES {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    let root: Value = serde_json::from_str(text).ok()?;
    let obj = match &root {
        Value::Object(map) => map,
        Value::Array(items) => items.first()?.as_object()?,
        _ => return None,
    };

    if let Some(err) = obj.get("error") {
        match err {
            Value::String(s) => {
                let msg = sanitize_message(s)?;
                let err_type = extract_meta_str(obj.get("type"));
                let err_code = extract_meta_code(obj.get("code"));
                return Some((msg, err_type, err_code));
            }
            Value::Object(err_obj) => {
                let raw_msg = err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| err_obj.get("error").and_then(Value::as_str))?;
                let msg = sanitize_message(raw_msg)?;
                let err_type = extract_meta_str(err_obj.get("type"))
                    .or_else(|| extract_meta_str(err_obj.get("status")));
                let err_code = extract_meta_code(err_obj.get("code"));
                return Some((msg, err_type, err_code));
            }
            _ => {}
        }
    }

    if let Some(raw_msg) = obj.get("message").and_then(Value::as_str) {
        let msg = sanitize_message(raw_msg)?;
        let err_type = extract_meta_str(obj.get("type"))
            .or_else(|| extract_meta_str(obj.get("status")));
        let err_code = extract_meta_code(obj.get("code"));
        return Some((msg, err_type, err_code));
    }

    None
}

/// Extracts a human-readable error message from a decoded JSON error object.
pub(crate) fn extract_error_message(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let err = obj.get("error")?;
    if err.is_null() {
        return None;
    }
    if let Some(s) = err.as_str() {
        return Some(s.to_string());
    }
    err.as_object()
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| Some(err.to_string()))
}

fn default_openai_error_type(status_code: u16) -> &'static str {
    match status_code {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        429 => "rate_limit_error",
        500..=599 => "server_error",
        _ => "invalid_request_error",
    }
}

fn default_openai_error_code(status_code: u16) -> Option<&'static str> {
    match status_code {
        400 => Some("invalid_request"),
        401 => Some("invalid_api_key"),
        403 => Some("permission_denied"),
        404 => Some("model_not_found"),
        429 => Some("rate_limit_exceeded"),
        503 => Some("service_unavailable"),
        504 => Some("timeout"),
        500..=599 => Some("server_error"),
        _ => None,
    }
}

fn default_anthropic_error_type(status_code: u16) -> &'static str {
    match status_code {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        429 => "rate_limit_error",
        503 | 529 => "overloaded_error",
        _ => "api_error",
    }
}

fn default_gemini_grpc_status(status_code: u16) -> &'static str {
    match status_code {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        429 => "RESOURCE_EXHAUSTED",
        503 => "UNAVAILABLE",
        504 => "DEADLINE_EXCEEDED",
        _ => "INTERNAL",
    }
}

fn is_grpc_status(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b == b'_')
        && s.bytes().any(|b| b.is_ascii_uppercase())
}

fn sanitize_message(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_chars(trimmed, MAX_ERROR_MESSAGE_CHARS))
}

fn extract_meta_str(val: Option<&Value>) -> Option<String> {
    let s = val?.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    Some(truncate_chars(s, MAX_ERROR_META_CHARS))
}

fn extract_meta_code(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(truncate_chars(trimmed, MAX_ERROR_META_CHARS))
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].to_string(),
        None => s.to_string(),
    }
}
