use std::collections::BTreeMap;

use pica_core::presets::find_preset;
use pica_types::WireProtocol;
use pica_proto::{
    decode_request, decode_response, encode_models_antigravity, encode_models_openai,
    encode_protocol_error, encode_request, encode_response, ends_with_version_segment,
    extract_upstream_error_details, models_probe_url, upstream_path, validate_gemini_model_id,
    CanonicalMessage, CanonicalRequest, CanonicalResponse, CanonicalTool, CanonicalUsage,
    CatalogModel, ContentPart, ProtoError, Role, SseFrame, SseParser, StopReason, StreamDecoder,
    StreamEncoder, StreamEvent, ToolChoice,
};
use serde_json::{json, Value};

const ALL_PROTOCOLS: [WireProtocol; 4] = [
    WireProtocol::OpenAiChat,
    WireProtocol::OpenAiResponses,
    WireProtocol::Anthropic,
    WireProtocol::Gemini,
];

fn sample_text_and_tool_request() -> CanonicalRequest {
    CanonicalRequest {
        model: "test-model-v1".to_string(),
        system: Some("You are a concise coding assistant.".to_string()),
        system_cache_control: None,
        messages: vec![
            CanonicalMessage::user_text("What is the weather in Tokyo and NYC?"),
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![
                    ContentPart::Thinking {
                        text: "I should look up both cities.".to_string(),
                        signature: Some("sig_abc".to_string()),
                    },
                    ContentPart::Text {
                        text: "Checking both cities now.".to_string(),
                    },
                    ContentPart::ToolCall {
                        id: "call_1".to_string(),
                        name: "get_weather".to_string(),
                        arguments: r#"{"city":"Tokyo"}"#.to_string(),
                    },
                    ContentPart::ToolCall {
                        id: "call_2".to_string(),
                        name: "get_weather".to_string(),
                        arguments: r#"{"city":"NYC"}"#.to_string(),
                    },
                ],
                cache_control: None,
            },
            CanonicalMessage::tool_result("call_1", Some("get_weather".to_string()), "22C sunny", false),
            CanonicalMessage::tool_result("call_2", Some("get_weather".to_string()), "15C rainy", false),
            CanonicalMessage::user_text("Summarize in one line."),
        ],
        tools: vec![CanonicalTool {
            name: "get_weather".to_string(),
            description: Some("Look up current weather for a city".to_string()),
            parameters: json!({
                "type": "object",
                "properties": {
                    "city": { "type": "string" }
                },
                "required": ["city"]
            }),
            cache_control: None,
        }],
        tool_choice: Some(ToolChoice::Specific {
            name: "get_weather".to_string(),
        }),
        stream: false,
        temperature: Some(0.5),
        top_p: Some(0.9),
        max_tokens: Some(2048),
        stop: vec!["STOP_HERE".to_string()],
        reasoning_effort: Some("medium".to_string()),
        prompt_cache_key: None,
        metadata: BTreeMap::new(),
    }
}

fn sample_rich_response() -> CanonicalResponse {
    CanonicalResponse {
        id: "resp_test_001".to_string(),
        model: "test-model-v1".to_string(),
        parts: vec![
            ContentPart::Thinking {
                text: "Tokyo is 22C and NYC is 15C.".to_string(),
                signature: Some("sig_resp_1".to_string()),
            },
            ContentPart::Text {
                text: "Tokyo is 22C sunny and NYC is 15C rainy.".to_string(),
            },
            ContentPart::ToolCall {
                id: "call_followup".to_string(),
                name: "record_summary".to_string(),
                arguments: r#"{"cities":["Tokyo","NYC"]}"#.to_string(),
            },
        ],
        stop_reason: StopReason::ToolUse,
        usage: CanonicalUsage {
            input_tokens: 150,
            output_tokens: 60,
            cache_read_tokens: 40,
            cache_write_tokens: 10,
            reasoning_tokens: 25,
        },
    }
}

fn collect_text(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn collect_thinking(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Thinking { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn collect_tool_calls(parts: &[ContentPart]) -> Vec<(&str, &str, Value)> {
    parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::ToolCall {
                id,
                name,
                arguments,
            } => {
                let parsed: Value = serde_json::from_str(arguments).expect("valid tool args JSON");
                Some((id.as_str(), name.as_str(), parsed))
            }
            _ => None,
        })
        .collect()
}

fn collect_all_tool_results(messages: &[CanonicalMessage]) -> Vec<(&str, &str)> {
    messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            ContentPart::ToolResult {
                tool_call_id,
                content,
                ..
            } => Some((tool_call_id.as_str(), content.as_str())),
            _ => None,
        })
        .collect()
}

/// Exhaustively verifies all 4x4 (16) request translation pairs:
/// Canonical -> encode(src) -> decode(src) -> encode(dst) -> decode(dst).
#[test]
fn all_16_request_translation_pairs() {
    let base = sample_text_and_tool_request();

    for src in ALL_PROTOCOLS {
        let src_bytes = encode_request(src, &base).expect("encode src request");
        let mid = decode_request(src, &src_bytes, Some(&base.model)).expect("decode src request");

        for dst in ALL_PROTOCOLS {
            let dst_bytes = encode_request(dst, &mid).expect("encode dst request");
            let final_req =
                decode_request(dst, &dst_bytes, Some(&base.model)).expect("decode dst request");

            assert_eq!(
                final_req.model, base.model,
                "model mismatch for {src} -> {dst}"
            );
            assert_eq!(
                final_req.system.as_deref(),
                Some("You are a concise coding assistant."),
                "system prompt mismatch for {src} -> {dst}"
            );
            assert_eq!(
                final_req.tools.len(),
                1,
                "tool count mismatch for {src} -> {dst}"
            );
            assert_eq!(final_req.tools[0].name, "get_weather");
            assert_eq!(
                final_req.tool_choice,
                Some(ToolChoice::Specific {
                    name: "get_weather".to_string()
                }),
                "tool_choice mismatch for {src} -> {dst}"
            );
            if src == WireProtocol::Anthropic || dst == WireProtocol::Anthropic {
                // Anthropic rejects temperature != 1.0 and top_p < 0.95 when thinking is enabled.
                assert_eq!(final_req.temperature, None, "temp for {src} -> {dst}");
                assert_eq!(final_req.top_p, None, "top_p for {src} -> {dst}");
            } else {
                assert_eq!(final_req.temperature, Some(0.5));
                assert_eq!(final_req.top_p, Some(0.9));
            }
            assert_eq!(
                final_req.reasoning_effort.as_deref(),
                Some("medium"),
                "reasoning_effort mismatch for {src} -> {dst}"
            );

            // Verify user prompt, assistant thinking + text + 2 tool calls, and 2 tool results survived.
            let all_assistant_parts: Vec<ContentPart> = final_req
                .messages
                .iter()
                .filter(|m| m.role == Role::Assistant)
                .flat_map(|m| m.parts.clone())
                .collect();
            let expected_thinking = if src == WireProtocol::OpenAiChat
                && dst == WireProtocol::Anthropic
            {
                // OpenAI Chat does not carry thinking signatures, and Anthropic rejects unsigned thinking blocks.
                ""
            } else {
                "I should look up both cities."
            };
            assert_eq!(
                collect_thinking(&all_assistant_parts),
                expected_thinking,
                "thinking mismatch for {src} -> {dst}"
            );
            assert_eq!(
                collect_text(&all_assistant_parts),
                "Checking both cities now.",
                "assistant text mismatch for {src} -> {dst}"
            );
            let tcs = collect_tool_calls(&all_assistant_parts);
            assert_eq!(tcs.len(), 2, "tool call count mismatch for {src} -> {dst}");
            assert_eq!(tcs[0], ("call_1", "get_weather", json!({"city": "Tokyo"})));
            assert_eq!(tcs[1], ("call_2", "get_weather", json!({"city": "NYC"})));

            let trs = collect_all_tool_results(&final_req.messages);
            assert_eq!(
                trs,
                vec![("call_1", "22C sunny"), ("call_2", "15C rainy")],
                "tool results mismatch for {src} -> {dst}"
            );

            // Verify Gemini request specifically resolved `functionResponse.name` even when coming from Anthropic/Responses.
            if dst == WireProtocol::Gemini {
                let raw_json: Value = serde_json::from_slice(&dst_bytes).expect("gemini json");
                let contents = raw_json["contents"].as_array().expect("contents");
                let fn_responses: Vec<&Value> = contents
                    .iter()
                    .flat_map(|c| c["parts"].as_array().into_iter().flatten())
                    .filter_map(|p| p.get("functionResponse"))
                    .collect();
                assert_eq!(fn_responses.len(), 2);
                assert_eq!(fn_responses[0]["name"], "get_weather");
                assert_eq!(fn_responses[1]["name"], "get_weather");
            }
        }
    }
}

/// Exhaustively verifies all 4x4 (16) non-streaming response translation pairs.
#[test]
fn all_16_non_streaming_response_translation_pairs() {
    let base = sample_rich_response();

    for src in ALL_PROTOCOLS {
        let src_bytes = encode_response(src, &base).expect("encode src response");
        let mid = decode_response(src, &src_bytes, &base.model).expect("decode src response");

        for dst in ALL_PROTOCOLS {
            let dst_bytes = encode_response(dst, &mid).expect("encode dst response");
            let final_resp =
                decode_response(dst, &dst_bytes, &base.model).expect("decode dst response");

            assert_eq!(
                final_resp.model, base.model,
                "model mismatch for {src} -> {dst}"
            );
            assert_eq!(
                collect_thinking(&final_resp.parts),
                "Tokyo is 22C and NYC is 15C.",
                "thinking mismatch for {src} -> {dst}"
            );
            assert_eq!(
                collect_text(&final_resp.parts),
                "Tokyo is 22C sunny and NYC is 15C rainy.",
                "text mismatch for {src} -> {dst}"
            );
            assert_eq!(
                collect_tool_calls(&final_resp.parts),
                vec![(
                    "call_followup",
                    "record_summary",
                    json!({"cities": ["Tokyo", "NYC"]})
                )],
                "tool call mismatch for {src} -> {dst}"
            );
            assert_eq!(
                final_resp.stop_reason,
                StopReason::ToolUse,
                "stop_reason mismatch for {src} -> {dst}"
            );
            let expected_uncached = if matches!(
                src,
                WireProtocol::OpenAiResponses | WireProtocol::Gemini
            ) || matches!(
                dst,
                WireProtocol::OpenAiResponses | WireProtocol::Gemini
            ) {
                // OpenAI Responses and Gemini have no separate cache_write field, so
                // cache_write_tokens (10) is folded into uncached input_tokens (150 + 10).
                160
            } else {
                150
            };
            assert_eq!(
                final_resp.usage.input_tokens, expected_uncached,
                "input_tokens mismatch for {src} -> {dst}"
            );
            assert_eq!(
                final_resp.usage.output_tokens, 60,
                "output_tokens mismatch for {src} -> {dst}"
            );
            assert_eq!(
                final_resp.usage.cache_read_tokens, 40,
                "cache_read_tokens mismatch for {src} -> {dst}"
            );
            assert_eq!(
                final_resp.usage.total_tokens(),
                260,
                "total_tokens mismatch for {src} -> {dst}"
            );
        }
    }
}

#[test]
fn multimodal_base64_image_roundtrips_across_all_protocols() {
    let req = CanonicalRequest {
        model: "vision-model".to_string(),
        messages: vec![CanonicalMessage {
            role: Role::User,
            parts: vec![
                ContentPart::Text {
                    text: "Describe this image.".to_string(),
                },
                ContentPart::ImageBase64 {
                    media_type: "image/png".to_string(),
                    data: "iVBORw0KGgo=".to_string(),
                },
            ],
            cache_control: None,
        }],
        ..Default::default()
    };

    for proto in ALL_PROTOCOLS {
        let encoded = encode_request(proto, &req).expect("encode image request");
        let decoded = decode_request(proto, &encoded, Some("vision-model")).expect("decode");
        assert_eq!(decoded.messages.len(), 1);
        assert_eq!(
            decoded.messages[0].parts,
            vec![
                ContentPart::Text {
                    text: "Describe this image.".to_string(),
                },
                ContentPart::ImageBase64 {
                    media_type: "image/png".to_string(),
                    data: "iVBORw0KGgo=".to_string(),
                },
            ],
            "image roundtrip failed for {proto}"
        );
    }
}

