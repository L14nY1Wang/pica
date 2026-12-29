//! Out-of-process JSON-RPC plugin provider candidate dispatch (non-streaming + SSE streaming).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use pica_core::{AppConfig, ModelInfo, ProviderConfig, RoutingGroup, WireProtocol};
use pica_plugin::{PluginChatMessage, PluginChatRequest, PluginStreamEvent};
use pica_proto::{
    encode_response, CanonicalMessage, CanonicalRequest, CanonicalUsage, ContentPart, Role,
    StopReason, StreamEvent,
};
use pica_redact::RedactionEngine;
use pica_router::{should_failover, RouteCandidate, RoutePlan};
use serde_json::{json, Value};

use crate::error::GatewayError;
use crate::proxy::stream::{spawn_sse_response, ResponseAccumulator, SseSource, SseStreamParams};
use crate::proxy::{
    attach_telemetry_headers, estimate_usage_cost, record_candidate_failure, record_route_success,
    record_usage, CandidateOutcome, UsageContext,
};
use crate::GatewayState;

pub(crate) type PluginTranslatedEvents = (Vec<StreamEvent>, Option<usize>);
pub(crate) type PluginEventError = (String, Option<u16>);

pub(crate) fn build_plugin_request(
    provider: &ProviderConfig,
    upstream_model_id: &str,
    canonical_req: &CanonicalRequest,
) -> PluginChatRequest {
    let messages = canonical_req
        .messages
        .iter()
        .map(canonical_message_to_plugin)
        .collect();
    let tools = canonical_req
        .tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect();
    let stop = if canonical_req.stop.is_empty() {
        None
    } else {
        Some(canonical_req.stop.clone())
    };
    let tool_choice = canonical_req
        .tool_choice
        .as_ref()
        .and_then(|tc| serde_json::to_value(tc).ok());
    let metadata = if canonical_req.metadata.is_empty() {
        None
    } else {
        let map: BTreeMap<String, String> = canonical_req
            .metadata
            .iter()
            .map(|(k, v)| {
                let s = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                (k.clone(), s)
            })
            .collect();
        Some(map)
    };

    PluginChatRequest {
        provider_id: provider.id.clone(),
        model: upstream_model_id.to_string(),
        system: canonical_req.system.clone(),
        messages,
        tools,
        stream: canonical_req.stream,
        max_tokens: canonical_req.max_tokens,
        temperature: canonical_req.temperature,
        top_p: canonical_req.top_p,
        stop,
        tool_choice,
        reasoning_effort: canonical_req.reasoning_effort.clone(),
        prompt_cache_key: canonical_req.prompt_cache_key.clone(),
        metadata,
    }
}

