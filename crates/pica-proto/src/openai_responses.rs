use std::collections::BTreeMap;

use chrono::Utc;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::error::{extract_error_message, ProtoError, Result};
use crate::ir::{
    decode_openai_tool, format_base64_data_uri, parse_base64_data_uri, CanonicalMessage,
    CanonicalRequest, CanonicalResponse, CanonicalUsage, ContentPart, Role, StopReason,
    StreamEvent, ToolChoice,
};
use crate::sse::SseFrame;

/// Decodes an OpenAI Responses (`/v1/responses`) request JSON body.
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

    let mut system_parts: Vec<String> = Vec::new();
    if let Some(instructions) = obj
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        system_parts.push(instructions.to_string());
    }

    let mut messages: Vec<CanonicalMessage> = Vec::new();

    match obj.get("input") {
        Some(Value::String(s)) => {
            messages.push(CanonicalMessage::user_text(s.clone()));
        }
        Some(Value::Array(items)) => {
            for (idx, item) in items.iter().enumerate() {
                decode_input_item(item, idx, &mut system_parts, &mut messages)?;
            }
        }
        Some(Value::Null) | None => {
            return Err(ProtoError::MissingField("input"));
        }
        Some(_) => {
            return Err(ProtoError::InvalidField {
                field: "input",
                message: "expected string or array".to_string(),
            });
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
        .get("max_output_tokens")
        .or_else(|| obj.get("max_tokens"))
        .and_then(Value::as_u64);

    let reasoning_effort = obj
        .get("reasoning")
        .and_then(Value::as_object)
        .and_then(|r| r.get("effort"))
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
        stop: Vec::new(),
        reasoning_effort,
        prompt_cache_key,
        metadata,
    })
}

/// Encodes a [`CanonicalRequest`] into an OpenAI Responses (`/v1/responses`) JSON body.
pub fn encode_request(req: &CanonicalRequest) -> Result<Vec<u8>> {
    let mut input_items: Vec<Value> = Vec::new();

    for msg in &req.messages {
        match msg.role {
            Role::System => {}
            Role::User => {
                let mut content_items = Vec::new();
                for part in &msg.parts {
                    match part {
                        ContentPart::ToolResult {
                            tool_call_id,
                            content,
                            ..
                        } => {
                            input_items.push(json!({
                                "type": "function_call_output",
                                "call_id": tool_call_id,
                                "output": content,
                            }));
                        }
                        ContentPart::Text { text } => {
                            content_items.push(json!({
                                "type": "input_text",
                                "text": text,
                            }));
                        }
                        ContentPart::ImageUrl { url, .. } => {
                            content_items.push(json!({
                                "type": "input_image",
                                "image_url": url,
                            }));
                        }
                        ContentPart::ImageBase64 { media_type, data } => {
                            content_items.push(json!({
                                "type": "input_image",
                                "image_url": format_base64_data_uri(media_type, data),
                            }));
                        }
                        _ => {}
                    }
                }
                if !content_items.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": content_items,
                    }));
                }
            }
            Role::Assistant => {
                let mut text_items = Vec::new();
                for part in &msg.parts {
                    match part {
                        ContentPart::Thinking { text, signature } => {
                            let mut reasoning = Map::new();
                            reasoning.insert(
                                "type".to_string(),
                                Value::String("reasoning".to_string()),
                            );
                            reasoning.insert(
                                "summary".to_string(),
                                json!([{ "type": "summary_text", "text": text }]),
                            );
                            if let Some(sig) = signature {
                                reasoning.insert(
                                    "encrypted_content".to_string(),
                                    Value::String(sig.clone()),
                                );
                            }
                            input_items.push(Value::Object(reasoning));
                        }
                        ContentPart::Text { text } => {
                            text_items.push(json!({
                                "type": "output_text",
                                "text": text,
                            }));
                        }
                        ContentPart::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            if !text_items.is_empty() {
                                input_items.push(json!({
                                    "type": "message",
                                    "role": "assistant",
                                    "content": std::mem::take(&mut text_items),
                                }));
                            }
                            input_items.push(json!({
                                "type": "function_call",
                                "call_id": id,
                                "name": name,
                                "arguments": arguments,
                            }));
                        }
                        _ => {}
                    }
                }
                if !text_items.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": text_items,
                    }));
                }
            }
            Role::Tool => {
                for part in &msg.parts {
                    if let ContentPart::ToolResult {
                        tool_call_id,
                        content,
                        ..
                    } = part
                    {
                        input_items.push(json!({
                            "type": "function_call_output",
                            "call_id": tool_call_id,
                            "output": content,
                        }));
                    }
                }
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".to_string(), Value::String(req.model.clone()));
    if let Some(sys) = req.effective_system() {
        body.insert("instructions".to_string(), Value::String(sys));
    }
    body.insert("input".to_string(), Value::Array(input_items));
    body.insert("stream".to_string(), Value::Bool(req.stream));

    if !req.tools.is_empty() {
        let tools_json: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut tool_obj = Map::new();
                tool_obj.insert("type".to_string(), Value::String("function".to_string()));
                tool_obj.insert("name".to_string(), Value::String(t.name.clone()));
                if let Some(desc) = &t.description {
                    tool_obj.insert("description".to_string(), Value::String(desc.clone()));
                }
                tool_obj.insert("parameters".to_string(), t.parameters.clone());
                Value::Object(tool_obj)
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
        body.insert("max_output_tokens".to_string(), json!(max_tokens));
    }
    if let Some(effort) = &req.reasoning_effort {
        body.insert("reasoning".to_string(), json!({ "effort": effort }));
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

/// Decodes a non-streaming OpenAI Responses JSON body.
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
        .unwrap_or_else(|| format!("resp_{}", Uuid::new_v4().simple()));

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(model_hint)
        .to_string();

    let mut parts = Vec::new();
    if let Some(outputs) = obj.get("output").and_then(Value::as_array) {
        for (idx, item) in outputs.iter().enumerate() {
            decode_output_item(item, idx, &mut parts);
        }
    } else if let Some(output_text) = obj
        .get("output_text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(ContentPart::Text {
            text: output_text.to_string(),
        });
    }

    let has_tool_calls = parts
        .iter()
        .any(|p| matches!(p, ContentPart::ToolCall { .. }));

    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let incomplete_reason = obj
        .get("incomplete_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str);

    let stop_reason = decode_stop_reason(status, incomplete_reason, has_tool_calls);
    let usage = obj.get("usage").map(decode_usage).unwrap_or_default();

    Ok(CanonicalResponse {
        id,
        model,
        parts,
        stop_reason,
        usage,
    })
}

