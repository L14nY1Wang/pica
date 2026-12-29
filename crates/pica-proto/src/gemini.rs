use std::collections::BTreeMap;

use pica_types::WireProtocol;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::error::{encode_protocol_error, extract_error_message, ProtoError, Result};
use crate::ir::{
    effort_from_thinking_budget, parse_tool_arguments_object, thinking_budget_from_effort,
    CanonicalMessage, CanonicalRequest, CanonicalResponse, CanonicalTool, CanonicalUsage,
    ContentPart, Role, StopReason, StreamEvent, ToolChoice,
};
use crate::sse::{write_sse_data, SseFrame};

/// Decodes a Google Gemini (`:generateContent` / `:streamGenerateContent`) request body.
pub fn decode_request(body: &[u8], model_hint: Option<&str>) -> Result<CanonicalRequest> {
    let root: Value = serde_json::from_slice(body)?;
    let obj = root.as_object().ok_or_else(|| ProtoError::InvalidField {
        field: "root",
        message: "expected JSON object".to_string(),
    })?;

    let raw_model = model_hint
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            obj.get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .ok_or(ProtoError::MissingField("model"))?;
    let model = raw_model
        .strip_prefix("models/")
        .unwrap_or(&raw_model)
        .to_string();

    let system = get_either(obj, "systemInstruction", "system_instruction")
        .and_then(Value::as_object)
        .and_then(|si| si.get("parts"))
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        })
        .filter(|s| !s.is_empty());

    let raw_contents = obj
        .get("contents")
        .and_then(Value::as_array)
        .ok_or(ProtoError::MissingField("contents"))?;

    let mut messages = Vec::new();
    let mut call_counter = 0usize;

    for raw_content in raw_contents {
        let c_obj = raw_content
            .as_object()
            .ok_or_else(|| ProtoError::InvalidField {
                field: "contents",
                message: "content entry must be an object".to_string(),
            })?;
        let role_str = c_obj.get("role").and_then(Value::as_str).unwrap_or("user");
        let parts = c_obj
            .get("parts")
            .and_then(Value::as_array)
            .map(|arr| decode_parts(arr, &mut call_counter))
            .unwrap_or_default();

        let role = match role_str {
            "model" | "assistant" => Role::Assistant,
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
            "system" => Role::System,
            other => {
                return Err(ProtoError::InvalidField {
                    field: "contents[].role",
                    message: format!("unsupported Gemini role `{other}`"),
                });
            }
        };

        messages.push(CanonicalMessage {
            role,
            parts,
            cache_control: None,
        });
    }

    let mut tools = Vec::new();
    if let Some(raw_tools) = obj.get("tools").and_then(Value::as_array) {
        for tool_group in raw_tools {
            let Some(tg_obj) = tool_group.as_object() else {
                continue;
            };
            if let Some(decls) =
                get_either(tg_obj, "functionDeclarations", "function_declarations")
                    .and_then(Value::as_array)
            {
                for decl in decls {
                    if let Some(t) = decode_tool(decl) {
                        tools.push(t);
                    }
                }
            }
        }
    }

    let tool_choice = get_either(obj, "toolConfig", "tool_config")
        .and_then(Value::as_object)
        .and_then(|tc| get_either(tc, "functionCallingConfig", "function_calling_config"))
        .and_then(decode_tool_choice);

    let gen_cfg = get_either(obj, "generationConfig", "generation_config").and_then(Value::as_object);
    let temperature = gen_cfg
        .and_then(|g| g.get("temperature"))
        .and_then(Value::as_f64);
    let top_p = gen_cfg
        .and_then(|g| get_either(g, "topP", "top_p"))
        .and_then(Value::as_f64);
    let max_tokens = gen_cfg
        .and_then(|g| get_either(g, "maxOutputTokens", "max_output_tokens"))
        .and_then(Value::as_u64);
    let stop = gen_cfg
        .and_then(|g| get_either(g, "stopSequences", "stop_sequences"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let reasoning_effort = gen_cfg
        .and_then(|g| get_either(g, "thinkingConfig", "thinking_config"))
        .and_then(decode_thinking_config);

    Ok(CanonicalRequest {
        model,
        system,
        system_cache_control: None,
        messages,
        tools,
        tool_choice,
        stream: false,
        temperature,
        top_p,
        max_tokens,
        stop,
        reasoning_effort,
        prompt_cache_key: None,
        metadata: BTreeMap::new(),
    })
}

/// Encodes a [`CanonicalRequest`] into a Google Gemini JSON request body.
pub fn encode_request(req: &CanonicalRequest) -> Result<Vec<u8>> {
    // Map prior tool_call IDs to function names so ToolResults without an explicit name
    // (e.g. from Anthropic or OpenAI Responses) still populate Gemini's required `functionResponse.name`.
    let mut call_id_to_name: BTreeMap<String, String> = BTreeMap::new();
    for msg in &req.messages {
        for part in &msg.parts {
            if let ContentPart::ToolCall { id, name, .. } = part {
                if !id.is_empty() && !name.is_empty() {
                    call_id_to_name.insert(id.clone(), name.clone());
                }
            }
        }
    }

    let mut grouped: Vec<(&'static str, Vec<Value>)> = Vec::new();

    for msg in &req.messages {
        let target_role = match msg.role {
            Role::System => continue,
            Role::User | Role::Tool => "user",
            Role::Assistant => "model",
        };
        let mut parts = encode_parts(&msg.parts, &call_id_to_name);
        if parts.is_empty() {
            continue;
        }
        if let Some((last_role, last_parts)) = grouped.last_mut() {
            if *last_role == target_role {
                last_parts.append(&mut parts);
                continue;
            }
        }
        grouped.push((target_role, parts));
    }

    let contents: Vec<Value> = grouped
        .into_iter()
        .map(|(role, parts)| {
            json!({
                "role": role,
                "parts": parts,
            })
        })
        .collect();

    let mut body = Map::new();
    if let Some(sys) = req.effective_system() {
        body.insert(
            "systemInstruction".to_string(),
            json!({
                "parts": [{ "text": sys }]
            }),
        );
    }
    body.insert("contents".to_string(), Value::Array(contents));

    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut decl = Map::new();
                decl.insert("name".to_string(), Value::String(t.name.clone()));
                if let Some(desc) = &t.description {
                    decl.insert("description".to_string(), Value::String(desc.clone()));
                }
                decl.insert("parameters".to_string(), t.parameters.clone());
                Value::Object(decl)
            })
            .collect();
        body.insert(
            "tools".to_string(),
            json!([{ "functionDeclarations": decls }]),
        );
    }

    if let Some(choice) = &req.tool_choice {
        body.insert(
            "toolConfig".to_string(),
            json!({
                "functionCallingConfig": encode_tool_choice(choice)
            }),
        );
    }

    let mut gen_cfg = Map::new();
    if let Some(temp) = req.temperature {
        gen_cfg.insert("temperature".to_string(), json!(temp));
    }
    if let Some(top_p) = req.top_p {
        gen_cfg.insert("topP".to_string(), json!(top_p));
    }
    if let Some(max_tokens) = req.max_tokens {
        gen_cfg.insert("maxOutputTokens".to_string(), json!(max_tokens));
    }
    if !req.stop.is_empty() {
        gen_cfg.insert("stopSequences".to_string(), json!(req.stop));
    }
    if let Some(effort) = &req.reasoning_effort {
        if let Some(tc) = encode_thinking_config(&req.model, effort) {
            gen_cfg.insert("thinkingConfig".to_string(), tc);
        }
    }
    if !gen_cfg.is_empty() {
        body.insert("generationConfig".to_string(), Value::Object(gen_cfg));
    }

    Ok(serde_json::to_vec(&Value::Object(body))?)
}

