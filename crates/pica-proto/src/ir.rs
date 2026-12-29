use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Conversation turn role in the canonical IR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// Tool invocation preference in a canonical request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolChoice {
    Auto,
    None,
    Required,
    Specific { name: String },
}

/// Single content element inside a message or response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    ImageUrl {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_type: Option<String>,
    },
    ImageBase64 {
        media_type: String,
        data: String,
    },
    Thinking {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    ToolResult {
        tool_call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        content: String,
        #[serde(default)]
        is_error: bool,
    },
}

/// One message turn in a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalMessage {
    pub role: Role,
    #[serde(default)]
    pub parts: Vec<ContentPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<Value>,
}

impl CanonicalMessage {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            parts: vec![ContentPart::Text { text: text.into() }],
            cache_control: None,
        }
    }

    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            parts: vec![ContentPart::Text { text: text.into() }],
            cache_control: None,
        }
    }

    pub fn tool_result(
        tool_call_id: impl Into<String>,
        name: Option<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self {
            role: Role::Tool,
            parts: vec![ContentPart::ToolResult {
                tool_call_id: tool_call_id.into(),
                name,
                content: content.into(),
                is_error,
            }],
            cache_control: None,
        }
    }
}

/// Canonical function/tool definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_empty_object")]
    pub parameters: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<Value>,
}

fn default_empty_object() -> Value {
    serde_json::json!({ "type": "object", "properties": {} })
}

/// Protocol-neutral LLM request.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CanonicalRequest {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_cache_control: Option<Value>,
    #[serde(default)]
    pub messages: Vec<CanonicalMessage>,
    #[serde(default)]
    pub tools: Vec<CanonicalTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub stop: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Optional provider routing hint for prompt-cache affinity (OpenAI `prompt_cache_key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

impl CanonicalRequest {
    /// Walks and mutates all user-visible prompt text and tool results without
    /// modifying structural protocol fields (`model`, `id`, `name`, `tool_call_id`,
    /// `signature`, JSON object keys in tool arguments, tool schemas, or metadata).
    pub fn walk_text_mut<F>(&mut self, mut f: F)
    where
        F: FnMut(&mut String),
    {
        let _ = self.try_walk_text_mut::<std::convert::Infallible, _>(|s| {
            f(s);
            Ok(())
        });
    }

    /// Fallible variant of [`Self::walk_text_mut`], allowing callers such as
    /// block-mode redactors to fail closed on the first disallowed secret.
    pub fn try_walk_text_mut<E, F>(&mut self, mut f: F) -> std::result::Result<(), E>
    where
        F: FnMut(&mut String) -> std::result::Result<(), E>,
    {
        if let Some(sys) = self.system.as_mut() {
            f(sys)?;
        }
        for msg in &mut self.messages {
            for part in &mut msg.parts {
                walk_part_text_mut(part, &mut f)?;
            }
        }
        Ok(())
    }

    /// Returns the combined system prompt including any `Role::System` messages.
    pub(crate) fn effective_system(&self) -> Option<String> {
        let mut segments = Vec::new();
        if let Some(sys) = &self.system {
            if !sys.is_empty() {
                segments.push(sys.clone());
            }
        }
        for msg in &self.messages {
            if msg.role == Role::System {
                for part in &msg.parts {
                    if let ContentPart::Text { text } = part {
                        if !text.is_empty() {
                            segments.push(text.clone());
                        }
                    }
                }
            }
        }
        if segments.is_empty() {
            None
        } else {
            Some(segments.join("\n\n"))
        }
    }
}

/// Token usage statistics normalized across all protocols.
///
/// Invariant: `input_tokens` counts **uncached** input tokens only (excluding
/// `cache_read_tokens` and `cache_write_tokens`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CanonicalUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
}

impl CanonicalUsage {
    pub fn is_empty(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_write_tokens == 0
            && self.reasoning_tokens == 0
    }

    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    /// Merges incremental usage updates where later chunks may report only a subset
    /// of fields (e.g. Anthropic `message_start` vs `message_delta`).
    pub fn merge(&mut self, other: &CanonicalUsage) {
        if other.input_tokens > 0 {
            self.input_tokens = other.input_tokens;
        }
        if other.output_tokens > 0 {
            self.output_tokens = other.output_tokens;
        }
        if other.cache_read_tokens > 0 {
            self.cache_read_tokens = other.cache_read_tokens;
        }
        if other.cache_write_tokens > 0 {
            self.cache_write_tokens = other.cache_write_tokens;
        }
        if other.reasoning_tokens > 0 {
            self.reasoning_tokens = other.reasoning_tokens;
        }
    }
}

/// Normalized stop / finish reason.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum StopReason {
    #[default]
    EndTurn,
    MaxTokens,
    ToolUse,
    StopSequence,
    ContentFilter,
    Other(String),
}

/// Protocol-neutral non-streaming LLM response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalResponse {
    pub id: String,
    pub model: String,
    #[serde(default)]
    pub parts: Vec<ContentPart>,
    #[serde(default)]
    pub stop_reason: StopReason,
    #[serde(default)]
    pub usage: CanonicalUsage,
}

impl CanonicalResponse {
    /// Walks and mutates user-visible output text (including string values inside
    /// JSON tool call arguments) without corrupting structural fields.
    pub fn walk_text_mut<F>(&mut self, mut f: F)
    where
        F: FnMut(&mut String),
    {
        let _ = self.try_walk_text_mut::<std::convert::Infallible, _>(|s| {
            f(s);
            Ok(())
        });
    }

    /// Fallible variant of [`Self::walk_text_mut`].
    pub fn try_walk_text_mut<E, F>(&mut self, mut f: F) -> std::result::Result<(), E>
    where
        F: FnMut(&mut String) -> std::result::Result<(), E>,
    {
        for part in &mut self.parts {
            walk_part_text_mut(part, &mut f)?;
        }
        Ok(())
    }
}

/// Protocol-neutral streaming event emitted by `StreamDecoder` and consumed by `StreamEncoder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    MessageStart {
        id: String,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<CanonicalUsage>,
    },
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolCallArgsDelta {
        index: usize,
        arguments_delta: String,
    },
    UsageDelta {
        usage: CanonicalUsage,
    },
    MessageStop {
        stop_reason: StopReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<CanonicalUsage>,
    },
    Error {
        message: String,
    },
}

