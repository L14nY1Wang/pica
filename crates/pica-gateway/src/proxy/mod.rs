//! Multi-protocol streaming LLM proxy pipeline (`/v1/chat/completions`, `/v1/responses`,
//! `/v1/messages`, `/v1beta/models/*`, `/v1/models`).

pub(crate) mod http;
pub(crate) mod plugin;
pub(crate) mod stream;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Uri};
use axum::response::Response;
use axum::Json;
use chrono::{DateTime, Utc};
use pica_core::{
    estimate_cost_usd, lookup_model_info, AppConfig, AuthPrincipal, ClientKeyConfig, ModelInfo,
    ProviderKind, RedactMode, RedactionEventRecord, RoutingGroup, StickyMode, UsageRecord,
    WireProtocol,
};
use pica_proto::{
    decode_request, encode_models_antigravity, encode_models_openai, CanonicalRequest,
    CanonicalUsage, ContentPart, Role,
};
use pica_redact::{to_event_records, RedactError, RedactMatchMeta, RedactionEngine};
use pica_router::{
    compute_stable_session_fingerprint, ModelTarget, RouteCandidate, RoutePlan, RouterEngine,
    RouterError, BASE_COOLDOWN_SECS, MAX_COOLDOWN_SECS,
};
use serde::Deserialize;
use serde_json::Value;

use crate::auth_guard::{
    enforce_client_budget, enforce_client_model_access, principal_client_key_id,
    principal_session_id,
};
use crate::error::{gateway_error_for_protocol, GatewayError};
use crate::proxy::http::try_http_candidate;
use crate::proxy::plugin::try_plugin_candidate;
use crate::state::{catalog_models_from_config, RedactorSlot};
pub use crate::transport::{
    apply_protocol_auth, build_no_redirect_http_client, sanitize_proxy_text,
};
use crate::GatewayState;

const MAX_BLOCK_AUDIT_EVENTS: usize = 20;
const REDACTION_OFFLOAD_THRESHOLD_BYTES: usize = 32 * 1024;
const MAX_GROUP_RPM_DEPTH: usize = 8;

// ---------- Public HTTP endpoints ----------

/// `POST /v1/chat/completions`
pub async fn openai_chat_completions(
    State(state): State<Arc<GatewayState>>,
    Extension(principal): Extension<Option<AuthPrincipal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match forward_request(
        state,
        principal,
        &headers,
        WireProtocol::OpenAiChat,
        &body,
        None,
        None,
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => gateway_error_for_protocol(WireProtocol::OpenAiChat, err),
    }
}

/// `POST /v1/responses`
pub async fn openai_responses(
    State(state): State<Arc<GatewayState>>,
    Extension(principal): Extension<Option<AuthPrincipal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match forward_request(
        state,
        principal,
        &headers,
        WireProtocol::OpenAiResponses,
        &body,
        None,
        None,
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => gateway_error_for_protocol(WireProtocol::OpenAiResponses, err),
    }
}

/// `POST /v1/messages`
pub async fn anthropic_messages(
    State(state): State<Arc<GatewayState>>,
    Extension(principal): Extension<Option<AuthPrincipal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match forward_request(
        state,
        principal,
        &headers,
        WireProtocol::Anthropic,
        &body,
        None,
        None,
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => gateway_error_for_protocol(WireProtocol::Anthropic, err),
    }
}

/// `POST /v1beta/models/{*rest}`
///
/// Supports `<model>:generateContent` and `<model>:streamGenerateContent` (with `?alt=sse`).
pub async fn gemini_generate(
    State(state): State<Arc<GatewayState>>,
    Extension(principal): Extension<Option<AuthPrincipal>>,
    headers: HeaderMap,
    Path(rest): Path<String>,
    uri: Uri,
    body: Bytes,
) -> Response {
    let (model, action) = match parse_gemini_path(&rest) {
        Ok(parsed) => parsed,
        Err(err) => return gateway_error_for_protocol(WireProtocol::Gemini, err),
    };
    if action != "generateContent" && action != "streamGenerateContent" {
        return gateway_error_for_protocol(
            WireProtocol::Gemini,
            GatewayError::NotFound(format!("unknown Gemini model action: {action}")),
        );
    }
    let alt_sse = query_has_alt_sse(&uri);
    let stream_flag = action == "streamGenerateContent" || alt_sse;
    let model = model
        .trim()
        .strip_prefix("models/")
        .unwrap_or(model.trim())
        .to_string();

    match forward_request(
        state,
        principal,
        &headers,
        WireProtocol::Gemini,
        &body,
        Some(&model),
        Some(stream_flag),
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => gateway_error_for_protocol(WireProtocol::Gemini, err),
    }
}

#[derive(Debug, Deserialize)]
pub struct ModelsQuery {
    #[serde(default)]
    pub format: Option<String>,
}