#[test]
fn sse_parser_handles_crlf_mid_utf8_multiline_comments_and_done() {
    let raw = concat!(
        "\u{feff}: keepalive comment\r\n",
        "\r\n",
        "event: message\r\n",
        "data: line1 你好🚀\r\n",
        "data:  leading space\r\n",
        "\r\n",
        "data: [DONE]\n\n",
        "data: trailing-without-blank-line"
    );

    // Feed 1 byte at a time so every CRLF and multibyte UTF-8 sequence is split mid-token.
    let mut parser = SseParser::new();
    let mut frames = Vec::new();
    for byte in raw.as_bytes() {
        frames.extend(parser.push(std::slice::from_ref(byte)).expect("push byte"));
    }
    frames.extend(parser.finish().expect("finish"));

    assert_eq!(
        frames,
        vec![
            SseFrame {
                event: Some("message".to_string()),
                data: "line1 你好🚀\n leading space".to_string(),
            },
            SseFrame {
                event: None,
                data: "[DONE]".to_string(),
            },
            SseFrame {
                event: None,
                data: "trailing-without-blank-line".to_string(),
            },
        ]
    );
    assert!(frames[1].is_done());
}

fn translate_sse_chunked(
    src_proto: WireProtocol,
    dst_proto: WireProtocol,
    model: &str,
    src_sse: &[u8],
    chunk_size: usize,
) -> Vec<u8> {
    let mut decoder = StreamDecoder::new(src_proto, model);
    let mut encoder = StreamEncoder::new(dst_proto, "stream_id_1", model);
    let mut out = Vec::new();

    for chunk in src_sse.chunks(chunk_size) {
        let events = decoder.feed_bytes(chunk).expect("decode chunk");
        out.extend_from_slice(&encoder.encode_events(&events).expect("encode events"));
    }
    let tail_events = decoder.finish().expect("finish decode");
    out.extend_from_slice(&encoder.encode_events(&tail_events).expect("encode tail"));
    out.extend_from_slice(&encoder.finish().expect("finish encode"));
    out
}

struct StreamSummary {
    thinking: String,
    text: String,
    tools: Vec<(String, String, Value)>,
    stop_reason: StopReason,
    usage: CanonicalUsage,
}

fn collect_stream_summary(
    proto: WireProtocol,
    model: &str,
    sse_bytes: &[u8],
) -> StreamSummary {
    let mut decoder = StreamDecoder::new(proto, model);
    let mut events = Vec::new();
    // Feed in awkward 5-byte slices to test mid-line splitting on every protocol.
    for chunk in sse_bytes.chunks(5) {
        events.extend(decoder.feed_bytes(chunk).expect("feed"));
    }
    events.extend(decoder.finish().expect("finish"));

    let mut thinking = String::new();
    let mut text = String::new();
    let mut tools: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut stop_reason = StopReason::EndTurn;
    let mut usage = CanonicalUsage::default();

    for ev in events {
        match ev {
            StreamEvent::MessageStart { usage: Some(u), .. } => usage.merge(&u),
            StreamEvent::ThinkingDelta { text: t, .. } => thinking.push_str(&t),
            StreamEvent::TextDelta { text: t } => text.push_str(&t),
            StreamEvent::ToolCallStart { index, id, name } => {
                tools.insert(index, (id, name, String::new()));
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if let Some(entry) = tools.get_mut(&index) {
                    entry.2.push_str(&arguments_delta);
                }
            }
            StreamEvent::UsageDelta { usage: u } => usage.merge(&u),
            StreamEvent::MessageStop {
                stop_reason: sr,
                usage: u,
            } => {
                stop_reason = sr;
                if let Some(u) = u {
                    usage.merge(&u);
                }
            }
            StreamEvent::MessageStart { usage: None, .. } => {}
            StreamEvent::Error { message } => panic!("unexpected stream error: {message}"),
        }
    }

    let parsed_tools = tools
        .into_values()
        .map(|(id, name, args)| {
            let v: Value = serde_json::from_str(&args)
                .unwrap_or_else(|e| panic!("invalid tool args JSON `{args}`: {e}"));
            (id, name, v)
        })
        .collect();

    StreamSummary {
        thinking,
        text,
        tools: parsed_tools,
        stop_reason,
        usage,
    }
}

#[test]
fn streaming_anthropic_sse_to_openai_chat_sse_mid_line_chunks() {
    let anthropic_sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-20250514\",\"usage\":{\"input_tokens\":120,\"output_tokens\":1,\"cache_read_input_tokens\":45,\"cache_creation_input_tokens\":10}}}\n\n",
        "event: ping\n",
        "data: {\"type\":\"ping\"}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Step 1. \"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_xyz\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello, \"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"world!\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":22}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );

    let openai_sse = translate_sse_chunked(
        WireProtocol::Anthropic,
        WireProtocol::OpenAiChat,
        "claude-sonnet-4-20250514",
        anthropic_sse.as_bytes(),
        7,
    );

    let wire_str = std::str::from_utf8(&openai_sse).expect("utf8");
    assert!(wire_str.ends_with("data: [DONE]\n\n"));

    let summary = collect_stream_summary(
        WireProtocol::OpenAiChat,
        "claude-sonnet-4-20250514",
        &openai_sse,
    );
    assert_eq!(summary.thinking, "Step 1. ");
    assert_eq!(summary.text, "Hello, world!");
    assert!(summary.tools.is_empty());
    assert_eq!(summary.stop_reason, StopReason::EndTurn);
    assert_eq!(summary.usage.input_tokens, 120);
    assert_eq!(summary.usage.output_tokens, 22);
    assert_eq!(summary.usage.cache_read_tokens, 45);
    assert_eq!(summary.usage.cache_write_tokens, 10);
}

#[test]
fn streaming_gemini_sse_to_anthropic_sse() {
    let gemini_sse = concat!(
        "data: {\"responseId\":\"gem_1\",\"modelVersion\":\"gemini-2.5-pro\",\"candidates\":[{\"index\":0,\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Thinking deeply\",\"thought\":true,\"thoughtSignature\":\"gsig\"}]}}]}\n\n",
        "data: {\"responseId\":\"gem_1\",\"modelVersion\":\"gemini-2.5-pro\",\"candidates\":[{\"index\":0,\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Calling tool.\"}]}}]}\n\n",
        "data: {\"responseId\":\"gem_1\",\"modelVersion\":\"gemini-2.5-pro\",\"candidates\":[{\"index\":0,\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"id\":\"fc_99\",\"name\":\"read_file\",\"args\":{\"path\":\"Cargo.toml\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":80,\"candidatesTokenCount\":30,\"cachedContentTokenCount\":12,\"thoughtsTokenCount\":18}}\n\n"
    );

    let anthropic_sse = translate_sse_chunked(
        WireProtocol::Gemini,
        WireProtocol::Anthropic,
        "gemini-2.5-pro",
        gemini_sse.as_bytes(),
        11,
    );

    // Verify Anthropic content block indices increment cleanly: 0 (thinking), 1 (text), 2 (tool_use).
    let mut parser = SseParser::new();
    let frames = parser.push(&anthropic_sse).expect("parse anthropic sse");
    let block_starts: Vec<(u64, String)> = frames
        .iter()
        .filter(|f| f.event.as_deref() == Some("content_block_start"))
        .map(|f| {
            let v: Value = serde_json::from_str(&f.data).expect("json");
            (
                v["index"].as_u64().expect("index"),
                v["content_block"]["type"].as_str().expect("type").to_string(),
            )
        })
        .collect();
    assert_eq!(
        block_starts,
        vec![
            (0, "thinking".to_string()),
            (1, "text".to_string()),
            (2, "tool_use".to_string()),
        ]
    );
    assert!(frames.iter().any(|f| f.event.as_deref() == Some("message_stop")));

    let summary =
        collect_stream_summary(WireProtocol::Anthropic, "gemini-2.5-pro", &anthropic_sse);
    assert_eq!(summary.thinking, "Thinking deeply");
    assert_eq!(summary.text, "Calling tool.");
    assert_eq!(
        summary.tools,
        vec![("fc_99".to_string(), "read_file".to_string(), json!({"path": "Cargo.toml"}))]
    );
    assert_eq!(summary.stop_reason, StopReason::ToolUse);
    assert_eq!(summary.usage.input_tokens, 68);
    assert_eq!(summary.usage.output_tokens, 48);
    assert_eq!(summary.usage.cache_read_tokens, 12);
    assert_eq!(summary.usage.total_tokens(), 128);
}

#[test]
fn streaming_openai_responses_sse_to_openai_chat_sse() {
    let responses_sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_42\",\"object\":\"response\",\"status\":\"in_progress\",\"model\":\"gpt-4.1\",\"output\":[]}}\n\n",
        "event: response.reasoning_summary_text.delta\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"sequence_number\":1,\"output_index\":0,\"summary_index\":0,\"delta\":\"Planning...\"}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"sequence_number\":2,\"output_index\":1,\"content_index\":0,\"delta\":\"Answer: \"}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"sequence_number\":3,\"output_index\":1,\"content_index\":0,\"delta\":\"42\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"sequence_number\":4,\"response\":{\"id\":\"resp_42\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"gpt-4.1\",\"output\":[],\"usage\":{\"input_tokens\":64,\"input_tokens_details\":{\"cached_tokens\":16},\"output_tokens\":12,\"output_tokens_details\":{\"reasoning_tokens\":8},\"total_tokens\":76}}}\n\n"
    );

    let chat_sse = translate_sse_chunked(
        WireProtocol::OpenAiResponses,
        WireProtocol::OpenAiChat,
        "gpt-4.1",
        responses_sse.as_bytes(),
        9,
    );

    let summary = collect_stream_summary(WireProtocol::OpenAiChat, "gpt-4.1", &chat_sse);
    assert_eq!(summary.thinking, "Planning...");
    assert_eq!(summary.text, "Answer: 42");
    assert!(summary.tools.is_empty());
    assert_eq!(summary.stop_reason, StopReason::EndTurn);
    assert_eq!(summary.usage.input_tokens, 48);
    assert_eq!(summary.usage.output_tokens, 12);
    assert_eq!(summary.usage.cache_read_tokens, 16);
    assert_eq!(summary.usage.reasoning_tokens, 8);
    assert_eq!(summary.usage.total_tokens(), 76);
}