/// Encodes a [`CanonicalResponse`] into a non-streaming OpenAI Responses JSON body.
pub fn encode_response(resp: &CanonicalResponse) -> Result<Vec<u8>> {
    let mut output_items: Vec<Value> = Vec::new();
    let mut text_blocks: Vec<Value> = Vec::new();

    for (idx, part) in resp.parts.iter().enumerate() {
        match part {
            ContentPart::Thinking { text, signature } => {
                let mut item = Map::new();
                item.insert("id".to_string(), Value::String(format!("rs_{idx}")));
                item.insert("type".to_string(), Value::String("reasoning".to_string()));
                item.insert(
                    "summary".to_string(),
                    json!([{ "type": "summary_text", "text": text }]),
                );
                if let Some(sig) = signature {
                    item.insert("encrypted_content".to_string(), Value::String(sig.clone()));
                }
                output_items.push(Value::Object(item));
            }
            ContentPart::Text { text } => {
                text_blocks.push(json!({
                    "type": "output_text",
                    "text": text,
                    "annotations": [],
                }));
            }
            ContentPart::ToolCall {
                id,
                name,
                arguments,
            } => {
                if !text_blocks.is_empty() {
                    output_items.push(json!({
                        "id": format!("msg_{}", output_items.len()),
                        "type": "message",
                        "status": "completed",
                        "role": "assistant",
                        "content": std::mem::take(&mut text_blocks),
                    }));
                }
                output_items.push(json!({
                    "id": format!("fc_{idx}"),
                    "type": "function_call",
                    "status": "completed",
                    "call_id": id,
                    "name": name,
                    "arguments": arguments,
                }));
            }
            _ => {}
        }
    }

    if !text_blocks.is_empty() {
        output_items.push(json!({
            "id": format!("msg_{}", output_items.len()),
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": text_blocks,
        }));
    }

    let (status, incomplete_details) = encode_status(&resp.stop_reason);
    let id = if resp.id.is_empty() {
        format!("resp_{}", Uuid::new_v4().simple())
    } else {
        resp.id.clone()
    };

    let payload = json!({
        "id": id,
        "object": "response",
        "created_at": Utc::now().timestamp(),
        "status": status,
        "incomplete_details": incomplete_details,
        "model": resp.model,
        "output": output_items,
        "usage": encode_usage(&resp.usage),
    });

    Ok(serde_json::to_vec(&payload)?)
}

