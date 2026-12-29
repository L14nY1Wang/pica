use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::error::{extract_error_message, ProtoError, Result};
use crate::ir::{
    decode_openai_tool, format_base64_data_uri, parse_base64_data_uri, CanonicalMessage,
    CanonicalRequest, CanonicalResponse, CanonicalUsage, ContentPart, Role, StopReason,
    StreamEvent, ToolChoice,
};
use crate::sse::{write_sse_data, SseFrame};

/// Decodes an OpenAI Chat Completions (`/v1/chat/completions`) request JSON body.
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

    let raw_messages = obj
        .get("messages")
        .and_then(Value::as_array)
        .ok_or(ProtoError::MissingField("messages"))?;

    let mut system_parts: Vec<String> = Vec::new();
    let mut messages: Vec<CanonicalMessage> = Vec::new();

    for raw_msg in raw_messages {
        let msg_obj = raw_msg.as_object().ok_or_else(|| ProtoError::InvalidField {
            field: "messages",
            message: "message entry must be an object".to_string(),
        })?;
        let role_str = msg_obj
            .get("role")
            .and_then(Value::as_str)
            .ok_or(ProtoError::MissingField("messages[].role"))?;

        match role_str {
            "system" | "developer" => {
                let text = extract_text_content(msg_obj.get("content"));
                if !text.is_empty() {
                    system_parts.push(text);
                }
            }
            "user" => {
                let parts = decode_content_parts(msg_obj.get("content"));
                messages.push(CanonicalMessage {
                    role: Role::User,
                    parts,
                    cache_control: None,
                });
            }
            "assistant" => {
                let mut parts = Vec::new();
                if let Some(reasoning) = msg_obj
                    .get("reasoning_content")
                    .or_else(|| msg_obj.get("reasoning"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    parts.push(ContentPart::Thinking {
                        text: reasoning.to_string(),
                        signature: None,
                    });
                }
                parts.extend(decode_content_parts(msg_obj.get("content")));
                if let Some(tool_calls) = msg_obj.get("tool_calls").and_then(Value::as_array) {
                    for (idx, tc) in tool_calls.iter().enumerate() {
                        if let Some(part) = decode_tool_call(tc, idx) {
                            parts.push(part);
                        }
                    }
                }
                messages.push(CanonicalMessage {
                    role: Role::Assistant,
                    parts,
                    cache_control: None,
                });
            }
            "tool" => {
                let tool_call_id = msg_obj
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let name = msg_obj
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let content = extract_text_content(msg_obj.get("content"));
                messages.push(CanonicalMessage {
                    role: Role::Tool,
                    parts: vec![ContentPart::ToolResult {
                        tool_call_id,
                        name,
                        content,
                        is_error: false,
                    }],
                    cache_control: None,
                });
            }
            other => {
                return Err(ProtoError::InvalidField {
                    field: "messages[].role",
                    message: format!("unsupported role `{other}`"),
                });
            }
        }
    }

    let system = if system_parts.is_empty() {
        None
    } else {
        Some(system_parts.join("\n\n"))
    };

    let mut tools = Vec::new();
    if let Some(raw_tools) = obj.get("tools").and_then(Value::as_array) {
        for raw_tool in raw_tools {
            if let Some(tool) = decode_openai_tool(raw_tool) {
                tools.push(tool);
            }
        }
    }

    let tool_choice = obj.get("tool_choice").and_then(decode_tool_choice);
    let stream = obj.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);
    let max_tokens = obj
        .get("max_tokens")
        .or_else(|| obj.get("max_completion_tokens"))
        .and_then(Value::as_u64);

    let stop = match obj.get("stop") {
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
        _ => Vec::new(),
    };

    let reasoning_effort = obj
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let prompt_cache_key = obj
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut metadata = BTreeMap::new();
    if let Some(meta_obj) = obj.get("metadata").and_then(Value::as_object) {
        for (k, v) in meta_obj {
            metadata.insert(k.clone(), v.clone());
        }
    }

    Ok(CanonicalRequest {
        model,
        system,
        system_cache_control: None,
        messages,
        tools,
        tool_choice,
        stream,
        temperature,
        top_p,
        max_tokens,
        stop,
        reasoning_effort,
        prompt_cache_key,
        metadata,
    })
}