fn canonical_message_to_plugin(msg: &CanonicalMessage) -> PluginChatMessage {
    let role = match msg.role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
    .to_string();

    let content = if msg.parts.is_empty() {
        Value::String(String::new())
    } else if msg
        .parts
        .iter()
        .all(|p| matches!(p, ContentPart::Text { .. }))
    {
        let joined = msg
            .parts
            .iter()
            .filter_map(|p| match p {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        Value::String(joined)
    } else if msg.parts.len() == 1 {
        if let ContentPart::Text { text } = &msg.parts[0] {
            Value::String(text.clone())
        } else {
            serde_json::to_value(&msg.parts).unwrap_or(Value::Null)
        }
    } else {
        serde_json::to_value(&msg.parts).unwrap_or(Value::Null)
    };

    PluginChatMessage { role, content }
}

fn parse_plugin_stop_reason(raw: Option<&str>) -> StopReason {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("stop") | Some("end_turn") => StopReason::EndTurn,
        Some("length") | Some("max_tokens") => StopReason::MaxTokens,
        Some("tool_calls") | Some("tool_use") | Some("function_call") => StopReason::ToolUse,
        Some("stop_sequence") => StopReason::StopSequence,
        Some("content_filter") => StopReason::ContentFilter,
        Some(other) => StopReason::Other(other.to_string()),
    }
}

pub(crate) fn plugin_event_to_stream_events(
    ev: PluginStreamEvent,
    next_tool_idx: &mut usize,
) -> Result<PluginTranslatedEvents, PluginEventError> {
    match ev {
        PluginStreamEvent::TextDelta { text } => Ok((vec![StreamEvent::TextDelta { text }], None)),
        PluginStreamEvent::ThinkingDelta { text, signature } => {
            Ok((vec![StreamEvent::ThinkingDelta { text, signature }], None))
        }
        PluginStreamEvent::ToolCall {
            id,
            name,
            arguments,
        } => {
            let index = *next_tool_idx;
            *next_tool_idx += 1;
            if arguments.is_null() {
                return Ok((vec![StreamEvent::ToolCallStart { index, id, name }], None));
            }
            let args_json = serde_json::to_string(&arguments).map_err(|e| {
                (
                    format!("failed to serialize plugin tool arguments: {e}"),
                    None,
                )
            })?;
            Ok((
                vec![
                    StreamEvent::ToolCallStart { index, id, name },
                    StreamEvent::ToolCallArgsDelta {
                        index,
                        arguments_delta: args_json,
                    },
                ],
                Some(index),
            ))
        }
        PluginStreamEvent::ToolCallArgsDelta { index, delta } => Ok((
            vec![StreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta: delta,
            }],
            None,
        )),
        PluginStreamEvent::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
        } => Ok((
            vec![StreamEvent::UsageDelta {
                usage: CanonicalUsage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    reasoning_tokens,
                },
            }],
            None,
        )),
        PluginStreamEvent::Done { stop_reason } => Ok((
            vec![StreamEvent::MessageStop {
                stop_reason: parse_plugin_stop_reason(stop_reason.as_deref()),
                usage: None,
            }],
            None,
        )),
        PluginStreamEvent::Error {
            message,
            status_code,
        } => Err((message, status_code)),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn try_plugin_candidate(
    state: &Arc<GatewayState>,
    cfg: &AppConfig,
    provider: &ProviderConfig,
    plugin_id: &str,
    candidate: &RouteCandidate,
    group_cfg: &Option<RoutingGroup>,
    plan: &RoutePlan,
    member_max_rpm: Option<u32>,
    force_bypass_rpm: bool,
    gateway_timeout_secs: u64,
    model_info: &Option<ModelInfo>,
    canonical_req: &CanonicalRequest,
    in_proto: WireProtocol,
    req_id: &str,
    session_fp: &str,
    redaction_fp: &str,
    client_key_id: &Option<String>,
    agent_id: &Option<String>,
    redactor_engine: Option<Arc<RedactionEngine>>,
    redaction_active: bool,
    redacted_count: u32,
    request_started: Instant,
    request_ts: DateTime<Utc>,
) -> CandidateOutcome {
    let entry = cfg.find_plugin(plugin_id).filter(|p| p.enabled).cloned();
    let Some(entry) = entry else {
        record_candidate_failure(
            &state.router,
            candidate,
            Some(503),
            None,
            plan,
            Utc::now(),
        );
        return CandidateOutcome::Skip(GatewayError::BadGateway(format!(
            "plugin '{plugin_id}' is missing or disabled"
        )));
    };

    let key_max_rpm = candidate
        .key_ref
        .as_deref()
        .and_then(|kr| provider.find_key_entry(kr))
        .and_then(|e| e.max_rpm);

    let upstream_model_id = model_info
        .as_ref()
        .map(|m| m.effective_upstream_id().to_string())
        .unwrap_or_else(|| candidate.model_id.clone());
    let plugin_req = build_plugin_request(provider, &upstream_model_id, canonical_req);
    let timeout_secs = provider.timeout_secs.unwrap_or(gateway_timeout_secs).max(1);
    let idle_timeout = Duration::from_secs(timeout_secs);

    if !force_bypass_rpm {
        if !state
            .router
            .try_acquire_rpm(candidate, member_max_rpm, key_max_rpm, Utc::now())
        {
            return CandidateOutcome::RpmThrottled;
        }
    } else {
        state.router.record_request(candidate, Utc::now());
    }

    let plugin_rx = match state
        .plugins
        .send_chat_stream_with_timeout(&entry, &plugin_req, idle_timeout)
        .await
    {
        Ok(rx) => rx,
        Err(err) => {
            record_candidate_failure(
                &state.router,
                candidate,
                Some(502),
                None,
                plan,
                Utc::now(),
            );
            return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                "plugin '{plugin_id}' failed to start: {err}"
            )));
        }
    };

    if !canonical_req.stream {
        let mut acc = ResponseAccumulator::new(
            req_id.to_string(),
            canonical_req.model.clone(),
            redactor_engine,
            redaction_active,
            redaction_fp.to_string(),
        );
        let mut next_tool_idx = 0usize;
        let mut plugin_err: Option<(String, Option<u16>)> = None;
        let mut plugin_rx = plugin_rx;

        while let Some(item) = plugin_rx.recv().await {
            match item {
                Ok(pev) => match plugin_event_to_stream_events(pev, &mut next_tool_idx) {
                    Ok((events, tool_idx)) => {
                        for ev in events {
                            if let Err(limit_err) = acc.push_event(ev) {
                                plugin_err = Some((limit_err, Some(502)));
                                break;
                            }
                        }
                        if plugin_err.is_some() {
                            break;
                        }
                        if let Some(idx) = tool_idx {
                            if let Err(limit_err) = acc.flush_tool(idx) {
                                plugin_err = Some((limit_err, Some(502)));
                                break;
                            }
                        }
                    }
                    Err((msg, status_code)) => {
                        plugin_err = Some((msg, status_code));
                        break;
                    }
                },
                Err(err) => {
                    plugin_err = Some((err.to_string(), None));
                    break;
                }
            }
        }

        if let Some((err_msg, status_code)) = plugin_err {
            if let Some(code) = status_code {
                if !should_failover(Some(code), &plan.failover_on_statuses) {
                    let mapped = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
                    record_usage(
                        state,
                        UsageContext {
                            req_id,
                            ts: request_ts,
                            client_key_id: client_key_id.clone(),
                            provider_id: &candidate.provider_id,
                            model_id: &candidate.model_id,
                            group_id: candidate.group_id.clone(),
                            agent_id: agent_id.clone(),
                            in_proto,
                            redacted_count,
                            streamed: false,
                            request_started,
                        },
                        code,
                        CanonicalUsage::default(),
                        0.0,
                        None,
                        Some("plugin_error"),
                    )
                    .await;
                    return CandidateOutcome::Fatal(GatewayError::upstream(
                        mapped, err_msg, None, None,
                    ));
                }
            }
            record_candidate_failure(
                &state.router,
                candidate,
                status_code.or(Some(502)),
                None,
                plan,
                Utc::now(),
            );
            let err = if status_code == Some(429) {
                GatewayError::upstream(StatusCode::TOO_MANY_REQUESTS, err_msg, None, None)
            } else {
                GatewayError::BadGateway(format!("plugin '{plugin_id}' stream failed: {err_msg}"))
            };
            return CandidateOutcome::Retry(err);
        }

        let canonical_resp = match acc.finish() {
            Ok(r) => r,
            Err(limit_err) => {
                record_candidate_failure(
                    &state.router,
                    candidate,
                    Some(502),
                    None,
                    plan,
                    Utc::now(),
                );
                return CandidateOutcome::Retry(GatewayError::BadGateway(limit_err));
            }
        };

        // Encode downstream response BEFORE recording route success & usage.
        let encoded = match encode_response(in_proto, &canonical_resp) {
            Ok(b) => b,
            Err(err) => {
                record_candidate_failure(
                    &state.router,
                    candidate,
                    Some(502),
                    None,
                    plan,
                    Utc::now(),
                );
                return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                    "failed to encode downstream response: {err}"
                )));
            }
        };

        let cost_usd = estimate_usage_cost(model_info.as_ref(), &canonical_resp.usage);
        record_route_success(
            &state.router,
            candidate,
            group_cfg.as_ref(),
            session_fp,
            &canonical_resp.usage,
            Utc::now(),
        );
        record_usage(
            state,
            UsageContext {
                req_id,
                ts: request_ts,
                client_key_id: client_key_id.clone(),
                provider_id: &candidate.provider_id,
                model_id: &candidate.model_id,
                group_id: candidate.group_id.clone(),
                agent_id: agent_id.clone(),
                in_proto,
                redacted_count,
                streamed: false,
                request_started,
            },
            200,
            canonical_resp.usage,
            cost_usd,
            None,
            None,
        )
        .await;

        let mut response = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(encoded))
            .unwrap_or_else(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "failed to build response" })),
                )
                    .into_response()
            });
        attach_telemetry_headers(
            &mut response,
            &candidate.provider_id,
            &candidate.model_id,
            req_id,
            candidate.group_id.as_deref(),
        );
        return CandidateOutcome::Done(response);
    }

    // Streaming plugin path.
    let response = spawn_sse_response(SseStreamParams {
        state: Arc::clone(state),
        source: SseSource::Plugin {
            rx: plugin_rx,
            next_tool_idx: 0,
        },
        timeout_secs,
        in_proto,
        candidate: candidate.clone(),
        group_cfg: group_cfg.clone(),
        model_info: model_info.clone(),
        requested_model: canonical_req.model.clone(),
        client_key_id: client_key_id.clone(),
        agent_id: agent_id.clone(),
        session_fp: session_fp.to_string(),
        redaction_fp: redaction_fp.to_string(),
        req_id: req_id.to_string(),
        redactor_engine,
        redaction_active,
        redacted_count,
        request_started,
        request_ts,
    });

    CandidateOutcome::Done(response)
}
