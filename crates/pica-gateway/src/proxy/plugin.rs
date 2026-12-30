//! Out-of-process JSON-RPC plugin provider candidate dispatch (non-streaming + SSE streaming).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{header, StatusCode};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use pica_core::{AppConfig, ModelInfo, PluginEntry, ProviderConfig, RoutingGroup, WireProtocol};
use pica_plugin::{
    PluginChatMessage, PluginChatRequest, PluginError, PluginHttpFetchRequest,
    PluginHttpStreamEvent, PluginStreamEvent,
};
use pica_proto::{
    encode_request, extract_upstream_error_details, upstream_path, CanonicalMessage,
    CanonicalRequest, CanonicalUsage, ContentPart, Role, StopReason, StreamDecoder, StreamEvent,
};
use pica_redact::RedactionEngine;
use pica_router::{parse_retry_after_secs, should_failover, RouteCandidate, RoutePlan};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::error::GatewayError;
use crate::proxy::http::{
    finalize_canonical_response, finalize_non_stream_body, handle_upstream_error_outcome,
    ingest_ratelimit_headers, UpstreamErrorInfo,
};
use crate::proxy::stream::{spawn_sse_response, ResponseAccumulator, SseSource, SseStreamParams};
use crate::proxy::{record_candidate_failure, CandidateOutcome, UsageContext};
use crate::transport::{
    apply_extra_query_params, build_outbound_headers, MAX_NON_STREAM_RESPONSE_BYTES,
};
use crate::GatewayState;

const MAX_UPSTREAM_ERROR_SNIPPET_BYTES: usize = 4096;
const MAX_UPSTREAM_ERROR_DRAIN_BYTES: usize = 64 * 1024;
const PLUGIN_LOCAL_SENTINEL_BASE_URL: &str = "https://plugin.local";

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

    let manifest = match state.plugins.manifest(&entry).await {
        Ok(m) => m,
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
                "plugin '{plugin_id}' manifest probe failed: {err}"
            )));
        }
    };

    if manifest.supports_http_fetch {
        return try_plugin_http_fetch_candidate(
            state,
            provider,
            plugin_id,
            &entry,
            candidate,
            group_cfg,
            plan,
            member_max_rpm,
            key_max_rpm,
            force_bypass_rpm,
            gateway_timeout_secs,
            model_info,
            canonical_req,
            in_proto,
            req_id,
            session_fp,
            redaction_fp,
            client_key_id,
            agent_id,
            redactor_engine,
            redaction_active,
            redacted_count,
            request_started,
            request_ts,
        )
        .await;
    }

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
            let valid_status = status_code.filter(|c| (100..=599).contains(c));
            let is_direct_msg = valid_status == Some(429)
                || valid_status.is_some_and(|c| !should_failover(Some(c), &plan.failover_on_statuses));
            let formatted_msg = if is_direct_msg {
                err_msg
            } else {
                format!("plugin '{plugin_id}' stream failed: {err_msg}")
            };
            return handle_upstream_error_outcome(
                state,
                candidate,
                plan,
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
                UpstreamErrorInfo {
                    status_code: valid_status,
                    retry_after_secs: None,
                    message: Some(formatted_msg),
                    error_type: None,
                    error_code: None,
                    error_kind: "plugin_error",
                },
            )
            .await;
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

        return finalize_canonical_response(
            state,
            candidate,
            group_cfg.as_ref(),
            plan,
            model_info.as_ref(),
            canonical_resp,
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
            session_fp,
        )
        .await;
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