/// Encodes a [`CanonicalRequest`] into an OpenAI Chat Completions JSON payload.
pub fn encode_request(req: &CanonicalRequest) -> Result<Vec<u8>> {
    let mut out_messages: Vec<Value> = Vec::new();

    if let Some(sys) = req.effective_system() {
        out_messages.push(json!({
            "role": "system",
            "content": sys,
        }));
    }

    for msg in &req.messages {
        match msg.role {
            Role::System => {}
            Role::User => {
                let mut tool_results = Vec::new();
                let mut user_parts = Vec::new();
                for part in &msg.parts {
                    match part {
                        ContentPart::ToolResult { .. } => tool_results.push(part),
                        other => user_parts.push(other),
                    }
                }
                for tr in tool_results {
                    if let ContentPart::ToolResult {
                        tool_call_id,
                        name,
                        content,
                        ..
                    } = tr
                    {
                        out_messages.push(encode_tool_result_msg(tool_call_id, name.as_deref(), content));
                    }
                }
                if !user_parts.is_empty() {
                    out_messages.push(json!({
                        "role": "user",
                        "content": encode_user_content(&user_parts),
                    }));
                }
            }
            Role::Assistant => {
                let mut text_segments = Vec::new();
                let mut thinking_segments = Vec::new();
                let mut tool_calls = Vec::new();

                for part in &msg.parts {
                    match part {
                        ContentPart::Text { text } => text_segments.push(text.as_str()),
                        ContentPart::Thinking { text, .. } => {
                            if !text.is_empty() {
                                thinking_segments.push(text.as_str());
                            }
                        }
                        ContentPart::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": arguments,
                                }
                            }));
                        }
                        _ => {}
                    }
                }

                let mut map = Map::new();
                map.insert("role".to_string(), Value::String("assistant".to_string()));
                let joined_text = text_segments.join("");
                if joined_text.is_empty() && !tool_calls.is_empty() {
                    map.insert("content".to_string(), Value::Null);
                } else {
                    map.insert("content".to_string(), Value::String(joined_text));
                }
                if !thinking_segments.is_empty() {
                    map.insert(
                        "reasoning_content".to_string(),
                        Value::String(thinking_segments.join("")),
                    );
                }
                if !tool_calls.is_empty() {
                    map.insert("tool_calls".to_string(), Value::Array(tool_calls));
                }
                out_messages.push(Value::Object(map));
            }
            Role::Tool => {
                for part in &msg.parts {
                    if let ContentPart::ToolResult {
                        tool_call_id,
                        name,
                        content,
                        ..
                    } = part
                    {
                        out_messages.push(encode_tool_result_msg(tool_call_id, name.as_deref(), content));
                    }
                }
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".to_string(), Value::String(req.model.clone()));
    body.insert("messages".to_string(), Value::Array(out_messages));
    body.insert("stream".to_string(), Value::Bool(req.stream));
    if req.stream {
        body.insert(
            "stream_options".to_string(),
            json!({ "include_usage": true }),
        );
    }

    if !req.tools.is_empty() {
        let tools_json: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut fn_obj = Map::new();
                fn_obj.insert("name".to_string(), Value::String(t.name.clone()));
                if let Some(desc) = &t.description {
                    fn_obj.insert("description".to_string(), Value::String(desc.clone()));
                }
                fn_obj.insert("parameters".to_string(), t.parameters.clone());
                json!({
                    "type": "function",
                    "function": Value::Object(fn_obj),
                })
            })
            .collect();
        body.insert("tools".to_string(), Value::Array(tools_json));
    }

    if let Some(choice) = &req.tool_choice {
        body.insert("tool_choice".to_string(), encode_tool_choice(choice));
    }
    if let Some(temp) = req.temperature {
        body.insert("temperature".to_string(), json!(temp));
    }
    if let Some(top_p) = req.top_p {
        body.insert("top_p".to_string(), json!(top_p));
    }
    if let Some(max_tokens) = req.max_tokens {
        body.insert("max_tokens".to_string(), json!(max_tokens));
    }
    if !req.stop.is_empty() {
        body.insert("stop".to_string(), json!(req.stop));
    }
    if let Some(effort) = &req.reasoning_effort {
        body.insert(
            "reasoning_effort".to_string(),
            Value::String(effort.clone()),
        );
    }
    if let Some(key) = &req.prompt_cache_key {
        body.insert(
            "prompt_cache_key".to_string(),
            Value::String(key.clone()),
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

/// Decodes a non-streaming OpenAI Chat Completions response body.
pub fn decode_response(body: &[u8], model_hint: &str) -> Result<CanonicalResponse> {
    let root: Value = serde_json::from_slice(body)?;
    let obj = root.as_object().ok_or_else(|| ProtoError::InvalidField {
        field: "root",
        message: "expected JSON object".to_string(),
    })?;

    if let Some(err_msg) = extract_error_message(obj) {
        return Err(ProtoError::Protocol(err_msg));
    }

    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("chatcmpl-{}", Uuid::new_v4().simple()));

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(model_hint)
        .to_string();

    let mut parts = Vec::new();
    let mut finish_reason_raw: Option<&str> = None;

    if let Some(choice) = obj
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_object)
    {
        finish_reason_raw = choice.get("finish_reason").and_then(Value::as_str);
        if let Some(msg) = choice.get("message").and_then(Value::as_object) {
            if let Some(reasoning) = msg
                .get("reasoning_content")
                .or_else(|| msg.get("reasoning"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                parts.push(ContentPart::Thinking {
                    text: reasoning.to_string(),
                    signature: None,
                });
            }
            parts.extend(decode_content_parts(msg.get("content")));
            if let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array) {
                for (idx, tc) in tool_calls.iter().enumerate() {
                    if let Some(part) = decode_tool_call(tc, idx) {
                        parts.push(part);
                    }
                }
            }
        }
    }

    let has_tool_calls = parts
        .iter()
        .any(|p| matches!(p, ContentPart::ToolCall { .. }));

    let stop_reason = match finish_reason_raw {
        Some(r) => decode_stop_reason(r),
        None if has_tool_calls => StopReason::ToolUse,
        None => StopReason::EndTurn,
    };

    let usage = obj
        .get("usage")
        .map(decode_usage)
        .unwrap_or_default();

    Ok(CanonicalResponse {
        id,
        model,
        parts,
        stop_reason,
        usage,
    })
}

