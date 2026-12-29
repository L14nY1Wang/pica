//! Unified streaming SSE pump, shared `EventRestorer`, `StreamTransform`, and
//! bounded non-streaming `ResponseAccumulator`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use pica_core::{ModelInfo, RoutingGroup, WireProtocol};
use pica_plugin::{PluginHttpStreamEvent, PluginStreamEvent};
use pica_proto::{
    CanonicalResponse, CanonicalUsage, ContentPart, StopReason, StreamDecoder, StreamEncoder,
    StreamEvent,
};
use pica_redact::{RedactionEngine, StreamRestorer};
use pica_router::RouteCandidate;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::proxy::plugin::plugin_event_to_stream_events;
use crate::proxy::{
    attach_telemetry_headers, estimate_usage_cost, record_route_success, record_stream_failure,
    record_usage, UsageContext,
};
use crate::transport::MAX_NON_STREAM_RESPONSE_BYTES;
use crate::GatewayState;

const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Upstream event source feeding the unified SSE pump.
pub(crate) enum SseSource {
    Http {
        bytes_stream: std::pin::Pin<
            Box<dyn futures_util::Stream<Item = reqwest::Result<Bytes>> + Send + 'static>,
        >,
        decoder: Box<StreamDecoder>,
    },
    Plugin {
        rx: mpsc::Receiver<pica_plugin::Result<PluginStreamEvent>>,
        next_tool_idx: usize,
    },
    PluginHttp {
        rx: mpsc::Receiver<pica_plugin::Result<PluginHttpStreamEvent>>,
        decoder: Box<StreamDecoder>,
    },
}

/// Parameters required to spawn and account for one SSE streaming response.
pub(crate) struct SseStreamParams {
    pub state: Arc<GatewayState>,
    pub source: SseSource,
    pub timeout_secs: u64,
    pub in_proto: WireProtocol,
    pub candidate: RouteCandidate,
    pub group_cfg: Option<RoutingGroup>,
    pub model_info: Option<ModelInfo>,
    pub requested_model: String,
    pub client_key_id: Option<String>,
    pub agent_id: Option<String>,
    pub session_fp: String,
    pub redaction_fp: String,
    pub req_id: String,
    pub redactor_engine: Option<Arc<RedactionEngine>>,
    pub redaction_active: bool,
    pub redacted_count: u32,
    pub request_started: Instant,
    pub request_ts: DateTime<Utc>,
}

/// Spawns the background SSE pump task and builds the downstream `text/event-stream` HTTP response
/// with telemetry headers attached.
pub(crate) fn spawn_sse_response(params: SseStreamParams) -> Response {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    let provider_id = params.candidate.provider_id.clone();
    let model_id = params.candidate.model_id.clone();
    let req_id = params.req_id.clone();
    let group_id = params.candidate.group_id.clone();

    tokio::spawn(async move {
        run_sse_pump(tx, params).await;
    });

    let stream_body = Body::from_stream(ReceiverStream::new(rx));
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(stream_body)
        .unwrap_or_else(|_| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": "failed to build stream response" })),
            )
                .into_response()
        });
    attach_telemetry_headers(
        &mut response,
        &provider_id,
        &model_id,
        &req_id,
        group_id.as_deref(),
    );
    response
}

enum PumpError {
    /// HTTP upstream emitted a `StreamEvent::Error` that was already forwarded downstream once.
    ForwardedUpstreamError,
    /// Transport, decoder, timeout, or plugin error that needs a downstream `StreamEvent::Error`.
    StreamFailure {
        status_code: Option<u16>,
        message: String,
        error_kind: &'static str,
    },
}

enum SourceStep {
    Events {
        events: Vec<StreamEvent>,
        flush_tool_idx: Option<usize>,
    },
    Error {
        status_code: Option<u16>,
        message: String,
        error_kind: &'static str,
    },
    Eof,
}

