//! HTTP upstream provider candidate dispatch (non-streaming + SSE streaming).

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use pica_core::{
    resolve_proxy, ModelInfo, ProviderConfig, ProviderKind, RoutingGroup, WireProtocol,
};
use pica_proto::{
    decode_response, encode_request, encode_response, extract_upstream_error_details,
    upstream_path, CanonicalRequest, CanonicalResponse, CanonicalUsage, StreamDecoder,
};
use pica_redact::RedactionEngine;
use pica_router::{
    parse_ratelimit_headers, parse_retry_after_secs, should_failover, RouteCandidate, RoutePlan,
};
use serde_json::json;
use zeroize::Zeroizing;

use crate::error::GatewayError;
use crate::proxy::stream::{spawn_sse_response, SseSource, SseStreamParams};
use crate::proxy::{
    attach_telemetry_headers, collect_headers, estimate_usage_cost, record_candidate_failure,
    record_route_success, record_usage, CandidateOutcome, UsageContext,
};
use crate::transport::{
    apply_extra_query_params, build_outbound_headers, read_response_bytes_capped,
    read_response_prefix_capped, sanitize_proxy_text, sanitize_reqwest_error,
    MAX_NON_STREAM_RESPONSE_BYTES,
};
use crate::GatewayState;

const MAX_UPSTREAM_ERROR_SNIPPET_BYTES: usize = 4096;

pub(crate) struct UpstreamErrorInfo {
    pub status_code: Option<u16>,
    pub retry_after_secs: Option<u64>,
    pub message: Option<String>,
    pub error_type: Option<String>,
    pub error_code: Option<String>,
    pub error_kind: &'static str,
}

/// Extracts and persists rate-limit quota signals from response headers.
pub(crate) async fn ingest_ratelimit_headers(
    state: &GatewayState,
    member_key: &str,
    header_pairs: &[(String, String)],
    now: DateTime<Utc>,
) {
    let signals = parse_ratelimit_headers(member_key, header_pairs, now);
    for signal in signals {
        state.router.ingest_quota(signal.clone());
        if let Err(err) = state.upsert_quota_async(signal).await {
            tracing::warn!(error = %err, "failed to persist quota signal");
        }
    }
}

/// Shared non-2xx / upstream-error failover and usage accounting handler.
///
/// Validates `status_code` against `100..=599` before failover classification and usage
/// recording so out-of-range status codes (e.g. `0` or `9999`) never block failover or
/// pollute `usage.db`.
pub(crate) async fn handle_upstream_error_outcome(
    state: &GatewayState,
    candidate: &RouteCandidate,
    plan: &RoutePlan,
    usage_ctx: UsageContext<'_>,
    err_info: UpstreamErrorInfo,
) -> CandidateOutcome {
    let valid_status = err_info.status_code.filter(|c| (100..=599).contains(c));
    if let Some(code) = valid_status {
        if !should_failover(Some(code), &plan.failover_on_statuses) {
            let mapped = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
            let msg = err_info
                .message
                .unwrap_or_else(|| format!("upstream returned HTTP {code}"));
            record_usage(
                state,
                usage_ctx,
                code,
                CanonicalUsage::default(),
                0.0,
                None,
                Some(err_info.error_kind),
            )
            .await;
            return CandidateOutcome::Fatal(GatewayError::upstream(
                mapped,
                msg,
                err_info.error_type,
                err_info.error_code,
            ));
        }
    }

    let failure_status = valid_status.or(Some(502));
    record_candidate_failure(
        &state.router,
        candidate,
        failure_status,
        err_info.retry_after_secs,
        plan,
        Utc::now(),
    );
    let err = if valid_status == Some(429) {
        GatewayError::upstream(
            StatusCode::TOO_MANY_REQUESTS,
            err_info
                .message
                .unwrap_or_else(|| "upstream rate limited (HTTP 429)".to_string()),
            err_info.error_type,
            err_info.error_code,
        )
    } else {
        let fallback = match valid_status {
            Some(code) => format!("upstream error (HTTP {code})"),
            None => "upstream error".to_string(),
        };
        GatewayError::upstream(
            StatusCode::BAD_GATEWAY,
            err_info.message.unwrap_or(fallback),
            err_info.error_type,
            err_info.error_code,
        )
    };
    CandidateOutcome::Retry(err)
}

