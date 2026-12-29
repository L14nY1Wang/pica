use std::collections::BTreeMap;

use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::error::{extract_error_message, ProtoError, Result};
use crate::ir::{
    effort_from_thinking_budget, parse_tool_arguments_object, thinking_budget_from_effort,
    CanonicalMessage, CanonicalRequest, CanonicalResponse, CanonicalTool, CanonicalUsage,
    ContentPart, Role, StopReason, StreamEvent, ToolChoice,
};
use crate::sse::SseFrame;

const DEFAULT_MAX_TOKENS: u64 = 4096;

/// Decodes an Anthropic Messages (`/v1/messages`) request JSON body.
pub fn decode_request(body: &[u8], model_hint: Option<&str>) -> Result<CanonicalRequest> {
    let root: Value = serde_json::from_slice(body)?;
    let obj = root.as_object().ok_or_else(|| ProtoError::InvalidField {
        field: "root",
        message: "expected JSON object".to_string(),
    })?;

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            model_hint
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .ok_or(ProtoError::MissingField("model"))?;

    let (system, system_cache_control) = decode_system(obj.get("system"));

    let raw_messages = obj
        .get("messages")
        .and_then(Value::as_array)
        .ok_or(ProtoError::MissingField("messages"))?;

    let mut messages = Vec::new();
    for raw_msg in raw_messages {
        let msg_obj = raw_msg.as_object().ok_or_else(|| ProtoError::InvalidField {
            field: "messages",
            message: "message entry must be an object".to_string(),
        })?;
        let role_str = msg_obj
            .get("role")
            .and_then(Value::as_str)
            .ok_or(ProtoError::MissingField("messages[].role"))?;

        let parts = decode_content_blocks(msg_obj.get("content"));
        let cache_control = extract_message_cache_control(msg_obj);

        let role = match role_str {
            "user" => {
                if !parts.is_empty()
                    && parts
                        .iter()
                        .all(|p| matches!(p, ContentPart::ToolResult { .. }))
                {
                    Role::Tool
                } else {
                    Role::User
                }
            }
            "assistant" => Role::Assistant,
            other => {
                return Err(ProtoError::InvalidField {
                    field: "messages[].role",
                    message: format!("unsupported Anthropic role `{other}`"),
                });
            }
        };

        messages.push(CanonicalMessage {
            role,
            parts,
            cache_control,
        });
    }

    let mut tools = Vec::new();
    if let Some(raw_tools) = obj.get("tools").and_then(Value::as_array) {
        for raw_tool in raw_tools {
            if let Some(t) = decode_tool(raw_tool) {
                tools.push(t);
            }
        }
    }

    let tool_choice = obj.get("tool_choice").and_then(decode_tool_choice);
    let stream = obj.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);
    let max_tokens = obj.get("max_tokens").and_then(Value::as_u64);

    let stop = obj
        .get("stop_sequences")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let reasoning_effort = decode_thinking_effort(obj);

    let mut metadata = BTreeMap::new();
    if let Some(meta_obj) = obj.get("metadata").and_then(Value::as_object) {
        for (k, v) in meta_obj {
            metadata.insert(k.clone(), v.clone());
        }
    }

    Ok(CanonicalRequest {
        model,
        system,
        system_cache_control,
        messages,
        tools,
        tool_choice,
        stream,
        temperature,
        top_p,
        max_tokens,
        stop,
        reasoning_effort,
        prompt_cache_key: None,
        metadata,
    })
}