/// Stateful OpenAI Responses SSE decoder.
#[derive(Debug)]
pub struct OpenAiResponsesStreamDecoder {
    model_hint: String,
    started: bool,
    finished: bool,
    saw_tool_call: bool,
    next_tool_idx: usize,
    output_index_to_tool: BTreeMap<usize, usize>,
    item_id_to_tool: BTreeMap<String, usize>,
    accumulated_usage: CanonicalUsage,
}

impl OpenAiResponsesStreamDecoder {
    pub fn new(model_hint: String) -> Self {
        Self {
            model_hint,
            started: false,
            finished: false,
            saw_tool_call: false,
            next_tool_idx: 0,
            output_index_to_tool: BTreeMap::new(),
            item_id_to_tool: BTreeMap::new(),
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
            "response.created" => {
                if !self.started {
                    self.started = true;
                    let resp_obj = obj.get("response").and_then(Value::as_object);
                    let id = resp_obj
                        .and_then(|r| r.get("id"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("resp_{}", Uuid::new_v4().simple()));
                    let model = resp_obj
                        .and_then(|r| r.get("model"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&self.model_hint)
                        .to_string();
                    let usage = resp_obj
                        .and_then(|r| r.get("usage"))
                        .filter(|v| !v.is_null())
                        .map(decode_usage)
                        .filter(|u| !u.is_empty());
                    if let Some(u) = usage {
                        self.accumulated_usage.merge(&u);
                    }
                    events.push(StreamEvent::MessageStart { id, model, usage });
                }
            }
            "response.output_text.delta" => {
                self.ensure_started(&mut events);
                if let Some(delta) = obj
                    .get("delta")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    events.push(StreamEvent::TextDelta {
                        text: delta.to_string(),
                    });
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                self.ensure_started(&mut events);
                if let Some(delta) = obj
                    .get("delta")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    events.push(StreamEvent::ThinkingDelta {
                        text: delta.to_string(),
                        signature: None,
                    });
                }
            }
            "response.output_item.added" => {
                self.ensure_started(&mut events);
                if let Some(item) = obj.get("item").and_then(Value::as_object) {
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let tool_idx = self.next_tool_idx;
                        self.next_tool_idx += 1;
                        self.saw_tool_call = true;

                        if let Some(out_idx) =
                            obj.get("output_index").and_then(Value::as_u64).map(|n| n as usize)
                        {
                            self.output_index_to_tool.insert(out_idx, tool_idx);
                        }
                        if let Some(item_id) = item.get("id").and_then(Value::as_str) {
                            self.item_id_to_tool.insert(item_id.to_string(), tool_idx);
                        }

                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| format!("call_{tool_idx}"));
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();

                        events.push(StreamEvent::ToolCallStart {
                            index: tool_idx,
                            id: call_id,
                            name,
                        });

                        if let Some(initial_args) = item
                            .get("arguments")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(StreamEvent::ToolCallArgsDelta {
                                index: tool_idx,
                                arguments_delta: initial_args.to_string(),
                            });
                        }
                    }
                }
            }
            "response.output_item.done" => {
                self.ensure_started(&mut events);
                if let Some(item) = obj.get("item").and_then(Value::as_object) {
                    if item.get("type").and_then(Value::as_str) == Some("reasoning") {
                        if let Some(enc) = item
                            .get("encrypted_content")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(StreamEvent::ThinkingDelta {
                                text: String::new(),
                                signature: Some(enc.to_string()),
                            });
                        }
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                self.ensure_started(&mut events);
                if let Some(delta) = obj
                    .get("delta")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let tool_idx = obj
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .and_then(|n| self.output_index_to_tool.get(&(n as usize)).copied())
                        .or_else(|| {
                            obj.get("item_id")
                                .and_then(Value::as_str)
                                .and_then(|id| self.item_id_to_tool.get(id).copied())
                        })
                        .unwrap_or_else(|| self.next_tool_idx.saturating_sub(1));

                    events.push(StreamEvent::ToolCallArgsDelta {
                        index: tool_idx,
                        arguments_delta: delta.to_string(),
                    });
                }
            }
            "response.completed" | "response.incomplete" => {
                self.ensure_started(&mut events);
                self.finished = true;
                let resp_obj = obj.get("response").and_then(Value::as_object);
                if let Some(u) = resp_obj
                    .and_then(|r| r.get("usage"))
                    .filter(|v| !v.is_null())
                    .map(decode_usage)
                {
                    self.accumulated_usage.merge(&u);
                }
                let has_fc = self.saw_tool_call
                    || resp_obj
                        .and_then(|r| r.get("output"))
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter().any(|item| {
                                item.get("type").and_then(Value::as_str) == Some("function_call")
                            })
                        });
                let status = resp_obj
                    .and_then(|r| r.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or(if event_type == "response.incomplete" {
                        "incomplete"
                    } else {
                        "completed"
                    });
                let incomplete_reason = resp_obj
                    .and_then(|r| r.get("incomplete_details"))
                    .and_then(Value::as_object)
                    .and_then(|d| d.get("reason"))
                    .and_then(Value::as_str);

                let stop_reason = decode_stop_reason(status, incomplete_reason, has_fc);
                let usage = if self.accumulated_usage.is_empty() {
                    None
                } else {
                    Some(self.accumulated_usage)
                };
                events.push(StreamEvent::MessageStop { stop_reason, usage });
            }
            "response.failed" | "error" => {
                self.finished = true;
                let message = extract_error_message(obj)
                    .or_else(|| {
                        obj.get("response")
                            .and_then(Value::as_object)
                            .and_then(extract_error_message)
                    })
                    .or_else(|| {
                        obj.get("message")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned)
                    })
                    .unwrap_or_else(|| "upstream response failed".to_string());
                events.push(StreamEvent::Error { message });
            }
            _ => {}
        }

        Ok(events)
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if !self.started || self.finished {
            return Vec::new();
        }
        self.finished = true;
        let stop_reason = if self.saw_tool_call {
            StopReason::ToolUse
        } else {
            StopReason::EndTurn
        };
        let usage = if self.accumulated_usage.is_empty() {
            None
        } else {
            Some(self.accumulated_usage)
        };
        vec![StreamEvent::MessageStop { stop_reason, usage }]
    }

    fn ensure_started(&mut self, events: &mut Vec<StreamEvent>) {
        if !self.started {
            self.started = true;
            events.push(StreamEvent::MessageStart {
                id: format!("resp_{}", Uuid::new_v4().simple()),
                model: self.model_hint.clone(),
                usage: None,
            });
        }
    }
}