async fn next_source_step(source: &mut SseSource) -> SourceStep {
    match source {
        SseSource::Http {
            bytes_stream,
            decoder,
        } => match bytes_stream.next().await {
            None => SourceStep::Eof,
            Some(Ok(chunk)) => match decoder.feed_bytes(&chunk) {
                Ok(events) => SourceStep::Events {
                    events,
                    flush_tool_idx: None,
                },
                Err(err) => SourceStep::Error {
                    status_code: Some(502),
                    message: format!("upstream stream error: {err}"),
                    error_kind: "stream_error",
                },
            },
            Some(Err(_)) => SourceStep::Error {
                status_code: Some(502),
                message: "upstream stream error: upstream stream transport error".to_string(),
                error_kind: "stream_error",
            },
        },
        SseSource::Plugin { rx, next_tool_idx } => match rx.recv().await {
            None => SourceStep::Eof,
            Some(Ok(pev)) => match plugin_event_to_stream_events(pev, next_tool_idx) {
                Ok((events, flush_tool_idx)) => SourceStep::Events {
                    events,
                    flush_tool_idx,
                },
                Err((msg, status_code)) => SourceStep::Error {
                    status_code,
                    message: format!("plugin stream error: {msg}"),
                    error_kind: "plugin_error",
                },
            },
            Some(Err(err)) => SourceStep::Error {
                status_code: None,
                message: format!("plugin stream error: {err}"),
                error_kind: "plugin_error",
            },
        },
        SseSource::PluginHttp { rx, decoder } => match rx.recv().await {
            None | Some(Ok(PluginHttpStreamEvent::End)) => SourceStep::Eof,
            Some(Ok(PluginHttpStreamEvent::BodyChunk { data_base64 })) => {
                match base64::engine::general_purpose::STANDARD.decode(data_base64.as_bytes()) {
                    Ok(bytes) => match decoder.feed_bytes(&bytes) {
                        Ok(events) => SourceStep::Events {
                            events,
                            flush_tool_idx: None,
                        },
                        Err(err) => SourceStep::Error {
                            status_code: Some(502),
                            message: format!("plugin http stream decode error: {err}"),
                            error_kind: "plugin_error",
                        },
                    },
                    Err(err) => SourceStep::Error {
                        status_code: Some(502),
                        message: format!("plugin http stream invalid base64: {err}"),
                        error_kind: "plugin_error",
                    },
                }
            }
            Some(Ok(PluginHttpStreamEvent::Error {
                message,
                status_code,
            })) => SourceStep::Error {
                status_code,
                message: format!("plugin http stream error: {message}"),
                error_kind: "plugin_error",
            },
            Some(Ok(PluginHttpStreamEvent::Head { .. })) => SourceStep::Error {
                status_code: Some(502),
                message: "plugin http stream error: unexpected head frame".to_string(),
                error_kind: "plugin_error",
            },
            Some(Err(err)) => SourceStep::Error {
                status_code: None,
                message: format!("plugin http stream error: {err}"),
                error_kind: "plugin_error",
            },
        },
    }
}