/// Encodes a [`CanonicalRequest`] into an Anthropic Messages (`/v1/messages`) JSON body.
pub fn encode_request(req: &CanonicalRequest) -> Result<Vec<u8>> {
    let mut grouped: Vec<(&'static str, Vec<Value>)> = Vec::new();

    for msg in &req.messages {
        let target_role = match msg.role {
            Role::System => continue,
            Role::User | Role::Tool => "user",
            Role::Assistant => "assistant",
        };
        let mut blocks = encode_content_blocks(&msg.parts, true);
        if blocks.is_empty() {
            continue;
        }
        if let Some(cc) = &msg.cache_control {
            if let Some(Value::Object(last_block)) = blocks.last_mut() {
                last_block.insert("cache_control".to_string(), cc.clone());
            }
        }
        if let Some((last_role, last_blocks)) = grouped.last_mut() {
            if *last_role == target_role {
                last_blocks.append(&mut blocks);
                continue;
            }
        }
        grouped.push((target_role, blocks));
    }

    let out_messages: Vec<Value> = grouped
        .into_iter()
        .map(|(role, blocks)| {
            json!({
                "role": role,
                "content": blocks,
            })
        })
        .collect();

    let thinking_budget = req
        .reasoning_effort
        .as_deref()
        .and_then(thinking_budget_from_effort);
    let explicit_thinking_disabled = req.reasoning_effort.as_deref().is_some_and(|e| {
        matches!(
            e.trim().to_ascii_lowercase().as_str(),
            "none" | "off" | "disabled"
        )
    });

    let mut max_tokens = req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
    if let Some(budget) = thinking_budget {
        if max_tokens <= budget {
            max_tokens = budget.saturating_add(1024);
        }
    }

    let mut body = Map::new();
    body.insert("model".to_string(), Value::String(req.model.clone()));
    body.insert("max_tokens".to_string(), json!(max_tokens));
    if let Some(sys) = req.effective_system() {
        if let Some(cc) = &req.system_cache_control {
            body.insert(
                "system".to_string(),
                json!([{
                    "type": "text",
                    "text": sys,
                    "cache_control": cc,
                }]),
            );
        } else {
            body.insert("system".to_string(), Value::String(sys));
        }
    }
    body.insert("messages".to_string(), Value::Array(out_messages));
    body.insert("stream".to_string(), Value::Bool(req.stream));

    if !req.tools.is_empty() {
        let tools_json: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut tool_obj = Map::new();
                tool_obj.insert("name".to_string(), Value::String(t.name.clone()));
                if let Some(desc) = &t.description {
                    tool_obj.insert("description".to_string(), Value::String(desc.clone()));
                }
                tool_obj.insert("input_schema".to_string(), t.parameters.clone());
                if let Some(cc) = &t.cache_control {
                    tool_obj.insert("cache_control".to_string(), cc.clone());
                }
                Value::Object(tool_obj)
            })
            .collect();
        body.insert("tools".to_string(), Value::Array(tools_json));
    }

    if let Some(choice) = &req.tool_choice {
        body.insert("tool_choice".to_string(), encode_tool_choice(choice));
    }
    if let Some(temp) = req.temperature {
        if thinking_budget.is_none() || (temp - 1.0).abs() < 1e-9 {
            body.insert("temperature".to_string(), json!(temp));
        }
    }
    if let Some(top_p) = req.top_p {
        if thinking_budget.is_none() || top_p >= 0.95 {
            body.insert("top_p".to_string(), json!(top_p));
        }
    }
    if !req.stop.is_empty() {
        body.insert("stop_sequences".to_string(), json!(req.stop));
    }
    if let Some(budget) = thinking_budget {
        body.insert(
            "thinking".to_string(),
            json!({
                "type": "enabled",
                "budget_tokens": budget,
            }),
        );
    } else if explicit_thinking_disabled {
        body.insert(
            "thinking".to_string(),
            json!({
                "type": "disabled",
            }),
        );
    }
    if !req.metadata.is_empty() {
        let meta: Map<String, Value> = req
            .metadata
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        body.insert("metadata".to_string(), Value::Object(meta));
    }

    Ok(serde_json::to_vec(&Value::Object(body))?)
}

/// Decodes a non-streaming Anthropic Messages response JSON body.
pub fn decode_response(body: &[u8], model_hint: &str) -> Result<CanonicalResponse> {
    let root: Value = serde_json::from_slice(body)?;
    let obj = root.as_object().ok_or_else(|| ProtoError::InvalidField {
        field: "root",
        message: "expected JSON object".to_string(),
    })?;

    if obj.get("type").and_then(Value::as_str) == Some("error") || obj.contains_key("error") {
        if let Some(msg) = extract_error_message(obj) {
            return Err(ProtoError::Protocol(msg));
        }
    }

    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("msg_{}", Uuid::new_v4().simple()));

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(model_hint)
        .to_string();

    let parts = decode_content_blocks(obj.get("content"));
    let has_tool_calls = parts
        .iter()
        .any(|p| matches!(p, ContentPart::ToolCall { .. }));

    let stop_reason = match obj.get("stop_reason").and_then(Value::as_str) {
        Some(r) => decode_stop_reason(r),
        None if has_tool_calls => StopReason::ToolUse,
        None => StopReason::EndTurn,
    };

    let usage = obj.get("usage").map(decode_usage).unwrap_or_default();

    Ok(CanonicalResponse {
        id,
        model,
        parts,
        stop_reason,
        usage,
    })
}