/// Decodes a non-streaming Google Gemini response body.
pub fn decode_response(body: &[u8], model_hint: &str) -> Result<CanonicalResponse> {
    let root: Value = serde_json::from_slice(body)?;
    let obj = root.as_object().ok_or_else(|| ProtoError::InvalidField {
        field: "root",
        message: "expected JSON object".to_string(),
    })?;

    if let Some(err_msg) = extract_error_message(obj) {
        return Err(ProtoError::Protocol(err_msg));
    }

    let id = get_either(obj, "responseId", "response_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("resp_gemini_{}", Uuid::new_v4().simple()));

    let model = get_either(obj, "modelVersion", "model_version")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(model_hint)
        .to_string();

    let mut parts = Vec::new();
    let mut finish_reason_raw: Option<&str> = None;
    let mut call_counter = 0usize;

    if let Some(candidate) = obj
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_object)
    {
        finish_reason_raw = get_either(candidate, "finishReason", "finish_reason")
            .and_then(Value::as_str);
        if let Some(raw_parts) = candidate
            .get("content")
            .and_then(Value::as_object)
            .and_then(|c| c.get("parts"))
            .and_then(Value::as_array)
        {
            parts = decode_parts(raw_parts, &mut call_counter);
        }
    }

    let has_tool_calls = parts
        .iter()
        .any(|p| matches!(p, ContentPart::ToolCall { .. }));

    let stop_reason = decode_stop_reason(finish_reason_raw, has_tool_calls);
    let usage = get_either(obj, "usageMetadata", "usage_metadata")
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

/// Encodes a [`CanonicalResponse`] into a non-streaming Google Gemini JSON response body.
pub fn encode_response(resp: &CanonicalResponse) -> Result<Vec<u8>> {
    let empty_names = BTreeMap::new();
    let parts = encode_parts(&resp.parts, &empty_names);
    let id = if resp.id.is_empty() {
        format!("resp_gemini_{}", Uuid::new_v4().simple())
    } else {
        resp.id.clone()
    };

    let payload = json!({
        "responseId": id,
        "modelVersion": resp.model,
        "candidates": [{
            "index": 0,
            "content": {
                "role": "model",
                "parts": parts,
            },
            "finishReason": encode_stop_reason(&resp.stop_reason),
        }],
        "usageMetadata": encode_usage(&resp.usage),
    });

    Ok(serde_json::to_vec(&payload)?)
}

/// Stateful Google Gemini SSE decoder (`:streamGenerateContent?alt=sse`).
#[derive(Debug)]
pub struct GeminiStreamDecoder {
    model_hint: String,
    started: bool,
    finished: bool,
    saw_tool_call: bool,
    next_tool_idx: usize,
    pending_stop_reason: Option<StopReason>,
    accumulated_usage: CanonicalUsage,
}

impl GeminiStreamDecoder {
    pub fn new(model_hint: String) -> Self {
        Self {
            model_hint,
            started: false,
            finished: false,
            saw_tool_call: false,
            next_tool_idx: 0,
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

        if let Some(err_msg) = extract_error_message(obj) {
            self.finished = true;
            return Ok(vec![StreamEvent::Error { message: err_msg }]);
        }

        let mut events = Vec::new();
        let id = get_either(obj, "responseId", "response_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("resp_gemini_{}", Uuid::new_v4().simple()));
        let model = get_either(obj, "modelVersion", "model_version")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.model_hint)
            .to_string();

        let chunk_usage = get_either(obj, "usageMetadata", "usage_metadata")
            .map(decode_usage)
            .filter(|u| !u.is_empty());
        if let Some(u) = chunk_usage {
            self.accumulated_usage.merge(&u);
        }

        if !self.started {
            self.started = true;
            events.push(StreamEvent::MessageStart {
                id,
                model,
                usage: None,
            });
        }

        let mut finish_reason_raw: Option<&str> = None;

        if let Some(candidate) = obj
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_object)
        {
            finish_reason_raw = get_either(candidate, "finishReason", "finish_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());

            if let Some(raw_parts) = candidate
                .get("content")
                .and_then(Value::as_object)
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
            {
                for raw_part in raw_parts {
                    let Some(p_obj) = raw_part.as_object() else {
                        continue;
                    };
                    if let Some(fc) = get_either(p_obj, "functionCall", "function_call")
                        .and_then(Value::as_object)
                    {
                        let tool_idx = self.next_tool_idx;
                        self.next_tool_idx += 1;
                        self.saw_tool_call = true;

                        let call_id = fc
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| format!("call_gemini_{tool_idx}"));
                        let name = fc
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let args_str = match fc.get("args") {
                            Some(v) => serde_json::to_string(v)?,
                            None => "{}".to_string(),
                        };

                        events.push(StreamEvent::ToolCallStart {
                            index: tool_idx,
                            id: call_id,
                            name,
                        });
                        events.push(StreamEvent::ToolCallArgsDelta {
                            index: tool_idx,
                            arguments_delta: args_str,
                        });
                        continue;
                    }

                    let is_thought = p_obj
                        .get("thought")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let signature = get_either(p_obj, "thoughtSignature", "thought_signature")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);

                    if let Some(text) = p_obj.get("text").and_then(Value::as_str) {
                        if is_thought {
                            if !text.is_empty() || signature.is_some() {
                                events.push(StreamEvent::ThinkingDelta {
                                    text: text.to_string(),
                                    signature,
                                });
                            }
                        } else if !text.is_empty() {
                            events.push(StreamEvent::TextDelta {
                                text: text.to_string(),
                            });
                        }
                    } else if let Some(sig) = signature {
                        events.push(StreamEvent::ThinkingDelta {
                            text: String::new(),
                            signature: Some(sig),
                        });
                    }
                }
            }
        }

        if let Some(fr) = finish_reason_raw {
            self.pending_stop_reason = Some(decode_stop_reason(Some(fr), self.saw_tool_call));
        }
        if let Some(u) = chunk_usage {
            events.push(StreamEvent::UsageDelta { usage: u });
        }

        Ok(events)
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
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

#[derive(Debug)]
struct PendingGeminiTool {
    id: String,
    name: String,
    arguments: String,
}

/// Stateful Google Gemini SSE encoder (`data: {...}\n\n`).
#[derive(Debug)]
pub struct GeminiStreamEncoder {
    id: String,
    model: String,
    started: bool,
    finished: bool,
    pending_tools: BTreeMap<usize, PendingGeminiTool>,
    accumulated_usage: CanonicalUsage,
}

impl GeminiStreamEncoder {
    pub fn new(id: String, model: String) -> Self {
        Self {
            id: if id.is_empty() {
                format!("resp_gemini_{}", Uuid::new_v4().simple())
            } else {
                id
            },
            model,
            started: false,
            finished: false,
            pending_tools: BTreeMap::new(),
            accumulated_usage: CanonicalUsage::default(),
        }
    }

    pub fn encode_event(&mut self, event: &StreamEvent) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        match event {
            StreamEvent::MessageStart { id, model, usage } => {
                self.started = true;
                if !id.is_empty() {
                    self.id = id.clone();
                }
                if !model.is_empty() {
                    self.model = model.clone();
                }
                if let Some(u) = usage {
                    self.accumulated_usage.merge(u);
                }
            }
            StreamEvent::ThinkingDelta { text, signature } => {
                if text.is_empty() && signature.as_deref().unwrap_or("").is_empty() {
                    return Ok(out);
                }
                self.started = true;
                let mut part = Map::new();
                part.insert("text".to_string(), Value::String(text.clone()));
                part.insert("thought".to_string(), Value::Bool(true));
                if let Some(sig) = signature.as_deref().filter(|s| !s.is_empty()) {
                    part.insert("thoughtSignature".to_string(), Value::String(sig.to_string()));
                }
                self.write_chunk(&mut out, vec![Value::Object(part)], None, false)?;
            }
            StreamEvent::TextDelta { text } => {
                if text.is_empty() {
                    return Ok(out);
                }
                self.started = true;
                self.write_chunk(&mut out, vec![json!({ "text": text })], None, false)?;
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                self.started = true;
                self.pending_tools.insert(
                    *index,
                    PendingGeminiTool {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: String::new(),
                    },
                );
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                self.started = true;
                if let Some(tool) = self.pending_tools.get_mut(index) {
                    tool.arguments.push_str(arguments_delta);
                }
            }
            StreamEvent::UsageDelta { usage } => {
                self.accumulated_usage.merge(usage);
            }
            StreamEvent::MessageStop { stop_reason, usage } => {
                if self.finished {
                    return Ok(out);
                }
                self.started = true;
                if let Some(u) = usage {
                    self.accumulated_usage.merge(u);
                }
                self.emit_stop(&mut out, stop_reason)?;
            }
            StreamEvent::Error { message } => {
                self.finished = true;
                let status_code = classify_stream_error_status(message);
                let payload =
                    encode_protocol_error(WireProtocol::Gemini, status_code, message, None, None);
                write_sse_data(&mut out, &payload)?;
            }
        }
        Ok(out)
    }

    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if self.started && !self.finished {
            let reason = if self.pending_tools.is_empty() {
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
        let tools = std::mem::take(&mut self.pending_tools);
        let mut parts = Vec::new();
        for (_, tool) in tools {
            let mut fc = Map::new();
            if !tool.id.is_empty() {
                fc.insert("id".to_string(), Value::String(tool.id));
            }
            fc.insert("name".to_string(), Value::String(tool.name));
            fc.insert(
                "args".to_string(),
                parse_tool_arguments_object(&tool.arguments),
            );
            parts.push(json!({ "functionCall": Value::Object(fc) }));
        }
        self.write_chunk(out, parts, Some(encode_stop_reason(stop_reason)), true)
    }

    fn write_chunk(
        &self,
        out: &mut Vec<u8>,
        parts: Vec<Value>,
        finish_reason: Option<&str>,
        include_usage: bool,
    ) -> Result<()> {
        let mut candidate = Map::new();
        candidate.insert("index".to_string(), json!(0));
        candidate.insert(
            "content".to_string(),
            json!({
                "role": "model",
                "parts": parts,
            }),
        );
        if let Some(fr) = finish_reason {
            candidate.insert("finishReason".to_string(), Value::String(fr.to_string()));
        }

        let mut payload = Map::new();
        payload.insert("responseId".to_string(), Value::String(self.id.clone()));
        payload.insert(
            "modelVersion".to_string(),
            Value::String(self.model.clone()),
        );
        payload.insert(
            "candidates".to_string(),
            Value::Array(vec![Value::Object(candidate)]),
        );
        if include_usage && !self.accumulated_usage.is_empty() {
            payload.insert(
                "usageMetadata".to_string(),
                encode_usage(&self.accumulated_usage),
            );
        }

        write_sse_data(out, &Value::Object(payload))
    }
}

fn get_either<'a>(obj: &'a Map<String, Value>, camel: &str, snake: &str) -> Option<&'a Value> {
    obj.get(camel).or_else(|| obj.get(snake))
}