async fn run_sse_pump(
    tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
    mut params: SseStreamParams,
) {
    let mut transform = StreamTransform::new(
        StreamEncoder::new(
            params.in_proto,
            params.req_id.clone(),
            params.requested_model.clone(),
        ),
        params.redactor_engine.take(),
        params.redaction_active,
        params.redaction_fp.clone(),
    );

    let idle_timeout = Duration::from_secs(params.timeout_secs.max(1));
    let idle_sleep = tokio::time::sleep(idle_timeout);
    tokio::pin!(idle_sleep);
    let mut keepalive = tokio::time::interval(SSE_KEEPALIVE_INTERVAL);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    keepalive.tick().await; // consume immediate initial tick

    let is_plugin = matches!(
        params.source,
        SseSource::Plugin { .. } | SseSource::PluginHttp { .. }
    );
    let mut ttft_ms: Option<u64> = None;
    let mut pump_err: Option<PumpError> = None;
    let mut client_closed = false;
    let mut saw_stop = false;

    'pump: loop {
        let step = tokio::select! {
            biased;
            _ = tx.closed() => {
                client_closed = true;
                break 'pump;
            }
            _ = &mut idle_sleep => {
                let kind_label = if is_plugin { "plugin" } else { "upstream" };
                pump_err = Some(PumpError::StreamFailure {
                    status_code: None,
                    message: format!(
                        "{kind_label} stream error: {kind_label} stream idle timeout after {}s",
                        params.timeout_secs
                    ),
                    error_kind: if is_plugin { "plugin_error" } else { "stream_error" },
                });
                break 'pump;
            }
            _ = keepalive.tick() => {
                if !send_bytes(&tx, b": ping\n\n".to_vec()).await {
                    client_closed = true;
                    break 'pump;
                }
                // Intentionally do NOT reset `idle_sleep` on keepalive pings.
                continue 'pump;
            }
            step = next_source_step(&mut params.source) => step,
        };

        match step {
            SourceStep::Eof => break 'pump,
            SourceStep::Error {
                status_code,
                message,
                error_kind,
            } => {
                pump_err = Some(PumpError::StreamFailure {
                    status_code,
                    message,
                    error_kind,
                });
                break 'pump;
            }
            SourceStep::Events {
                events,
                flush_tool_idx,
            } => {
                idle_sleep
                    .as_mut()
                    .reset(tokio::time::Instant::now() + idle_timeout);
                keepalive.reset();

                if !emit_events_batch(
                    &tx,
                    &mut transform,
                    events,
                    params.request_started,
                    is_plugin,
                    &mut ttft_ms,
                    &mut saw_stop,
                    &mut client_closed,
                    &mut pump_err,
                )
                .await
                {
                    break 'pump;
                }

                if let Some(idx) = flush_tool_idx {
                    if let Ok(tail) = transform.flush_tool_index(idx) {
                        if !tail.is_empty() {
                            if ttft_ms.is_none() {
                                ttft_ms =
                                    Some(params.request_started.elapsed().as_millis() as u64);
                            }
                            if !send_bytes(&tx, tail).await {
                                client_closed = true;
                                break 'pump;
                            }
                        }
                    }
                }
            }
        }
    }

    // Drain any buffered events left in the HTTP / PluginHttp decoder on clean EOF.
    if !client_closed && pump_err.is_none() {
        let decoder_opt = match &mut params.source {
            SseSource::Http { ref mut decoder, .. } => Some(decoder),
            SseSource::PluginHttp { ref mut decoder, .. } => Some(decoder),
            SseSource::Plugin { .. } => None,
        };
        if let Some(decoder) = decoder_opt {
            match decoder.finish() {
                Ok(events) => {
                    let _ = emit_events_batch(
                        &tx,
                        &mut transform,
                        events,
                        params.request_started,
                        is_plugin,
                        &mut ttft_ms,
                        &mut saw_stop,
                        &mut client_closed,
                        &mut pump_err,
                    )
                    .await;
                }
                Err(err) => {
                    pump_err = Some(PumpError::StreamFailure {
                        status_code: Some(502),
                        message: format!("upstream stream error: {err}"),
                        error_kind: if is_plugin {
                            "plugin_error"
                        } else {
                            "stream_error"
                        },
                    });
                }
            }
        }
    }

    if !client_closed {
        match &pump_err {
            Some(PumpError::ForwardedUpstreamError) => {
                // Upstream StreamEvent::Error was already encoded and forwarded once;
                // never emit a synthetic MessageStop or trailing normal completion.
            }
            Some(PumpError::StreamFailure { message, .. }) => {
                let err_ev = StreamEvent::Error {
                    message: message.clone(),
                };
                if let Ok((bytes, _)) = transform.process_event(err_ev) {
                    let _ = send_bytes(&tx, bytes).await;
                }
            }
            None => {
                if !saw_stop && !transform.flushed_before_stop() && transform.has_output() {
                    let stop_ev = StreamEvent::MessageStop {
                        stop_reason: if transform.has_tools() {
                            StopReason::ToolUse
                        } else {
                            StopReason::EndTurn
                        },
                        usage: transform.usage_snapshot(),
                    };
                    if let Ok((bytes, _)) = transform.process_event(stop_ev) {
                        let _ = send_bytes(&tx, bytes).await;
                    }
                }
                if let Ok(tail) = transform.finish_encoding() {
                    if ttft_ms.is_none() && !tail.is_empty() {
                        ttft_ms = Some(params.request_started.elapsed().as_millis() as u64);
                    }
                    let _ = send_bytes(&tx, tail).await;
                }
            }
        }
    }

    let usage = transform.usage_snapshot().unwrap_or_default();
    let cost_usd = estimate_usage_cost(params.model_info.as_ref(), &usage);
    let usage_ctx = UsageContext {
        req_id: &params.req_id,
        ts: params.request_ts,
        client_key_id: params.client_key_id,
        provider_id: &params.candidate.provider_id,
        model_id: &params.candidate.model_id,
        group_id: params.candidate.group_id.clone(),
        agent_id: params.agent_id,
        in_proto: params.in_proto,
        redacted_count: params.redacted_count,
        streamed: true,
        request_started: params.request_started,
    };

    if client_closed {
        record_usage(
            &params.state,
            usage_ctx,
            200,
            usage,
            cost_usd,
            ttft_ms,
            Some("client_disconnected"),
        )
        .await;
        return;
    }

    match pump_err {
        Some(PumpError::ForwardedUpstreamError) => {
            record_stream_failure(
                &params.state.router,
                &params.candidate,
                params.group_cfg.as_ref(),
                Some(502),
            );
            record_usage(
                &params.state,
                usage_ctx,
                502,
                usage,
                cost_usd,
                ttft_ms,
                Some("upstream_stream_error"),
            )
            .await;
        }
        Some(PumpError::StreamFailure {
            status_code,
            error_kind,
            ..
        }) => {
            record_stream_failure(
                &params.state.router,
                &params.candidate,
                params.group_cfg.as_ref(),
                status_code.or(Some(502)),
            );
            record_usage(
                &params.state,
                usage_ctx,
                status_code.unwrap_or(502),
                usage,
                cost_usd,
                ttft_ms,
                Some(error_kind),
            )
            .await;
        }
        None => {
            record_route_success(
                &params.state.router,
                &params.candidate,
                params.group_cfg.as_ref(),
                &params.session_fp,
                &usage,
                Utc::now(),
            );
            record_usage(
                &params.state,
                usage_ctx,
                200,
                usage,
                cost_usd,
                ttft_ms,
                None,
            )
            .await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn emit_events_batch(
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    transform: &mut StreamTransform,
    events: Vec<StreamEvent>,
    request_started: Instant,
    is_plugin: bool,
    ttft_ms: &mut Option<u64>,
    saw_stop: &mut bool,
    client_closed: &mut bool,
    pump_err: &mut Option<PumpError>,
) -> bool {
    for ev in events {
        if matches!(ev, StreamEvent::Error { .. }) {
            *pump_err = Some(PumpError::ForwardedUpstreamError);
            if let Ok((bytes, _)) = transform.process_event(ev) {
                if !send_bytes(tx, bytes).await {
                    *client_closed = true;
                }
            }
            return false;
        }
        if matches!(ev, StreamEvent::MessageStop { .. }) {
            *saw_stop = true;
        }
        match transform.process_event(ev) {
            Ok((bytes, is_token)) => {
                if is_token && ttft_ms.is_none() && !bytes.is_empty() {
                    *ttft_ms = Some(request_started.elapsed().as_millis() as u64);
                }
                if !send_bytes(tx, bytes).await {
                    *client_closed = true;
                    return false;
                }
            }
            Err(err) => {
                let kind_label = if is_plugin { "plugin" } else { "upstream" };
                *pump_err = Some(PumpError::StreamFailure {
                    status_code: Some(502),
                    message: format!("{kind_label} stream error: {err}"),
                    error_kind: if is_plugin {
                        "plugin_error"
                    } else {
                        "stream_error"
                    },
                });
                return false;
            }
        }
    }
    true
}

async fn send_bytes(tx: &mpsc::Sender<Result<Bytes, std::io::Error>>, bytes: Vec<u8>) -> bool {
    if bytes.is_empty() {
        return true;
    }
    tx.send(Ok(Bytes::from(bytes))).await.is_ok()
}

// ---------- Shared streaming/non-streaming EventRestorer ----------

/// Shared boundary-safe redaction restorer over [`StreamEvent`] streams, used by both
/// [`StreamTransform`] (SSE) and [`ResponseAccumulator`] (non-streaming plugin responses).
///
/// Ordering invariants:
/// - Flushes `thinking_restorer` BEFORE emitting any `ThinkingDelta` carrying `signature.is_some()`.
/// - Flushes all pending `tool_restorers` BEFORE emitting any `TextDelta` or `ThinkingDelta`.
/// - Flushes `thinking_restorer` and `text_restorer` BEFORE emitting `ToolCallStart`.
/// - Flushes all restorers BEFORE emitting `MessageStop` (and once on `finish()`).
pub(crate) struct EventRestorer {
    thinking_restorer: Option<StreamRestorer>,
    text_restorer: Option<StreamRestorer>,
    tool_restorers: BTreeMap<usize, StreamRestorer>,
    redactor_engine: Option<Arc<RedactionEngine>>,
    session_fp: String,
    flushed_before_stop: bool,
}

impl EventRestorer {
    pub(crate) fn new(
        redactor_engine: Option<Arc<RedactionEngine>>,
        redaction_active: bool,
        session_fp: String,
    ) -> Self {
        let active_engine = if redaction_active {
            redactor_engine
        } else {
            None
        };
        let thinking_restorer = active_engine
            .as_ref()
            .map(|e| e.new_stream_restorer(&session_fp));
        let text_restorer = active_engine
            .as_ref()
            .map(|e| e.new_stream_restorer(&session_fp));
        Self {
            thinking_restorer,
            text_restorer,
            tool_restorers: BTreeMap::new(),
            redactor_engine: active_engine,
            session_fp,
            flushed_before_stop: false,
        }
    }

    pub(crate) fn flushed_before_stop(&self) -> bool {
        self.flushed_before_stop
    }

    fn flush_thinking(&mut self, out: &mut Vec<StreamEvent>) {
        if let Some(r) = self.thinking_restorer.as_mut() {
            let tail = r.finish();
            if !tail.is_empty() {
                out.push(StreamEvent::ThinkingDelta {
                    text: tail,
                    signature: None,
                });
            }
        }
    }

    fn flush_text(&mut self, out: &mut Vec<StreamEvent>) {
        if let Some(r) = self.text_restorer.as_mut() {
            let tail = r.finish();
            if !tail.is_empty() {
                out.push(StreamEvent::TextDelta { text: tail });
            }
        }
    }

    fn flush_all_tools(&mut self, out: &mut Vec<StreamEvent>) {
        for (&idx, r) in &mut self.tool_restorers {
            let tail = r.finish();
            if !tail.is_empty() {
                out.push(StreamEvent::ToolCallArgsDelta {
                    index: idx,
                    arguments_delta: tail,
                });
            }
        }
    }

    pub(crate) fn flush_tool_index(&mut self, index: usize) -> Option<StreamEvent> {
        let r = self.tool_restorers.get_mut(&index)?;
        let tail = r.finish();
        if tail.is_empty() {
            None
        } else {
            Some(StreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta: tail,
            })
        }
    }

    fn flush_all(&mut self, out: &mut Vec<StreamEvent>) {
        self.flush_thinking(out);
        self.flush_text(out);
        self.flush_all_tools(out);
    }

    pub(crate) fn restore_event(&mut self, event: StreamEvent) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        match event {
            StreamEvent::MessageStart { .. }
            | StreamEvent::UsageDelta { .. }
            | StreamEvent::Error { .. } => {
                out.push(event);
            }
            StreamEvent::TextDelta { text } => {
                self.flush_thinking(&mut out);
                self.flush_all_tools(&mut out);
                if let Some(r) = self.text_restorer.as_mut() {
                    let restored = r.push_chunk(&text);
                    if !restored.is_empty() {
                        out.push(StreamEvent::TextDelta { text: restored });
                    }
                } else {
                    out.push(StreamEvent::TextDelta { text });
                }
            }
            StreamEvent::ThinkingDelta { text, signature } => {
                self.flush_text(&mut out);
                self.flush_all_tools(&mut out);
                if let Some(r) = self.thinking_restorer.as_mut() {
                    let mut restored = r.push_chunk(&text);
                    if signature.is_some() {
                        let tail = r.finish();
                        if !tail.is_empty() {
                            restored.push_str(&tail);
                        }
                    }
                    if !restored.is_empty() {
                        out.push(StreamEvent::ThinkingDelta {
                            text: restored,
                            signature: None,
                        });
                    }
                    if let Some(sig) = signature {
                        out.push(StreamEvent::ThinkingDelta {
                            text: String::new(),
                            signature: Some(sig),
                        });
                    }
                } else {
                    out.push(StreamEvent::ThinkingDelta { text, signature });
                }
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                self.flush_thinking(&mut out);
                self.flush_text(&mut out);
                if let Some(engine) = self.redactor_engine.as_ref() {
                    self.tool_restorers
                        .entry(index)
                        .or_insert_with(|| engine.new_stream_restorer(&self.session_fp));
                }
                out.push(StreamEvent::ToolCallStart { index, id, name });
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if let Some(engine) = self.redactor_engine.as_ref() {
                    let r = self
                        .tool_restorers
                        .entry(index)
                        .or_insert_with(|| engine.new_stream_restorer(&self.session_fp));
                    let restored = r.push_json_string_delta(&arguments_delta);
                    if !restored.is_empty() {
                        out.push(StreamEvent::ToolCallArgsDelta {
                            index,
                            arguments_delta: restored,
                        });
                    }
                } else {
                    out.push(StreamEvent::ToolCallArgsDelta {
                        index,
                        arguments_delta,
                    });
                }
            }
            StreamEvent::MessageStop {
                stop_reason,
                usage,
            } => {
                self.flush_all(&mut out);
                self.flushed_before_stop = true;
                out.push(StreamEvent::MessageStop {
                    stop_reason,
                    usage,
                });
            }
        }
        out
    }

    pub(crate) fn finish(&mut self) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if !self.flushed_before_stop {
            self.flush_all(&mut out);
            self.flushed_before_stop = true;
        }
        out
    }
}