/// Encodes a [`CanonicalResponse`] into a non-streaming Anthropic Messages JSON body.
pub fn encode_response(resp: &CanonicalResponse) -> Result<Vec<u8>> {
    let content = encode_content_blocks(&resp.parts, false);
    let id = if resp.id.is_empty() {
        format!("msg_{}", Uuid::new_v4().simple())
    } else {
        resp.id.clone()
    };

    let payload = json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": resp.model,
        "content": content,
        "stop_reason": encode_stop_reason(&resp.stop_reason),
        "stop_sequence": Value::Null,
        "usage": encode_usage(&resp.usage),
    });

    Ok(serde_json::to_vec(&payload)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnthropicBlockKind {
    Text,
    Thinking,
    RedactedThinking,
    ToolUse,
}

/// Stateful Anthropic Messages SSE decoder.
#[derive(Debug)]
pub struct AnthropicStreamDecoder {
    model_hint: String,
    started: bool,
    finished: bool,
    saw_tool_call: bool,
    next_tool_idx: usize,
    block_to_tool_idx: BTreeMap<usize, usize>,
    active_blocks: BTreeMap<usize, AnthropicBlockKind>,
    signature_block_index: Option<usize>,
    pending_stop_reason: Option<StopReason>,
    accumulated_usage: CanonicalUsage,
}

impl AnthropicStreamDecoder {
    pub fn new(model_hint: String) -> Self {
        Self {
            model_hint,
            started: false,
            finished: false,
            saw_tool_call: false,
            next_tool_idx: 0,
            block_to_tool_idx: BTreeMap::new(),
            active_blocks: BTreeMap::new(),
            signature_block_index: None,
            pending_stop_reason: None,
            accumulated_usage: CanonicalUsage::default(),
        }
    }

    pub fn decode_frame(&mut self, frame: &SseFrame) -> Result<Vec<StreamEvent>> {
        let data = frame.data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(Vec::new());
        }

        let root: Value = serde_json::from_str(data)?;
        let Some(obj) = root.as_object() else {
            return Ok(Vec::new());
        };

        let event_type = obj
            .get("type")
            .and_then(Value::as_str)
            .or(frame.event.as_deref())
            .unwrap_or("");

        let mut events = Vec::new();

        match event_type {
            "ping" => {}
            "content_block_stop" => {
                if let Some(block_index) = obj
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                {
                    self.active_blocks.remove(&block_index);
                }
            }
            "message_start" => {
                self.started = true;
                let msg = obj.get("message").and_then(Value::as_object);
                let id = msg
                    .and_then(|m| m.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("msg_{}", Uuid::new_v4().simple()));
                let model = msg
                    .and_then(|m| m.get("model"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.model_hint)
                    .to_string();
                let usage = msg
                    .and_then(|m| m.get("usage"))
                    .map(decode_usage)
                    .filter(|u| !u.is_empty());
                if let Some(u) = usage {
                    self.accumulated_usage.merge(&u);
                }
                events.push(StreamEvent::MessageStart { id, model, usage });
            }
            "content_block_start" => {
                self.ensure_started(&mut events);
                let block_index = obj
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(0);
                if let Some(block) = obj.get("content_block").and_then(Value::as_object) {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            self.active_blocks
                                .insert(block_index, AnthropicBlockKind::Text);
                            if let Some(text) = block
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                events.push(StreamEvent::TextDelta {
                                    text: text.to_string(),
                                });
                            }
                        }
                        Some("thinking") => {
                            self.active_blocks
                                .insert(block_index, AnthropicBlockKind::Thinking);
                            let thinking = block
                                .get("thinking")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let raw_sig = block
                                .get("signature")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty());
                            let signature = raw_sig.and_then(|s| {
                                if self.signature_block_index.is_none()
                                    || self.signature_block_index == Some(block_index)
                                {
                                    self.signature_block_index = Some(block_index);
                                    Some(s.to_string())
                                } else {
                                    None
                                }
                            });
                            if !thinking.is_empty() || signature.is_some() {
                                events.push(StreamEvent::ThinkingDelta {
                                    text: thinking.to_string(),
                                    signature,
                                });
                            }
                        }
                        Some("redacted_thinking") => {
                            self.active_blocks
                                .insert(block_index, AnthropicBlockKind::RedactedThinking);
                        }
                        Some("tool_use") => {
                            let tool_idx = self.next_tool_idx;
                            self.next_tool_idx += 1;
                            self.saw_tool_call = true;
                            self.block_to_tool_idx.insert(block_index, tool_idx);
                            self.active_blocks
                                .insert(block_index, AnthropicBlockKind::ToolUse);

                            let id = block
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned)
                                .unwrap_or_else(|| format!("toolu_{tool_idx}"));
                            let name = block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();

                            events.push(StreamEvent::ToolCallStart {
                                index: tool_idx,
                                id,
                                name,
                            });

                            if let Some(input_obj) =
                                block.get("input").and_then(Value::as_object)
                            {
                                if !input_obj.is_empty() {
                                    if let Ok(serialized) = serde_json::to_string(input_obj) {
                                        events.push(StreamEvent::ToolCallArgsDelta {
                                            index: tool_idx,
                                            arguments_delta: serialized,
                                        });
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_delta" => {
                self.ensure_started(&mut events);
                let block_index = obj
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(0);
                let block_kind = self.active_blocks.get(&block_index).copied();
                if block_kind == Some(AnthropicBlockKind::RedactedThinking) {
                    return Ok(events);
                }
                if let Some(delta) = obj.get("delta").and_then(Value::as_object) {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(text) = delta
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                events.push(StreamEvent::TextDelta {
                                    text: text.to_string(),
                                });
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(thinking) = delta
                                .get("thinking")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                events.push(StreamEvent::ThinkingDelta {
                                    text: thinking.to_string(),
                                    signature: None,
                                });
                            }
                        }
                        Some("signature_delta") => {
                            let allow_sig = matches!(
                                block_kind,
                                Some(AnthropicBlockKind::Thinking) | None
                            ) && (self.signature_block_index.is_none()
                                || self.signature_block_index == Some(block_index));
                            if allow_sig {
                                if let Some(sig) = delta
                                    .get("signature")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    self.signature_block_index = Some(block_index);
                                    events.push(StreamEvent::ThinkingDelta {
                                        text: String::new(),
                                        signature: Some(sig.to_string()),
                                    });
                                }
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(partial) = delta
                                .get("partial_json")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                let tool_idx = self
                                    .block_to_tool_idx
                                    .get(&block_index)
                                    .copied()
                                    .unwrap_or_else(|| self.next_tool_idx.saturating_sub(1));
                                events.push(StreamEvent::ToolCallArgsDelta {
                                    index: tool_idx,
                                    arguments_delta: partial.to_string(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                self.ensure_started(&mut events);
                if let Some(delta) = obj.get("delta").and_then(Value::as_object) {
                    if let Some(sr) = delta
                        .get("stop_reason")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        self.pending_stop_reason = Some(decode_stop_reason(sr));
                    }
                }
                if let Some(usage_val) = obj.get("usage").filter(|v| !v.is_null()) {
                    let delta_usage = decode_usage(usage_val);
                    if !delta_usage.is_empty() {
                        self.accumulated_usage.merge(&delta_usage);
                        events.push(StreamEvent::UsageDelta {
                            usage: self.accumulated_usage,
                        });
                    }
                }
            }
            "message_stop" => {
                events.extend(self.flush_stop());
            }
            "error" => {
                self.finished = true;
                let message = extract_error_message(obj)
                    .unwrap_or_else(|| "upstream Anthropic stream error".to_string());
                events.push(StreamEvent::Error { message });
            }
            _ => {}
        }

        Ok(events)
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
        self.flush_stop()
    }

    fn ensure_started(&mut self, events: &mut Vec<StreamEvent>) {
        if !self.started {
            self.started = true;
            events.push(StreamEvent::MessageStart {
                id: format!("msg_{}", Uuid::new_v4().simple()),
                model: self.model_hint.clone(),
                usage: None,
            });
        }
    }

    fn flush_stop(&mut self) -> Vec<StreamEvent> {
        if !self.started || self.finished {
            return Vec::new();
        }
        self.finished = true;
        let default_reason = if self.saw_tool_call {
            StopReason::ToolUse
        } else {
            StopReason::EndTurn
        };
        let stop_reason = self.pending_stop_reason.take().unwrap_or(default_reason);
        let usage = if self.accumulated_usage.is_empty() {
            None
        } else {
            Some(self.accumulated_usage)
        };
        vec![StreamEvent::MessageStop { stop_reason, usage }]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveBlock {
    Thinking(usize),
    Text(usize),
    ToolUse { block_index: usize, tool_index: usize },
}

#[derive(Debug)]
struct PendingToolCall {
    id: String,
    name: String,
    args_deltas: Vec<String>,
}

/// Stateful Anthropic Messages SSE encoder tracking content block indices and lifecycle.
#[derive(Debug)]
pub struct AnthropicStreamEncoder {
    id: String,
    model: String,
    started: bool,
    finished: bool,
    saw_tool_call: bool,
    next_block_index: usize,
    active_block: Option<ActiveBlock>,
    pending_tools: BTreeMap<usize, PendingToolCall>,
    accumulated_usage: CanonicalUsage,
}

impl AnthropicStreamEncoder {
    pub fn new(id: String, model: String) -> Self {
        Self {
            id: if id.is_empty() {
                format!("msg_{}", Uuid::new_v4().simple())
            } else {
                id
            },
            model,
            started: false,
            finished: false,
            saw_tool_call: false,
            next_block_index: 0,
            active_block: None,
            pending_tools: BTreeMap::new(),
            accumulated_usage: CanonicalUsage::default(),
        }
    }

    pub fn encode_event(&mut self, event: &StreamEvent) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        match event {
            StreamEvent::MessageStart { id, model, usage } => {
                if !id.is_empty() {
                    self.id = id.clone();
                }
                if !model.is_empty() {
                    self.model = model.clone();
                }
                if let Some(u) = usage {
                    self.accumulated_usage.merge(u);
                }
                self.ensure_started(&mut out)?;
            }
            StreamEvent::ThinkingDelta { text, signature } => {
                if text.is_empty() && signature.as_deref().unwrap_or("").is_empty() {
                    return Ok(out);
                }
                self.ensure_started(&mut out)?;
                let block_idx = match self.active_block {
                    Some(ActiveBlock::Thinking(idx)) => idx,
                    _ => {
                        self.close_active_block(&mut out)?;
                        self.flush_pending_tools(&mut out)?;
                        let idx = self.alloc_block();
                        self.active_block = Some(ActiveBlock::Thinking(idx));
                        write_sse_event(
                            &mut out,
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": idx,
                                "content_block": {
                                    "type": "thinking",
                                    "thinking": "",
                                }
                            }),
                        )?;
                        idx
                    }
                };
                if !text.is_empty() {
                    write_sse_event(
                        &mut out,
                        "content_block_delta",
                        &json!({
                            "type": "content_block_delta",
                            "index": block_idx,
                            "delta": {
                                "type": "thinking_delta",
                                "thinking": text,
                            }
                        }),
                    )?;
                }
                if let Some(sig) = signature.as_deref().filter(|s| !s.is_empty()) {
                    write_sse_event(
                        &mut out,
                        "content_block_delta",
                        &json!({
                            "type": "content_block_delta",
                            "index": block_idx,
                            "delta": {
                                "type": "signature_delta",
                                "signature": sig,
                            }
                        }),
                    )?;
                }
            }
            StreamEvent::TextDelta { text } => {
                if text.is_empty() {
                    return Ok(out);
                }
                self.ensure_started(&mut out)?;
                let block_idx = match self.active_block {
                    Some(ActiveBlock::Text(idx)) => idx,
                    _ => {
                        self.close_active_block(&mut out)?;
                        self.flush_pending_tools(&mut out)?;
                        let idx = self.alloc_block();
                        self.active_block = Some(ActiveBlock::Text(idx));
                        write_sse_event(
                            &mut out,
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": idx,
                                "content_block": {
                                    "type": "text",
                                    "text": "",
                                }
                            }),
                        )?;
                        idx
                    }
                };
                write_sse_event(
                    &mut out,
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": block_idx,
                        "delta": {
                            "type": "text_delta",
                            "text": text,
                        }
                    }),
                )?;
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                self.ensure_started(&mut out)?;
                self.saw_tool_call = true;
                match self.active_block {
                    Some(ActiveBlock::ToolUse { tool_index, .. }) if tool_index == *index => {}
                    Some(ActiveBlock::ToolUse { .. }) => {
                        self.pending_tools.entry(*index).or_insert_with(|| {
                            PendingToolCall {
                                id: id.clone(),
                                name: name.clone(),
                                args_deltas: Vec::new(),
                            }
                        });
                    }
                    _ => {
                        self.close_active_block(&mut out)?;
                        let block_idx = self.alloc_block();
                        self.active_block = Some(ActiveBlock::ToolUse {
                            block_index: block_idx,
                            tool_index: *index,
                        });
                        write_sse_event(
                            &mut out,
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": block_idx,
                                "content_block": {
                                    "type": "tool_use",
                                    "id": id,
                                    "name": name,
                                    "input": {},
                                }
                            }),
                        )?;
                    }
                }
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if arguments_delta.is_empty() {
                    return Ok(out);
                }
                self.ensure_started(&mut out)?;
                if let Some(ActiveBlock::ToolUse {
                    block_index,
                    tool_index,
                }) = self.active_block
                {
                    if tool_index == *index {
                        write_sse_event(
                            &mut out,
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": block_index,
                                "delta": {
                                    "type": "input_json_delta",
                                    "partial_json": arguments_delta,
                                }
                            }),
                        )?;
                        return Ok(out);
                    }
                }
                if let Some(pending) = self.pending_tools.get_mut(index) {
                    pending.args_deltas.push(arguments_delta.clone());
                }
            }
            StreamEvent::UsageDelta { usage } => {
                self.accumulated_usage.merge(usage);
            }
            StreamEvent::MessageStop { stop_reason, usage } => {
                if self.finished {
                    return Ok(out);
                }
                self.ensure_started(&mut out)?;
                if let Some(u) = usage {
                    self.accumulated_usage.merge(u);
                }
                self.emit_stop(&mut out, stop_reason)?;
            }
            StreamEvent::Error { message } => {
                self.finished = true;
                write_sse_event(
                    &mut out,
                    "error",
                    &json!({
                        "type": "error",
                        "error": {
                            "type": "api_error",
                            "message": message,
                        }
                    }),
                )?;
            }
        }
        Ok(out)
    }

    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if self.started && !self.finished {
            let reason = if self.saw_tool_call {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            };
            self.emit_stop(&mut out, &reason)?;
        }
        Ok(out)
    }

    fn alloc_block(&mut self) -> usize {
        let idx = self.next_block_index;
        self.next_block_index += 1;
        idx
    }

    fn ensure_started(&mut self, out: &mut Vec<u8>) -> Result<()> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        write_sse_event(
            out,
            "message_start",
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.id,
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "model": self.model,
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": encode_usage(&self.accumulated_usage),
                }
            }),
        )
    }

    fn close_active_block(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let Some(active) = self.active_block.take() else {
            return Ok(());
        };
        let block_index = match active {
            ActiveBlock::Thinking(idx)
            | ActiveBlock::Text(idx)
            | ActiveBlock::ToolUse { block_index: idx, .. } => idx,
        };
        write_sse_event(
            out,
            "content_block_stop",
            &json!({
                "type": "content_block_stop",
                "index": block_index,
            }),
        )
    }

    fn flush_pending_tools(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let pending = std::mem::take(&mut self.pending_tools);
        for (_, tool) in pending {
            let block_idx = self.alloc_block();
            write_sse_event(
                out,
                "content_block_start",
                &json!({
                    "type": "content_block_start",
                    "index": block_idx,
                    "content_block": {
                        "type": "tool_use",
                        "id": tool.id,
                        "name": tool.name,
                        "input": {},
                    }
                }),
            )?;
            for delta in tool.args_deltas {
                write_sse_event(
                    out,
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": block_idx,
                        "delta": {
                            "type": "input_json_delta",
                            "partial_json": delta,
                        }
                    }),
                )?;
            }
            write_sse_event(
                out,
                "content_block_stop",
                &json!({
                    "type": "content_block_stop",
                    "index": block_idx,
                }),
            )?;
        }
        Ok(())
    }

    fn emit_stop(&mut self, out: &mut Vec<u8>, stop_reason: &StopReason) -> Result<()> {
        self.finished = true;
        self.close_active_block(out)?;
        self.flush_pending_tools(out)?;
        write_sse_event(
            out,
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": encode_stop_reason(stop_reason),
                    "stop_sequence": Value::Null,
                },
                "usage": encode_usage(&self.accumulated_usage),
            }),
        )?;
        write_sse_event(
            out,
            "message_stop",
            &json!({
                "type": "message_stop",
            }),
        )
    }
}