/// `GET /v1/models` (standard OpenAI list or `?format=antigravity`)
pub async fn list_models(
    State(state): State<Arc<GatewayState>>,
    Extension(principal): Extension<Option<AuthPrincipal>>,
    Query(query): Query<ModelsQuery>,
) -> Json<Value> {
    let cfg = state.config_snapshot();
    let mut catalog = catalog_models_from_config(&cfg);
    if let Some(AuthPrincipal::ClientKey { ref id }) = principal {
        if let Some(ck) = cfg.find_client_key(id) {
            catalog.retain(|m| {
                if let Some(gid) = m.id.strip_prefix("group/") {
                    if !ck.allows_catalog_model(&m.id, None) {
                        return false;
                    }
                    if ck.allowed_providers.is_empty() {
                        return true;
                    }
                    let mut visited = HashSet::new();
                    group_has_allowed_provider(&cfg, gid, ck, &mut visited)
                } else {
                    ck.allows_catalog_model(&m.id, Some(&m.owned_by))
                }
            });
        } else {
            catalog.clear();
        }
    }
    let payload = if query
        .format
        .as_deref()
        .is_some_and(|f| f.eq_ignore_ascii_case("antigravity"))
    {
        encode_models_antigravity(&catalog)
    } else {
        encode_models_openai(&catalog)
    };
    Json(payload)
}

fn group_has_allowed_provider(
    cfg: &AppConfig,
    group_id: &str,
    ck: &ClientKeyConfig,
    visited: &mut HashSet<String>,
) -> bool {
    if !visited.insert(group_id.to_string()) {
        return false;
    }
    let Some(group) = cfg.find_group(group_id).filter(|g| g.enabled) else {
        return false;
    };
    for member in &group.members {
        if !member.enabled {
            continue;
        }
        if let Some(child_id) = member.nested_group_id() {
            if group_has_allowed_provider(cfg, child_id, ck, visited) {
                return true;
            }
            continue;
        }
        if cfg
            .find_provider(&member.provider_id)
            .is_some_and(|p| p.enabled)
            && ck
                .allowed_providers
                .iter()
                .any(|ap| ap.trim().eq_ignore_ascii_case(&member.provider_id))
        {
            return true;
        }
    }
    false
}

// ---------- Core forwarding pipeline ----------

fn parse_gemini_path(rest: &str) -> Result<(String, String), GatewayError> {
    let Some((model, action)) = rest.rsplit_once(':') else {
        return Err(GatewayError::NotFound(
            "invalid Gemini model path; expected <model>:generateContent or <model>:streamGenerateContent"
                .to_string(),
        ));
    };
    let model = model.trim();
    let action = action.trim();
    if model.is_empty() || action.is_empty() {
        return Err(GatewayError::NotFound(
            "invalid Gemini model path".to_string(),
        ));
    }
    Ok((model.to_string(), action.to_string()))
}

fn query_has_alt_sse(uri: &Uri) -> bool {
    let Some(query) = uri.query() else {
        return false;
    };
    url::form_urlencoded::parse(query.as_bytes())
        .any(|(k, v)| k.eq_ignore_ascii_case("alt") && v.eq_ignore_ascii_case("sse"))
}

fn normalize_model_ref(model: &str, cfg: &AppConfig) -> String {
    let trimmed = model.trim();
    if let Some(rest) = trimmed.strip_prefix("pica/group/") {
        if !rest.trim().is_empty() {
            return format!("group/{}", rest.trim());
        }
    }
    if let Some(rest) = trimmed.strip_prefix("pica/") {
        if !rest.contains('/') && cfg.find_group(rest).is_some() {
            return format!("group/{rest}");
        }
        return trimmed.to_string();
    }
    trimmed.to_string()
}

fn extract_session_affinity_header(headers: &HeaderMap) -> Option<String> {
    for name in ["x-session-affinity", "x-session-id", "x-prompt-cache-key"] {
        if let Some(val) = headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(val.to_string());
        }
    }
    None
}