#[derive(Debug)]
struct OpenReasoningItem {
    output_index: usize,
    item_id: String,
    text: String,
    signature: Option<String>,
}

#[derive(Debug)]
struct OpenTextItem {
    output_index: usize,
    item_id: String,
    text: String,
}

#[derive(Debug)]
struct OpenToolItem {
    output_index: usize,
    item_id: String,
    call_id: String,
    name: String,
    arguments: String,
}

/// Stateful OpenAI Responses SSE encoder tracking sequence numbers and item lifecycle.
#[derive(Debug)]
pub struct OpenAiResponsesStreamEncoder {
    id: String,
    model: String,
    created_at: i64,
    seq: u64,
    started: bool,
    finished: bool,
    next_output_index: usize,
    open_reasoning: Option<OpenReasoningItem>,
    open_text: Option<OpenTextItem>,
    open_tools: BTreeMap<usize, OpenToolItem>,
    completed_items: Vec<Value>,
    accumulated_usage: CanonicalUsage,
}

impl OpenAiResponsesStreamEncoder {
    pub fn new(id: String, model: String) -> Self {
        Self {
            id: if id.is_empty() {
                format!("resp_{}", Uuid::new_v4().simple())
            } else {
                id
            },
            model,
            created_at: Utc::now().timestamp(),
            seq: 0,
            started: false,
            finished: false,
            next_output_index: 0,
            open_reasoning: None,
            open_text: None,
            open_tools: BTreeMap::new(),
            completed_items: Vec::new(),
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
                self.close_text_item(&mut out)?;
                if self.open_reasoning.is_none() {
                    let output_index = self.next_output_index;
                    self.next_output_index += 1;
                    let item_id = format!("rs_{output_index}");
                    let item = json!({
                        "id": item_id,
                        "type": "reasoning",
                        "summary": [],
                    });
                    self.emit(
                        &mut out,
                        "response.output_item.added",
                        json!({
                            "type": "response.output_item.added",
                            "output_index": output_index,
                            "item": item,
                        }),
                    )?;
                    self.open_reasoning = Some(OpenReasoningItem {
                        output_index,
                        item_id,
                        text: String::new(),
                        signature: None,
                    });
                }
                if let Some(ref mut rs) = self.open_reasoning {
                    if let Some(sig) = signature.as_deref().filter(|s| !s.is_empty()) {
                        match rs.signature.as_mut() {
                            Some(existing) => existing.push_str(sig),
                            None => rs.signature = Some(sig.to_string()),
                        }
                    }
                    if !text.is_empty() {
                        rs.text.push_str(text);
                        let item_id = rs.item_id.clone();
                        let output_index = rs.output_index;
                        self.emit(
                            &mut out,
                            "response.reasoning_summary_text.delta",
                            json!({
                                "type": "response.reasoning_summary_text.delta",
                                "item_id": item_id,
                                "output_index": output_index,
                                "summary_index": 0,
                                "delta": text,
                            }),
                        )?;
                    }
                }
            }
            StreamEvent::TextDelta { text } => {
                if text.is_empty() {
                    return Ok(out);
                }
                self.ensure_started(&mut out)?;
                self.close_reasoning_item(&mut out)?;
                if self.open_text.is_none() {
                    let output_index = self.next_output_index;
                    self.next_output_index += 1;
                    let item_id = format!("msg_{output_index}");
                    self.emit(
                        &mut out,
                        "response.output_item.added",
                        json!({
                            "type": "response.output_item.added",
                            "output_index": output_index,
                            "item": {
                                "id": item_id,
                                "type": "message",
                                "status": "in_progress",
                                "role": "assistant",
                                "content": [],
                            }
                        }),
                    )?;
                    self.emit(
                        &mut out,
                        "response.content_part.added",
                        json!({
                            "type": "response.content_part.added",
                            "item_id": item_id,
                            "output_index": output_index,
                            "content_index": 0,
                            "part": {
                                "type": "output_text",
                                "text": "",
                                "annotations": [],
                            }
                        }),
                    )?;
                    self.open_text = Some(OpenTextItem {
                        output_index,
                        item_id,
                        text: String::new(),
                    });
                }
                if let Some(ref mut txt) = self.open_text {
                    txt.text.push_str(text);
                    let item_id = txt.item_id.clone();
                    let output_index = txt.output_index;
                    self.emit(
                        &mut out,
                        "response.output_text.delta",
                        json!({
                            "type": "response.output_text.delta",
                            "item_id": item_id,
                            "output_index": output_index,
                            "content_index": 0,
                            "delta": text,
                        }),
                    )?;
                }
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                self.ensure_started(&mut out)?;
                self.close_reasoning_item(&mut out)?;
                self.close_text_item(&mut out)?;

                let output_index = self.next_output_index;
                self.next_output_index += 1;
                let item_id = format!("fc_{output_index}");
                self.emit(
                    &mut out,
                    "response.output_item.added",
                    json!({
                        "type": "response.output_item.added",
                        "output_index": output_index,
                        "item": {
                            "id": item_id,
                            "type": "function_call",
                            "status": "in_progress",
                            "call_id": id,
                            "name": name,
                            "arguments": "",
                        }
                    }),
                )?;
                self.open_tools.insert(
                    *index,
                    OpenToolItem {
                        output_index,
                        item_id,
                        call_id: id.clone(),
                        name: name.clone(),
                        arguments: String::new(),
                    },
                );
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if arguments_delta.is_empty() {
                    return Ok(out);
                }
                self.ensure_started(&mut out)?;
                if let Some(tool) = self.open_tools.get_mut(index) {
                    tool.arguments.push_str(arguments_delta);
                    let item_id = tool.item_id.clone();
                    let output_index = tool.output_index;
                    self.emit(
                        &mut out,
                        "response.function_call_arguments.delta",
                        json!({
                            "type": "response.function_call_arguments.delta",
                            "item_id": item_id,
                            "output_index": output_index,
                            "delta": arguments_delta,
                        }),
                    )?;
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
                self.emit_terminal(&mut out, stop_reason)?;
            }
            StreamEvent::Error { message } => {
                self.finished = true;
                self.emit(
                    &mut out,
                    "error",
                    json!({
                        "type": "error",
                        "error": {
                            "type": "server_error",
                            "code": "server_error",
                            "message": message,
                        },
                        "message": message,
                    }),
                )?;
            }
        }
        Ok(out)
    }

    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if !self.finished && self.started {
            let reason = if self.open_tools.is_empty() {
                StopReason::EndTurn
            } else {
                StopReason::ToolUse
            };
            self.emit_terminal(&mut out, &reason)?;
        }
        Ok(out)
    }

    fn ensure_started(&mut self, out: &mut Vec<u8>) -> Result<()> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        let base_resp = json!({
            "id": self.id,
            "object": "response",
            "created_at": self.created_at,
            "status": "in_progress",
            "model": self.model,
            "output": [],
        });
        self.emit(
            out,
            "response.created",
            json!({
                "type": "response.created",
                "response": base_resp,
            }),
        )?;
        self.emit(
            out,
            "response.in_progress",
            json!({
                "type": "response.in_progress",
                "response": base_resp,
            }),
        )?;
        Ok(())
    }

    fn close_reasoning_item(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let Some(rs) = self.open_reasoning.take() else {
            return Ok(());
        };
        self.emit(
            out,
            "response.reasoning_summary_text.done",
            json!({
                "type": "response.reasoning_summary_text.done",
                "item_id": rs.item_id,
                "output_index": rs.output_index,
                "summary_index": 0,
                "text": rs.text,
            }),
        )?;
        let mut done_item = Map::new();
        done_item.insert("id".to_string(), Value::String(rs.item_id));
        done_item.insert("type".to_string(), Value::String("reasoning".to_string()));
        done_item.insert(
            "summary".to_string(),
            json!([{ "type": "summary_text", "text": rs.text }]),
        );
        if let Some(sig) = rs.signature {
            done_item.insert("encrypted_content".to_string(), Value::String(sig));
        }
        let item_val = Value::Object(done_item);
        self.emit(
            out,
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": rs.output_index,
                "item": item_val,
            }),
        )?;
        self.completed_items.push(item_val);
        Ok(())
    }

    fn close_text_item(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let Some(txt) = self.open_text.take() else {
            return Ok(());
        };
        self.emit(
            out,
            "response.output_text.done",
            json!({
                "type": "response.output_text.done",
                "item_id": txt.item_id,
                "output_index": txt.output_index,
                "content_index": 0,
                "text": txt.text,
            }),
        )?;
        let part = json!({
            "type": "output_text",
            "text": txt.text,
            "annotations": [],
        });
        self.emit(
            out,
            "response.content_part.done",
            json!({
                "type": "response.content_part.done",
                "item_id": txt.item_id,
                "output_index": txt.output_index,
                "content_index": 0,
                "part": part,
            }),
        )?;
        let item_val = json!({
            "id": txt.item_id,
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [part],
        });
        self.emit(
            out,
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": txt.output_index,
                "item": item_val,
            }),
        )?;
        self.completed_items.push(item_val);
        Ok(())
    }

    fn close_tool_items(&mut self, out: &mut Vec<u8>) -> Result<()> {
        let tools = std::mem::take(&mut self.open_tools);
        for (_, tool) in tools {
            self.emit(
                out,
                "response.function_call_arguments.done",
                json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": tool.item_id,
                    "output_index": tool.output_index,
                    "arguments": tool.arguments,
                }),
            )?;
            let item_val = json!({
                "id": tool.item_id,
                "type": "function_call",
                "status": "completed",
                "call_id": tool.call_id,
                "name": tool.name,
                "arguments": tool.arguments,
            });
            self.emit(
                out,
                "response.output_item.done",
                json!({
                    "type": "response.output_item.done",
                    "output_index": tool.output_index,
                    "item": item_val,
                }),
            )?;
            self.completed_items.push(item_val);
        }
        Ok(())
    }

    fn emit_terminal(&mut self, out: &mut Vec<u8>, stop_reason: &StopReason) -> Result<()> {
        self.finished = true;
        self.close_reasoning_item(out)?;
        self.close_text_item(out)?;
        self.close_tool_items(out)?;

        let (status, incomplete_details) = encode_status(stop_reason);
        let event_name = if status == "incomplete" {
            "response.incomplete"
        } else {
            "response.completed"
        };

        let response = json!({
            "id": self.id,
            "object": "response",
            "created_at": self.created_at,
            "status": status,
            "incomplete_details": incomplete_details,
            "model": self.model,
            "output": self.completed_items,
            "usage": encode_usage(&self.accumulated_usage),
        });

        self.emit(
            out,
            event_name,
            json!({
                "type": event_name,
                "response": response,
            }),
        )
    }

    fn emit(&mut self, out: &mut Vec<u8>, event_name: &str, mut payload: Value) -> Result<()> {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("sequence_number".to_string(), json!(self.seq));
        }
        self.seq += 1;
        out.extend_from_slice(b"event: ");
        out.extend_from_slice(event_name.as_bytes());
        out.extend_from_slice(b"\ndata: ");
        serde_json::to_writer(&mut *out, &payload)?;
        out.extend_from_slice(b"\n\n");
        Ok(())
    }
}