#[test]
fn streaming_openai_chat_tool_call_chunks_to_anthropic_and_responses() {
    let chat_sse = concat!(
        "data: {\"id\":\"chatcmpl-tc\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"type\":\"function\",\"function\":{\"name\":\"search\",\"arguments\":\"{\\\"q\\\"\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-tc\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\":\\\"rust\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-tc\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_b\",\"type\":\"function\",\"function\":{\"name\":\"fetch\",\"arguments\":\"{\\\"id\\\":7}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-tc\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"id\":\"chatcmpl-tc\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":25,\"total_tokens\":75}}\n\n",
        "data: [DONE]\n\n"
    );

    // 1. OpenAI Chat -> Anthropic tool_use blocks
    let anthropic_sse = translate_sse_chunked(
        WireProtocol::OpenAiChat,
        WireProtocol::Anthropic,
        "gpt-4o",
        chat_sse.as_bytes(),
        13,
    );
    let summary = collect_stream_summary(WireProtocol::Anthropic, "gpt-4o", &anthropic_sse);
    assert_eq!(
        summary.tools,
        vec![
            ("call_a".to_string(), "search".to_string(), json!({"q": "rust"})),
            ("call_b".to_string(), "fetch".to_string(), json!({"id": 7})),
        ]
    );
    assert_eq!(summary.stop_reason, StopReason::ToolUse);
    assert_eq!(summary.usage.input_tokens, 50);
    assert_eq!(summary.usage.output_tokens, 25);

    // 2. OpenAI Chat -> OpenAI Responses (verify monotonic sequence numbers!)
    let responses_sse = translate_sse_chunked(
        WireProtocol::OpenAiChat,
        WireProtocol::OpenAiResponses,
        "gpt-4o",
        chat_sse.as_bytes(),
        13,
    );
    let mut parser = SseParser::new();
    let frames = parser.push(&responses_sse).expect("parse responses sse");
    let seqs: Vec<u64> = frames
        .iter()
        .map(|f| {
            let v: Value = serde_json::from_str(&f.data).expect("json");
            v["sequence_number"].as_u64().expect("sequence_number")
        })
        .collect();
    let expected_seqs: Vec<u64> = (0..seqs.len() as u64).collect();
    assert_eq!(seqs, expected_seqs, "sequence_number must be strictly 0..N");

    let resp_summary =
        collect_stream_summary(WireProtocol::OpenAiResponses, "gpt-4o", &responses_sse);
    assert_eq!(resp_summary.tools, summary.tools);
    assert_eq!(resp_summary.stop_reason, StopReason::ToolUse);
    assert_eq!(resp_summary.usage.input_tokens, 50);
    assert_eq!(resp_summary.usage.output_tokens, 25);
}

/// Matrix test verifying ALL 4x4 (16) streaming protocol pairs preserve thinking, text,
/// tool calls, stop reason, and token usage under arbitrary mid-line chunking.
#[test]
fn all_16_streaming_translation_pairs() {
    let canonical_events = vec![
        StreamEvent::MessageStart {
            id: "stream_matrix_1".to_string(),
            model: "matrix-model".to_string(),
            usage: Some(CanonicalUsage {
                input_tokens: 90,
                output_tokens: 0,
                cache_read_tokens: 30,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
            }),
        },
        StreamEvent::ThinkingDelta {
            text: "First thought. ".to_string(),
            signature: None,
        },
        StreamEvent::TextDelta {
            text: "Hello ".to_string(),
        },
        StreamEvent::TextDelta {
            text: "matrix!".to_string(),
        },
        StreamEvent::ToolCallStart {
            index: 0,
            id: "call_m1".to_string(),
            name: "ping".to_string(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 0,
            arguments_delta: r#"{"host":"#.to_string(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 0,
            arguments_delta: r#""localhost"}"#.to_string(),
        },
        StreamEvent::MessageStop {
            stop_reason: StopReason::ToolUse,
            usage: Some(CanonicalUsage {
                input_tokens: 90,
                output_tokens: 35,
                cache_read_tokens: 30,
                cache_write_tokens: 0,
                reasoning_tokens: 10,
            }),
        },
    ];

    for src in ALL_PROTOCOLS {
        let mut src_enc = StreamEncoder::new(src, "stream_matrix_1", "matrix-model");
        let mut src_wire = src_enc.encode_events(&canonical_events).expect("encode src");
        src_wire.extend_from_slice(&src_enc.finish().expect("finish src"));

        for dst in ALL_PROTOCOLS {
            let dst_wire = translate_sse_chunked(src, dst, "matrix-model", &src_wire, 17);
            let summary = collect_stream_summary(dst, "matrix-model", &dst_wire);

            assert_eq!(summary.thinking, "First thought. ", "thinking {src} -> {dst}");
            assert_eq!(summary.text, "Hello matrix!", "text {src} -> {dst}");
            assert_eq!(
                summary.tools,
                vec![(
                    "call_m1".to_string(),
                    "ping".to_string(),
                    json!({"host": "localhost"})
                )],
                "tools {src} -> {dst}"
            );
            assert_eq!(
                summary.stop_reason,
                StopReason::ToolUse,
                "stop_reason {src} -> {dst}"
            );
            assert_eq!(summary.usage.input_tokens, 90, "input_tokens {src} -> {dst}");
            assert_eq!(summary.usage.output_tokens, 35, "output_tokens {src} -> {dst}");
            assert_eq!(summary.usage.cache_read_tokens, 30, "cache_read {src} -> {dst}");
        }
    }
}

#[test]
fn walk_text_mut_redacts_user_text_without_corrupting_structural_fields() {
    let mut req = sample_text_and_tool_request();
    req.system = Some("Secret token sk-secret-1 in system".to_string());
    req.messages[0] = CanonicalMessage::user_text("User has sk-secret-1");
    req.messages[1].parts[0] = ContentPart::Thinking {
        text: "Thinking about sk-secret-1".to_string(),
        signature: Some("sk-secret-1-signature-must-stay".to_string()),
    };
    req.messages[1].parts[2] = ContentPart::ToolCall {
        id: "sk-secret-1-id-must-stay".to_string(),
        name: "sk-secret-1-name-must-stay".to_string(),
        arguments: r#"{"sk-secret-1-key":"value with sk-secret-1 and \"quotes\""}"#.to_string(),
    };
    req.messages[2] = CanonicalMessage::tool_result(
        "sk-secret-1-id-must-stay",
        Some("sk-secret-1-name-must-stay".to_string()),
        "Result contains sk-secret-1",
        false,
    );
    req.metadata
        .insert("trace_id".to_string(), json!("sk-secret-1-meta-must-stay"));

    req.walk_text_mut(|s| {
        *s = s.replace("sk-secret-1", "[REDACTED \"1\"]");
    });

    // User-visible text & tool results & JSON string values inside tool arguments are redacted.
    assert_eq!(
        req.system.as_deref(),
        Some("Secret token [REDACTED \"1\"] in system")
    );
    assert_eq!(
        req.messages[0].parts[0],
        ContentPart::Text {
            text: "User has [REDACTED \"1\"]".to_string()
        }
    );
    // Signature MUST remain untouched!
    assert_eq!(
        req.messages[1].parts[0],
        ContentPart::Thinking {
            text: "Thinking about [REDACTED \"1\"]".to_string(),
            signature: Some("sk-secret-1-signature-must-stay".to_string()),
        }
    );
    // ToolCall id, name, and JSON object keys MUST remain untouched, and JSON remains valid!
    match &req.messages[1].parts[2] {
        ContentPart::ToolCall {
            id,
            name,
            arguments,
        } => {
            assert_eq!(id, "sk-secret-1-id-must-stay");
            assert_eq!(name, "sk-secret-1-name-must-stay");
            let parsed: Value =
                serde_json::from_str(arguments).expect("arguments must remain valid JSON");
            assert_eq!(
                parsed["sk-secret-1-key"],
                "value with [REDACTED \"1\"] and \"quotes\""
            );
        }
        other => panic!("expected ToolCall, got {other:?}"),
    }
    // ToolResult content redacted, tool_call_id & name untouched!
    assert_eq!(
        req.messages[2].parts[0],
        ContentPart::ToolResult {
            tool_call_id: "sk-secret-1-id-must-stay".to_string(),
            name: Some("sk-secret-1-name-must-stay".to_string()),
            content: "Result contains [REDACTED \"1\"]".to_string(),
            is_error: false,
        }
    );
    // Model, tools schema, and metadata untouched!
    assert_eq!(req.model, "test-model-v1");
    assert_eq!(req.metadata["trace_id"], "sk-secret-1-meta-must-stay");

    // Fallible walk_text_mut fails closed on first match (RedactMode::Block behavior).
    let blocked = req.try_walk_text_mut(|s| {
        if s.contains("REDACTED") {
            Err("blocked secret")
        } else {
            Ok(())
        }
    });
    assert_eq!(blocked, Err("blocked secret"));
}

#[test]
fn models_encoding_openai_and_antigravity() {
    let anthropic = find_preset("anthropic").expect("anthropic preset");
    let sonnet = &anthropic.models[0];
    let mut catalog_model = CatalogModel::from_model_info(sonnet, "anthropic");
    catalog_model.created = 1_700_000_000;

    let openai_json = encode_models_openai(std::slice::from_ref(&catalog_model));
    assert_eq!(openai_json["object"], "list");
    assert_eq!(openai_json["data"][0]["id"], sonnet.id);
    assert_eq!(openai_json["data"][0]["object"], "model");
    assert_eq!(openai_json["data"][0]["created"], 1_700_000_000);
    assert_eq!(openai_json["data"][0]["owned_by"], "anthropic");
    assert!(openai_json["data"][0].get("displayName").is_none());

    let ag_json = encode_models_antigravity(std::slice::from_ref(&catalog_model));
    assert_eq!(ag_json["object"], "list");
    assert_eq!(ag_json["data"][0]["id"], sonnet.id);
    assert_eq!(ag_json["data"][0]["displayName"], sonnet.display_name);
    assert_eq!(ag_json["data"][0]["maxTokens"], sonnet.context_window);
    assert_eq!(ag_json["data"][0]["contextWindow"], sonnet.context_window);
    assert_eq!(
        ag_json["data"][0]["maxOutputTokens"],
        sonnet.max_output_tokens
    );
    assert_eq!(ag_json["data"][0]["supportsImages"], sonnet.supports_vision);
    assert_eq!(
        ag_json["data"][0]["supportsReasoning"],
        sonnet.supports_reasoning
    );
    assert_eq!(
        ag_json["data"][0]["supportsThinking"],
        sonnet.supports_reasoning
    );
    assert_eq!(ag_json["data"][0]["supportsTools"], sonnet.supports_tools);
}

#[test]
fn upstream_path_url_joining_without_duplicate_prefixes() {
    // OpenAI Chat
    assert_eq!(
        upstream_path(WireProtocol::OpenAiChat, "https://api.openai.com/v1", "gpt-4o", false)
            .expect("path"),
        "https://api.openai.com/v1/chat/completions"
    );
    assert_eq!(
        upstream_path(WireProtocol::OpenAiChat, "https://api.openai.com/v1/", "gpt-4o", true)
            .expect("path"),
        "https://api.openai.com/v1/chat/completions"
    );
    assert_eq!(
        upstream_path(WireProtocol::OpenAiChat, "https://api.openai.com", "gpt-4o", false)
            .expect("path"),
        "https://api.openai.com/v1/chat/completions"
    );
    assert_eq!(
        upstream_path(
            WireProtocol::OpenAiChat,
            "https://open.bigmodel.cn/api/paas/v4",
            "glm-4.5",
            false
        )
        .expect("path"),
        "https://open.bigmodel.cn/api/paas/v4/chat/completions"
    );
    assert_eq!(
        upstream_path(
            WireProtocol::OpenAiChat,
            "https://api.openai.com/v1/chat/completions",
            "gpt-4o",
            false
        )
        .expect("path"),
        "https://api.openai.com/v1/chat/completions"
    );

    // OpenAI Responses
    assert_eq!(
        upstream_path(WireProtocol::OpenAiResponses, "https://api.openai.com/v1", "gpt-4.1", false)
            .expect("path"),
        "https://api.openai.com/v1/responses"
    );
    assert_eq!(
        upstream_path(WireProtocol::OpenAiResponses, "https://api.openai.com", "gpt-4.1", true)
            .expect("path"),
        "https://api.openai.com/v1/responses"
    );
    assert_eq!(
        upstream_path(
            WireProtocol::OpenAiResponses,
            "https://api.openai.com/v1/responses",
            "gpt-4.1",
            false
        )
        .expect("path"),
        "https://api.openai.com/v1/responses"
    );

    // Anthropic
    assert_eq!(
        upstream_path(WireProtocol::Anthropic, "https://api.anthropic.com", "claude-sonnet-4", false)
            .expect("path"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        upstream_path(WireProtocol::Anthropic, "https://api.anthropic.com/v1", "claude-sonnet-4", true)
            .expect("path"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        upstream_path(WireProtocol::Anthropic, "https://api.anthropic.com/v1/", "claude-sonnet-4", false)
            .expect("path"),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        upstream_path(
            WireProtocol::Anthropic,
            "https://api.anthropic.com/v1/messages",
            "claude-sonnet-4",
            false
        )
        .expect("path"),
        "https://api.anthropic.com/v1/messages"
    );

    // Gemini
    assert_eq!(
        upstream_path(
            WireProtocol::Gemini,
            "https://generativelanguage.googleapis.com/v1beta",
            "gemini-2.5-pro",
            false
        )
        .expect("path"),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent"
    );
    assert_eq!(
        upstream_path(
            WireProtocol::Gemini,
            "https://generativelanguage.googleapis.com/v1beta/",
            "models/gemini-2.5-pro",
            true
        )
        .expect("path"),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        upstream_path(
            WireProtocol::Gemini,
            "https://generativelanguage.googleapis.com",
            "gemini-2.5-flash",
            true
        )
        .expect("path"),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
    );
}

#[test]
fn error_handling_fails_closed_on_invalid_inputs() {
    for proto in ALL_PROTOCOLS {
        assert!(matches!(
            decode_request(proto, b"not json", Some("m")),
            Err(ProtoError::InvalidJson(_))
        ));
        assert!(matches!(
            decode_request(proto, b"{}", None),
            Err(ProtoError::MissingField("model"))
        ));
        assert!(matches!(
            decode_response(proto, b"not json", "m"),
            Err(ProtoError::InvalidJson(_))
        ));
    }

    // Upstream error payloads surface as ProtoError::Protocol.
    let err_openai = br#"{"error":{"message":"invalid api key"}}"#;
    assert!(matches!(
        decode_response(WireProtocol::OpenAiChat, err_openai, "gpt-4o"),
        Err(ProtoError::Protocol(msg)) if msg == "invalid api key"
    ));

    let err_anthropic = br#"{"type":"error","error":{"type":"authentication_error","message":"bad key"}}"#;
    assert!(matches!(
        decode_response(WireProtocol::Anthropic, err_anthropic, "claude"),
        Err(ProtoError::Protocol(msg)) if msg == "bad key"
    ));

    let err_gemini = br#"{"error":{"code":401,"message":"API key not valid"}}"#;
    assert!(matches!(
        decode_response(WireProtocol::Gemini, err_gemini, "gemini-2.5-pro"),
        Err(ProtoError::Protocol(msg)) if msg == "API key not valid"
    ));

    // Invalid UTF-8 in SSE parser fails closed.
    let mut parser = SseParser::new();
    assert!(matches!(
        parser.push(&[0xff, 0xfe, b'\n']),
        Err(ProtoError::InvalidUtf8(_))
    ));
}

#[test]
fn protocol_specific_variants_and_dialects() {
    // 1. OpenAI Chat: developer role, max_completion_tokens, single-string stop, DeepSeek cache hit field.
    let chat_req_bytes = br#"{
        "model": "o3-mini",
        "messages": [
            {"role": "developer", "content": "Follow strict rules."},
            {"role": "user", "content": "Hi"}
        ],
        "max_completion_tokens": 512,
        "stop": "DONE",
        "reasoning_effort": "high"
    }"#;
    let chat_req = decode_request(WireProtocol::OpenAiChat, chat_req_bytes, None).expect("decode");
    assert_eq!(chat_req.system.as_deref(), Some("Follow strict rules."));
    assert_eq!(chat_req.max_tokens, Some(512));
    assert_eq!(chat_req.stop, vec!["DONE"]);
    assert_eq!(chat_req.reasoning_effort.as_deref(), Some("high"));

    let deepseek_resp = br#"{
        "id": "ds-1",
        "model": "deepseek-reasoner",
        "choices": [{"index": 0, "message": {"role": "assistant", "reasoning_content": "Hmm", "content": "Ok"}, "finish_reason": "length"}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 20, "prompt_cache_hit_tokens": 60}
    }"#;
    let decoded_ds =
        decode_response(WireProtocol::OpenAiChat, deepseek_resp, "deepseek-reasoner").expect("ds");
    assert_eq!(decoded_ds.stop_reason, StopReason::MaxTokens);
    assert_eq!(decoded_ds.usage.input_tokens, 40);
    assert_eq!(decoded_ds.usage.cache_read_tokens, 60);
    assert_eq!(decoded_ds.usage.total_tokens(), 120);

    // 2. OpenAI Responses: shorthand string input + incomplete max_output_tokens.
    let resp_req_bytes = br#"{"model": "gpt-4.1", "instructions": "Be brief.", "input": "Ping"}"#;
    let resp_req =
        decode_request(WireProtocol::OpenAiResponses, resp_req_bytes, None).expect("decode");
    assert_eq!(resp_req.system.as_deref(), Some("Be brief."));
    assert_eq!(resp_req.messages, vec![CanonicalMessage::user_text("Ping")]);

    // 3. Anthropic: array system blocks, array tool_result content with is_error, and thinking max_tokens guard.
    let anth_req_bytes = br#"{
        "model": "claude-sonnet-4-20250514",
        "max_tokens": 1024,
        "system": [
            {"type": "text", "text": "Part A"},
            {"type": "text", "text": "Part B", "cache_control": {"type": "ephemeral"}}
        ],
        "messages": [
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu_1", "is_error": true, "content": [{"type": "text", "text": "boom"}]}]}
        ],
        "thinking": {"type": "enabled", "budget_tokens": 16384}
    }"#;
    let anth_req = decode_request(WireProtocol::Anthropic, anth_req_bytes, None).expect("decode");
    assert_eq!(anth_req.system.as_deref(), Some("Part A\n\nPart B"));
    assert_eq!(anth_req.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(
        anth_req.messages[0].parts[0],
        ContentPart::ToolResult {
            tool_call_id: "tu_1".to_string(),
            name: None,
            content: "boom".to_string(),
            is_error: true,
        }
    );
    // Re-encoding with high thinking effort must ensure max_tokens > budget_tokens (16384).
    let reencoded_anth: Value =
        serde_json::from_slice(&encode_request(WireProtocol::Anthropic, &anth_req).expect("enc"))
            .expect("json");
    assert!(reencoded_anth["max_tokens"].as_u64().expect("max_tokens") > 16384);

    // 4. Gemini: snake_case SDK payload decoding + models/ prefix stripping.
    let gemini_snake = br#"{
        "system_instruction": {"parts": [{"text": "Snake system"}]},
        "contents": [
            {"role": "user", "parts": [{"text": "Hello"}]}
        ],
        "generation_config": {
            "max_output_tokens": 256,
            "top_p": 0.8,
            "stop_sequences": ["END"],
            "thinking_config": {"thinking_budget": 2048}
        }
    }"#;
    let gem_req = decode_request(
        WireProtocol::Gemini,
        gemini_snake,
        Some("models/gemini-2.5-flash"),
    )
    .expect("gemini snake");
    assert_eq!(gem_req.model, "gemini-2.5-flash");
    assert_eq!(gem_req.system.as_deref(), Some("Snake system"));
    assert_eq!(gem_req.max_tokens, Some(256));
    assert_eq!(gem_req.top_p, Some(0.8));
    assert_eq!(gem_req.stop, vec!["END"]);
    assert_eq!(gem_req.reasoning_effort.as_deref(), Some("low"));
}