fn resolve_explicit_session_affinity(
    headers: &HeaderMap,
    req: &CanonicalRequest,
) -> Option<String> {
    extract_session_affinity_header(headers).or_else(|| {
        req.prompt_cache_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

fn contains_token(haystack_lower: &str, token: &str) -> bool {
    haystack_lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .any(|part| part == token)
}

/// Infers the calling coding agent identifier from `x-pica-agent` or `User-Agent`.
pub(crate) fn infer_agent_id(headers: &HeaderMap) -> Option<String> {
    if let Some(explicit) = headers
        .get("x-pica-agent")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
    {
        let bounded: String = explicit.chars().take(64).collect();
        return Some(bounded);
    }

    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let lower = ua.to_ascii_lowercase();

    if lower.contains("oh-my-pi") || contains_token(&lower, "omp") {
        Some("omp".to_string())
    } else if lower.contains("claude-code") || lower.contains("claude") {
        Some("claude-code".to_string())
    } else if lower.contains("codex") {
        Some("codex".to_string())
    } else if lower.contains("gemini-cli") || lower.contains("gemini") {
        Some("gemini-cli".to_string())
    } else if lower.contains("opencode") {
        Some("opencode".to_string())
    } else if lower.contains("agy-cli") {
        Some("agy-cli".to_string())
    } else if lower.contains("antigravity") || contains_token(&lower, "agy") {
        Some("agy".to_string())
    } else {
        None
    }
}

fn first_user_message_hint(req: &CanonicalRequest) -> String {
    for msg in &req.messages {
        if msg.role == Role::User {
            for part in &msg.parts {
                if let ContentPart::Text { text } = part {
                    if !text.is_empty() {
                        return text.chars().take(64).collect();
                    }
                }
            }
        }
    }
    for msg in &req.messages {
        for part in &msg.parts {
            if let ContentPart::Text { text } = part {
                if !text.is_empty() {
                    return text.chars().take(64).collect();
                }
            }
        }
    }
    format!("msgs:{}", req.messages.len())
}

pub(crate) fn attach_telemetry_headers(
    response: &mut Response,
    provider_id: &str,
    model_id: &str,
    req_id: &str,
    group_id: Option<&str>,
) {
    let headers = response.headers_mut();
    if let Ok(v) = HeaderValue::from_str(provider_id) {
        headers.insert("x-pica-provider", v);
    }
    if let Ok(v) = HeaderValue::from_str(model_id) {
        headers.insert("x-pica-model", v);
    }
    if let Ok(v) = HeaderValue::from_str(req_id) {
        headers.insert("x-pica-request-id", v);
    }
    if let Some(gid) = group_id.filter(|s| !s.is_empty()) {
        if let Ok(v) = HeaderValue::from_str(gid) {
            headers.insert("x-pica-group", v);
        }
    }
}

fn map_router_error(err: RouterError) -> GatewayError {
    match err {
        RouterError::EmptyModel | RouterError::InvalidTarget(_) => {
            GatewayError::BadRequest(err.to_string())
        }
        RouterError::GroupNotFound(_)
        | RouterError::ProviderNotFound(_)
        | RouterError::TargetNotFound(_)
        | RouterError::NoEligibleMembers(_) => GatewayError::NotFound(err.to_string()),
    }
}

fn estimate_request_text_bytes(req: &CanonicalRequest) -> usize {
    let mut total = req.system.as_ref().map_or(0, String::len);
    for msg in &req.messages {
        for part in &msg.parts {
            match part {
                ContentPart::Text { text } => total = total.saturating_add(text.len()),
                ContentPart::Thinking { text, .. } => total = total.saturating_add(text.len()),
                ContentPart::ToolCall { arguments, .. } => {
                    total = total.saturating_add(arguments.len())
                }
                ContentPart::ToolResult { content, .. } => {
                    total = total.saturating_add(content.len())
                }
                ContentPart::ImageUrl { .. } | ContentPart::ImageBase64 { .. } => {}
            }
        }
    }
    total
}

/// Inspects `canonical_req` using the already-compiled `engine.preview_text(...)` with ZERO
/// regex recompilation and ZERO request cloning.
fn collect_block_matches_for_audit(
    engine: &RedactionEngine,
    canonical_req: &mut CanonicalRequest,
) -> Vec<RedactMatchMeta> {
    let mut collected: Vec<RedactMatchMeta> = Vec::new();
    canonical_req.walk_text_mut(|text| {
        if collected.len() >= MAX_BLOCK_AUDIT_EVENTS {
            return;
        }
        for mut m in engine.preview_text(text) {
            if collected.len() >= MAX_BLOCK_AUDIT_EVENTS {
                break;
            }
            m.action = "block".to_string();
            collected.push(m);
        }
    });
    collected
}

enum RedactPassOutcome {
    Allowed {
        req: Box<CanonicalRequest>,
        matches: Vec<RedactMatchMeta>,
    },
    Blocked {
        kind: String,
        total_matches: usize,
        detailed: Vec<RedactMatchMeta>,
    },
    Failed(String),
}

fn run_redaction_pass(
    engine: &RedactionEngine,
    mut canonical_req: CanonicalRequest,
    redaction_fp: &str,
) -> RedactPassOutcome {
    let is_redact_mode = engine.config().mode == RedactMode::Redact;
    let mut all_matches: Vec<RedactMatchMeta> = Vec::new();

    let walk_res: Result<(), RedactError> = canonical_req.try_walk_text_mut(|text| {
        let outcome = engine.redact_text(redaction_fp, text)?;
        if outcome.blocked {
            return Err(RedactError::Blocked {
                kind: "policy".to_string(),
                count: outcome.matches.len().max(1),
            });
        }
        if is_redact_mode {
            *text = outcome.text;
        }
        all_matches.extend(outcome.matches);
        Ok(())
    });

    match walk_res {
        Ok(()) => RedactPassOutcome::Allowed {
            req: Box::new(canonical_req),
            matches: all_matches,
        },
        Err(RedactError::Blocked { kind, count }) => {
            // Block mode never mutates `canonical_req`, so we inspect it directly in place
            // via `engine.preview_text` with zero cloning and zero regex recompilation.
            let detailed = collect_block_matches_for_audit(engine, &mut canonical_req);
            let total_matches = detailed.len().max(count);
            RedactPassOutcome::Blocked {
                kind,
                total_matches,
                detailed,
            }
        }
        Err(RedactError::EngineFailure(msg)) => RedactPassOutcome::Failed(msg),
    }
}

async fn apply_inbound_redaction(
    state: &GatewayState,
    canonical_req: CanonicalRequest,
    redaction_fp: &str,
    req_id: &str,
) -> Result<(CanonicalRequest, Option<Arc<RedactionEngine>>, bool, u32), GatewayError> {
    let (engine, active, failed_error) = {
        let slot = state.redactor_read();
        let active = slot.is_active();
        match &*slot {
            RedactorSlot::Ready { engine, .. } => (Some(Arc::clone(engine)), active, None),
            RedactorSlot::Failed { error, .. } => (None, active, Some(error.clone())),
        }
    };

    let Some(engine) = engine else {
        if active {
            return Err(GatewayError::ServiceUnavailable(
                failed_error
                    .map(|e| format!("redaction engine unavailable: {e}"))
                    .unwrap_or_else(|| "redaction engine unavailable".to_string()),
            ));
        }
        return Ok((canonical_req, None, false, 0));
    };

    if !active {
        return Ok((canonical_req, Some(engine), false, 0));
    }

    let pass_outcome = if estimate_request_text_bytes(&canonical_req)
        >= REDACTION_OFFLOAD_THRESHOLD_BYTES
    {
        let eng = Arc::clone(&engine);
        let fp = redaction_fp.to_string();
        tokio::task::spawn_blocking(move || run_redaction_pass(&eng, canonical_req, &fp))
            .await
            .map_err(|e| {
                GatewayError::ServiceUnavailable(format!("redaction task failed: {e}"))
            })?
    } else {
        run_redaction_pass(&engine, canonical_req, redaction_fp)
    };

    match pass_outcome {
        RedactPassOutcome::Allowed { req, matches } => {
            let count = matches.len().min(u32::MAX as usize) as u32;
            if !matches.is_empty() {
                let records = to_event_records(&matches, req_id, Utc::now());
                if let Err(err) = state.record_redaction_events_async(records).await {
                    tracing::warn!(error = %err, "failed to persist redaction audit events");
                }
            }
            Ok((*req, Some(engine), true, count))
        }
        RedactPassOutcome::Blocked {
            kind,
            total_matches,
            detailed,
        } => {
            let now = Utc::now();
            let records: Vec<RedactionEventRecord> = if !detailed.is_empty() {
                to_event_records(&detailed, req_id, now)
            } else {
                vec![RedactionEventRecord {
                    id: None,
                    ts: now,
                    request_id: req_id.to_string(),
                    kind: kind.clone(),
                    action: "block".to_string(),
                    value_len: 0,
                    prefix_hint: "***".to_string(),
                }]
            };
            if let Err(err) = state.record_redaction_events_async(records).await {
                tracing::warn!(error = %err, "failed to persist blocked redaction events");
            }
            Err(GatewayError::Forbidden(format!(
                "request blocked by redaction policy: detected {total_matches} {kind} match(es)"
            )))
        }
        RedactPassOutcome::Failed(msg) => Err(GatewayError::ServiceUnavailable(format!(
            "redaction engine failure: {msg}"
        ))),
    }
}

struct RedactedRequestCache {
    req: CanonicalRequest,
    engine: Option<Arc<RedactionEngine>>,
    active: bool,
    count: u32,
}

fn resolve_member_max_rpm(cfg: &AppConfig, candidate: &RouteCandidate) -> Option<u32> {
    let gid = candidate.group_id.as_deref()?;
    let mut visited = HashSet::new();
    find_member_max_rpm_in_group(
        cfg,
        gid,
        &candidate.provider_id,
        &candidate.model_id,
        0,
        &mut visited,
    )
}

fn find_member_max_rpm_in_group(
    cfg: &AppConfig,
    group_id: &str,
    provider_id: &str,
    model_id: &str,
    depth: usize,
    visited: &mut HashSet<String>,
) -> Option<u32> {
    if depth >= MAX_GROUP_RPM_DEPTH || !visited.insert(group_id.to_string()) {
        return None;
    }
    let Some(group) = cfg.find_group(group_id).filter(|g| g.enabled) else {
        visited.remove(group_id);
        return None;
    };

    let mut tightest: Option<u32> = None;
    for member in &group.members {
        if !member.enabled {
            continue;
        }
        if let Some(child_id) = member.nested_group_id() {
            if let Some(child_rpm) = find_member_max_rpm_in_group(
                cfg,
                child_id,
                provider_id,
                model_id,
                depth + 1,
                visited,
            ) {
                tightest = Some(tightest.map_or(child_rpm, |cur| cur.min(child_rpm)));
            }
            continue;
        }
        if member.provider_id == provider_id && member.model_id == model_id {
            if let Some(rpm) = member.max_rpm.filter(|&r| r > 0) {
                tightest = Some(tightest.map_or(rpm, |cur| cur.min(rpm)));
            }
        }
    }

    visited.remove(group_id);
    tightest
}

async fn forward_request(
    state: Arc<GatewayState>,
    principal: Option<AuthPrincipal>,
    headers: &HeaderMap,
    in_proto: WireProtocol,
    raw_body: &[u8],
    model_hint: Option<&str>,
    force_stream: Option<bool>,
) -> Result<Response, GatewayError> {
    let request_started = Instant::now();
    let request_ts = Utc::now();
    let agent_id = infer_agent_id(headers);

    // 1. Decode inbound wire request into canonical IR.
    let mut raw_canonical_req = decode_request(in_proto, raw_body, model_hint)
        .map_err(|err| GatewayError::BadRequest(format!("invalid request payload: {err}")))?;

    if let Some(flag) = force_stream {
        raw_canonical_req.stream = flag;
    }

    if raw_canonical_req.model.trim().is_empty() {
        return Err(GatewayError::BadRequest(
            "request is missing required `model` field".to_string(),
        ));
    }

    let cfg = state.config_snapshot();
    raw_canonical_req.model = normalize_model_ref(&raw_canonical_req.model, &cfg);

    // 2. Resolve target early so scoped client-key model/provider checks know the target.
    let parsed_target = ModelTarget::parse(&raw_canonical_req.model, &cfg);
    match &parsed_target {
        Ok(ModelTarget::Direct { provider_id, .. }) => {
            enforce_client_model_access(
                &state,
                &principal,
                &raw_canonical_req.model,
                Some(provider_id),
            )?;
        }
        Ok(ModelTarget::Group { group_id }) => {
            let group_prefixed = format!("group/{group_id}");
            if enforce_client_model_access(&state, &principal, &raw_canonical_req.model, None)
                .is_err()
            {
                enforce_client_model_access(&state, &principal, &group_prefixed, None)?;
            }
        }
        Err(_) => {
            enforce_client_model_access(&state, &principal, &raw_canonical_req.model, None)?;
        }
    }

    // 3. Enforce scoped client-key expiry, budgets, token limits, and RPM before forwarding.
    enforce_client_budget(&state, &principal).await?;

    let target = parsed_target.map_err(map_router_error)?;

    // 4. Compute non-sensitive SHA-256 routing sticky fingerprint (header/key-first) and
    //    model-independent redaction session fingerprint.
    let session_id = principal_session_id(&principal);
    let explicit_affinity = resolve_explicit_session_affinity(headers, &raw_canonical_req);
    let first_user_hint = first_user_message_hint(&raw_canonical_req);
    let session_fp = compute_stable_session_fingerprint(
        explicit_affinity.as_deref(),
        &session_id,
        &raw_canonical_req.model,
        raw_canonical_req.system.as_deref(),
        &first_user_hint,
    );
    let redaction_fp = compute_stable_session_fingerprint(
        explicit_affinity.as_deref(),
        &session_id,
        "",
        None,
        &first_user_hint,
    );

    let req_id = format!("req_{}", uuid::Uuid::new_v4().simple());
    let client_key_id = principal_client_key_id(&principal);

    // 5. Route planning (direct with session affinity vs group) & client-key candidate scoping.
    let mut plan = match &target {
        ModelTarget::Direct {
            provider_id,
            model_id,
        } => state
            .router
            .plan_direct_with_session(&cfg, provider_id, model_id, Some(&session_fp), Utc::now())
            .map_err(map_router_error)?,
        ModelTarget::Group { .. } => state
            .router
            .plan_route_detailed(&cfg, &raw_canonical_req.model, Some(&session_fp), Utc::now())
            .map_err(map_router_error)?,
    };

    if let Some(AuthPrincipal::ClientKey { ref id }) = principal {
        if let Some(ck) = cfg.find_client_key(id) {
            let had_candidates = !plan.candidates.is_empty();
            let group_prefixed = match &target {
                ModelTarget::Group { group_id } => Some(format!("group/{group_id}")),
                ModelTarget::Direct { .. } => None,
            };
            plan.candidates.retain(|c| {
                let candidate_direct = format!("{}/{}", c.provider_id, c.model_id);
                ck.allows_model_request(&raw_canonical_req.model, Some(&c.provider_id))
                    || group_prefixed
                        .as_deref()
                        .is_some_and(|gp| ck.allows_model_request(gp, Some(&c.provider_id)))
                    || ck.allows_model_request(&candidate_direct, Some(&c.provider_id))
            });
            if had_candidates && plan.candidates.is_empty() {
                return Err(GatewayError::Forbidden(format!(
                    "client key '{}' is not permitted to access any candidate provider for '{}'",
                    ck.name, raw_canonical_req.model
                )));
            }
        }
    }

    if plan.candidates.is_empty() {
        record_usage(
            &state,
            UsageContext {
                req_id: &req_id,
                ts: request_ts,
                client_key_id: client_key_id.clone(),
                provider_id: "unknown",
                model_id: &raw_canonical_req.model,
                group_id: None,
                agent_id: agent_id.clone(),
                in_proto,
                redacted_count: 0,
                streamed: raw_canonical_req.stream,
                request_started,
            },
            404,
            CanonicalUsage::default(),
            0.0,
            None,
            Some("no_candidates"),
        )
        .await;
        return Err(GatewayError::NotFound(
            "no eligible routing candidates available".to_string(),
        ));
    }

    let max_total_attempts: u32 = if plan.max_retries > 0 {
        plan.max_retries.saturating_add(1)
    } else {
        u32::MAX
    };
    let mut attempts_done: u32 = 0;
    let global_default_proxy = cfg.gateway.default_proxy.clone();
    let gateway_timeout_secs = cfg.gateway.request_timeout_secs.max(1);
    let mut last_error: Option<GatewayError> = None;
    let mut redacted_cache: Option<RedactedRequestCache> = None;
    let mut rpm_throttled: Vec<&RouteCandidate> = Vec::new();

    for pass in 0..2 {
        let force_bypass_rpm = pass == 1;
        let candidates_iter: Vec<&RouteCandidate> = if pass == 0 {
            plan.candidates.iter().collect()
        } else {
            if rpm_throttled.is_empty() || attempts_done >= max_total_attempts {
                break;
            }
            std::mem::take(&mut rpm_throttled)
        };

        for candidate in candidates_iter {
            if attempts_done >= max_total_attempts {
                break;
            }
            let provider = match cfg.find_provider(&candidate.provider_id) {
                Some(p) if p.enabled => p.clone(),
                _ => {
                    record_candidate_failure(
                        &state.router,
                        candidate,
                        Some(503),
                        None,
                        &plan,
                        Utc::now(),
                    );
                    last_error = Some(GatewayError::BadGateway(format!(
                        "provider unavailable: {}",
                        candidate.provider_id
                    )));
                    continue;
                }
            };

            let (effective_req, redactor_engine, redaction_active, redacted_count) =
                if provider.effective_skip_redaction() {
                    (&raw_canonical_req, None, false, 0u32)
                } else {
                    if redacted_cache.is_none() {
                        let (redacted_req, engine, active, count) = apply_inbound_redaction(
                            &state,
                            raw_canonical_req.clone(),
                            &redaction_fp,
                            &req_id,
                        )
                        .await?;
                        redacted_cache = Some(RedactedRequestCache {
                            req: redacted_req,
                            engine,
                            active,
                            count,
                        });
                    }
                    match redacted_cache.as_ref() {
                        Some(c) => (&c.req, c.engine.clone(), c.active, c.count),
                        None => (&raw_canonical_req, None, false, 0u32),
                    }
                };

            let group_cfg = candidate
                .group_id
                .as_deref()
                .and_then(|gid| cfg.find_group(gid))
                .cloned();
            let member_max_rpm = resolve_member_max_rpm(&cfg, candidate);
            let model_info = lookup_model_info(&cfg, &candidate.provider_id, &candidate.model_id);

            let outcome = match &provider.kind {
                ProviderKind::Plugin { plugin_id } => {
                    try_plugin_candidate(
                        &state,
                        &cfg,
                        &provider,
                        plugin_id,
                        candidate,
                        &group_cfg,
                        &plan,
                        member_max_rpm,
                        force_bypass_rpm,
                        gateway_timeout_secs,
                        &model_info,
                        effective_req,
                        in_proto,
                        &req_id,
                        &session_fp,
                        &redaction_fp,
                        &client_key_id,
                        &agent_id,
                        redactor_engine,
                        redaction_active,
                        redacted_count,
                        request_started,
                        request_ts,
                    )
                    .await
                }
                ProviderKind::ApiKey | ProviderKind::Local => {
                    try_http_candidate(
                        &state,
                        &provider,
                        candidate,
                        &group_cfg,
                        &plan,
                        member_max_rpm,
                        force_bypass_rpm,
                        global_default_proxy.as_deref(),
                        gateway_timeout_secs,
                        &model_info,
                        effective_req,
                        in_proto,
                        &req_id,
                        &session_fp,
                        &redaction_fp,
                        &client_key_id,
                        &agent_id,
                        redactor_engine,
                        redaction_active,
                        redacted_count,
                        request_started,
                        request_ts,
                    )
                    .await
                }
            };

            match outcome {
                CandidateOutcome::Done(response) => return Ok(response),
                CandidateOutcome::Fatal(err) => return Err(err),
                CandidateOutcome::RpmThrottled => {
                    if !force_bypass_rpm {
                        rpm_throttled.push(candidate);
                    }
                    continue;
                }
                CandidateOutcome::Skip(err) => {
                    last_error = Some(err);
                    continue;
                }
                CandidateOutcome::Retry(err) => {
                    attempts_done = attempts_done.saturating_add(1);
                    last_error = Some(err);
                    continue;
                }
            }
        }
    }

    let err = last_error.unwrap_or_else(|| {
        GatewayError::BadGateway("all upstream routing candidates failed".to_string())
    });
    let status = err.status_code().as_u16();
    let error_kind = if status == 429 {
        "rate_limited"
    } else if status == 503 {
        "unavailable"
    } else {
        "upstream_error"
    };
    let last_candidate = plan.candidates.last();
    let recorded_redacted_count = redacted_cache.as_ref().map_or(0, |c| c.count);
    record_usage(
        &state,
        UsageContext {
            req_id: &req_id,
            ts: request_ts,
            client_key_id,
            provider_id: last_candidate
                .map(|c| c.provider_id.as_str())
                .unwrap_or("unknown"),
            model_id: last_candidate
                .map(|c| c.model_id.as_str())
                .unwrap_or(&raw_canonical_req.model),
            group_id: last_candidate.and_then(|c| c.group_id.clone()),
            agent_id,
            in_proto,
            redacted_count: recorded_redacted_count,
            streamed: raw_canonical_req.stream,
            request_started,
        },
        status,
        CanonicalUsage::default(),
        0.0,
        None,
        Some(error_kind),
    )
    .await;

    Err(err)
}

pub(crate) enum CandidateOutcome {
    Done(Response),
    Retry(GatewayError),
    Skip(GatewayError),
    Fatal(GatewayError),
    RpmThrottled,
}

// ---------- Shared routing & usage accounting helpers ----------

pub(crate) fn record_candidate_failure(
    router: &RouterEngine,
    candidate: &RouteCandidate,
    status_code: Option<u16>,
    retry_after_secs: Option<u64>,
    plan: &RoutePlan,
    now: DateTime<Utc>,
) {
    let (base_secs, max_secs) = match candidate.cooldown_secs {
        Some(cs) => (cs, cs),
        None => (plan.cooldown_base_secs, plan.cooldown_max_secs),
    };
    router.record_failure_with_policy(
        candidate,
        status_code,
        retry_after_secs,
        base_secs,
        max_secs,
        now,
    );
}

pub(crate) fn record_stream_failure(
    router: &RouterEngine,
    candidate: &RouteCandidate,
    group_cfg: Option<&RoutingGroup>,
    status_code: Option<u16>,
) {
    let (base_secs, max_secs) = match candidate.cooldown_secs {
        Some(cs) => (cs, cs),
        None => match group_cfg {
            Some(g) => (g.cooldown_base_secs, g.cooldown_max_secs),
            None => (BASE_COOLDOWN_SECS, MAX_COOLDOWN_SECS),
        },
    };
    router.record_failure_with_policy(
        candidate,
        status_code.or(Some(502)),
        None,
        base_secs,
        max_secs,
        Utc::now(),
    );
}

pub(crate) fn record_route_success(
    router: &RouterEngine,
    candidate: &RouteCandidate,
    group_cfg: Option<&RoutingGroup>,
    session_fp: &str,
    usage: &CanonicalUsage,
    now: DateTime<Utc>,
) {
    router.record_success(
        candidate,
        group_cfg,
        Some(session_fp),
        usage.total_tokens(),
        now,
    );
    if !session_fp.is_empty() {
        let should_record_cache = match group_cfg {
            Some(g) => g.sticky_mode != StickyMode::Off && g.sticky_ttl_secs > 0,
            None => true,
        };
        if should_record_cache {
            let scope_id = match group_cfg {
                Some(g) => g.id.clone(),
                None => format!("direct:{}:{}", candidate.provider_id, candidate.model_id),
            };
            let cache_tokens = usage
                .cache_read_tokens
                .saturating_add(usage.cache_write_tokens);
            router.record_cache_activity(
                &scope_id,
                session_fp,
                &candidate.provider_id,
                &candidate.member_key,
                cache_tokens,
                usage.input_tokens,
            );
        }
    }
}

pub(crate) fn estimate_usage_cost(model_info: Option<&ModelInfo>, usage: &CanonicalUsage) -> f64 {
    model_info
        .map(|info| {
            estimate_cost_usd(
                info,
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens,
            )
        })
        .unwrap_or(0.0)
}

pub(crate) fn collect_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, val)| {
            val.to_str()
                .ok()
                .map(|s| (name.as_str().to_string(), s.to_string()))
        })
        .collect()
}