fn decode_parts(raw_parts: &[Value], call_counter: &mut usize) -> Vec<ContentPart> {
    let mut parts = Vec::new();
    for raw in raw_parts {
        let Some(obj) = raw.as_object() else {
            continue;
        };

        if let Some(fc) = get_either(obj, "functionCall", "function_call").and_then(Value::as_object)
        {
            let idx = *call_counter;
            *call_counter += 1;
            let id = fc
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("call_gemini_{idx}"));
            let name = fc
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = match fc.get("args") {
                Some(v) => serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string()),
                None => "{}".to_string(),
            };
            parts.push(ContentPart::ToolCall {
                id,
                name,
                arguments,
            });
            continue;
        }

        if let Some(fr) =
            get_either(obj, "functionResponse", "function_response").and_then(Value::as_object)
        {
            let name = fr
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let tool_call_id = fr
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| name.clone())
                .unwrap_or_default();
            let (content, is_error) = decode_function_response_payload(fr.get("response"));
            parts.push(ContentPart::ToolResult {
                tool_call_id,
                name,
                content,
                is_error,
            });
            continue;
        }

        if let Some(inline) =
            get_either(obj, "inlineData", "inline_data").and_then(Value::as_object)
        {
            let media_type = get_either(inline, "mimeType", "mime_type")
                .and_then(Value::as_str)
                .unwrap_or("image/png")
                .to_string();
            if let Some(data) = inline.get("data").and_then(Value::as_str) {
                parts.push(ContentPart::ImageBase64 {
                    media_type,
                    data: data.to_string(),
                });
            }
            continue;
        }

        if let Some(file_data) = get_either(obj, "fileData", "file_data").and_then(Value::as_object)
        {
            let media_type = get_either(file_data, "mimeType", "mime_type")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            if let Some(url) = get_either(file_data, "fileUri", "file_uri").and_then(Value::as_str)
            {
                parts.push(ContentPart::ImageUrl {
                    url: url.to_string(),
                    media_type,
                });
            }
            continue;
        }

        if let Some(text) = obj.get("text").and_then(Value::as_str) {
            let is_thought = obj.get("thought").and_then(Value::as_bool).unwrap_or(false);
            let signature = get_either(obj, "thoughtSignature", "thought_signature")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if is_thought {
                parts.push(ContentPart::Thinking {
                    text: text.to_string(),
                    signature,
                });
            } else {
                parts.push(ContentPart::Text {
                    text: text.to_string(),
                });
            }
        }
    }
    parts
}