#[test]
fn tool_choice_and_stop_reason_variants_across_all_protocols() {
    let choices = [
        ToolChoice::Auto,
        ToolChoice::None,
        ToolChoice::Required,
        ToolChoice::Specific {
            name: "run_cmd".to_string(),
        },
    ];
    for choice in choices {
        let req = CanonicalRequest {
            model: "m".to_string(),
            messages: vec![CanonicalMessage::user_text("hi")],
            tools: vec![CanonicalTool {
                name: "run_cmd".to_string(),
                description: None,
                parameters: json!({"type": "object", "properties": {}}),
                cache_control: None,
            }],
            tool_choice: Some(choice.clone()),
            ..Default::default()
        };
        for proto in ALL_PROTOCOLS {
            let bytes = encode_request(proto, &req).expect("encode");
            let decoded = decode_request(proto, &bytes, Some("m")).expect("decode");
            assert_eq!(decoded.tool_choice, Some(choice.clone()), "proto={proto}");
        }
    }

    let reasons = [
        StopReason::EndTurn,
        StopReason::MaxTokens,
        StopReason::ContentFilter,
    ];
    for reason in reasons {
        let resp = CanonicalResponse {
            id: "r1".to_string(),
            model: "m".to_string(),
            parts: vec![ContentPart::Text {
                text: "done".to_string(),
            }],
            stop_reason: reason.clone(),
            usage: CanonicalUsage::default(),
        };
        for proto in ALL_PROTOCOLS {
            let bytes = encode_response(proto, &resp).expect("encode");
            let decoded = decode_response(proto, &bytes, "m").expect("decode");
            assert_eq!(decoded.stop_reason, reason, "proto={proto}");
        }
    }
}

#[test]
fn stream_error_events_and_response_walk_text_mut() {
    for proto in ALL_PROTOCOLS {
        let mut enc = StreamEncoder::new(proto, "err_1", "m");
        let bytes = enc
            .encode_event(&StreamEvent::Error {
                message: "rate limited".to_string(),
            })
            .expect("encode error");
        // finish() must NOT fabricate a fake completion when nothing started.
        assert!(enc.finish().expect("finish").is_empty());

        let mut dec = StreamDecoder::new(proto, "m");
        let events = dec.feed_bytes(&bytes).expect("decode error");
        assert_eq!(
            events,
            vec![StreamEvent::Error {
                message: "rate limited".to_string(),
            }],
            "error event roundtrip failed for {proto}"
        );
    }

    // CanonicalResponse::walk_text_mut restores redacted tokens safely inside text, thinking, and tool call JSON.
    let mut resp = sample_rich_response();
    resp.parts[0] = ContentPart::Thinking {
        text: "Secret [PICA_1]".to_string(),
        signature: Some("[PICA_1]_sig_keep".to_string()),
    };
    resp.parts[1] = ContentPart::Text {
        text: "Answer is [PICA_1]".to_string(),
    };
    resp.parts[2] = ContentPart::ToolCall {
        id: "[PICA_1]_id_keep".to_string(),
        name: "[PICA_1]_fn_keep".to_string(),
        arguments: r#"{"token":"[PICA_1]"}"#.to_string(),
    };
    resp.walk_text_mut(|s| {
        *s = s.replace("[PICA_1]", "real-\"secret\"");
    });

    assert_eq!(
        resp.parts[0],
        ContentPart::Thinking {
            text: "Secret real-\"secret\"".to_string(),
            signature: Some("[PICA_1]_sig_keep".to_string()),
        }
    );
    assert_eq!(
        resp.parts[1],
        ContentPart::Text {
            text: "Answer is real-\"secret\"".to_string(),
        }
    );
    match &resp.parts[2] {
        ContentPart::ToolCall {
            id,
            name,
            arguments,
        } => {
            assert_eq!(id, "[PICA_1]_id_keep");
            assert_eq!(name, "[PICA_1]_fn_keep");
            let parsed: Value = serde_json::from_str(arguments).expect("still valid json");
            assert_eq!(parsed["token"], "real-\"secret\"");
        }
        other => panic!("expected ToolCall, got {other:?}"),
    }
}