// ---------- StreamTransform & ResponseAccumulator ----------

pub(crate) struct StreamTransform {
    encoder: StreamEncoder,
    restorer: EventRestorer,
    usage: CanonicalUsage,
    saw_output: bool,
    saw_tool_call: bool,
}

impl StreamTransform {
    pub(crate) fn new(
        encoder: StreamEncoder,
        redactor_engine: Option<Arc<RedactionEngine>>,
        redaction_active: bool,
        session_fp: String,
    ) -> Self {
        Self {
            encoder,
            restorer: EventRestorer::new(redactor_engine, redaction_active, session_fp),
            usage: CanonicalUsage::default(),
            saw_output: false,
            saw_tool_call: false,
        }
    }

    pub(crate) fn flushed_before_stop(&self) -> bool {
        self.restorer.flushed_before_stop()
    }

    pub(crate) fn has_output(&self) -> bool {
        self.saw_output
    }

    pub(crate) fn has_tools(&self) -> bool {
        self.saw_tool_call
    }

    pub(crate) fn usage_snapshot(&self) -> Option<CanonicalUsage> {
        if self.usage.is_empty() {
            None
        } else {
            Some(self.usage)
        }
    }

    pub(crate) fn flush_tool_index(&mut self, index: usize) -> Result<Vec<u8>, pica_proto::ProtoError> {
        let Some(ev) = self.restorer.flush_tool_index(index) else {
            return Ok(Vec::new());
        };
        self.saw_output = true;
        self.encoder.encode_event(&ev)
    }