fn encode_parts(parts: &[ContentPart], call_id_to_name: &BTreeMap<String, String>) -> Vec<Value> {
    let mut out = Vec::new();
    for part in parts {
        match part {
            ContentPart::Text { text } => {
                out.push(json!({ "text": text }));
            }
            ContentPart::Thinking { text, signature } => {
                let mut map = Map::new();
                map.insert("text".to_string(), Value::String(text.clone()));
                map.insert("thought".to_string(), Value::Bool(true));
                if let Some(sig) = signature {
                    map.insert("thoughtSignature".to_string(), Value::String(sig.clone()));
                }
                out.push(Value::Object(map));
            }
            ContentPart::ImageBase64 { media_type, data } => {
                out.push(json!({
                    "inlineData": {
                        "mimeType": media_type,
                        "data": data,
                    }
                }));
            }
            ContentPart::ImageUrl { url, media_type } => {
                let mut fd = Map::new();
                fd.insert(
                    "mimeType".to_string(),
                    Value::String(
                        media_type
                            .clone()
                            .unwrap_or_else(|| "image/png".to_string()),
                    ),
                );
                fd.insert("fileUri".to_string(), Value::String(url.clone()));
                out.push(json!({ "fileData": Value::Object(fd) }));
            }
            ContentPart::ToolCall {
                id,
                name,
                arguments,
            } => {
                let mut fc = Map::new();
                if !id.is_empty() {
                    fc.insert("id".to_string(), Value::String(id.clone()));
                }
                fc.insert("name".to_string(), Value::String(name.clone()));
                fc.insert("args".to_string(), parse_tool_arguments_object(arguments));
                out.push(json!({ "functionCall": Value::Object(fc) }));
            }
            ContentPart::ToolResult {
                tool_call_id,
                name,
                content,
                is_error,
            } => {
                let resolved_name = name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .or_else(|| call_id_to_name.get(tool_call_id).cloned())
                    .or_else(|| {
                        if tool_call_id.is_empty() {
                            None
                        } else {
                            Some(tool_call_id.clone())
                        }
                    })
                    .unwrap_or_else(|| "tool".to_string());

                let response_obj = encode_function_response_payload(content, *is_error);
                let mut fr = Map::new();
                if !tool_call_id.is_empty() {
                    fr.insert("id".to_string(), Value::String(tool_call_id.clone()));
                }
                fr.insert("name".to_string(), Value::String(resolved_name));
                fr.insert("response".to_string(), response_obj);
                out.push(json!({ "functionResponse": Value::Object(fr) }));
            }
        }
    }
    out
}