fn write_sse_event(out: &mut Vec<u8>, event_name: &str, payload: &Value) -> Result<()> {
    out.extend_from_slice(b"event: ");
    out.extend_from_slice(event_name.as_bytes());
    out.extend_from_slice(b"\ndata: ");
    serde_json::to_writer(&mut *out, payload)?;
    out.extend_from_slice(b"\n\n");
    Ok(())
}

fn decode_system(val: Option<&Value>) -> (Option<String>, Option<Value>) {
    match val {
        Some(Value::String(s)) if !s.is_empty() => (Some(s.clone()), None),
        Some(Value::Array(items)) => {
            let texts: Vec<&str> = items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .collect();
            let cache_control = items
                .iter()
                .rev()
                .find_map(|item| item.get("cache_control").filter(|v| !v.is_null()).cloned());
            let sys = if texts.is_empty() {
                None
            } else {
                Some(texts.join("\n\n"))
            };
            (sys, cache_control)
        }
        _ => (None, None),
    }
}

fn extract_message_cache_control(msg_obj: &Map<String, Value>) -> Option<Value> {
    if let Some(items) = msg_obj.get("content").and_then(Value::as_array) {
        if let Some(cc) = items
            .iter()
            .rev()
            .find_map(|item| item.get("cache_control").filter(|v| !v.is_null()).cloned())
        {
            return Some(cc);
        }
    }
    msg_obj
        .get("cache_control")
        .filter(|v| !v.is_null())
        .cloned()
}