    pub(crate) fn process_event(
        &mut self,
        event: StreamEvent,
    ) -> Result<(Vec<u8>, bool), pica_proto::ProtoError> {
        let mut is_token = false;
        match &event {
            StreamEvent::TextDelta { .. } | StreamEvent::ThinkingDelta { .. } => {
                self.saw_output = true;
            }
            StreamEvent::ToolCallStart { .. } | StreamEvent::ToolCallArgsDelta { .. } => {
                self.saw_output = true;
                self.saw_tool_call = true;
            }
            _ => {}
        }

        let restored_events = self.restorer.restore_event(event);
        let mut out = Vec::new();
        for ev in restored_events {
            match ev {
                StreamEvent::MessageStart { id, model, usage } => {
                    if let Some(u) = usage {
                        self.usage.merge(&u);
                    }
                    out.extend_from_slice(&self.encoder.encode_event(&StreamEvent::MessageStart {
                        id,
                        model,
                        usage,
                    })?);
                }
                StreamEvent::UsageDelta { usage } => {
                    self.usage.merge(&usage);
                    out.extend_from_slice(
                        &self.encoder.encode_event(&StreamEvent::UsageDelta { usage })?,
                    );
                }
                StreamEvent::MessageStop {
                    stop_reason,
                    usage,
                } => {
                    if let Some(u) = usage {
                        self.usage.merge(&u);
                    }
                    let final_usage = self.usage_snapshot();
                    out.extend_from_slice(&self.encoder.encode_event(
                        &StreamEvent::MessageStop {
                            stop_reason,
                            usage: final_usage,
                        },
                    )?);
                    is_token = true;
                }
                StreamEvent::Error { message } => {
                    out.extend_from_slice(
                        &self.encoder.encode_event(&StreamEvent::Error { message })?,
                    );
                }
                other => {
                    let bytes = self.encoder.encode_event(&other)?;
                    if !bytes.is_empty() {
                        self.saw_output = true;
                        is_token = true;
                        out.extend_from_slice(&bytes);
                    }
                }
            }
        }
        let emitted = is_token && !out.is_empty();
        Ok((out, emitted))
    }