/// Shared non-streaming response finalizer: encodes `CanonicalResponse` to `in_proto`,
/// records route success and usage, builds the HTTP 200 JSON response, and attaches
/// gateway telemetry headers.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn finalize_canonical_response(
    state: &GatewayState,
    candidate: &RouteCandidate,
    group_cfg: Option<&RoutingGroup>,
    plan: &RoutePlan,
    model_info: Option<&ModelInfo>,
    canonical_resp: CanonicalResponse,
    usage_ctx: UsageContext<'_>,
    session_fp: &str,
) -> CandidateOutcome {
    // Encode downstream response BEFORE recording route success & usage so encode failures
    // never emit premature/duplicate req_id rows on failover retry.
    let encoded = match encode_response(usage_ctx.in_proto, &canonical_resp) {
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

    let req_id = usage_ctx.req_id;
    let cost_usd = estimate_usage_cost(model_info, &canonical_resp.usage);
    record_route_success(
        &state.router,
        candidate,
        group_cfg,
        session_fp,
        &canonical_resp.usage,
        Utc::now(),
    );
    record_usage(
        state,
        usage_ctx,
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
    CandidateOutcome::Done(response)
}

/// Decodes raw upstream non-streaming response bytes into [`CanonicalResponse`], restores
/// redacted placeholders if redaction is active, and delegates to [`finalize_canonical_response`].
#[allow(clippy::too_many_arguments)]
pub(crate) async fn finalize_non_stream_body(
    state: &GatewayState,
    upstream_proto: WireProtocol,
    decode_label: &str,
    body_bytes: &[u8],
    candidate: &RouteCandidate,
    group_cfg: Option<&RoutingGroup>,
    plan: &RoutePlan,
    model_info: Option<&ModelInfo>,
    redactor_engine: Option<&RedactionEngine>,
    redaction_active: bool,
    redaction_fp: &str,
    usage_ctx: UsageContext<'_>,
    session_fp: &str,
) -> CandidateOutcome {
    let mut canonical_resp = match decode_response(upstream_proto, body_bytes, &candidate.model_id) {
        Ok(r) => r,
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
                "failed to decode {decode_label}: {err}"
            )));
        }
    };

    if redaction_active {
        if let Some(engine) = redactor_engine {
            canonical_resp.walk_text_mut(|s| {
                *s = engine.restore_text(redaction_fp, s);
            });
        }
    }

    finalize_canonical_response(
        state,
        candidate,
        group_cfg,
        plan,
        model_info,
        canonical_resp,
        usage_ctx,
        session_fp,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn try_http_candidate(
    state: &Arc<GatewayState>,
    provider: &ProviderConfig,
    candidate: &RouteCandidate,
    group_cfg: &Option<RoutingGroup>,
    plan: &RoutePlan,
    member_max_rpm: Option<u32>,
    force_bypass_rpm: bool,
    global_default_proxy: Option<&str>,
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
    // Fetch secret wrapped in Zeroizing<String>; never log secret material.
    let resolved_key_ref: Option<String> = candidate
        .key_ref
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            provider
                .effective_keys()
                .into_iter()
                .find(|k| k.enabled && !k.key_ref.is_empty())
                .map(|k| k.key_ref)
        });
    let key_ref = resolved_key_ref.as_deref();

    let key_entry = key_ref.and_then(|kr| provider.find_key_entry(kr));
    let key_max_rpm = key_entry.as_ref().and_then(|e| e.max_rpm);
    let key_proxy_mode = key_entry
        .as_ref()
        .map(|e| e.proxy_mode.clone())
        .unwrap_or_default();
    let resolved_proxy = resolve_proxy(
        &key_proxy_mode,
        &provider.proxy_mode,
        provider.proxy.as_deref(),
        global_default_proxy,
    );

    let api_key: Option<Zeroizing<String>> = match key_ref {
        Some(kr) => match state.secret_get_async(kr.to_string()).await {
            Ok(Some(v)) if !v.is_empty() => Some(v),
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(
                    provider_id = %provider.id,
                    error = %err,
                    "secret store lookup failed"
                );
                None
            }
        },
        None => None,
    };

    if provider.kind == ProviderKind::ApiKey && api_key.is_none() {
        tracing::warn!(provider_id = %provider.id, "missing API key secret for provider");
        record_candidate_failure(
            &state.router,
            candidate,
            Some(503),
            None,
            plan,
            Utc::now(),
        );
        return CandidateOutcome::Skip(GatewayError::BadGateway(format!(
            "provider '{}' has no configured API key",
            provider.id
        )));
    }

    let upstream_model_id = model_info
        .as_ref()
        .map(|m| m.effective_upstream_id().to_string())
        .unwrap_or_else(|| candidate.model_id.clone());

    let mut upstream_req = canonical_req.clone();
    upstream_req.model = upstream_model_id.clone();

    let upstream_body = match encode_request(provider.protocol, &upstream_req) {
        Ok(bytes) => bytes,
        Err(err) => {
            return CandidateOutcome::Fatal(GatewayError::BadRequest(format!(
                "failed to encode upstream request: {err}"
            )));
        }
    };

    let base_url = match upstream_path(
        provider.protocol,
        &provider.base_url,
        &upstream_model_id,
        upstream_req.stream,
    ) {
        Ok(u) => u,
        Err(err) => {
            return CandidateOutcome::Fatal(GatewayError::BadRequest(format!(
                "invalid upstream model path: {err}"
            )));
        }
    };
    let url = apply_extra_query_params(&base_url, &provider.extra_query_params);

    let timeout_secs = provider.timeout_secs.unwrap_or(gateway_timeout_secs).max(1);

    let http = match state.http_client(&resolved_proxy, timeout_secs) {
        Ok(c) => c,
        Err(err) => {
            let sanitized = sanitize_proxy_text(err.message(), resolved_proxy.custom_url());
            return CandidateOutcome::Retry(GatewayError::BadGateway(sanitized));
        }
    };

    let req_headers = build_outbound_headers(
        provider,
        api_key.as_deref().map(String::as_str),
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
    let rb = http.post(&url).headers(req_headers);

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

    let send_res = if upstream_req.stream {
        match tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            rb.body(upstream_body).send(),
        )
        .await
        {
            Ok(res) => res
                .map_err(|err| sanitize_reqwest_error(err, resolved_proxy.custom_url())),
            Err(_) => Err(format!(
                "upstream response headers timed out after {timeout_secs}s"
            )),
        }
    } else {
        rb.timeout(Duration::from_secs(timeout_secs))
            .body(upstream_body)
            .send()
            .await
            .map_err(|err| sanitize_reqwest_error(err, resolved_proxy.custom_url()))
    };

    let resp = match send_res {
        Ok(r) => r,
        Err(msg) => {
            let now = Utc::now();
            record_candidate_failure(&state.router, candidate, None, None, plan, now);
            return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                "upstream transport error: {msg}"
            )));
        }
    };

    // Extract & ingest rate-limit headers on every response (success or error).
    let now = Utc::now();
    let header_pairs = collect_headers(resp.headers());
    ingest_ratelimit_headers(state, &candidate.member_key, &header_pairs, now).await;

    let status = resp.status();

    if !status.is_success() {
        let status_u16 = status.as_u16();
        let retry_after_secs = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| parse_retry_after_secs(raw, now));
        let err_bytes = read_response_prefix_capped(resp, MAX_UPSTREAM_ERROR_SNIPPET_BYTES).await;

        let (upstream_msg, upstream_type, upstream_code) =
            match extract_upstream_error_details(&err_bytes) {
                Some((msg, et, ec)) => {
                    let sanitized_msg = sanitize_proxy_text(&msg, resolved_proxy.custom_url());
                    let final_msg = if redaction_active {
                        redactor_engine
                            .as_ref()
                            .map(|e| e.restore_text(redaction_fp, &sanitized_msg))
                            .unwrap_or(sanitized_msg)
                    } else {
                        sanitized_msg
                    };
                    let final_type =
                        et.map(|s| sanitize_proxy_text(&s, resolved_proxy.custom_url()));
                    let final_code =
                        ec.map(|s| sanitize_proxy_text(&s, resolved_proxy.custom_url()));
                    (Some(final_msg), final_type, final_code)
                }
                None => (None, None, None),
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
        let body_bytes = match read_response_bytes_capped(resp, MAX_NON_STREAM_RESPONSE_BYTES).await
        {
            Ok(b) => b,
            Err(err) => {
                let msg = sanitize_proxy_text(&err, resolved_proxy.custom_url());
                record_candidate_failure(&state.router, candidate, None, None, plan, Utc::now());
                return CandidateOutcome::Retry(GatewayError::BadGateway(format!(
                    "failed reading upstream response body: {msg}"
                )));
            }
        };

        return finalize_non_stream_body(
            state,
            provider.protocol,
            "upstream response",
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

    // Streaming SSE path.
    let response = spawn_sse_response(SseStreamParams {
        state: Arc::clone(state),
        source: SseSource::Http {
            bytes_stream: Box::pin(resp.bytes_stream()),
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