/// Encodes a [`CanonicalResponse`] into a non-streaming OpenAI Chat Completions JSON body.
pub fn encode_response(resp: &CanonicalResponse) -> Result<Vec<u8>> {
    let mut text_segments = Vec::new();
    let mut thinking_segments = Vec::new();
    let mut tool_calls = Vec::new();

    for part in &resp.parts {
        match part {
            ContentPart::Text { text } => text_segments.push(text.as_str()),
            ContentPart::Thinking { text, .. } => {
                if !text.is_empty() {
                    thinking_segments.push(text.as_str());
                }
            }
            ContentPart::ToolCall {
                id,
                name,
                arguments,
            } => {
                tool_calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": arguments,
                    }
                }));
            }
            _ => {}
        }
    }

    let mut message = Map::new();
    message.insert("role".to_string(), Value::String("assistant".to_string()));
    let joined_text = text_segments.join("");
    if joined_text.is_empty() && !tool_calls.is_empty() {
        message.insert("content".to_string(), Value::Null);
    } else {
        message.insert("content".to_string(), Value::String(joined_text));
    }
    if !thinking_segments.is_empty() {
        message.insert(
            "reasoning_content".to_string(),
            Value::String(thinking_segments.join("")),
        );
    }
    if !tool_calls.is_empty() {
        message.insert("tool_calls".to_string(), Value::Array(tool_calls));
    }

    let id = if resp.id.is_empty() {
        format!("chatcmpl-{}", Uuid::new_v4().simple())
    } else {
        resp.id.clone()
    };

    let payload = json!({
        "id": id,
        "object": "chat.completion",
        "created": Utc::now().timestamp(),
        "model": resp.model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": encode_stop_reason(&resp.stop_reason),
        }],
        "usage": encode_usage(&resp.usage),
    });

    Ok(serde_json::to_vec(&payload)?)
}

/// Stateful OpenAI Chat Completions SSE decoder.
#[derive(Debug)]
pub struct OpenAiChatStreamDecoder {
    model_hint: String,
    started: bool,
    finished: bool,
    saw_tool_calls: bool,
    started_tool_indices: BTreeSet<usize>,
    pending_tool_headers: BTreeMap<usize, (Option<String>, Option<String>)>,
    pending_stop_reason: Option<StopReason>,
    accumulated_usage: CanonicalUsage,
}