    pub(crate) fn finish_encoding(&mut self) -> Result<Vec<u8>, pica_proto::ProtoError> {
        let mut out = Vec::new();
        for ev in self.restorer.finish() {
            out.extend_from_slice(&self.encoder.encode_event(&ev)?);
        }
        out.extend_from_slice(&self.encoder.finish()?);
        Ok(out)
    }
}

pub(crate) struct ResponseAccumulator {
    id: String,
    model: String,
    parts: Vec<ContentPart>,
    pending_tools: BTreeMap<usize, (String, String, String)>,
    stop_reason: StopReason,
    usage: CanonicalUsage,
    restorer: EventRestorer,
    accumulated_bytes: usize,
    max_bytes: usize,
}

impl ResponseAccumulator {
    pub(crate) fn new(
        id: String,
        model: String,
        redactor_engine: Option<Arc<RedactionEngine>>,
        redaction_active: bool,
        session_fp: String,
    ) -> Self {
        Self::with_max_bytes(
            id,
            model,
            redactor_engine,
            redaction_active,
            session_fp,
            MAX_NON_STREAM_RESPONSE_BYTES,
        )
    }

    pub(crate) fn with_max_bytes(
        id: String,
        model: String,
        redactor_engine: Option<Arc<RedactionEngine>>,
        redaction_active: bool,
        session_fp: String,
        max_bytes: usize,
    ) -> Self {
        Self {
            id,
            model,
            parts: Vec::new(),
            pending_tools: BTreeMap::new(),
            stop_reason: StopReason::EndTurn,
            usage: CanonicalUsage::default(),
            restorer: EventRestorer::new(redactor_engine, redaction_active, session_fp),
            accumulated_bytes: 0,
            max_bytes,
        }
    }

    fn charge_bytes(&mut self, added: usize) -> Result<(), String> {
        self.accumulated_bytes = self.accumulated_bytes.saturating_add(added);
        if self.accumulated_bytes > self.max_bytes {
            return Err(format!(
                "non-streaming plugin response exceeded {} bytes limit",
                self.max_bytes
            ));
        }
        Ok(())
    }