fn decode_content_blocks(val: Option<&Value>) -> Vec<ContentPart> {
    match val {
        Some(Value::String(s)) if !s.is_empty() => vec![ContentPart::Text { text: s.clone() }],
        Some(Value::Array(items)) => {
            let mut parts = Vec::new();
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                match obj.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = obj.get("text").and_then(Value::as_str) {
                            parts.push(ContentPart::Text {
                                text: text.to_string(),
                            });
                        }
                    }
                    Some("thinking") => {
                        let text = obj
                            .get("thinking")
                            .or_else(|| obj.get("text"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let signature = obj
                            .get("signature")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        parts.push(ContentPart::Thinking { text, signature });
                    }
                    Some("redacted_thinking") => {}
                    Some("image") => {
                        if let Some(source) = obj.get("source").and_then(Value::as_object) {
                            match source.get("type").and_then(Value::as_str) {
                                Some("base64") => {
                                    let media_type = source
                                        .get("media_type")
                                        .and_then(Value::as_str)
                                        .unwrap_or("image/png")
                                        .to_string();
                                    if let Some(data) = source.get("data").and_then(Value::as_str) {
                                        parts.push(ContentPart::ImageBase64 {
                                            media_type,
                                            data: data.to_string(),
                                        });
                                    }
                                }
                                Some("url") => {
                                    if let Some(url) = source.get("url").and_then(Value::as_str) {
                                        parts.push(ContentPart::ImageUrl {
                                            url: url.to_string(),
                                            media_type: None,
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some("tool_use") => {
                        let id = obj
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let name = obj
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let arguments = match obj.get("input") {
                            Some(Value::String(s)) => s.clone(),
                            Some(other) => {
                                serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string())
                            }
                            None => "{}".to_string(),
                        };
                        parts.push(ContentPart::ToolCall {
                            id,
                            name,
                            arguments,
                        });
                    }
                    Some("tool_result") => {
                        let tool_call_id = obj
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let is_error = obj
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let content = match obj.get("content") {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Array(arr)) => arr
                                .iter()
                                .filter_map(|b| b.get("text").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join("\n"),
                            Some(other) => serde_json::to_string(other).unwrap_or_default(),
                            None => String::new(),
                        };
                        parts.push(ContentPart::ToolResult {
                            tool_call_id,
                            name: None,
                            content,
                            is_error,
                        });
                    }
                    _ => {}
                }
            }
            parts
        }
        _ => Vec::new(),
    }
}

fn encode_content_blocks(parts: &[ContentPart], require_thinking_signature: bool) -> Vec<Value> {
    let mut blocks = Vec::new();
    for part in parts {
        match part {
            ContentPart::Text { text } => {
                blocks.push(json!({
                    "type": "text",
                    "text": text,
                }));
            }
            ContentPart::Thinking { text, signature } => {
                let valid_sig = signature
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if require_thinking_signature && valid_sig.is_none() {
                    continue;
                }
                let mut map = Map::new();
                map.insert("type".to_string(), Value::String("thinking".to_string()));
                map.insert("thinking".to_string(), Value::String(text.clone()));
                if let Some(sig) = signature.as_deref().filter(|s| !s.trim().is_empty()) {
                    map.insert("signature".to_string(), Value::String(sig.to_string()));
                }
                blocks.push(Value::Object(map));
            }
            ContentPart::ImageBase64 { media_type, data } => {
                blocks.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": media_type,
                        "data": data,
                    }
                }));
            }
            ContentPart::ImageUrl { url, .. } => {
                blocks.push(json!({
                    "type": "image",
                    "source": {
                        "type": "url",
                        "url": url,
                    }
                }));
            }
            ContentPart::ToolCall {
                id,
                name,
                arguments,
            } => {
                blocks.push(json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": parse_tool_arguments_object(arguments),
                }));
            }
            ContentPart::ToolResult {
                tool_call_id,
                content,
                is_error,
                ..
            } => {
                let mut map = Map::new();
                map.insert("type".to_string(), Value::String("tool_result".to_string()));
                map.insert(
                    "tool_use_id".to_string(),
                    Value::String(tool_call_id.clone()),
                );
                map.insert("content".to_string(), Value::String(content.clone()));
                if *is_error {
                    map.insert("is_error".to_string(), Value::Bool(true));
                }
                blocks.push(Value::Object(map));
            }
        }
    }
    blocks
}