impl OpenAiChatStreamDecoder {
    pub fn new(model_hint: String) -> Self {
        Self {
            model_hint,
            started: false,
            finished: false,
            saw_tool_calls: false,
            started_tool_indices: BTreeSet::new(),
            pending_tool_headers: BTreeMap::new(),
            pending_stop_reason: None,
            accumulated_usage: CanonicalUsage::default(),
        }
    }

    pub fn decode_frame(&mut self, frame: &SseFrame) -> Result<Vec<StreamEvent>> {
        let data = frame.data.trim();
        if data.is_empty() {
            return Ok(Vec::new());
        }
        if data == "[DONE]" {
            return Ok(self.flush_stop());
        }

        let root: Value = serde_json::from_str(data)?;
        let Some(obj) = root.as_object() else {
            return Ok(Vec::new());
        };

        if let Some(err_msg) = extract_error_message(obj) {
            self.finished = true;
            return Ok(vec![StreamEvent::Error { message: err_msg }]);
        }

        let mut events = Vec::new();
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("chatcmpl-{}", Uuid::new_v4().simple()));
        let model = obj
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.model_hint)
            .to_string();

        if !self.started {
            self.started = true;
            events.push(StreamEvent::MessageStart {
                id,
                model,
                usage: None,
            });
        }

        if let Some(usage_val) = obj.get("usage").filter(|v| !v.is_null()) {
            let usage = decode_usage(usage_val);
            if !usage.is_empty() {
                self.accumulated_usage.merge(&usage);
                events.push(StreamEvent::UsageDelta { usage });
            }
        }

        if let Some(choice) = obj
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_object)
        {
            if let Some(delta) = choice.get("delta").and_then(Value::as_object) {
                if let Some(reasoning) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    events.push(StreamEvent::ThinkingDelta {
                        text: reasoning.to_string(),
                        signature: None,
                    });
                }

                if let Some(content) = delta
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    events.push(StreamEvent::TextDelta {
                        text: content.to_string(),
                    });
                }

                if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for (pos, tc) in tool_calls.iter().enumerate() {
                        let Some(tc_obj) = tc.as_object() else {
                            continue;
                        };
                        let idx = tc_obj
                            .get("index")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize)
                            .unwrap_or(pos);
                        let fn_obj = tc_obj.get("function").and_then(Value::as_object);
                        let id_opt = tc_obj
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty());
                        let name_opt = fn_obj
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty());
                        let args_opt = fn_obj
                            .and_then(|f| f.get("arguments"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty());

                        if !self.started_tool_indices.contains(&idx) {
                            if id_opt.is_some() || name_opt.is_some() {
                                let entry = self.pending_tool_headers.entry(idx).or_default();
                                if let Some(id_str) = id_opt {
                                    if entry.0.is_none() {
                                        entry.0 = Some(id_str.to_string());
                                    }
                                }
                                if let Some(name_str) = name_opt {
                                    if entry.1.is_none() {
                                        entry.1 = Some(name_str.to_string());
                                    }
                                }
                            }

                            let ready = self
                                .pending_tool_headers
                                .get(&idx)
                                .is_some_and(|(_, name)| name.is_some());
                            if ready {
                                self.emit_pending_tool_header(idx, &mut events);
                            }
                        }

                        if let Some(args_delta) = args_opt {
                            if !self.started_tool_indices.contains(&idx)
                                && self.pending_tool_headers.contains_key(&idx)
                            {
                                self.emit_pending_tool_header(idx, &mut events);
                            }
                            events.push(StreamEvent::ToolCallArgsDelta {
                                index: idx,
                                arguments_delta: args_delta.to_string(),
                            });
                        }
                    }
                }
            }

            if let Some(fr) = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.pending_stop_reason = Some(decode_stop_reason(fr));
            }
        }

        Ok(events)
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
        self.flush_stop()
    }

    fn emit_pending_tool_header(&mut self, idx: usize, events: &mut Vec<StreamEvent>) {
        if let Some((id_opt, name_opt)) = self.pending_tool_headers.remove(&idx) {
            if self.started_tool_indices.insert(idx) {
                self.saw_tool_calls = true;
                events.push(StreamEvent::ToolCallStart {
                    index: idx,
                    id: id_opt.unwrap_or_else(|| format!("call_{idx}")),
                    name: name_opt.unwrap_or_default(),
                });
            }
        }
    }

    fn flush_stop(&mut self) -> Vec<StreamEvent> {
        if self.finished || !self.started {
            return Vec::new();
        }
        self.finished = true;
        let mut events = Vec::new();
        let pending_indices: Vec<usize> = self.pending_tool_headers.keys().copied().collect();
        for idx in pending_indices {
            self.emit_pending_tool_header(idx, &mut events);
        }
        let default_reason = if self.saw_tool_calls {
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
        events.push(StreamEvent::MessageStop { stop_reason, usage });
        events
    }
}