#[test]
fn malformed_tool_call_json_is_walked_and_fails_closed() {
    let mut req = CanonicalRequest {
        model: "m".to_string(),
        messages: vec![CanonicalMessage {
            role: Role::Assistant,
            parts: vec![ContentPart::ToolCall {
                id: "call_malformed".to_string(),
                name: "run_cmd".to_string(),
                arguments: r#"{"token":"sk-secret-raw-bypass"#.to_string(),
            }],
            cache_control: None,
        }],
        ..Default::default()
    };

    // Block mode: try_walk_text_mut MUST inspect malformed arguments and fail closed.
    let blocked = req.try_walk_text_mut(|s| {
        if s.contains("sk-secret-raw-bypass") {
            Err("secret detected")
        } else {
            Ok(())
        }
    });
    assert_eq!(blocked, Err("secret detected"));

    // Mask mode: walk_text_mut MUST redact the raw arguments string directly.
    req.walk_text_mut(|s| {
        *s = s.replace("sk-secret-raw-bypass", "[REDACTED]");
    });
    assert_eq!(
        req.messages[0].parts[0],
        ContentPart::ToolCall {
            id: "call_malformed".to_string(),
            name: "run_cmd".to_string(),
            arguments: r#"{"token":"[REDACTED]"#.to_string(),
        }
    );

    // Same guarantee on CanonicalResponse.
    let mut resp = CanonicalResponse {
        id: "r_mal".to_string(),
        model: "m".to_string(),
        parts: vec![ContentPart::ToolCall {
            id: "call_malformed_resp".to_string(),
            name: "run_cmd".to_string(),
            arguments: "not-json sk-secret-resp".to_string(),
        }],
        stop_reason: StopReason::ToolUse,
        usage: CanonicalUsage::default(),
    };
    assert_eq!(
        resp.try_walk_text_mut(|s| {
            if s.contains("sk-secret-resp") {
                Err("blocked")
            } else {
                Ok(())
            }
        }),
        Err("blocked")
    );
}

#[test]
fn openai_prompt_cache_key_roundtrips_across_openai_protocols() {
    let cases = [
        (
            WireProtocol::OpenAiChat,
            br#"{
                "model": "deepseek-v4.1-flash",
                "messages": [{"role": "user", "content": "hi"}],
                "prompt_cache_key": "conv-123"
            }"#.as_slice(),
        ),
        (
            WireProtocol::OpenAiResponses,
            br#"{
                "model": "deepseek-v4.1-flash",
                "input": "hi",
                "prompt_cache_key": "conv-123"
            }"#.as_slice(),
        ),
    ];
    for (proto, raw) in cases {
        let decoded = decode_request(proto, raw, Some("deepseek-v4.1-flash"))
            .expect("decode openai request");
        assert_eq!(decoded.prompt_cache_key.as_deref(), Some("conv-123"), "proto={proto}");
        let encoded = encode_request(proto, &decoded).expect("encode openai request");
        let value: Value = serde_json::from_slice(&encoded).expect("json");
        assert_eq!(value["prompt_cache_key"], "conv-123", "proto={proto}");
    }

    // Non-OpenAI protocols should decode without a cache key and not invent one.
    let anth = decode_request(
        WireProtocol::Anthropic,
        br#"{"model":"claude-sonnet-4","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#,
        None,
    )
    .expect("decode anthropic");
    assert_eq!(anth.prompt_cache_key, None);
}

#[test]
fn cross_protocol_usage_normalization_prevents_double_counting() {
    // 1. OpenAI Chat (cached) -> Canonical -> Anthropic -> OpenAI Chat -> Responses -> Gemini -> Canonical
    let openai_chat_raw = br#"{
        "id": "chatcmpl-cache",
        "object": "chat.completion",
        "model": "gpt-4o",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
        "usage": {
            "prompt_tokens": 100,
            "completion_tokens": 25,
            "total_tokens": 125,
            "prompt_tokens_details": {"cached_tokens": 40}
        }
    }"#;

    let canonical =
        decode_response(WireProtocol::OpenAiChat, openai_chat_raw, "gpt-4o").expect("decode chat");
    assert_eq!(canonical.usage.input_tokens, 60);
    assert_eq!(canonical.usage.cache_read_tokens, 40);
    assert_eq!(canonical.usage.output_tokens, 25);
    assert_eq!(canonical.usage.total_tokens(), 125);

    // Canonical -> Anthropic (input_tokens must stay uncached = 60)
    let anth_bytes = encode_response(WireProtocol::Anthropic, &canonical).expect("enc anth");
    let anth_json: Value = serde_json::from_slice(&anth_bytes).expect("anth json");
    assert_eq!(anth_json["usage"]["input_tokens"], 60);
    assert_eq!(anth_json["usage"]["cache_read_input_tokens"], 40);
    assert_eq!(anth_json["usage"]["output_tokens"], 25);

    // Anthropic -> Canonical -> OpenAI Chat (prompt_tokens = 100 >= cached_tokens = 40)
    let from_anth = decode_response(WireProtocol::Anthropic, &anth_bytes, "gpt-4o").expect("dec anth");
    let chat_bytes = encode_response(WireProtocol::OpenAiChat, &from_anth).expect("enc chat");
    let chat_json: Value = serde_json::from_slice(&chat_bytes).expect("chat json");
    assert_eq!(chat_json["usage"]["prompt_tokens"], 100);
    assert_eq!(chat_json["usage"]["prompt_tokens_details"]["cached_tokens"], 40);
    assert_eq!(chat_json["usage"]["completion_tokens"], 25);
    assert_eq!(chat_json["usage"]["total_tokens"], 125);
    assert!(
        chat_json["usage"]["prompt_tokens"].as_u64().expect("p")
            >= chat_json["usage"]["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .expect("c")
    );

    // OpenAI Chat -> Canonical -> Responses (input_tokens = 100, cached_tokens = 40, total = 125)
    let from_chat = decode_response(WireProtocol::OpenAiChat, &chat_bytes, "gpt-4o").expect("dec chat");
    let resp_bytes = encode_response(WireProtocol::OpenAiResponses, &from_chat).expect("enc resp");
    let resp_json: Value = serde_json::from_slice(&resp_bytes).expect("resp json");
    assert_eq!(resp_json["usage"]["input_tokens"], 100);
    assert_eq!(resp_json["usage"]["input_tokens_details"]["cached_tokens"], 40);
    assert_eq!(resp_json["usage"]["total_tokens"], 125);

    // Responses -> Canonical -> Gemini (promptTokenCount = 100, cachedContentTokenCount = 40, total = 125)
    let from_resp =
        decode_response(WireProtocol::OpenAiResponses, &resp_bytes, "gpt-4o").expect("dec resp");
    let gem_bytes = encode_response(WireProtocol::Gemini, &from_resp).expect("enc gem");
    let gem_json: Value = serde_json::from_slice(&gem_bytes).expect("gem json");
    assert_eq!(gem_json["usageMetadata"]["promptTokenCount"], 100);
    assert_eq!(gem_json["usageMetadata"]["cachedContentTokenCount"], 40);
    assert_eq!(gem_json["usageMetadata"]["candidatesTokenCount"], 25);
    assert_eq!(gem_json["usageMetadata"]["totalTokenCount"], 125);

    // Gemini -> Canonical (zero drift!)
    let from_gem = decode_response(WireProtocol::Gemini, &gem_bytes, "gpt-4o").expect("dec gem");
    assert_eq!(from_gem.usage.input_tokens, 60);
    assert_eq!(from_gem.usage.cache_read_tokens, 40);
    assert_eq!(from_gem.usage.output_tokens, 25);
    assert_eq!(from_gem.usage.total_tokens(), 125);

    // 2. Anthropic with cache_write_tokens -> OpenAI Chat -> Anthropic (lossless, prompt_tokens >= cached_tokens)
    let anth_with_write = CanonicalResponse {
        id: "msg_cw".to_string(),
        model: "claude-sonnet-4".to_string(),
        parts: vec![ContentPart::Text {
            text: "ok".to_string(),
        }],
        stop_reason: StopReason::EndTurn,
        usage: CanonicalUsage {
            input_tokens: 50,
            output_tokens: 10,
            cache_read_tokens: 30,
            cache_write_tokens: 20,
            reasoning_tokens: 0,
        },
    };
    let chat_cw_bytes =
        encode_response(WireProtocol::OpenAiChat, &anth_with_write).expect("enc chat cw");
    let chat_cw_json: Value = serde_json::from_slice(&chat_cw_bytes).expect("json");
    assert_eq!(chat_cw_json["usage"]["prompt_tokens"], 100);
    assert_eq!(chat_cw_json["usage"]["total_tokens"], 110);
    let roundtrip =
        decode_response(WireProtocol::OpenAiChat, &chat_cw_bytes, "claude-sonnet-4").expect("dec");
    assert_eq!(roundtrip.usage, anth_with_write.usage);
}

#[test]
fn mid_stream_error_after_text_produces_no_synthetic_message_stop() {
    for proto in ALL_PROTOCOLS {
        let mut enc = StreamEncoder::new(proto, "err_mid_1", "test-model");
        let mut wire = Vec::new();
        wire.extend_from_slice(
            &enc.encode_event(&StreamEvent::MessageStart {
                id: "err_mid_1".to_string(),
                model: "test-model".to_string(),
                usage: None,
            })
            .expect("start"),
        );
        wire.extend_from_slice(
            &enc.encode_event(&StreamEvent::TextDelta {
                text: "partial output".to_string(),
            })
            .expect("delta"),
        );
        wire.extend_from_slice(
            &enc.encode_event(&StreamEvent::Error {
                message: "upstream connection reset".to_string(),
            })
            .expect("error"),
        );
        // Encoder finish() MUST emit nothing after an error frame!
        let enc_tail = enc.finish().expect("enc finish");
        assert!(
            enc_tail.is_empty(),
            "encoder.finish() emitted trailing completion after Error for {proto}: {:?}",
            String::from_utf8_lossy(&enc_tail)
        );
        // Subsequent stray MessageStop MUST also be ignored.
        let stray_stop = enc
            .encode_event(&StreamEvent::MessageStop {
                stop_reason: StopReason::EndTurn,
                usage: None,
            })
            .expect("stray stop");
        assert!(
            stray_stop.is_empty(),
            "encoder emitted MessageStop after Error for {proto}"
        );

        // Decoder MUST emit Error and MUST NOT synthesize MessageStop on finish().
        let mut dec = StreamDecoder::new(proto, "test-model");
        let mut events = dec.feed_bytes(&wire).expect("decode wire");
        let dec_tail = dec.finish().expect("dec finish");
        assert!(
            dec_tail.is_empty(),
            "decoder.finish() synthesized events after Error for {proto}: {dec_tail:?}"
        );
        events.extend(dec_tail);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::TextDelta { text } if text == "partial output")),
            "missing partial text for {proto}"
        );
        assert!(
            matches!(
                events.last(),
                Some(StreamEvent::Error { message }) if message == "upstream connection reset"
            ),
            "last event must be Error for {proto}, got: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, StreamEvent::MessageStop { .. })),
            "decoder emitted synthetic MessageStop after Error for {proto}: {events:?}"
        );
    }

    // OpenAI Chat decoder receiving trailing [DONE] after mid-stream error must NOT emit MessageStop.
    let mut chat_dec = StreamDecoder::new(WireProtocol::OpenAiChat, "gpt-4o");
    let chat_err_then_done = concat!(
        "data: {\"id\":\"c1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
        "data: {\"error\":{\"message\":\"overloaded\"}}\n\n",
        "data: [DONE]\n\n"
    );
    let mut chat_events = chat_dec
        .feed_bytes(chat_err_then_done.as_bytes())
        .expect("chat feed");
    chat_events.extend(chat_dec.finish().expect("chat finish"));
    assert!(
        !chat_events
            .iter()
            .any(|e| matches!(e, StreamEvent::MessageStop { .. })),
        "OpenAI Chat emitted MessageStop on [DONE] after Error: {chat_events:?}"
    );
}