fn walk_part_text_mut<E, F>(part: &mut ContentPart, f: &mut F) -> std::result::Result<(), E>
where
    F: FnMut(&mut String) -> std::result::Result<(), E>,
{
    match part {
        ContentPart::Text { text } => f(text),
        ContentPart::Thinking { text, .. } => f(text),
        ContentPart::ToolResult { content, .. } => f(content),
        ContentPart::ToolCall { arguments, .. } => {
            if let Ok(mut parsed) = serde_json::from_str::<Value>(arguments) {
                let mut changed = false;
                try_walk_json_strings_mut(&mut parsed, &mut changed, f)?;
                if changed {
                    if let Ok(serialized) = serde_json::to_string(&parsed) {
                        *arguments = serialized;
                    }
                }
                Ok(())
            } else {
                f(arguments)
            }
        }
        ContentPart::ImageUrl { .. } | ContentPart::ImageBase64 { .. } => Ok(()),
    }
}

fn try_walk_json_strings_mut<E, F>(
    val: &mut Value,
    changed: &mut bool,
    f: &mut F,
) -> std::result::Result<(), E>
where
    F: FnMut(&mut String) -> std::result::Result<(), E>,
{
    match val {
        Value::String(s) => {
            let before = s.clone();
            f(s)?;
            if *s != before {
                *changed = true;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                try_walk_json_strings_mut(item, changed, f)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                try_walk_json_strings_mut(v, changed, f)?;
            }
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

/// Parses an RFC 2397 base64 data URI (`data:<media_type>;base64,<data>`).
pub(crate) fn parse_base64_data_uri(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let media_type = meta.strip_suffix(";base64")?;
    if media_type.is_empty() {
        return None;
    }
    Some((media_type.to_string(), data.to_string()))
}

/// Formats a base64 image as an RFC 2397 data URI.
pub(crate) fn format_base64_data_uri(media_type: &str, data: &str) -> String {
    format!("data:{media_type};base64,{data}")
}

/// Parses a JSON arguments string into a JSON object `Value`, falling back to `{}`
/// when empty or wrapping non-object JSON safely so wire encoders never fail.
pub(crate) fn parse_tool_arguments_object(arguments: &str) -> Value {
    let trimmed = arguments.trim();
    if trimmed.is_empty() {
        return serde_json::json!({});
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(map)) => Value::Object(map),
        Ok(other) => serde_json::json!({ "value": other }),
        Err(_) => serde_json::json!({ "raw": arguments }),
    }
}

/// Decodes a tool definition from either OpenAI Chat or OpenAI Responses wire format.
pub(crate) fn decode_openai_tool(raw: &Value) -> Option<CanonicalTool> {
    let obj = raw.as_object()?;
    let target = obj
        .get("function")
        .and_then(Value::as_object)
        .unwrap_or(obj);
    let name = target.get("name").and_then(Value::as_str)?.to_string();
    let description = target
        .get("description")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let parameters = target
        .get("parameters")
        .cloned()
        .unwrap_or_else(default_empty_object);
    Some(CanonicalTool {
        name,
        description,
        parameters,
        cache_control: None,
    })
}

/// Maps a canonical reasoning effort label to a thinking token budget.
pub(crate) fn thinking_budget_from_effort(effort: &str) -> Option<u64> {
    match effort.trim().to_ascii_lowercase().as_str() {
        "" | "none" | "off" | "disabled" => None,
        "minimal" => Some(1024),
        "low" => Some(2048),
        "medium" => Some(8192),
        "high" => Some(16384),
        "xhigh" => Some(24576),
        "max" => Some(32768),
        _ => Some(8192),
    }
}

/// Maps a thinking token budget back to a canonical reasoning effort label.
pub(crate) fn effort_from_thinking_budget(budget: u64) -> &'static str {
    if budget <= 1536 {
        "minimal"
    } else if budget <= 4096 {
        "low"
    } else if budget <= 12288 {
        "medium"
    } else if budget <= 20480 {
        "high"
    } else if budget <= 28672 {
        "xhigh"
    } else {
        "max"
    }
}