/// Stateful OpenAI Chat Completions SSE encoder.
#[derive(Debug)]
pub struct OpenAiChatStreamEncoder {
    id: String,
    model: String,
    created: i64,
    sent_role: bool,
    finished: bool,
    next_tool_idx: usize,
    tool_index_map: BTreeMap<usize, usize>,
    accumulated_usage: CanonicalUsage,
}

impl OpenAiChatStreamEncoder {
    pub fn new(id: String, model: String) -> Self {
        Self {
            id: if id.is_empty() {
                format!("chatcmpl-{}", Uuid::new_v4().simple())
            } else {
                id
            },
            model,
            created: Utc::now().timestamp(),
            sent_role: false,
            finished: false,
            next_tool_idx: 0,
            tool_index_map: BTreeMap::new(),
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
                if !self.sent_role {
                    self.sent_role = true;
                    self.push_chunk(
                        &mut out,
                        json!({ "role": "assistant", "content": "" }),
                        Value::Null,
                    )?;
                }
            }
            StreamEvent::TextDelta { text } => {
                if text.is_empty() {
                    return Ok(out);
                }
                let mut delta = Map::new();
                if !self.sent_role {
                    self.sent_role = true;
                    delta.insert("role".to_string(), Value::String("assistant".to_string()));
                }
                delta.insert("content".to_string(), Value::String(text.clone()));
                self.push_chunk(&mut out, Value::Object(delta), Value::Null)?;
            }
            StreamEvent::ThinkingDelta { text, .. } => {
                if text.is_empty() {
                    return Ok(out);
                }
                let mut delta = Map::new();
                if !self.sent_role {
                    self.sent_role = true;
                    delta.insert("role".to_string(), Value::String("assistant".to_string()));
                }
                delta.insert(
                    "reasoning_content".to_string(),
                    Value::String(text.clone()),
                );
                self.push_chunk(&mut out, Value::Object(delta), Value::Null)?;
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                let dense_idx = *self.tool_index_map.entry(*index).or_insert_with(|| {
                    let cur = self.next_tool_idx;
                    self.next_tool_idx += 1;
                    cur
                });
                let mut delta = Map::new();
                if !self.sent_role {
                    self.sent_role = true;
                    delta.insert("role".to_string(), Value::String("assistant".to_string()));
                }
                delta.insert(
                    "tool_calls".to_string(),
                    json!([{
                        "index": dense_idx,
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": "",
                        }
                    }]),
                );
                self.push_chunk(&mut out, Value::Object(delta), Value::Null)?;
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if arguments_delta.is_empty() {
                    return Ok(out);
                }
                self.sent_role = true;
                let dense_idx = *self.tool_index_map.get(index).unwrap_or(index);
                self.push_chunk(
                    &mut out,
                    json!({
                        "tool_calls": [{
                            "index": dense_idx,
                            "function": {
                                "arguments": arguments_delta,
                            }
                        }]
                    }),
                    Value::Null,
                )?;
            }
            StreamEvent::UsageDelta { usage } => {
                self.accumulated_usage.merge(usage);
            }
            StreamEvent::MessageStop { stop_reason, usage } => {
                if self.finished {
                    return Ok(out);
                }
                self.sent_role = true;
                if let Some(u) = usage {
                    self.accumulated_usage.merge(u);
                }
                self.emit_stop(&mut out, stop_reason)?;
            }
            StreamEvent::Error { message } => {
                self.finished = true;
                let payload = json!({
                    "error": {
                        "message": message,
                        "type": "server_error",
                    }
                });
                write_sse_data(&mut out, &payload)?;
            }
        }
        Ok(out)
    }

    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if self.sent_role && !self.finished {
            let reason = if self.tool_index_map.is_empty() {
                StopReason::EndTurn
            } else {
                StopReason::ToolUse
            };
            self.emit_stop(&mut out, &reason)?;
        }
        Ok(out)
    }

    fn emit_stop(&mut self, out: &mut Vec<u8>, stop_reason: &StopReason) -> Result<()> {
        self.finished = true;
        self.push_chunk(
            out,
            json!({}),
            Value::String(encode_stop_reason(stop_reason).to_string()),
        )?;
        if !self.accumulated_usage.is_empty() {
            let usage_chunk = json!({
                "id": self.id,
                "object": "chat.completion.chunk",
                "created": self.created,
                "model": self.model,
                "choices": [],
                "usage": encode_usage(&self.accumulated_usage),
            });
            write_sse_data(out, &usage_chunk)?;
        }
        out.extend_from_slice(b"data: [DONE]\n\n");
        Ok(())
    }

    fn push_chunk(&self, out: &mut Vec<u8>, delta: Value, finish_reason: Value) -> Result<()> {
        let chunk = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }]
        });
        write_sse_data(out, &chunk)
    }
}