#[test]
fn anthropic_streaming_interleaved_parallel_tool_calls_are_strictly_non_overlapping() {
    let events = vec![
        StreamEvent::MessageStart {
            id: "msg_parallel".to_string(),
            model: "claude-sonnet-4".to_string(),
            usage: None,
        },
        StreamEvent::ToolCallStart {
            index: 0,
            id: "call_0".to_string(),
            name: "get_weather".to_string(),
        },
        StreamEvent::ToolCallStart {
            index: 1,
            id: "call_1".to_string(),
            name: "get_time".to_string(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 0,
            arguments_delta: r#"{"city":"#.to_string(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 1,
            arguments_delta: r#"{"tz":"#.to_string(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 0,
            arguments_delta: r#""Tokyo"}"#.to_string(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 1,
            arguments_delta: r#""UTC"}"#.to_string(),
        },
        StreamEvent::MessageStop {
            stop_reason: StopReason::ToolUse,
            usage: None,
        },
    ];

    let mut enc = StreamEncoder::new(WireProtocol::Anthropic, "msg_parallel", "claude-sonnet-4");
    let mut sse = enc.encode_events(&events).expect("encode parallel tools");
    sse.extend_from_slice(&enc.finish().expect("finish"));

    // Verify strict Anthropic content block lifecycle:
    // at most one block open at a time, deltas only for the currently open block,
    // and every block closed before the next starts.
    let mut parser = SseParser::new();
    let frames = parser.push(&sse).expect("parse sse");
    let mut open_block: Option<u64> = None;
    let mut closed_blocks: Vec<u64> = Vec::new();
    for frame in &frames {
        let v: Value = serde_json::from_str(&frame.data).expect("valid json");
        match frame.event.as_deref() {
            Some("content_block_start") => {
                let idx = v["index"].as_u64().expect("index");
                assert!(
                    open_block.is_none(),
                    "content_block_start({idx}) while block {open_block:?} is still open"
                );
                open_block = Some(idx);
            }
            Some("content_block_delta") => {
                let idx = v["index"].as_u64().expect("index");
                assert_eq!(
                    open_block,
                    Some(idx),
                    "content_block_delta({idx}) does not match currently open block {open_block:?}"
                );
            }
            Some("content_block_stop") => {
                let idx = v["index"].as_u64().expect("index");
                assert_eq!(
                    open_block,
                    Some(idx),
                    "content_block_stop({idx}) does not match currently open block {open_block:?}"
                );
                open_block = None;
                closed_blocks.push(idx);
            }
            _ => {}
        }
    }
    assert!(open_block.is_none(), "all blocks must be closed before message_stop");
    assert_eq!(closed_blocks, vec![0, 1]);

    // Decode back via AnthropicStreamDecoder and confirm both tools & arguments survived intact.
    let summary = collect_stream_summary(WireProtocol::Anthropic, "claude-sonnet-4", &sse);
    assert_eq!(
        summary.tools,
        vec![
            (
                "call_0".to_string(),
                "get_weather".to_string(),
                json!({"city": "Tokyo"})
            ),
            (
                "call_1".to_string(),
                "get_time".to_string(),
                json!({"tz": "UTC"})
            ),
        ]
    );
    assert_eq!(summary.stop_reason, StopReason::ToolUse);
}

#[test]
fn sse_parser_rejects_oversized_lines_and_events_and_handles_multichunk_lines() {
    use pica_proto::sse::{MAX_SSE_EVENT_BYTES, MAX_SSE_LINE_BYTES};

    // 1. Oversized single line without newline is rejected and resets parser state.
    let mut parser = SseParser::new();
    let chunk = vec![b'a'; 1024 * 1024];
    let mut errored = false;
    for _ in 0..9 {
        match parser.push(&chunk) {
            Ok(_) => {}
            Err(ProtoError::Protocol(msg)) => {
                assert!(msg.contains("maximum size"), "unexpected msg: {msg}");
                errored = true;
                break;
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert!(errored, "expected oversized line error");

    // Parser must have cleared its buffer and still accept subsequent valid frames cleanly.
    let recovered = parser
        .push(b"data: recovered\n\n")
        .expect("recovered push");
    assert_eq!(
        recovered,
        vec![SseFrame {
            event: None,
            data: "recovered".to_string(),
        }]
    );

    // 2. Oversized single line WITH trailing newline is rejected.
    let mut oversized_line = vec![b'x'; MAX_SSE_LINE_BYTES + 1];
    oversized_line.push(b'\n');
    let mut parser2 = SseParser::new();
    assert!(matches!(
        parser2.push(&oversized_line),
        Err(ProtoError::Protocol(_))
    ));

    // 3. Oversized multi-line event (many small data: lines exceeding MAX_SSE_EVENT_BYTES) is rejected.
    let mut parser3 = SseParser::new();
    let mut line = Vec::with_capacity(6 + 1024 * 1024 + 1);
    line.extend_from_slice(b"data: ");
    line.extend(std::iter::repeat_n(b'z', 1024 * 1024));
    line.push(b'\n');
    let mut event_errored = false;
    for _ in 0..((MAX_SSE_EVENT_BYTES / (1024 * 1024)) + 2) {
        match parser3.push(&line) {
            Ok(_) => {}
            Err(ProtoError::Protocol(msg)) => {
                assert!(msg.contains("maximum size"), "unexpected msg: {msg}");
                event_errored = true;
                break;
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert!(event_errored, "expected oversized multi-line event error");

    // 4. Multi-chunk line assembly across arbitrary chunk sizes produces exact frames.
    let payload = "hello-🚀-".repeat(2000);
    let wire = format!("event: custom\r\ndata: {payload}\r\n\r\n");
    let mut parser4 = SseParser::new();
    let mut frames = Vec::new();
    for piece in wire.as_bytes().chunks(37) {
        frames.extend(parser4.push(piece).expect("push chunk"));
    }
    frames.extend(parser4.finish().expect("finish"));
    assert_eq!(
        frames,
        vec![SseFrame {
            event: Some("custom".to_string()),
            data: payload,
        }]
    );
}

#[test]
fn protocol_native_http_error_envelopes_match_each_wire_protocol() {
    // OpenAI Chat & Responses share the OpenAI error envelope shape.
    for proto in [WireProtocol::OpenAiChat, WireProtocol::OpenAiResponses] {
        let not_found = encode_protocol_error(proto, 404, "unknown model", None, None);
        assert_eq!(
            not_found,
            json!({
                "error": {
                    "message": "unknown model",
                    "type": "not_found_error",
                    "code": "model_not_found",
                    "param": null,
                }
            })
        );

        let rate_limited = encode_protocol_error(proto, 429, "slow down", None, None);
        assert_eq!(rate_limited["error"]["type"], "rate_limit_error");
        assert_eq!(rate_limited["error"]["code"], "rate_limit_exceeded");
        assert!(rate_limited["error"]["param"].is_null());

        let auth = encode_protocol_error(proto, 401, "bad key", None, None);
        assert_eq!(auth["error"]["type"], "authentication_error");

        let forbidden = encode_protocol_error(proto, 403, "denied", None, None);
        assert_eq!(forbidden["error"]["type"], "permission_error");

        let bad_req = encode_protocol_error(proto, 400, "invalid", None, None);
        assert_eq!(bad_req["error"]["type"], "invalid_request_error");

        let server = encode_protocol_error(proto, 502, "upstream down", None, None);
        assert_eq!(server["error"]["type"], "server_error");

        let explicit = encode_protocol_error(
            proto,
            400,
            "quota",
            Some("insufficient_quota"),
            Some("billing_hard_limit"),
        );
        assert_eq!(explicit["error"]["type"], "insufficient_quota");
        assert_eq!(explicit["error"]["code"], "billing_hard_limit");
    }

    // Anthropic error envelope.
    assert_eq!(
        encode_protocol_error(WireProtocol::Anthropic, 529, "overloaded", None, None),
        json!({
            "type": "error",
            "error": {
                "type": "overloaded_error",
                "message": "overloaded",
            }
        })
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Anthropic, 503, "busy", None, None)["error"]["type"],
        "overloaded_error"
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Anthropic, 500, "boom", None, None)["error"]["type"],
        "api_error"
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Anthropic, 429, "limit", None, None)["error"]["type"],
        "rate_limit_error"
    );
    // Gemini gRPC status should not leak into Anthropic's error.type.
    assert_eq!(
        encode_protocol_error(
            WireProtocol::Anthropic,
            429,
            "quota",
            Some("RESOURCE_EXHAUSTED"),
            Some("429"),
        )["error"]["type"],
        "rate_limit_error"
    );

    // Gemini error envelope.
    assert_eq!(
        encode_protocol_error(WireProtocol::Gemini, 400, "bad arg", None, None),
        json!({
            "error": {
                "code": 400,
                "message": "bad arg",
                "status": "INVALID_ARGUMENT",
            }
        })
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Gemini, 401, "unauth", None, None)["error"]["status"],
        "UNAUTHENTICATED"
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Gemini, 403, "denied", None, None)["error"]["status"],
        "PERMISSION_DENIED"
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Gemini, 404, "missing", None, None)["error"]["status"],
        "NOT_FOUND"
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Gemini, 429, "exhausted", None, None)["error"]
            ["status"],
        "RESOURCE_EXHAUSTED"
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Gemini, 503, "down", None, None)["error"]["status"],
        "UNAVAILABLE"
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Gemini, 504, "timeout", None, None)["error"]["status"],
        "DEADLINE_EXCEEDED"
    );
    assert_eq!(
        encode_protocol_error(WireProtocol::Gemini, 500, "err", None, None)["error"]["status"],
        "INTERNAL"
    );
    // OpenAI snake_case type/code should not leak into Gemini gRPC status.
    assert_eq!(
        encode_protocol_error(
            WireProtocol::Gemini,
            429,
            "rate limit",
            Some("rate_limit_error"),
            Some("rate_limit_exceeded"),
        )["error"]["status"],
        "RESOURCE_EXHAUSTED"
    );
}

#[test]
fn extract_upstream_error_details_parses_all_formats_and_truncates_utf8_safely() {
    let openai = br#"{"error":{"message":"Incorrect API key","type":"invalid_request_error","code":"invalid_api_key"}}"#;
    assert_eq!(
        extract_upstream_error_details(openai),
        Some((
            "Incorrect API key".to_string(),
            Some("invalid_request_error".to_string()),
            Some("invalid_api_key".to_string()),
        ))
    );

    let anthropic =
        br#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
    assert_eq!(
        extract_upstream_error_details(anthropic),
        Some((
            "Overloaded".to_string(),
            Some("overloaded_error".to_string()),
            None,
        ))
    );

    let gemini =
        br#"{"error":{"code":429,"message":"Resource has been exhausted","status":"RESOURCE_EXHAUSTED"}}"#;
    assert_eq!(
        extract_upstream_error_details(gemini),
        Some((
            "Resource has been exhausted".to_string(),
            Some("RESOURCE_EXHAUSTED".to_string()),
            Some("429".to_string()),
        ))
    );

    let gemini_arr =
        br#"[{"error":{"code":503,"message":"Backend unavailable","status":"UNAVAILABLE"}}]"#;
    assert_eq!(
        extract_upstream_error_details(gemini_arr),
        Some((
            "Backend unavailable".to_string(),
            Some("UNAVAILABLE".to_string()),
            Some("503".to_string()),
        ))
    );

    let flat = br#"{"error":"plain error message"}"#;
    assert_eq!(
        extract_upstream_error_details(flat),
        Some(("plain error message".to_string(), None, None))
    );

    // Invalid UTF-8, HTML, and empty inputs return None safely.
    assert_eq!(extract_upstream_error_details(b""), None);
    assert_eq!(extract_upstream_error_details(&[0xff, 0xfe]), None);
    assert_eq!(extract_upstream_error_details(b"<html>502 Bad Gateway</html>"), None);

    // Multi-byte UTF-8 message > 512 chars is truncated cleanly to 512 chars.
    let long_msg = "界".repeat(600);
    let long_body = serde_json::to_vec(&json!({ "error": { "message": long_msg } })).expect("json");
    let (extracted_msg, _, _) =
        extract_upstream_error_details(&long_body).expect("extracted long message");
    assert_eq!(extracted_msg.chars().count(), 512);
    assert!(extracted_msg.chars().all(|c| c == '界'));
}