fn decode_input_item(
    item: &Value,
    idx: usize,
    system_parts: &mut Vec<String>,
    messages: &mut Vec<CanonicalMessage>,
) -> Result<()> {
    let obj = item.as_object().ok_or_else(|| ProtoError::InvalidField {
        field: "input",
        message: "input item must be an object".to_string(),
    })?;

    let item_type = obj.get("type").and_then(Value::as_str).unwrap_or("message");

    match item_type {
        "function_call" => {
            let call_id = obj
                .get("call_id")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("call_{idx}"));
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = match obj.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
                None => "{}".to_string(),
            };
            push_assistant_part(
                messages,
                ContentPart::ToolCall {
                    id: call_id,
                    name,
                    arguments,
                },
            );
        }
        "function_call_output" => {
            let call_id = obj
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let content = match obj.get("output") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => serde_json::to_string(other).unwrap_or_default(),
                None => String::new(),
            };
            messages.push(CanonicalMessage {
                role: Role::Tool,
                parts: vec![ContentPart::ToolResult {
                    tool_call_id: call_id,
                    name: None,
                    content,
                    is_error: false,
                }],
                cache_control: None,
            });
        }
        "reasoning" => {
            if let Some(thinking) = decode_reasoning_item(obj) {
                push_assistant_part(messages, thinking);
            }
        }
        _ => {
            let role = obj.get("role").and_then(Value::as_str).unwrap_or("user");
            match role {
                "system" | "developer" => {
                    let text = extract_responses_text(obj.get("content"));
                    if !text.is_empty() {
                        system_parts.push(text);
                    }
                }
                "user" => {
                    let parts = decode_responses_content(obj.get("content"));
                    messages.push(CanonicalMessage {
                        role: Role::User,
                        parts,
                        cache_control: None,
                    });
                }
                "assistant" => {
                    let parts = decode_responses_content(obj.get("content"));
                    for p in parts {
                        push_assistant_part(messages, p);
                    }
                }
                other => {
                    return Err(ProtoError::InvalidField {
                        field: "input[].role",
                        message: format!("unsupported role `{other}`"),
                    });
                }
            }
        }
    }
    Ok(())
}