fn decode_function_response_payload(val: Option<&Value>) -> (String, bool) {
    match val {
        Some(Value::Object(map)) => {
            if map.len() == 1 {
                if let Some(Value::String(err)) = map.get("error") {
                    return (err.clone(), true);
                }
                if let Some(Value::String(res)) = map.get("result") {
                    return (res.clone(), false);
                }
            }
            let is_error = map.contains_key("error");
            let text = serde_json::to_string(map).unwrap_or_default();
            (text, is_error)
        }
        Some(Value::String(s)) => (s.clone(), false),
        Some(other) => (serde_json::to_string(other).unwrap_or_default(), false),
        None => (String::new(), false),
    }
}

fn encode_function_response_payload(content: &str, is_error: bool) -> Value {
    if is_error {
        return json!({ "error": content });
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(content) {
        return Value::Object(map);
    }
    json!({ "result": content })
}

fn decode_tool(raw: &Value) -> Option<CanonicalTool> {
    let obj = raw.as_object()?;
    let name = obj.get("name").and_then(Value::as_str)?.to_string();
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let parameters = obj
        .get("parameters")
        .cloned()
        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
    Some(CanonicalTool {
        name,
        description,
        parameters,
        cache_control: None,
    })
}

fn decode_tool_choice(val: &Value) -> Option<ToolChoice> {
    let obj = val.as_object()?;
    let mode = obj.get("mode").and_then(Value::as_str)?;
    match mode.to_ascii_uppercase().as_str() {
        "AUTO" => Some(ToolChoice::Auto),
        "NONE" => Some(ToolChoice::None),
        "ANY" => {
            let allowed = get_either(obj, "allowedFunctionNames", "allowed_function_names")
                .and_then(Value::as_array);
            if let Some(arr) = allowed {
                if arr.len() == 1 {
                    if let Some(name) = arr[0].as_str() {
                        return Some(ToolChoice::Specific {
                            name: name.to_string(),
                        });
                    }
                }
            }
            Some(ToolChoice::Required)
        }
        _ => None,
    }
}

fn encode_tool_choice(choice: &ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto => json!({ "mode": "AUTO" }),
        ToolChoice::None => json!({ "mode": "NONE" }),
        ToolChoice::Required => json!({ "mode": "ANY" }),
        ToolChoice::Specific { name } => json!({
            "mode": "ANY",
            "allowedFunctionNames": [name],
        }),
    }
}