pub(crate) struct UsageContext<'a> {
    pub req_id: &'a str,
    pub ts: DateTime<Utc>,
    pub client_key_id: Option<String>,
    pub provider_id: &'a str,
    pub model_id: &'a str,
    pub group_id: Option<String>,
    pub agent_id: Option<String>,
    pub in_proto: WireProtocol,
    pub redacted_count: u32,
    pub streamed: bool,
    pub request_started: Instant,
}

pub(crate) async fn record_usage(
    state: &GatewayState,
    ctx: UsageContext<'_>,
    status_code: u16,
    usage: CanonicalUsage,
    cost_usd: f64,
    ttft_ms: Option<u64>,
    error_kind: Option<&str>,
) {
    let rec = UsageRecord {
        id: ctx.req_id.to_string(),
        ts: ctx.ts,
        client_key_id: ctx.client_key_id,
        provider_id: ctx.provider_id.to_string(),
        model_id: ctx.model_id.to_string(),
        group_id: ctx.group_id,
        protocol: ctx.in_proto.as_str().to_string(),
        status_code,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_write_tokens: usage.cache_write_tokens,
        reasoning_tokens: usage.reasoning_tokens,
        cost_usd,
        latency_ms: ctx.request_started.elapsed().as_millis() as u64,
        ttft_ms,
        redacted_count: ctx.redacted_count,
        streamed: ctx.streamed,
        error_kind: error_kind.map(str::to_string),
        agent_id: ctx.agent_id,
        source: Some("gateway".to_string()),
    };
    if let Err(err) = state.record_request_async(rec).await {
        tracing::warn!(error = %err, "failed to persist usage record");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infer_agent_id_prefers_header_and_maps_known_user_agents() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::USER_AGENT,
            HeaderValue::from_static("claude-code/1.2.3"),
        );
        assert_eq!(infer_agent_id(&headers).as_deref(), Some("claude-code"));

        headers.insert("x-pica-agent", HeaderValue::from_static("custom-agent"));
        assert_eq!(infer_agent_id(&headers).as_deref(), Some("custom-agent"));

        for (ua, expected) in [
            ("oh-my-pi/0.9", Some("omp")),
            ("omp/0.2", Some("omp")),
            ("codex-cli/0.5", Some("codex")),
            ("gemini-cli/1.0", Some("gemini-cli")),
            ("opencode/2.0", Some("opencode")),
            ("antigravity-desktop/1.0", Some("agy")),
            ("agy-cli/0.3", Some("agy-cli")),
            ("curl/8.5.0", None),
        ] {
            let mut h = HeaderMap::new();
            h.insert(header::USER_AGENT, HeaderValue::from_static(ua));
            assert_eq!(infer_agent_id(&h).as_deref(), expected, "ua={ua}");
        }
    }

    #[test]
    fn resolve_explicit_session_affinity_supports_headers_and_prompt_cache_key() {
        let mut req = CanonicalRequest::default();
        let mut headers = HeaderMap::new();
        assert_eq!(resolve_explicit_session_affinity(&headers, &req), None);

        // Body `prompt_cache_key` acts as explicit affinity fallback when headers are absent.
        req.prompt_cache_key = Some("  conv-body-1  ".to_string());
        assert_eq!(
            resolve_explicit_session_affinity(&headers, &req).as_deref(),
            Some("conv-body-1")
        );

        // `x-prompt-cache-key` header takes precedence over body `prompt_cache_key`.
        headers.insert("x-prompt-cache-key", HeaderValue::from_static("hdr-cache-2"));
        assert_eq!(
            resolve_explicit_session_affinity(&headers, &req).as_deref(),
            Some("hdr-cache-2")
        );

        // `x-session-id` takes precedence over `x-prompt-cache-key`.
        headers.insert("x-session-id", HeaderValue::from_static("sess-id-3"));
        assert_eq!(
            resolve_explicit_session_affinity(&headers, &req).as_deref(),
            Some("sess-id-3")
        );

        // `x-session-affinity` has highest precedence.
        headers.insert("x-session-affinity", HeaderValue::from_static("affinity-4"));
        assert_eq!(
            resolve_explicit_session_affinity(&headers, &req).as_deref(),
            Some("affinity-4")
        );
    }
}