#[test]
fn mid_stream_error_encoders_emit_structured_responses_and_classified_gemini_errors() {
    // 1. OpenAI Responses stream encoder emits both structured `error` object and top-level `message`.
    let mut resp_enc = StreamEncoder::new(WireProtocol::OpenAiResponses, "resp_err", "gpt-4.1");
    let wire = resp_enc
        .encode_event(&StreamEvent::Error {
            message: "upstream exploded".to_string(),
        })
        .expect("encode responses error");
    let mut parser = SseParser::new();
    let frames = parser.push(&wire).expect("parse sse");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].event.as_deref(), Some("error"));
    let payload: Value = serde_json::from_str(&frames[0].data).expect("json");
    assert_eq!(payload["type"], "error");
    assert_eq!(payload["message"], "upstream exploded");
    assert_eq!(payload["error"]["type"], "server_error");
    assert_eq!(payload["error"]["code"], "server_error");
    assert_eq!(payload["error"]["message"], "upstream exploded");
    assert_eq!(payload["sequence_number"], 0);

    // 2. Gemini stream encoder classifies rate limit -> 429, timeout -> 503, default -> 500.
    let cases = [
        ("Rate limit exceeded", 429_u64, "RESOURCE_EXHAUSTED"),
        ("upstream request timeout", 503_u64, "UNAVAILABLE"),
        ("unexpected internal failure", 500_u64, "INTERNAL"),
    ];
    for (msg, expected_code, expected_status) in cases {
        let mut gem_enc = StreamEncoder::new(WireProtocol::Gemini, "gem_err", "gemini-2.5-pro");
        let wire = gem_enc
            .encode_event(&StreamEvent::Error {
                message: msg.to_string(),
            })
            .expect("encode gemini error");
        let mut p = SseParser::new();
        let fs = p.push(&wire).expect("parse gemini sse");
        let v: Value = serde_json::from_str(&fs[0].data).expect("json");
        assert_eq!(v["error"]["code"], expected_code, "msg={msg}");
        assert_eq!(v["error"]["status"], expected_status, "msg={msg}");
        assert_eq!(v["error"]["message"], msg);
    }
}

#[test]
fn anthropic_and_gemini_thinking_effort_mapping_and_adaptive_api() {
    // 1. Anthropic 6-level budget round-trip.
    let anthropic_levels = [
        ("minimal", 1024_u64),
        ("low", 2048),
        ("medium", 8192),
        ("high", 16384),
        ("xhigh", 24576),
        ("max", 32768),
    ];
    for (level, expected_budget) in anthropic_levels {
        let req = CanonicalRequest {
            model: "claude-sonnet-4".to_string(),
            messages: vec![CanonicalMessage::user_text("solve")],
            reasoning_effort: Some(level.to_string()),
            ..Default::default()
        };
        let bytes = encode_request(WireProtocol::Anthropic, &req).expect("encode anthropic");
        let v: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(v["thinking"]["type"], "enabled");
        assert_eq!(v["thinking"]["budget_tokens"], expected_budget);
        assert!(v["max_tokens"].as_u64().expect("max_tokens") > expected_budget);

        let decoded = decode_request(WireProtocol::Anthropic, &bytes, None).expect("decode");
        assert_eq!(decoded.reasoning_effort.as_deref(), Some(level));
    }

    // 2. Anthropic explicit off/disabled/none emits thinking: {"type": "disabled"}; None omits thinking.
    for disabled_val in ["off", "disabled", "none"] {
        let req = CanonicalRequest {
            model: "claude-sonnet-4".to_string(),
            messages: vec![CanonicalMessage::user_text("hi")],
            reasoning_effort: Some(disabled_val.to_string()),
            ..Default::default()
        };
        let bytes = encode_request(WireProtocol::Anthropic, &req).expect("encode disabled");
        let v: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(v["thinking"], json!({ "type": "disabled" }));
    }
    let omitted_req = CanonicalRequest {
        model: "claude-sonnet-4".to_string(),
        messages: vec![CanonicalMessage::user_text("hi")],
        reasoning_effort: None,
        ..Default::default()
    };
    let omitted_val: Value =
        serde_json::from_slice(&encode_request(WireProtocol::Anthropic, &omitted_req).expect("enc"))
            .expect("json");
    assert!(omitted_val.get("thinking").is_none());

    // 3. Anthropic adaptive thinking + top-level output_config.effort decoding.
    let adaptive_with_cfg = br#"{
        "model": "claude-opus-4-6",
        "max_tokens": 4096,
        "messages": [{"role": "user", "content": "think"}],
        "thinking": {"type": "adaptive"},
        "output_config": {"effort": "xhigh"}
    }"#;
    let dec_adaptive = decode_request(WireProtocol::Anthropic, adaptive_with_cfg, None).expect("dec");
    assert_eq!(dec_adaptive.reasoning_effort.as_deref(), Some("xhigh"));

    let adaptive_default = br#"{
        "model": "claude-opus-4-6",
        "max_tokens": 4096,
        "messages": [{"role": "user", "content": "think"}],
        "thinking": {"type": "adaptive"}
    }"#;
    let dec_adaptive_default =
        decode_request(WireProtocol::Anthropic, adaptive_default, None).expect("dec");
    assert_eq!(dec_adaptive_default.reasoning_effort.as_deref(), Some("high"));

    let output_cfg_only = br#"{
        "model": "claude-opus-4-6",
        "max_tokens": 4096,
        "messages": [{"role": "user", "content": "think"}],
        "output_config": {"effort": "max"}
    }"#;
    let dec_cfg_only = decode_request(WireProtocol::Anthropic, output_cfg_only, None).expect("dec");
    assert_eq!(dec_cfg_only.reasoning_effort.as_deref(), Some("max"));

    // 4. Gemini 2.5 6-level budget round-trip + explicit disabled.
    for (level, expected_budget) in anthropic_levels {
        let req = CanonicalRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![CanonicalMessage::user_text("solve")],
            reasoning_effort: Some(level.to_string()),
            ..Default::default()
        };
        let bytes = encode_request(WireProtocol::Gemini, &req).expect("encode gemini 2.5");
        let v: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(v["generationConfig"]["thinkingConfig"]["thinkingBudget"], expected_budget);
        assert_eq!(v["generationConfig"]["thinkingConfig"]["includeThoughts"], true);

        let decoded =
            decode_request(WireProtocol::Gemini, &bytes, Some("gemini-2.5-pro")).expect("decode");
        assert_eq!(decoded.reasoning_effort.as_deref(), Some(level));
    }

    for disabled_val in ["off", "none", "disabled"] {
        let req = CanonicalRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![CanonicalMessage::user_text("hi")],
            reasoning_effort: Some(disabled_val.to_string()),
            ..Default::default()
        };
        let bytes = encode_request(WireProtocol::Gemini, &req).expect("encode gemini off");
        let v: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(
            v["generationConfig"]["thinkingConfig"],
            json!({ "includeThoughts": false, "thinkingBudget": 0 })
        );
    }

    // 5. Gemini 3 / Gemini 4 / Gemma 4 models emit thinkingLevel and decode all levels.
    for model in ["gemini-3-pro-preview", "gemini-4-flash", "gemma-4-27b"] {
        let req = CanonicalRequest {
            model: model.to_string(),
            messages: vec![CanonicalMessage::user_text("reason")],
            reasoning_effort: Some("minimal".to_string()),
            ..Default::default()
        };
        let bytes = encode_request(WireProtocol::Gemini, &req).expect("encode gemini 3+");
        let v: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(
            v["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MINIMAL",
            "model={model}"
        );
        let decoded = decode_request(WireProtocol::Gemini, &bytes, Some(model)).expect("decode");
        assert_eq!(decoded.reasoning_effort.as_deref(), Some("minimal"));
    }

    for level in ["minimal", "low", "medium", "high", "xhigh", "max"] {
        let raw = serde_json::to_vec(&json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {
                "thinkingConfig": {
                    "thinkingLevel": level.to_ascii_uppercase()
                }
            }
        }))
        .expect("json");
        let dec = decode_request(WireProtocol::Gemini, &raw, Some("gemini-3-pro")).expect("dec");
        assert_eq!(dec.reasoning_effort.as_deref(), Some(level));
    }
}

#[test]
fn anthropic_prompt_caching_cache_control_roundtrips_and_is_serde_backwards_compatible() {
    let raw_anthropic = br#"{
        "model": "claude-sonnet-4-20250514",
        "max_tokens": 2048,
        "system": [
            {"type": "text", "text": "Static instructions."},
            {"type": "text", "text": "Cached repo context.", "cache_control": {"type": "ephemeral", "ttl": "1h"}}
        ],
        "tools": [
            {
                "name": "read_file",
                "description": "Reads a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}},
                "cache_control": {"type": "ephemeral"}
            }
        ],
        "messages": [
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": "Prefix block"},
                    {"type": "text", "text": "Cached user turn", "cache_control": {"type": "ephemeral"}}
                ]
            },
            {
                "role": "assistant",
                "content": [{"type": "text", "text": "Acknowledged."}]
            }
        ]
    }"#;

    let mut canonical =
        decode_request(WireProtocol::Anthropic, raw_anthropic, None).expect("decode anthropic");
    assert_eq!(
        canonical.system_cache_control,
        Some(json!({"type": "ephemeral", "ttl": "1h"}))
    );
    assert_eq!(
        canonical.tools[0].cache_control,
        Some(json!({"type": "ephemeral"}))
    );
    assert_eq!(
        canonical.messages[0].cache_control,
        Some(json!({"type": "ephemeral"}))
    );
    assert_eq!(canonical.messages[1].cache_control, None);

    // walk_text_mut must NOT alter cache_control metadata.
    canonical.walk_text_mut(|s| {
        *s = s.replace("ephemeral", "MUTATED");
    });
    assert_eq!(
        canonical.system_cache_control,
        Some(json!({"type": "ephemeral", "ttl": "1h"}))
    );

    let reencoded = encode_request(WireProtocol::Anthropic, &canonical).expect("re-encode");
    let v: Value = serde_json::from_slice(&reencoded).expect("json");
    assert_eq!(
        v["system"],
        json!([{
            "type": "text",
            "text": "Static instructions.\n\nCached repo context.",
            "cache_control": {"type": "ephemeral", "ttl": "1h"}
        }])
    );
    assert_eq!(v["tools"][0]["cache_control"], json!({"type": "ephemeral"}));
    assert!(v["messages"][0]["content"][0].get("cache_control").is_none());
    assert_eq!(
        v["messages"][0]["content"][1]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert!(v["messages"][1]["content"][0].get("cache_control").is_none());

    // Backwards-compatible serde deserialization when cache_control fields are absent.
    let legacy_json = json!({
        "model": "claude-sonnet-4",
        "system": "Be brief",
        "messages": [{"role": "user", "parts": [{"type": "text", "text": "hi"}]}],
        "tools": [{"name": "ping", "parameters": {"type": "object"}}]
    });
    let deserialized: CanonicalRequest =
        serde_json::from_value(legacy_json).expect("legacy canonical request");
    assert_eq!(deserialized.system_cache_control, None);
    assert_eq!(deserialized.messages[0].cache_control, None);
    assert_eq!(deserialized.tools[0].cache_control, None);
}

#[test]
fn catalog_model_handles_upstream_id_and_user_modified_model_info() {
    let mut info = find_preset("anthropic").expect("anthropic preset").models[0].clone();
    info.id = "claude-fast-alias".to_string();
    info.upstream_id = Some("claude-sonnet-4-20250514".to_string());
    info.user_modified = true;

    let catalog = CatalogModel::from_model_info(&info, "anthropic");
    assert_eq!(catalog.id, "claude-fast-alias");
    let openai = encode_models_openai(std::slice::from_ref(&catalog));
    assert_eq!(openai["data"][0]["id"], "claude-fast-alias");
    let ag = encode_models_antigravity(std::slice::from_ref(&catalog));
    assert_eq!(ag["data"][0]["id"], "claude-fast-alias");
}