fn decode_thinking_config(val: &Value) -> Option<String> {
    let obj = val.as_object()?;
    if let Some(level) = get_either(obj, "thinkingLevel", "thinking_level")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        return Some(level);
    }
    let budget = get_either(obj, "thinkingBudget", "thinking_budget").and_then(Value::as_u64)?;
    if budget == 0 {
        return Some("none".to_string());
    }
    Some(effort_from_thinking_budget(budget).to_string())
}

fn is_thinking_level_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("gemini-3") || lower.contains("gemini-4") || lower.contains("gemma-4")
}

fn encode_thinking_config(model: &str, effort: &str) -> Option<Value> {
    let normalized = effort.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    if matches!(normalized.as_str(), "none" | "off" | "disabled") {
        return Some(json!({
            "includeThoughts": false,
            "thinkingBudget": 0,
        }));
    }

    if is_thinking_level_model(model) {
        let level = match normalized.as_str() {
            "minimal" => "MINIMAL",
            "low" => "LOW",
            "medium" => "MEDIUM",
            "high" | "xhigh" | "max" => "HIGH",
            _ => "MEDIUM",
        };
        return Some(json!({
            "includeThoughts": true,
            "thinkingLevel": level,
        }));
    }

    let budget = thinking_budget_from_effort(&normalized)?;
    Some(json!({
        "includeThoughts": true,
        "thinkingBudget": budget,
    }))
}