fn decode_tool(raw: &Value) -> Option<CanonicalTool> {
    let obj = raw.as_object()?;
    let name = obj.get("name").and_then(Value::as_str)?.to_string();
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let parameters = obj
        .get("input_schema")
        .or_else(|| obj.get("parameters"))
        .cloned()
        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
    let cache_control = obj
        .get("cache_control")
        .filter(|v| !v.is_null())
        .cloned();
    Some(CanonicalTool {
        name,
        description,
        parameters,
        cache_control,
    })
}

fn decode_tool_choice(val: &Value) -> Option<ToolChoice> {
    let obj = val.as_object()?;
    match obj.get("type").and_then(Value::as_str) {
        Some("auto") => Some(ToolChoice::Auto),
        Some("none") => Some(ToolChoice::None),
        Some("any") => Some(ToolChoice::Required),
        Some("tool") => {
            let name = obj.get("name").and_then(Value::as_str)?.to_string();
            Some(ToolChoice::Specific { name })
        }
        _ => None,
    }
}

fn encode_tool_choice(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto => json!({ "type": "auto" }),
        ToolChoice::None => json!({ "type": "none" }),
        ToolChoice::Required => json!({ "type": "any" }),
        ToolChoice::Specific { name } => json!({ "type": "tool", "name": name }),
    }
}