/// Encodes a canonical request into a [`PluginHttpFetchRequest`] without Vault credentials,
/// returning `(fetch_req, resolved_url)`.
///
/// Omits `timeout_ms` on streaming requests so `PluginHost`'s per-chunk idle timeout governs
/// long-lived streams uniformly without bridges hard-aborting active streams.
pub(crate) fn build_plugin_http_fetch_request(
    provider: &ProviderConfig,
    upstream_model_id: &str,
    canonical_req: &CanonicalRequest,
    timeout_secs: u64,
) -> Result<(PluginHttpFetchRequest, String), GatewayError> {
    let mut upstream_req = canonical_req.clone();
    upstream_req.model = upstream_model_id.to_string();

    let upstream_body = encode_request(provider.protocol, &upstream_req).map_err(|err| {
        GatewayError::BadRequest(format!("failed to encode upstream request: {err}"))
    })?;

    let effective_base_url = if provider.base_url.trim().is_empty() {
        PLUGIN_LOCAL_SENTINEL_BASE_URL
    } else {
        provider.base_url.trim()
    };
    let raw_url = upstream_path(
        provider.protocol,
        effective_base_url,
        upstream_model_id,
        upstream_req.stream,
    )
    .map_err(|err| GatewayError::BadRequest(format!("invalid upstream model path: {err}")))?;
    let url = apply_extra_query_params(&raw_url, &provider.extra_query_params);

    // Unconditionally pass `api_key = None` so `pica` Vault secrets never enter
    // `PluginHttpFetchRequest.headers`.
    let req_headers_map = build_outbound_headers(
        provider,
        None,
        &[
            (header::CONTENT_TYPE, "application/json"),
            (
                header::ACCEPT,
                if upstream_req.stream {
                    "text/event-stream"
                } else {
                    "application/json"
                },
            ),
        ],
    );
    let mut headers = BTreeMap::new();
    for (name, val) in &req_headers_map {
        if let Ok(v) = val.to_str() {
            headers.insert(name.as_str().to_string(), v.to_string());
        }
    }

    let fetch_req = PluginHttpFetchRequest {
        provider_id: provider.id.clone(),
        model: upstream_model_id.to_string(),
        method: "POST".to_string(),
        url: url.clone(),
        headers,
        body_base64: base64::engine::general_purpose::STANDARD.encode(&upstream_body),
        stream: upstream_req.stream,
        timeout_ms: (!upstream_req.stream).then_some(timeout_secs.saturating_mul(1000)),
    };
    Ok((fetch_req, url))
}

/// Drains non-2xx error body frames from a plugin `http.fetch` stream up to
/// [`MAX_UPSTREAM_ERROR_DRAIN_BYTES`] (64 KiB) so healthy pooled workers reach `End`/`Error`
/// cleanly, while storing at most [`MAX_UPSTREAM_ERROR_SNIPPET_BYTES`] (4 KiB) for error parsing.
async fn drain_plugin_http_error_body(
    plugin_rx: &mut mpsc::Receiver<Result<PluginHttpStreamEvent, PluginError>>,
) -> (Vec<u8>, Option<String>) {
    let mut err_bytes = Vec::new();
    let mut drained_bytes: usize = 0;
    let mut stream_err_msg: Option<String> = None;
    loop {
        match plugin_rx.recv().await {
            Some(Ok(PluginHttpStreamEvent::BodyChunk { data_base64 })) => {
                if let Ok(bytes) =
                    base64::engine::general_purpose::STANDARD.decode(data_base64.as_bytes())
                {
                    drained_bytes = drained_bytes.saturating_add(bytes.len().max(1));
                    if err_bytes.len() < MAX_UPSTREAM_ERROR_SNIPPET_BYTES {
                        let remaining = MAX_UPSTREAM_ERROR_SNIPPET_BYTES - err_bytes.len();
                        err_bytes.extend_from_slice(&bytes[..bytes.len().min(remaining)]);
                    }
                } else {
                    drained_bytes = drained_bytes.saturating_add(data_base64.len().max(1));
                }
                if drained_bytes > MAX_UPSTREAM_ERROR_DRAIN_BYTES {
                    break;
                }
            }
            Some(Ok(PluginHttpStreamEvent::End)) | None => break,
            Some(Ok(PluginHttpStreamEvent::Error { message, .. })) => {
                stream_err_msg = Some(message);
                break;
            }
            Some(Ok(PluginHttpStreamEvent::Head { .. })) => break,
            Some(Err(err)) => {
                stream_err_msg = Some(err.to_string());
                break;
            }
        }
    }
    (err_bytes, stream_err_msg)
}