fn classify_stream_error_status(message: &str) -> u16 {
    let lower = message.to_ascii_lowercase();
    if lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("rate limited")
        || lower.contains("too many requests")
        || lower.contains("resource_exhausted")
        || lower.contains("quota")
        || lower.contains("429")
    {
        429
    } else if lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("deadline")
        || lower.contains("unavailable")
        || lower.contains("overloaded")
        || lower.contains("503")
    {
        503
    } else {
        500
    }
}

fn decode_stop_reason(raw: Option<&str>, has_tool_calls: bool) -> StopReason {
    match raw {
        Some("STOP") => {
            if has_tool_calls {
                StopReason::ToolUse
            } else {
                StopReason::EndTurn
            }
        }
        Some("MAX_TOKENS") => StopReason::MaxTokens,
        Some("SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII") => {
            StopReason::ContentFilter
        }
        Some(other) => StopReason::Other(other.to_string()),
        None if has_tool_calls => StopReason::ToolUse,
        None => StopReason::EndTurn,
    }
}

fn encode_stop_reason(reason: &StopReason) -> &str {
    match reason {
        StopReason::EndTurn | StopReason::ToolUse | StopReason::StopSequence => "STOP",
        StopReason::MaxTokens => "MAX_TOKENS",
        StopReason::ContentFilter => "SAFETY",
        StopReason::Other(s) => s.as_str(),
    }
}