fn decode_thinking_effort(obj: &Map<String, Value>) -> Option<String> {
    let output_effort = obj
        .get("output_config")
        .and_then(Value::as_object)
        .and_then(|c| c.get("effort"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let Some(thinking_obj) = obj.get("thinking").and_then(Value::as_object) else {
        return output_effort;
    };

    match thinking_obj.get("type").and_then(Value::as_str) {
        Some("disabled") => Some("none".to_string()),
        Some("adaptive") => {
            let inline_effort = thinking_obj
                .get("effort")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            Some(
                output_effort
                    .or(inline_effort)
                    .unwrap_or_else(|| "high".to_string()),
            )
        }
        Some("enabled") => {
            if let Some(budget) = thinking_obj.get("budget_tokens").and_then(Value::as_u64) {
                Some(effort_from_thinking_budget(budget).to_string())
            } else {
                Some(output_effort.unwrap_or_else(|| "medium".to_string()))
            }
        }
        _ => output_effort,
    }
}

fn decode_stop_reason(raw: &str) -> StopReason {
    match raw {
        "end_turn" => StopReason::EndTurn,
        "max_tokens" => StopReason::MaxTokens,
        "tool_use" => StopReason::ToolUse,
        "stop_sequence" => StopReason::StopSequence,
        "refusal" => StopReason::ContentFilter,
        other => StopReason::Other(other.to_string()),
    }
}

fn encode_stop_reason(reason: &StopReason) -> &str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::ToolUse => "tool_use",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ContentFilter => "refusal",
        StopReason::Other(s) => s.as_str(),
    }
}

fn decode_usage(val: &Value) -> CanonicalUsage {
    let Some(obj) = val.as_object() else {
        return CanonicalUsage::default();
    };
    CanonicalUsage {
        input_tokens: obj.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: obj.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read_tokens: obj
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_write_tokens: obj
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        reasoning_tokens: 0,
    }
}

fn encode_usage(usage: &CanonicalUsage) -> Value {
    let mut map = Map::new();
    map.insert("input_tokens".to_string(), json!(usage.input_tokens));
    map.insert("output_tokens".to_string(), json!(usage.output_tokens));
    if usage.cache_write_tokens > 0 {
        map.insert(
            "cache_creation_input_tokens".to_string(),
            json!(usage.cache_write_tokens),
        );
    }
    if usage.cache_read_tokens > 0 {
        map.insert(
            "cache_read_input_tokens".to_string(),
            json!(usage.cache_read_tokens),
        );
    }
    Value::Object(map)
}