#[allow(clippy::too_many_arguments)]
async fn try_plugin_http_fetch_candidate(
    state: &Arc<GatewayState>,
    provider: &ProviderConfig,
    plugin_id: &str,
    entry: &PluginEntry,
    candidate: &RouteCandidate,
    group_cfg: &Option<RoutingGroup>,
    plan: &RoutePlan,
    member_max_rpm: Option<u32>,
    key_max_rpm: Option<u32>,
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
    let upstream_model_id = model_info
        .as_ref()
        .map(|m| m.effective_upstream_id().to_string())
        .unwrap_or_else(|| candidate.model_id.clone());

    let timeout_secs = provider.timeout_secs.unwrap_or(gateway_timeout_secs).max(1);
    let idle_timeout = Duration::from_secs(timeout_secs);
    let (fetch_req, _url) =
        match build_plugin_http_fetch_request(provider, &upstream_model_id, canonical_req, timeout_secs)
        {
            Ok(built) => built,
            Err(err) => return CandidateOutcome::Fatal(err),
        };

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

    let mut plugin_rx = match state
        .plugins
        .http_fetch_stream_with_timeout(entry, &fetch_req, idle_timeout)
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
                "plugin '{plugin_id}' http.fetch failed to start: {err}"
            )));
        }
    };

    // Await initial `Head { status, headers }` BEFORE spawning SSE.
    let (status_u16, head_headers) = match plugin_rx.recv().await {
        Some(Ok(PluginHttpStreamEvent::Head { status, headers })) => (status, headers),
        Some(Ok(PluginHttpStreamEvent::Error {
            message,
            status_code,
        })) => {
            let valid_status = status_code.filter(|c| (100..=599).contains(c));
            return handle_upstream_error_outcome(
                state,
                candidate,
                plan,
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
                    streamed: canonical_req.stream,
                    request_started,
                },
                UpstreamErrorInfo {
                    status_code: valid_status,
                    retry_after_secs: None,
                    message: Some(message),
                    error_type: None,
                    error_code: None,
                    error_kind: "plugin_error",
                },
            )
            .await;
        }
        Some(Ok(_)) => {
            record_candidate_failure(
                &state.router,
                candidate,
                Some(502),
                None,
                plan,
                Utc::now(),
            );
            return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                "plugin '{plugin_id}' http.fetch protocol error: expected initial head frame"
            )));
        }
        Some(Err(err)) => {
            record_candidate_failure(
                &state.router,
                candidate,
                Some(502),
                None,
                plan,
                Utc::now(),
            );
            return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                "plugin '{plugin_id}' http.fetch failed: {err}"
            )));
        }
        None => {
            record_candidate_failure(
                &state.router,
                candidate,
                Some(502),
                None,
                plan,
                Utc::now(),
            );
            return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                "plugin '{plugin_id}' http.fetch ended without head frame"
            )));
        }
    };

    let now = Utc::now();
    let header_pairs: Vec<(String, String)> = head_headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    ingest_ratelimit_headers(state, &candidate.member_key, &header_pairs, now).await;

    let status_ok = StatusCode::from_u16(status_u16).is_ok_and(|s| s.is_success());
    if !status_ok {
        let retry_after_secs = head_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
            .and_then(|(_, raw)| parse_retry_after_secs(raw, now));

        let (err_bytes, stream_err_msg) = drain_plugin_http_error_body(&mut plugin_rx).await;

        let restore = |text: String| -> String {
            if redaction_active {
                redactor_engine
                    .as_ref()
                    .map(|e| e.restore_text(redaction_fp, &text))
                    .unwrap_or(text)
            } else {
                text
            }
        };
        let (upstream_msg, upstream_type, upstream_code) =
            match extract_upstream_error_details(&err_bytes) {
                Some((msg, et, ec)) => (Some(restore(msg)), et, ec),
                None => (stream_err_msg.map(restore), None, None),
            };

        return handle_upstream_error_outcome(
            state,
            candidate,
            plan,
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
                streamed: canonical_req.stream,
                request_started,
            },
            UpstreamErrorInfo {
                status_code: Some(status_u16),
                retry_after_secs,
                message: upstream_msg,
                error_type: upstream_type,
                error_code: upstream_code,
                error_kind: "upstream_error",
            },
        )
        .await;
    }

    if !canonical_req.stream {
        let mut body_bytes = Vec::new();
        while let Some(item) = plugin_rx.recv().await {
            match item {
                Ok(PluginHttpStreamEvent::BodyChunk { data_base64 }) => {
                    let bytes = match base64::engine::general_purpose::STANDARD
                        .decode(data_base64.as_bytes())
                    {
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
                                "plugin '{plugin_id}' http.fetch invalid base64 body chunk: {err}"
                            )));
                        }
                    };
                    if body_bytes.len().saturating_add(bytes.len()) > MAX_NON_STREAM_RESPONSE_BYTES
                    {
                        record_candidate_failure(
                            &state.router,
                            candidate,
                            Some(502),
                            None,
                            plan,
                            Utc::now(),
                        );
                        return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                            "plugin '{plugin_id}' http.fetch response exceeded {MAX_NON_STREAM_RESPONSE_BYTES} bytes limit"
                        )));
                    }
                    body_bytes.extend_from_slice(&bytes);
                }
                Ok(PluginHttpStreamEvent::End) => break,
                Ok(PluginHttpStreamEvent::Error {
                    message,
                    status_code,
                }) => {
                    let code = status_code
                        .filter(|c| (100..=599).contains(c))
                        .unwrap_or(502);
                    record_candidate_failure(
                        &state.router,
                        candidate,
                        Some(code),
                        None,
                        plan,
                        Utc::now(),
                    );
                    return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                        "plugin '{plugin_id}' http.fetch stream failed: {message}"
                    )));
                }
                Ok(PluginHttpStreamEvent::Head { .. }) => {
                    record_candidate_failure(
                        &state.router,
                        candidate,
                        Some(502),
                        None,
                        plan,
                        Utc::now(),
                    );
                    return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                        "plugin '{plugin_id}' http.fetch protocol error: duplicate head frame"
                    )));
                }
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
                        "plugin '{plugin_id}' http.fetch failed: {err}"
                    )));
                }
            }
        }

        return finalize_non_stream_body(
            state,
            provider.protocol,
            "plugin http.fetch response",
            &body_bytes,
            candidate,
            group_cfg.as_ref(),
            plan,
            model_info.as_ref(),
            redactor_engine.as_deref(),
            redaction_active,
            redaction_fp,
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
            session_fp,
        )
        .await;
    }

    // Streaming plugin http.fetch path.
    let response = spawn_sse_response(SseStreamParams {
        state: Arc::clone(state),
        source: SseSource::PluginHttp {
            rx: plugin_rx,
            decoder: Box::new(StreamDecoder::new(
                provider.protocol,
                candidate.model_id.clone(),
            )),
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

#[cfg(test)]
mod tests {
    use super::*;
    use pica_core::{
        AppPaths, LocalAuthManager, MemorySecretStore, ProviderKind, ProxyMode, UsageDb,
    };

    fn sample_plugin_provider(base_url: &str) -> ProviderConfig {
        ProviderConfig {
            id: "plug-prov".to_string(),
            name: "Plugin Provider".to_string(),
            kind: ProviderKind::Plugin {
                plugin_id: "mock-plugin".to_string(),
            },
            protocol: WireProtocol::Anthropic,
            base_url: base_url.to_string(),
            models: Vec::new(),
            key_refs: Vec::new(),
            keys: Vec::new(),
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::Inherit,
            key_strategy: pica_core::RoutingStrategy::Order,
            timeout_secs: None,
            icon_url: None,
            extra_headers: BTreeMap::new(),
            extra_query_params: BTreeMap::new(),
            skip_redaction: None,
        }
    }

    #[test]
    fn build_plugin_http_fetch_request_omits_timeout_for_streams_and_sets_for_unary() {
        let provider = sample_plugin_provider("");
        let mut req = CanonicalRequest {
            model: "claude-sonnet".to_string(),
            messages: vec![CanonicalMessage::user_text("hello")],
            max_tokens: Some(64),
            stream: true,
            ..CanonicalRequest::default()
        };

        let (stream_fetch, stream_url) =
            build_plugin_http_fetch_request(&provider, "claude-sonnet", &req, 45)
                .expect("stream fetch");
        assert_eq!(stream_fetch.timeout_ms, None);
        assert!(stream_fetch.stream);
        assert_eq!(stream_fetch.url, stream_url);
        assert!(stream_url.starts_with(PLUGIN_LOCAL_SENTINEL_BASE_URL));
        assert_eq!(
            stream_fetch.headers.get("accept").map(String::as_str),
            Some("text/event-stream")
        );
        assert!(!stream_fetch.headers.contains_key("authorization"));
        assert!(!stream_fetch.headers.contains_key("x-api-key"));

        req.stream = false;
        let (unary_fetch, _) =
            build_plugin_http_fetch_request(&provider, "claude-sonnet", &req, 45)
                .expect("unary fetch");
        assert_eq!(unary_fetch.timeout_ms, Some(45_000));
        assert!(!unary_fetch.stream);
        assert_eq!(
            unary_fetch.headers.get("accept").map(String::as_str),
            Some("application/json")
        );
    }

    #[tokio::test]
    async fn drain_plugin_http_error_body_reaches_end_past_4k_and_caps_at_64k() {
        // 1. 12 KiB error body (> 4 KiB snippet cap, < 64 KiB drain cap):
        //    must drain through `End` while retaining only first 4 KiB in err_bytes.
        let (tx, mut rx) = mpsc::channel(16);
        let chunk_4k = base64::engine::general_purpose::STANDARD.encode(vec![b'x'; 4096]);
        let sender = tokio::spawn(async move {
            for _ in 0..3 {
                tx.send(Ok(PluginHttpStreamEvent::BodyChunk {
                    data_base64: chunk_4k.clone(),
                }))
                .await
                .expect("send chunk");
            }
            tx.send(Ok(PluginHttpStreamEvent::End))
                .await
                .expect("send End must succeed without early drop");
        });

        let (err_bytes, stream_err) = drain_plugin_http_error_body(&mut rx).await;
        sender.await.expect("sender finished cleanly");
        assert_eq!(err_bytes.len(), MAX_UPSTREAM_ERROR_SNIPPET_BYTES);
        assert_eq!(stream_err, None);

        // 2. > 64 KiB body stops draining at the safety cap.
        let (tx2, mut rx2) = mpsc::channel(64);
        let chunk_16k = base64::engine::general_purpose::STANDARD.encode(vec![b'y'; 16 * 1024]);
        for _ in 0..10 {
            let _ = tx2.try_send(Ok(PluginHttpStreamEvent::BodyChunk {
                data_base64: chunk_16k.clone(),
            }));
        }
        let (err_bytes2, _) = drain_plugin_http_error_body(&mut rx2).await;
        assert_eq!(err_bytes2.len(), MAX_UPSTREAM_ERROR_SNIPPET_BYTES);
        // Remaining chunks were not drained past the 64 KiB cap.
        assert!(rx2.try_recv().is_ok());
    }

    #[tokio::test]
    async fn handle_upstream_error_outcome_filters_invalid_status_codes_for_failover_and_usage() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        let db = Arc::new(UsageDb::open_in_memory().expect("db"));
        let state = GatewayState::new_custom(
            paths,
            home,
            AppConfig::default(),
            Arc::new(MemorySecretStore::new()),
            Arc::new(
                LocalAuthManager::from_key("pica-local-errtest0123456789abcdef").expect("auth"),
            ),
            Arc::clone(&db),
        )
        .expect("state");

        let candidate = RouteCandidate {
            provider_id: "plug-prov".to_string(),
            model_id: "claude-sonnet".to_string(),
            key_ref: None,
            member_key: "plug-prov:claude-sonnet".to_string(),
            group_id: Some("g".to_string()),
            reason: "order".to_string(),
            cooldown_secs: None,
        };
        let plan = RoutePlan::direct(vec![candidate.clone()]);

        for invalid_code in [0u16, 99u16, 600u16, 9999u16] {
            let outcome = handle_upstream_error_outcome(
                &state,
                &candidate,
                &plan,
                UsageContext {
                    req_id: "req-invalid",
                    ts: Utc::now(),
                    client_key_id: None,
                    provider_id: &candidate.provider_id,
                    model_id: &candidate.model_id,
                    group_id: candidate.group_id.clone(),
                    agent_id: None,
                    in_proto: WireProtocol::OpenAiChat,
                    redacted_count: 0,
                    streamed: false,
                    request_started: Instant::now(),
                },
                UpstreamErrorInfo {
                    status_code: Some(invalid_code),
                    retry_after_secs: None,
                    message: Some("plugin error".to_string()),
                    error_type: None,
                    error_code: None,
                    error_kind: "plugin_error",
                },
            )
            .await;

            assert!(
                matches!(outcome, CandidateOutcome::Retry(ref e) if e.status_code() == StatusCode::BAD_GATEWAY),
                "invalid status {invalid_code} must trigger Retry(502), not Fatal"
            );
        }

        assert!(
            db.recent_requests(10).expect("recent").is_empty(),
            "invalid status codes must not pollute usage.db"
        );
    }
}