fn push_assistant_part(messages: &mut Vec<CanonicalMessage>, part: ContentPart) {
    if let Some(last) = messages.last_mut() {
        if last.role == Role::Assistant {
            last.parts.push(part);
            return;
        }
    }
    messages.push(CanonicalMessage {
        role: Role::Assistant,
        parts: vec![part],
        cache_control: None,
    });
}

fn decode_output_item(item: &Value, idx: usize, parts: &mut Vec<ContentPart>) {
    let Some(obj) = item.as_object() else {
        return;
    };
    match obj.get("type").and_then(Value::as_str) {
        Some("reasoning") => {
            if let Some(thinking) = decode_reasoning_item(obj) {
                parts.push(thinking);
            }
        }
        Some("message") => {
            parts.extend(decode_responses_content(obj.get("content")));
        }
        Some("function_call") => {
            let call_id = obj
                .get("call_id")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("call_{idx}"));
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = match obj.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
                None => "{}".to_string(),
            };
            parts.push(ContentPart::ToolCall {
                id: call_id,
                name,
                arguments,
            });
        }
        _ => {}
    }
}

fn decode_reasoning_item(obj: &Map<String, Value>) -> Option<ContentPart> {
    let mut texts = Vec::new();
    if let Some(summary) = obj.get("summary").and_then(Value::as_array) {
        for s in summary {
            if let Some(t) = s.get("text").and_then(Value::as_str) {
                if !t.is_empty() {
                    texts.push(t);
                }
            }
        }
    }
    if texts.is_empty() {
        if let Some(content) = obj.get("content").and_then(Value::as_array) {
            for c in content {
                if let Some(t) = c.get("text").and_then(Value::as_str) {
                    if !t.is_empty() {
                        texts.push(t);
                    }
                }
            }
        }
    }
    let signature = obj
        .get("encrypted_content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if texts.is_empty() && signature.is_none() {
        return None;
    }
    Some(ContentPart::Thinking {
        text: texts.join("\n"),
        signature,
    })
}

