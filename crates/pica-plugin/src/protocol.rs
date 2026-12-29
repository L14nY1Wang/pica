use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// JSON-RPC specification version string.
pub const JSONRPC_VERSION: &str = "2.0";

/// `pica` plugin protocol schema version.
pub const PLUGIN_PROTOCOL_VERSION: u32 = 1;

/// Standard JSON-RPC method names spoken over NDJSON stdio.
pub const METHOD_PLUGIN_MANIFEST: &str = "plugin.manifest";
pub const METHOD_AUTH_STATUS: &str = "auth.status";
pub const METHOD_AUTH_LOGIN: &str = "auth.login";
pub const METHOD_MODELS_LIST: &str = "models.list";
pub const METHOD_QUOTA_FETCH: &str = "quota.fetch";
pub const METHOD_CHAT_SEND: &str = "chat.send";
pub const METHOD_STREAM_CHUNK: &str = "stream.chunk";
pub const METHOD_HTTP_FETCH: &str = "http.fetch";
pub const METHOD_HTTP_CHUNK: &str = "http.chunk";

/// Outbound JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl JsonRpcRequest {
    pub fn new(id: u64, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            method: method.into(),
            params,
        }
    }
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcErrorObject {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Inbound JSON-RPC 2.0 NDJSON frame from a plugin (either a notification or a response).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcIncoming {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub params: Option<Value>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<JsonRpcErrorObject>,
}

/// Metadata returned by `plugin.manifest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub supports_quota: bool,
    #[serde(default)]
    pub supports_login: bool,
    #[serde(default)]
    pub supports_http_fetch: bool,
}

const fn default_protocol_version() -> u32 {
    PLUGIN_PROTOCOL_VERSION
}

/// Per-account summary optionally returned inside [`PluginAuthStatus`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginAccountSummary {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub authenticated: bool,
    #[serde(default)]
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkin: Option<Value>,
}

/// Authentication state returned by `auth.status` and `auth.login`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginAuthStatus {
    pub authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<PluginAccountSummary>>,
}

/// Model descriptor returned by `models.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginModel {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<String>,
}

/// Single chat message passed in `PluginChatRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginChatMessage {
    pub role: String,
    pub content: Value,
}

/// Self-contained chat request payload passed to `chat.send` (decoupled from `pica-proto`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginChatRequest {
    pub provider_id: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    pub messages: Vec<PluginChatMessage>,
    #[serde(default)]
    pub tools: Vec<Value>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
}

/// Streaming event emitted via JSON-RPC `stream.chunk` notifications during `chat.send`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginStreamEvent {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolCallArgsDelta {
        index: usize,
        delta: String,
    },
    Usage {
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
        #[serde(default)]
        cache_read_tokens: u64,
        #[serde(default)]
        cache_write_tokens: u64,
        #[serde(default)]
        reasoning_tokens: u64,
    },
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
    },
    Error {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_code: Option<u16>,
    },
}