fn extract_text_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| {
                item.as_object()
                    .and_then(|o| o.get("text"))
                    .and_then(Value::as_str)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn decode_content_parts(content: Option<&Value>) -> Vec<ContentPart> {
    match content {
        Some(Value::String(s)) if !s.is_empty() => vec![ContentPart::Text { text: s.clone() }],
        Some(Value::Array(items)) => {
            let mut parts = Vec::new();
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                match obj.get("type").and_then(Value::as_str) {
                    Some("text" | "input_text" | "output_text") => {
                        if let Some(text) = obj.get("text").and_then(Value::as_str) {
                            parts.push(ContentPart::Text {
                                text: text.to_string(),
                            });
                        }
                    }
                    Some("thinking") => {
                        if let Some(text) = obj
                            .get("thinking")
                            .or_else(|| obj.get("text"))
                            .and_then(Value::as_str)
                        {
                            let signature = obj
                                .get("signature")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned);
                            parts.push(ContentPart::Thinking {
                                text: text.to_string(),
                                signature,
                            });
                        }
                    }
                    Some("image_url" | "input_image") => {
                        let url_opt = obj.get("image_url").and_then(|v| {
                            v.as_str()
                                .or_else(|| v.as_object().and_then(|o| o.get("url")).and_then(Value::as_str))
                        });
                        if let Some(url) = url_opt {
                            if let Some((media_type, data)) = parse_base64_data_uri(url) {
                                parts.push(ContentPart::ImageBase64 { media_type, data });
                            } else {
                                parts.push(ContentPart::ImageUrl {
                                    url: url.to_string(),
                                    media_type: None,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            parts
        }
        _ => Vec::new(),
    }
}

fn decode_tool_call(tc: &Value, idx: usize) -> Option<ContentPart> {
    let obj = tc.as_object()?;
    let fn_obj = obj.get("function").and_then(Value::as_object);
    let name = fn_obj
        .and_then(|f| f.get("name"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)?
        .to_string();
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("call_{idx}"));
    let arguments = match fn_obj
        .and_then(|f| f.get("arguments"))
        .or_else(|| obj.get("arguments"))
    {
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
        None => "{}".to_string(),
    };
    Some(ContentPart::ToolCall {
        id,
        name,
        arguments,
    })
}

fn decode_tool_choice(val: &Value) -> Option<ToolChoice> {
    match val {
        Value::String(s) => match s.as_str() {
            "auto" => Some(ToolChoice::Auto),
            "none" => Some(ToolChoice::None),
            "required" => Some(ToolChoice::Required),
            _ => None,
        },
        Value::Object(obj) => {
            let name = obj
                .get("function")
                .and_then(Value::as_object)
                .and_then(|f| f.get("name"))
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)?;
            Some(ToolChoice::Specific {
                name: name.to_string(),
            })
        }
        _ => None,
    }
}

fn encode_tool_choice(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto => Value::String("auto".to_string()),
        ToolChoice::None => Value::String("none".to_string()),
        ToolChoice::Required => Value::String("required".to_string()),
        ToolChoice::Specific { name } => json!({
            "type": "function",
            "function": { "name": name }
        }),
    }
}

fn encode_tool_result_msg(tool_call_id: &str, name: Option<&str>, content: &str) -> Value {
    let mut map = Map::new();
    map.insert("role".to_string(), Value::String("tool".to_string()));
    map.insert(
        "tool_call_id".to_string(),
        Value::String(tool_call_id.to_string()),
    );
    if let Some(n) = name.filter(|s| !s.is_empty()) {
        map.insert("name".to_string(), Value::String(n.to_string()));
    }
    map.insert("content".to_string(), Value::String(content.to_string()));
    Value::Object(map)
}

fn encode_user_content(parts: &[&ContentPart]) -> Value {
    if parts.len() == 1 {
        if let ContentPart::Text { text } = parts[0] {
            return Value::String(text.clone());
        }
    }
    let arr: Vec<Value> = parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text { text } => Some(json!({ "type": "text", "text": text })),
            ContentPart::ImageUrl { url, .. } => Some(json!({
                "type": "image_url",
                "image_url": { "url": url }
            })),
            ContentPart::ImageBase64 { media_type, data } => Some(json!({
                "type": "image_url",
                "image_url": { "url": format_base64_data_uri(media_type, data) }
            })),
            _ => None,
        })
        .collect();
    Value::Array(arr)
}

fn decode_stop_reason(raw: &str) -> StopReason {
    match raw {
        "stop" => StopReason::EndTurn,
        "length" => StopReason::MaxTokens,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "content_filter" => StopReason::ContentFilter,
        other => StopReason::Other(other.to_string()),
    }
}

fn encode_stop_reason(reason: &StopReason) -> &str {
    match reason {
        StopReason::EndTurn | StopReason::StopSequence => "stop",
        StopReason::MaxTokens => "length",
        StopReason::ToolUse => "tool_calls",
        StopReason::ContentFilter => "content_filter",
        StopReason::Other(s) => s.as_str(),
    }
}

fn decode_usage(val: &Value) -> CanonicalUsage {
    let Some(obj) = val.as_object() else {
        return CanonicalUsage::default();
    };
    let has_prompt_tokens = obj.get("prompt_tokens").and_then(Value::as_u64).is_some();
    let raw_input = obj
        .get("prompt_tokens")
        .or_else(|| obj.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = obj
        .get("completion_tokens")
        .or_else(|| obj.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let openai_cached = obj
        .get("prompt_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| obj.get("prompt_cache_hit_tokens").and_then(Value::as_u64));
    let cache_read_tokens = openai_cached
        .or_else(|| obj.get("cache_read_input_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let cache_write_tokens = obj
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = obj
        .get("completion_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let input_tokens = if has_prompt_tokens || openai_cached.is_some() {
        raw_input
            .saturating_sub(cache_read_tokens)
            .saturating_sub(cache_write_tokens)
    } else {
        raw_input
    };

    CanonicalUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens,
    }
}

fn encode_usage(usage: &CanonicalUsage) -> Value {
    let prompt_tokens = usage
        .input_tokens
        .saturating_add(usage.cache_read_tokens)
        .saturating_add(usage.cache_write_tokens);
    let total_tokens = prompt_tokens.saturating_add(usage.output_tokens);
    let mut map = Map::new();
    map.insert("prompt_tokens".to_string(), json!(prompt_tokens));
    map.insert("completion_tokens".to_string(), json!(usage.output_tokens));
    map.insert("total_tokens".to_string(), json!(total_tokens));
    if usage.cache_read_tokens > 0 {
        map.insert(
            "prompt_tokens_details".to_string(),
            json!({ "cached_tokens": usage.cache_read_tokens }),
        );
    }
    if usage.cache_write_tokens > 0 {
        map.insert(
            "cache_creation_input_tokens".to_string(),
            json!(usage.cache_write_tokens),
        );
    }
    if usage.reasoning_tokens > 0 {
        map.insert(
            "completion_tokens_details".to_string(),
            json!({ "reasoning_tokens": usage.reasoning_tokens }),
        );
    }
    Value::Object(map)
}