fn extract_responses_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn decode_responses_content(content: Option<&Value>) -> Vec<ContentPart> {
    match content {
        Some(Value::String(s)) if !s.is_empty() => vec![ContentPart::Text { text: s.clone() }],
        Some(Value::Array(items)) => {
            let mut parts = Vec::new();
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                match obj.get("type").and_then(Value::as_str) {
                    Some("input_text" | "output_text" | "text") => {
                        if let Some(text) = obj.get("text").and_then(Value::as_str) {
                            parts.push(ContentPart::Text {
                                text: text.to_string(),
                            });
                        }
                    }
                    Some("input_image" | "image_url") => {
                        let url_opt = obj.get("image_url").and_then(|v| {
                            v.as_str()
                                .or_else(|| v.get("url").and_then(Value::as_str))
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
                .get("name")
                .or_else(|| obj.get("function").and_then(|f| f.get("name")))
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
            "name": name,
        }),
    }
}

fn decode_stop_reason(
    status: &str,
    incomplete_reason: Option<&str>,
    has_tool_calls: bool,
) -> StopReason {
    match status {
        "incomplete" => match incomplete_reason {
            Some("max_output_tokens") => StopReason::MaxTokens,
            Some("content_filter") => StopReason::ContentFilter,
            Some(other) => StopReason::Other(other.to_string()),
            None => StopReason::MaxTokens,
        },
        "completed" => {
            if has_tool_calls {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            }
        }
        other => StopReason::Other(other.to_string()),
    }
}

fn encode_status(reason: &StopReason) -> (&'static str, Value) {
    match reason {
        StopReason::MaxTokens => (
            "incomplete",
            json!({ "reason": "max_output_tokens" }),
        ),
        StopReason::ContentFilter => (
            "incomplete",
            json!({ "reason": "content_filter" }),
        ),
        StopReason::EndTurn
        | StopReason::ToolUse
        | StopReason::StopSequence
        | StopReason::Other(_) => ("completed", Value::Null),
    }
}

fn decode_usage(val: &Value) -> CanonicalUsage {
    let Some(obj) = val.as_object() else {
        return CanonicalUsage::default();
    };
    let raw_input = obj.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = obj
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read_tokens = obj
        .get("input_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = obj
        .get("output_tokens_details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    CanonicalUsage {
        input_tokens: raw_input.saturating_sub(cache_read_tokens),
        output_tokens,
        cache_read_tokens,
        cache_write_tokens: 0,
        reasoning_tokens,
    }
}

fn encode_usage(usage: &CanonicalUsage) -> Value {
    let input_tokens = usage
        .input_tokens
        .saturating_add(usage.cache_read_tokens)
        .saturating_add(usage.cache_write_tokens);
    let mut map = Map::new();
    map.insert("input_tokens".to_string(), json!(input_tokens));
    map.insert(
        "input_tokens_details".to_string(),
        json!({ "cached_tokens": usage.cache_read_tokens }),
    );
    map.insert("output_tokens".to_string(), json!(usage.output_tokens));
    map.insert(
        "output_tokens_details".to_string(),
        json!({ "reasoning_tokens": usage.reasoning_tokens }),
    );
    map.insert("total_tokens".to_string(), json!(usage.total_tokens()));
    Value::Object(map)
}