fn decode_usage(val: &Value) -> CanonicalUsage {
    let Some(obj) = val.as_object() else {
        return CanonicalUsage::default();
    };
    let raw_prompt = get_either(obj, "promptTokenCount", "prompt_token_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let candidates_tokens = get_either(obj, "candidatesTokenCount", "candidates_token_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read_tokens = get_either(obj, "cachedContentTokenCount", "cached_content_token_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = get_either(obj, "thoughtsTokenCount", "thoughts_token_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    CanonicalUsage {
        input_tokens: raw_prompt.saturating_sub(cache_read_tokens),
        output_tokens: candidates_tokens.saturating_add(reasoning_tokens),
        cache_read_tokens,
        cache_write_tokens: 0,
        reasoning_tokens,
    }
}

fn encode_usage(usage: &CanonicalUsage) -> Value {
    let prompt_tokens = usage
        .input_tokens
        .saturating_add(usage.cache_read_tokens)
        .saturating_add(usage.cache_write_tokens);
    let candidates_tokens = usage.output_tokens.saturating_sub(usage.reasoning_tokens);
    let mut map = Map::new();
    map.insert("promptTokenCount".to_string(), json!(prompt_tokens));
    map.insert(
        "candidatesTokenCount".to_string(),
        json!(candidates_tokens),
    );
    if usage.cache_read_tokens > 0 {
        map.insert(
            "cachedContentTokenCount".to_string(),
            json!(usage.cache_read_tokens),
        );
    }
    if usage.reasoning_tokens > 0 {
        map.insert(
            "thoughtsTokenCount".to_string(),
            json!(usage.reasoning_tokens),
        );
    }
    map.insert("totalTokenCount".to_string(), json!(usage.total_tokens()));
    Value::Object(map)
}