/// Request payload passed to JSON-RPC `http.fetch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginHttpFetchRequest {
    pub provider_id: String,
    pub model: String,
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body_base64: String,
    #[serde(default)]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Streaming event emitted via JSON-RPC `http.chunk` notifications during `http.fetch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginHttpStreamEvent {
    Head {
        status: u16,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    BodyChunk {
        data_base64: String,
    },
    End,
    Error {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_code: Option<u16>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chat_request_serializes_optional_feature_parity_fields() {
        let mut metadata = BTreeMap::new();
        metadata.insert("trace_id".to_string(), "abc123".to_string());
        metadata.insert("tenant".to_string(), "acme".to_string());

        let req = PluginChatRequest {
            provider_id: "mock-pro".to_string(),
            model: "mock-pro-1".to_string(),
            system: Some("Be concise.".to_string()),
            messages: vec![PluginChatMessage {
                role: "user".to_string(),
                content: json!("hello"),
            }],
            tools: vec![json!({"name": "lookup"})],
            stream: true,
            max_tokens: Some(512),
            temperature: Some(0.3),
            top_p: Some(0.9),
            stop: Some(vec!["END".to_string(), "\n\nHuman:".to_string()]),
            tool_choice: Some(json!({"type": "function", "name": "lookup"})),
            reasoning_effort: Some("high".to_string()),
            prompt_cache_key: Some("conv-abc".to_string()),
            metadata: Some(metadata),
        };

        let val = serde_json::to_value(&req).expect("serialize chat request");
        assert_eq!(val["provider_id"], "mock-pro");
        assert_eq!(val["model"], "mock-pro-1");
        assert_eq!(val["top_p"], json!(0.9));
        assert_eq!(val["stop"], json!(["END", "\n\nHuman:"]));
        assert_eq!(
            val["tool_choice"],
            json!({"type": "function", "name": "lookup"})
        );
        assert_eq!(val["reasoning_effort"], "high");
        assert_eq!(val["prompt_cache_key"], "conv-abc");
        assert_eq!(
            val["metadata"],
            json!({"tenant": "acme", "trace_id": "abc123"})
        );

        let roundtrip: PluginChatRequest =
            serde_json::from_value(val).expect("deserialize chat request");
        assert_eq!(roundtrip, req);
    }

    #[test]
    fn chat_request_skips_unset_optional_fields_and_accepts_legacy_payloads() {
        let req = PluginChatRequest {
            provider_id: "mock-pro".to_string(),
            model: "mock-pro-1".to_string(),
            messages: vec![],
            ..Default::default()
        };
        let val = serde_json::to_value(&req).expect("serialize minimal request");
        for key in [
            "system",
            "max_tokens",
            "temperature",
            "top_p",
            "stop",
            "tool_choice",
            "reasoning_effort",
            "prompt_cache_key",
            "metadata",
        ] {
            assert!(val.get(key).is_none(), "expected '{key}' to be skipped");
        }

        let legacy = json!({
            "provider_id": "mock-pro",
            "model": "mock-pro-1",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [],
            "stream": true
        });
        let parsed: PluginChatRequest = serde_json::from_value(legacy).expect("parse legacy");
        assert_eq!(parsed.top_p, None);
        assert_eq!(parsed.stop, None);
        assert_eq!(parsed.tool_choice, None);
        assert_eq!(parsed.reasoning_effort, None);
        assert_eq!(parsed.prompt_cache_key, None);
        assert_eq!(parsed.metadata, None);
    }

    #[test]
    fn stream_event_deserializes_with_and_without_new_optional_fields() {
        // ThinkingDelta without signature (legacy payload) -> None.
        let thin_legacy: PluginStreamEvent =
            serde_json::from_value(json!({"type": "thinking_delta", "text": "hmm"}))
                .expect("legacy thinking");
        assert_eq!(
            thin_legacy,
            PluginStreamEvent::ThinkingDelta {
                text: "hmm".to_string(),
                signature: None,
            }
        );
        let thin_json = serde_json::to_value(&thin_legacy).expect("serialize thinking");
        assert!(thin_json.get("signature").is_none());

        // ThinkingDelta with signature -> Some.
        let thin_signed: PluginStreamEvent = serde_json::from_value(json!({
            "type": "thinking_delta",
            "text": "hmm",
            "signature": "sig_1"
        }))
        .expect("signed thinking");
        assert_eq!(
            thin_signed,
            PluginStreamEvent::ThinkingDelta {
                text: "hmm".to_string(),
                signature: Some("sig_1".to_string()),
            }
        );

        // ToolCallArgsDelta.
        let args_delta: PluginStreamEvent = serde_json::from_value(json!({
            "type": "tool_call_args_delta",
            "index": 2,
            "delta": "{\"q\":\"rus"
        }))
        .expect("tool call args delta");
        assert_eq!(
            args_delta,
            PluginStreamEvent::ToolCallArgsDelta {
                index: 2,
                delta: "{\"q\":\"rus".to_string(),
            }
        );
        let args_roundtrip: PluginStreamEvent =
            serde_json::from_value(serde_json::to_value(&args_delta).expect("serialize args"))
                .expect("deserialize args");
        assert_eq!(args_roundtrip, args_delta);

        // Usage without cache_write_tokens (legacy payload) -> default 0.
        let usage_legacy: PluginStreamEvent = serde_json::from_value(json!({
            "type": "usage",
            "input_tokens": 12,
            "output_tokens": 7,
            "cache_read_tokens": 4,
            "reasoning_tokens": 3
        }))
        .expect("legacy usage");
        assert_eq!(
            usage_legacy,
            PluginStreamEvent::Usage {
                input_tokens: 12,
                output_tokens: 7,
                cache_read_tokens: 4,
                cache_write_tokens: 0,
                reasoning_tokens: 3,
            }
        );

        // Usage with cache_write_tokens and omitted optional fields.
        let usage_full: PluginStreamEvent = serde_json::from_value(json!({
            "type": "usage",
            "input_tokens": 10,
            "output_tokens": 5,
            "cache_write_tokens": 256
        }))
        .expect("usage with cache write");
        assert_eq!(
            usage_full,
            PluginStreamEvent::Usage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_write_tokens: 256,
                reasoning_tokens: 0,
            }
        );

        // Error without status_code (legacy payload) -> None.
        let err_legacy: PluginStreamEvent =
            serde_json::from_value(json!({"type": "error", "message": "boom"}))
                .expect("legacy error");
        assert_eq!(
            err_legacy,
            PluginStreamEvent::Error {
                message: "boom".to_string(),
                status_code: None,
            }
        );
        let err_json = serde_json::to_value(&err_legacy).expect("serialize error");
        assert!(err_json.get("status_code").is_none());

        // Error with status_code -> Some.
        let err_status: PluginStreamEvent = serde_json::from_value(json!({
            "type": "error",
            "message": "rate limited",
            "status_code": 429
        }))
        .expect("error with status");
        assert_eq!(
            err_status,
            PluginStreamEvent::Error {
                message: "rate limited".to_string(),
                status_code: Some(429),
            }
        );
    }

    #[test]
    fn manifest_protocol_version_defaults_to_current_version() {
        let legacy = json!({
            "id": "mock-plugin",
            "name": "Mock",
            "version": "0.1.0",
            "providers": ["mock-pro"]
        });
        let manifest: PluginManifest = serde_json::from_value(legacy).expect("legacy manifest");
        assert_eq!(manifest.protocol_version, PLUGIN_PROTOCOL_VERSION);
        assert_eq!(manifest.protocol_version, 1);

        let explicit = json!({
            "id": "mock-plugin",
            "name": "Mock",
            "version": "0.1.0",
            "protocol_version": 2
        });
        let manifest_v2: PluginManifest =
            serde_json::from_value(explicit).expect("explicit manifest");
        assert_eq!(manifest_v2.protocol_version, 2);
    }

    #[test]
    fn auth_status_supports_legacy_and_multi_account_payloads() {
        let legacy: PluginAuthStatus =
            serde_json::from_value(json!({"authenticated": true, "account_label": "user@ex"}))
                .expect("legacy auth status");
        assert!(legacy.authenticated);
        assert_eq!(legacy.count, None);
        assert_eq!(legacy.accounts, None);
        let legacy_val = serde_json::to_value(&legacy).expect("serialize legacy");
        assert!(legacy_val.get("accounts").is_none());
        assert!(legacy_val.get("count").is_none());

        let rich: PluginAuthStatus = serde_json::from_value(json!({
            "authenticated": true,
            "account_label": "WorkBuddy: Alice (+1)",
            "details": "WorkBuddy: 2/2 accounts signed in",
            "count": 2,
            "accounts": [
                {
                    "id": "u-1",
                    "site_id": "workbuddy",
                    "site_name": "WorkBuddy",
                    "label": "Alice",
                    "authenticated": true,
                    "active": true,
                    "quota": {"remaining_pct": 80.0, "display": "20 / 100"},
                    "checkin": {"day": "2026-12-29", "today": true, "outcome": "claimed", "credit": 50}
                }
            ]
        }))
        .expect("rich auth status");
        assert_eq!(rich.count, Some(2));
        let accounts = rich.accounts.as_ref().expect("accounts");
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].id, "u-1");
        assert!(accounts[0].active);
        assert_eq!(accounts[0].checkin.as_ref().unwrap()["outcome"], "claimed");
    }

    #[test]
    fn manifest_supports_http_fetch_defaults_false_and_roundtrips() {
        let legacy: PluginManifest = serde_json::from_value(json!({
            "id": "legacy",
            "name": "Legacy",
            "version": "1.0.0"
        }))
        .expect("legacy manifest");
        assert!(!legacy.supports_http_fetch);

        let enabled: PluginManifest = serde_json::from_value(json!({
            "id": "bridge",
            "name": "Bridge",
            "version": "1.0.0",
            "supports_http_fetch": true
        }))
        .expect("http fetch manifest");
        assert!(enabled.supports_http_fetch);
    }

    #[test]
    fn http_fetch_request_and_stream_events_roundtrip() {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        let req = PluginHttpFetchRequest {
            provider_id: "opencode".to_string(),
            model: "claude-sonnet".to_string(),
            method: "POST".to_string(),
            url: "https://plugin.local/v1/messages".to_string(),
            headers,
            body_base64: "e30=".to_string(),
            stream: true,
            timeout_ms: Some(15_000),
        };
        let encoded = serde_json::to_value(&req).expect("serialize http fetch req");
        let decoded: PluginHttpFetchRequest =
            serde_json::from_value(encoded).expect("deserialize http fetch req");
        assert_eq!(decoded, req);

        let events = vec![
            PluginHttpStreamEvent::Head {
                status: 200,
                headers: BTreeMap::from([("content-type".to_string(), "text/event-stream".to_string())]),
            },
            PluginHttpStreamEvent::BodyChunk {
                data_base64: "ZGF0YTogeyJva3kiOnRydWV9Cg==".to_string(),
            },
            PluginHttpStreamEvent::End,
            PluginHttpStreamEvent::Error {
                message: "upstream failed".to_string(),
                status_code: Some(502),
            },
        ];
        for ev in events {
            let val = serde_json::to_value(&ev).expect("serialize http stream event");
            let parsed: PluginHttpStreamEvent =
                serde_json::from_value(val).expect("deserialize http stream event");
            assert_eq!(parsed, ev);
        }
    }
}