    fn append_text(&mut self, text: String) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        self.charge_bytes(text.len())?;
        if let Some(ContentPart::Text { text: existing }) = self.parts.last_mut() {
            existing.push_str(&text);
        } else {
            self.parts.push(ContentPart::Text { text });
        }
        Ok(())
    }

    fn append_thinking(&mut self, text: String, signature: Option<String>) -> Result<(), String> {
        if text.is_empty() && signature.is_none() {
            return Ok(());
        }
        let added = text.len().saturating_add(signature.as_ref().map_or(0, String::len));
        self.charge_bytes(added)?;
        if let Some(ContentPart::Thinking {
            text: existing,
            signature: existing_sig,
        }) = self.parts.last_mut()
        {
            existing.push_str(&text);
            if let Some(sig) = signature.filter(|s| !s.is_empty()) {
                match existing_sig {
                    Some(cur) => cur.push_str(&sig),
                    None => *existing_sig = Some(sig),
                }
            }
        } else {
            self.parts.push(ContentPart::Thinking {
                text,
                signature: signature.filter(|s| !s.is_empty()),
            });
        }
        Ok(())
    }

    fn append_tool_args(&mut self, index: usize, chunk: String) -> Result<(), String> {
        if chunk.is_empty() {
            return Ok(());
        }
        self.charge_bytes(chunk.len())?;
        if let Some(entry) = self.pending_tools.get_mut(&index) {
            entry.2.push_str(&chunk);
        } else {
            self.pending_tools
                .insert(index, (String::new(), String::new(), chunk));
        }
        Ok(())
    }

    fn apply_restored_event(&mut self, event: StreamEvent) -> Result<(), String> {
        match event {
            StreamEvent::MessageStart { id, model, usage } => {
                if !id.is_empty() {
                    self.id = id;
                }
                if !model.is_empty() {
                    self.model = model;
                }
                if let Some(u) = usage {
                    self.usage.merge(&u);
                }
            }
            StreamEvent::TextDelta { text } => {
                self.append_text(text)?;
            }
            StreamEvent::ThinkingDelta { text, signature } => {
                self.append_thinking(text, signature)?;
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                self.charge_bytes(id.len().saturating_add(name.len()))?;
                self.pending_tools
                    .entry(index)
                    .or_insert_with(|| (id, name, String::new()));
            }
            StreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                self.append_tool_args(index, arguments_delta)?;
            }
            StreamEvent::UsageDelta { usage } => {
                self.usage.merge(&usage);
            }
            StreamEvent::MessageStop {
                stop_reason,
                usage,
            } => {
                self.stop_reason = stop_reason;
                if let Some(u) = usage {
                    self.usage.merge(&u);
                }
            }
            StreamEvent::Error { message } => {
                tracing::warn!(error = %message, "error event during non-streaming accumulation");
            }
        }
        Ok(())
    }

    pub(crate) fn push_event(&mut self, event: StreamEvent) -> Result<(), String> {
        for ev in self.restorer.restore_event(event) {
            self.apply_restored_event(ev)?;
        }
        Ok(())
    }

    pub(crate) fn flush_tool(&mut self, index: usize) -> Result<(), String> {
        if let Some(ev) = self.restorer.flush_tool_index(index) {
            self.apply_restored_event(ev)?;
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<CanonicalResponse, String> {
        for ev in self.restorer.finish() {
            self.apply_restored_event(ev)?;
        }
        for (_, (id, name, arguments)) in std::mem::take(&mut self.pending_tools) {
            self.parts.push(ContentPart::ToolCall {
                id,
                name,
                arguments,
            });
        }
        Ok(CanonicalResponse {
            id: self.id,
            model: self.model,
            parts: self.parts,
            stop_reason: self.stop_reason,
            usage: self.usage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_transform_keeps_thinking_and_text_restorers_separate_and_flushes_before_tools() {
        let engine =
            Arc::new(RedactionEngine::new(pica_core::RedactConfig::default()).expect("redactor"));
        let secret = "sk-proj-SeparateStreamSecret1234567890";
        let placeholder = engine
            .redact_text("sess-sep", secret)
            .expect("redact")
            .text;
        let (first_half, second_half) = placeholder.split_at(7); // "{{PICA_" + rest

        let mut transform = StreamTransform::new(
            StreamEncoder::new(
                WireProtocol::Anthropic,
                "req_sep".to_string(),
                "claude-sonnet-4".to_string(),
            ),
            Some(Arc::clone(&engine)),
            true,
            "sess-sep".to_string(),
        );

        let mut emitted = Vec::new();
        let (b1, _) = transform
            .process_event(StreamEvent::ThinkingDelta {
                text: format!("plan {first_half}"),
                signature: None,
            })
            .expect("think1");
        emitted.extend_from_slice(&b1);

        let (b2, _) = transform
            .process_event(StreamEvent::TextDelta {
                text: format!("answer {first_half}"),
            })
            .expect("text1");
        emitted.extend_from_slice(&b2);

        let (b3, _) = transform
            .process_event(StreamEvent::TextDelta {
                text: format!("{second_half} tail {{PICA_"),
            })
            .expect("text2");
        emitted.extend_from_slice(&b3);

        let (b4, _) = transform
            .process_event(StreamEvent::ToolCallStart {
                index: 0,
                id: "tool_1".to_string(),
                name: "read_file".to_string(),
            })
            .expect("tool_start");
        emitted.extend_from_slice(&b4);

        let (b5, _) = transform
            .process_event(StreamEvent::MessageStop {
                stop_reason: StopReason::ToolUse,
                usage: None,
            })
            .expect("stop");
        emitted.extend_from_slice(&b5);

        let sse = String::from_utf8(emitted).expect("utf8");
        assert!(sse.contains(secret), "restored secret missing: {sse}");
        assert!(
            sse.contains("thinking_delta"),
            "expected thinking_delta events: {sse}"
        );
        let tail_pos = sse.find("tail ").expect("tail text");
        let tool_pos = sse.find("read_file").expect("tool start");
        assert!(
            tail_pos < tool_pos,
            "pending text suffix must flush BEFORE ToolCallStart: {sse}"
        );
    }

    #[test]
    fn stream_transform_flushes_thinking_before_signature_and_tools_before_text() {
        let engine =
            Arc::new(RedactionEngine::new(pica_core::RedactConfig::default()).expect("redactor"));

        let mut transform = StreamTransform::new(
            StreamEncoder::new(
                WireProtocol::Anthropic,
                "req_order".to_string(),
                "claude-sonnet-4".to_string(),
            ),
            Some(Arc::clone(&engine)),
            true,
            "sess-order".to_string(),
        );

        let mut emitted = Vec::new();
        // Thinking ends with `{`, which StreamRestorer holds in its pending buffer.
        let (b1, _) = transform
            .process_event(StreamEvent::ThinkingDelta {
                text: "fn f() {".to_string(),
                signature: None,
            })
            .expect("think body");
        emitted.extend_from_slice(&b1);

        // Signature arrives -> pending `{` MUST flush BEFORE `signature_delta`.
        let (b2, _) = transform
            .process_event(StreamEvent::ThinkingDelta {
                text: String::new(),
                signature: Some("sig_part_1".to_string()),
            })
            .expect("think sig");
        emitted.extend_from_slice(&b2);

        // Tool starts and emits args ending with `{` (held in tool_restorer).
        let (b3, _) = transform
            .process_event(StreamEvent::ToolCallStart {
                index: 0,
                id: "call_1".to_string(),
                name: "eval".to_string(),
            })
            .expect("tool start");
        emitted.extend_from_slice(&b3);

        let (b4, _) = transform
            .process_event(StreamEvent::ToolCallArgsDelta {
                index: 0,
                arguments_delta: "{\"code\":\"{".to_string(),
            })
            .expect("tool args");
        emitted.extend_from_slice(&b4);

        // Switching directly to TextDelta MUST flush tool_restorer `{` BEFORE closing tool block.
        let (b5, _) = transform
            .process_event(StreamEvent::TextDelta {
                text: "all done".to_string(),
            })
            .expect("text after tool");
        emitted.extend_from_slice(&b5);

        let (b6, _) = transform
            .process_event(StreamEvent::MessageStop {
                stop_reason: StopReason::EndTurn,
                usage: None,
            })
            .expect("stop");
        emitted.extend_from_slice(&b6);

        let sse = String::from_utf8(emitted).expect("utf8");
        let brace_pos = sse
            .find("\"thinking\":\"{\"")
            .expect("flushed `{` thinking_delta missing");
        let sig_pos = sse
            .find("sig_part_1")
            .expect("signature_delta missing");
        assert!(
            brace_pos < sig_pos,
            "buffered `{{` must be emitted BEFORE signature_delta: {sse}"
        );

        let tool_tail_pos = sse
            .find("\"partial_json\":\"{\"")
            .expect("flushed `{` tool partial_json missing");
        let text_pos = sse.find("all done").expect("text_delta missing");
        assert!(
            tool_tail_pos < text_pos,
            "buffered tool `{{` must flush BEFORE TextDelta: {sse}"
        );
    }

    #[test]
    fn response_accumulator_appends_chunked_signatures_and_enforces_byte_cap() {
        let mut acc = ResponseAccumulator::with_max_bytes(
            "req_acc".to_string(),
            "model-x".to_string(),
            None,
            false,
            "sess-acc".to_string(),
            128,
        );
        acc.push_event(StreamEvent::ThinkingDelta {
            text: "step 1 ".to_string(),
            signature: Some("sig_A".to_string()),
        })
        .expect("think 1");
        acc.push_event(StreamEvent::ThinkingDelta {
            text: "step 2".to_string(),
            signature: Some("_sig_B".to_string()),
        })
        .expect("think 2");

        let resp = acc.finish().expect("finish");
        assert_eq!(resp.parts.len(), 1);
        match &resp.parts[0] {
            ContentPart::Thinking { text, signature } => {
                assert_eq!(text, "step 1 step 2");
                assert_eq!(signature.as_deref(), Some("sig_A_sig_B"));
            }
            other => panic!("expected thinking part, got {other:?}"),
        }

        // Byte cap enforcement
        let mut capped = ResponseAccumulator::with_max_bytes(
            "req_cap".to_string(),
            "model-x".to_string(),
            None,
            false,
            "sess-cap".to_string(),
            32,
        );
        capped
            .push_event(StreamEvent::TextDelta {
                text: "0123456789abcdef".to_string(),
            })
            .expect("16 bytes fits");
        let err = capped
            .push_event(StreamEvent::TextDelta {
                text: "0123456789abcdefX".to_string(),
            })
            .expect_err("33 bytes must exceed 32-byte limit");
        assert!(err.contains("exceeded 32 bytes limit"));
    }
}