#[test]
fn gemini_model_id_validation_and_models_probe_url() {
    for valid in ["gemini-2.5-pro", "gemini-2.0-flash-001", "gemma_3.1-27b"] {
        assert!(validate_gemini_model_id(valid).is_ok(), "expected valid: {valid}");
    }

    for invalid in [
        "",
        "../secret",
        "gemini/../admin",
        "gemini-2.5-pro/extra",
        "gemini-2.5-pro?key=leaked",
        "gemini-2.5-pro#fragment",
        "gemini 2.5 pro",
        "gemini\npro",
        "gemini\0pro",
        "models/",
    ] {
        if invalid != "models/" {
            assert!(
                matches!(
                    validate_gemini_model_id(invalid),
                    Err(ProtoError::InvalidRequest(_))
                ),
                "expected InvalidRequest for {invalid:?}"
            );
        }
        assert!(
            matches!(
                upstream_path(
                    WireProtocol::Gemini,
                    "https://generativelanguage.googleapis.com/v1beta",
                    invalid,
                    false
                ),
                Err(ProtoError::InvalidRequest(_))
            ),
            "expected upstream_path rejection for {invalid:?}"
        );
    }

    assert!(ends_with_version_segment("https://api.openai.com/v1"));
    assert!(ends_with_version_segment("https://generativelanguage.googleapis.com/v1beta"));
    assert!(!ends_with_version_segment("https://api.openai.com"));
    assert_eq!(
        models_probe_url(WireProtocol::OpenAiChat, "https://api.openai.com"),
        "https://api.openai.com/v1/models"
    );
    assert_eq!(
        models_probe_url(WireProtocol::OpenAiChat, "https://api.openai.com/v1/models/"),
        "https://api.openai.com/v1/models"
    );
    assert_eq!(
        models_probe_url(WireProtocol::Gemini, "https://generativelanguage.googleapis.com"),
        "https://generativelanguage.googleapis.com/v1beta/models"
    );
    assert_eq!(
        models_probe_url(WireProtocol::Gemini, "https://generativelanguage.googleapis.com/v1beta/"),
        "https://generativelanguage.googleapis.com/v1beta/models"
    );
}

#[test]
fn anthropic_drops_unsigned_thinking_and_filters_incompatible_sampling_params() {
    let req = CanonicalRequest {
        model: "claude-sonnet-4-20250514".to_string(),
        messages: vec![CanonicalMessage {
            role: Role::Assistant,
            parts: vec![
                ContentPart::Thinking {
                    text: "unsigned thought".to_string(),
                    signature: None,
                },
                ContentPart::Thinking {
                    text: "empty sig thought".to_string(),
                    signature: Some("   ".to_string()),
                },
                ContentPart::Thinking {
                    text: "signed thought".to_string(),
                    signature: Some("valid_sig_123".to_string()),
                },
                ContentPart::Text {
                    text: "final answer".to_string(),
                },
            ],
            cache_control: None,
        }],
        temperature: Some(0.4),
        top_p: Some(0.9),
        reasoning_effort: Some("high".to_string()),
        ..Default::default()
    };

    let bytes = encode_request(WireProtocol::Anthropic, &req).expect("encode");
    let v: Value = serde_json::from_slice(&bytes).expect("json");
    assert!(v.get("temperature").is_none());
    assert!(v.get("top_p").is_none());
    let content = v["messages"][0]["content"].as_array().expect("content");
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "thinking");
    assert_eq!(content[0]["signature"], "valid_sig_123");
    assert_eq!(content[1]["type"], "text");

    // temperature == 1.0 and top_p >= 0.95 are preserved with thinking enabled.
    let compatible = CanonicalRequest {
        temperature: Some(1.0),
        top_p: Some(0.95),
        ..req
    };
    let compat_val: Value =
        serde_json::from_slice(&encode_request(WireProtocol::Anthropic, &compatible).expect("enc"))
            .expect("json");
    assert_eq!(compat_val["temperature"], 1.0);
    assert_eq!(compat_val["top_p"], 0.95);
}

#[test]
fn anthropic_stream_and_response_handle_consecutive_thinking_and_redacted_thinking() {
    let resp_body = br#"{
        "id": "msg_redacted",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4",
        "content": [
            {"type": "redacted_thinking", "data": "opaque_blob"},
            {"type": "thinking", "thinking": "Step A", "signature": "sig_a"},
            {"type": "text", "text": "Done"}
        ],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 5}
    }"#;
    let decoded = decode_response(WireProtocol::Anthropic, resp_body, "claude-sonnet-4")
        .expect("decode response with redacted_thinking");
    assert_eq!(decoded.parts.len(), 2);
    assert_eq!(
        decoded.parts[0],
        ContentPart::Thinking {
            text: "Step A".to_string(),
            signature: Some("sig_a".to_string()),
        }
    );
    assert_eq!(
        decoded.parts[1],
        ContentPart::Text {
            text: "Done".to_string(),
        }
    );

    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"model\":\"claude-sonnet-4\"}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"First \"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_1a\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"_1b\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"secret\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"should_ignore\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Second\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_2_must_not_merge\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"text_delta\",\"text\":\"OK\"}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );

    let mut dec = StreamDecoder::new(WireProtocol::Anthropic, "claude-sonnet-4");
    let mut events = dec.feed_bytes(sse.as_bytes()).expect("feed");
    events.extend(dec.finish().expect("finish"));

    let sigs: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ThinkingDelta {
                signature: Some(s), ..
            } => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(sigs, vec!["sig_1a".to_string(), "_1b".to_string()]);
    assert!(events
        .iter()
        .any(|e| matches!(e, StreamEvent::TextDelta { text } if text == "OK")));
}

#[test]
fn openai_chat_stream_buffers_split_tool_call_header() {
    let sse = concat!(
        "data: {\"id\":\"c1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"read_file\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    let mut dec = StreamDecoder::new(WireProtocol::OpenAiChat, "gpt-4o");
    let mut events = dec.feed_bytes(sse.as_bytes()).expect("feed");
    events.extend(dec.finish().expect("finish"));

    assert!(events.iter().any(|e| matches!(
        e,
        StreamEvent::ToolCallStart { index: 0, id, name }
            if id == "call_1" && name == "read_file"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StreamEvent::ToolCallArgsDelta { index: 0, arguments_delta }
            if arguments_delta == r#"{"path":"a.rs"}"#
    )));
}

#[test]
fn openai_responses_encrypted_content_chunked_signature_and_empty_thinking_skip() {
    // 1. Decoder extracts encrypted_content from response.output_item.done for reasoning items.
    let sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\",\"model\":\"o3\"}}\n\n",
        "event: response.output_item.done\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_0\",\"type\":\"reasoning\",\"summary\":[],\"encrypted_content\":\"enc_abc\"}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"model\":\"o3\",\"output\":[]}}\n\n"
    );
    let mut dec = StreamDecoder::new(WireProtocol::OpenAiResponses, "o3");
    let mut events = dec.feed_bytes(sse.as_bytes()).expect("feed");
    events.extend(dec.finish().expect("finish"));
    assert!(events.iter().any(|e| matches!(
        e,
        StreamEvent::ThinkingDelta { text, signature: Some(sig) }
            if text.is_empty() && sig == "enc_abc"
    )));

    // 2. Encoder skips empty ThinkingDelta and appends chunked signatures.
    let mut enc = StreamEncoder::new(WireProtocol::OpenAiResponses, "r2", "o3");
    let mut wire = Vec::new();
    wire.extend_from_slice(
        &enc.encode_event(&StreamEvent::ThinkingDelta {
            text: String::new(),
            signature: None,
        })
        .expect("empty thinking"),
    );
    assert!(wire.is_empty(), "empty ThinkingDelta must not emit a reasoning item");

    wire.extend_from_slice(
        &enc.encode_event(&StreamEvent::ThinkingDelta {
            text: "plan".to_string(),
            signature: None,
        })
        .expect("text"),
    );
    wire.extend_from_slice(
        &enc.encode_event(&StreamEvent::ThinkingDelta {
            text: String::new(),
            signature: Some("part1_".to_string()),
        })
        .expect("sig1"),
    );
    wire.extend_from_slice(
        &enc.encode_event(&StreamEvent::ThinkingDelta {
            text: String::new(),
            signature: Some("part2".to_string()),
        })
        .expect("sig2"),
    );
    wire.extend_from_slice(
        &enc.encode_event(&StreamEvent::MessageStop {
            stop_reason: StopReason::EndTurn,
            usage: None,
        })
        .expect("stop"),
    );

    let mut parser = SseParser::new();
    let frames = parser.push(&wire).expect("parse");
    let done_item = frames
        .iter()
        .filter(|f| f.event.as_deref() == Some("response.output_item.done"))
        .map(|f| serde_json::from_str::<Value>(&f.data).expect("json"))
        .find(|v| v["item"]["type"] == "reasoning")
        .expect("reasoning done item");
    assert_eq!(done_item["item"]["encrypted_content"], "part1_part2");
}

#[test]
fn gemini_thoughts_token_count_roundtrip_and_trailing_usage_after_finish_reason() {
    let usage = CanonicalUsage {
        input_tokens: 100,
        output_tokens: 70, // includes 20 reasoning tokens
        cache_read_tokens: 10,
        cache_write_tokens: 0,
        reasoning_tokens: 20,
    };
    let resp = CanonicalResponse {
        id: "gem_u1".to_string(),
        model: "gemini-2.5-pro".to_string(),
        parts: vec![ContentPart::Text {
            text: "ok".to_string(),
        }],
        stop_reason: StopReason::EndTurn,
        usage,
    };
    let encoded = encode_response(WireProtocol::Gemini, &resp).expect("enc");
    let v: Value = serde_json::from_slice(&encoded).expect("json");
    assert_eq!(v["usageMetadata"]["promptTokenCount"], 110);
    assert_eq!(v["usageMetadata"]["candidatesTokenCount"], 50);
    assert_eq!(v["usageMetadata"]["thoughtsTokenCount"], 20);
    assert_eq!(v["usageMetadata"]["totalTokenCount"], 180);

    let decoded = decode_response(WireProtocol::Gemini, &encoded, "gemini-2.5-pro").expect("dec");
    assert_eq!(decoded.usage, usage);

    // Trailing usage chunk arriving after finishReason must be merged into the single MessageStop.
    let sse = concat!(
        "data: {\"responseId\":\"g1\",\"modelVersion\":\"gemini-2.5-pro\",\"candidates\":[{\"index\":0,\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hello\"}]}}]}\n\n",
        "data: {\"responseId\":\"g1\",\"modelVersion\":\"gemini-2.5-pro\",\"candidates\":[{\"index\":0,\"finishReason\":\"STOP\"}]}\n\n",
        "data: {\"responseId\":\"g1\",\"modelVersion\":\"gemini-2.5-pro\",\"usageMetadata\":{\"promptTokenCount\":40,\"candidatesTokenCount\":12,\"thoughtsTokenCount\":8}}\n\n"
    );
    let mut dec = StreamDecoder::new(WireProtocol::Gemini, "gemini-2.5-pro");
    let mut events = dec.feed_bytes(sse.as_bytes()).expect("feed");
    events.extend(dec.finish().expect("finish"));

    let stops: Vec<&StreamEvent> = events
        .iter()
        .filter(|e| matches!(e, StreamEvent::MessageStop { .. }))
        .collect();
    assert_eq!(stops.len(), 1, "expected exactly one MessageStop");
    match stops[0] {
        StreamEvent::MessageStop {
            stop_reason,
            usage: Some(u),
        } => {
            assert_eq!(*stop_reason, StopReason::EndTurn);
            assert_eq!(u.input_tokens, 40);
            assert_eq!(u.output_tokens, 20);
            assert_eq!(u.reasoning_tokens, 8);
            assert_eq!(u.total_tokens(), 60);
        }
        other => panic!("unexpected stop event: {other:?}"),
    }
}
