use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use chrono::{Duration, Utc};
use pica_core::{AppConfig, AuthPrincipal, GatewayConfig};

use crate::error::GatewayError;
use crate::state::GatewayState;

/// Extracts an API token from all supported client conventions:
/// - `Authorization: Bearer <token>`
/// - `x-api-key: <token>` (Anthropic clients)
/// - `x-goog-api-key: <token>` or `?key=<token>` (Gemini clients)
pub fn extract_token(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(token) = pica_core::extract_bearer_token(auth) {
            return Some(token.to_string());
        }
    }

    if let Some(val) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    if let Some(val) = headers
        .get("x-goog-api-key")
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    if let Some(query) = uri.query() {
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            if k.eq_ignore_ascii_case("key") {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    None
}

/// Validates an `Origin` header value against same-origin loopback/LAN rules and configured allowlist.
///
/// - Rejects `Origin: null` and foreign domains unless explicitly present in `allowed_origins`.
/// - Allows `http://127.0.0.1:<port>`, `http://localhost:<port>`, and `http://[::1]:<port>`
///   matching the configured listener port or the loopback port in the HTTP `Host` header.
/// - When the gateway is bound to a non-loopback host (`!is_loopback_host(&cfg.host)`) AND
///   `cfg.allow_lan_admin` is `true`, allows same-origin `http://<host>:<port>` matching the
///   HTTP `Host` header when `<host>` is an RFC1918 private IPv4 or loopback address.
pub fn is_origin_allowed(origin: &str, cfg: &GatewayConfig, request_host: Option<&str>) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty() {
        return false;
    }

    let normalized = trimmed.trim_end_matches('/');
    if cfg.allowed_origins.iter().any(|allowed| {
        allowed
            .trim()
            .trim_end_matches('/')
            .eq_ignore_ascii_case(normalized)
    }) {
        return true;
    }

    let Ok(url) = url::Url::parse(trimmed) else {
        return false;
    };
    if url.scheme() != "http" {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if !url.path().is_empty() && url.path() != "/" {
        return false;
    }
    if url.query().is_some() || url.fragment().is_some() {
        return false;
    }

    let Some(raw_host) = url.host_str() else {
        return false;
    };
    let host_unbracketed = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host);

    let Some(origin_port) = url.port_or_known_default() else {
        return false;
    };

    if pica_core::is_loopback_host(host_unbracketed) {
        if origin_port == cfg.port {
            return true;
        }
        if let Some(host_hdr) = request_host {
            if let Some((h_host, h_port)) = parse_host_header(host_hdr) {
                let effective_port = h_port.unwrap_or(80);
                if pica_core::is_loopback_host(&h_host) && effective_port == origin_port {
                    return true;
                }
            }
        }
        return false;
    }

    if !pica_core::is_loopback_host(&cfg.host) && cfg.allow_lan_admin {
        let is_private_lan_ipv4 = host_unbracketed
            .parse::<Ipv4Addr>()
            .is_ok_and(|ip| ip.is_private() || ip.is_loopback());
        if is_private_lan_ipv4 {
            if let Some(host_hdr) = request_host {
                if let Some((h_host, h_port)) = parse_host_header(host_hdr) {
                    let effective_port = h_port.unwrap_or(80);
                    if h_host.eq_ignore_ascii_case(host_unbracketed)
                        && effective_port == origin_port
                    {
                        return true;
                    }
                }
            }
        }
    }

    false
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn matches_expired_client_key(token: &str, cfg: &AppConfig) -> bool {
    let candidate_hash = pica_core::hash_token(token);
    let now = Utc::now();
    let mut expired_match = false;
    for ck in &cfg.client_keys {
        if ck.enabled && ck.is_expired(now) && constant_time_str_eq(&candidate_hash, &ck.key_hash) {
            expired_match = true;
        }
    }
    expired_match
}

fn parse_host_header(raw: &str) -> Option<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        return Some((host.to_string(), port));
    }
    match trimmed.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            let parsed = port.parse::<u16>().ok()?;
            Some((host.to_string(), Some(parsed)))
        }
        _ => Some((trimmed.to_string(), None)),
    }
}

/// Global security middleware enforcing:
/// 1. Strict Origin/CORS validation + preflight handling.
/// 2. LAN admin guardrail: non-loopback peers are blocked from `/api/*` (except `GET /api/health`)
///    unless `allow_lan_admin` is explicitly enabled.
/// 3. Mandatory local authentication when `require_local_auth` is true OR when bound to a
///    non-loopback host (fail-closed LAN auth).
/// 4. RBAC: `/api/*` (except `GET /api/health`) requires `AuthPrincipal::LocalAdmin`.
/// 5. Attaches verified `Option<AuthPrincipal>` to request extensions for downstream handlers.
pub async fn guard_middleware(
    State(state): State<Arc<GatewayState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let gw_cfg = {
        let cfg = state.config_read();
        let mut gw = cfg.gateway.clone();
        gw.host = state.runtime_host();
        gw.port = state.runtime_port();
        gw
    };
    let effective_require_local_auth =
        gw_cfg.require_local_auth || !pica_core::is_loopback_host(&gw_cfg.host);

    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let host_header = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if let Some(ref origin_val) = origin {
        if !is_origin_allowed(origin_val, &gw_cfg, host_header.as_deref()) {
            return GatewayError::Forbidden("origin not allowed".to_string()).into_response();
        }

        if req.method() == Method::OPTIONS {
            return build_preflight_response(origin_val);
        }
    }

    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let is_management_api = path == "/api" || path.starts_with("/api/");
    let is_proxy_path = path == "/v1"
        || path.starts_with("/v1/")
        || path == "/v1beta"
        || path.starts_with("/v1beta/");
    let is_health_get = path == "/api/health" && method == Method::GET;

    // LAN management guardrail: restrict management API to loopback unless explicitly enabled.
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    if let Some(ip) = peer_ip {
        if !is_loopback_ip(ip) && is_management_api && !is_health_get && !gw_cfg.allow_lan_admin {
            return GatewayError::Forbidden(
                "management API is restricted to localhost; enable allow_lan_admin in gateway settings or use a scoped client key on /v1/*"
                    .to_string(),
            )
            .into_response();
        }
    }

    // Static embedded Web Console assets (`/`, `/assets/*`, SPA fallback) and `GET /api/health`
    // are public so browsers can bootstrap the SPA before attaching the local key.
    let requires_auth = is_proxy_path || (is_management_api && !is_health_get);

    // Authenticate token if present, or require it when on protected paths.
    let token = extract_token(req.headers(), req.uri());
    let principal: Option<AuthPrincipal> = if requires_auth {
        match token {
            Some(tok) => {
                let (verified, expired) = {
                    let cfg = state.config_read();
                    let verified = state.verify_token(&tok, &cfg);
                    let expired = verified.is_none() && matches_expired_client_key(&tok, &cfg);
                    (verified, expired)
                };
                match verified {
                    Some(p) => Some(p),
                    None if expired => {
                        return GatewayError::Unauthorized("client key has expired".to_string())
                            .into_response();
                    }
                    None => {
                        return GatewayError::Unauthorized(
                            "invalid or missing local API key".to_string(),
                        )
                        .into_response();
                    }
                }
            }
            None => {
                if effective_require_local_auth {
                    return GatewayError::Unauthorized("missing local API key".to_string())
                        .into_response();
                }
                None
            }
        }
    } else {
        None
    };

    // RBAC for management API endpoints (except GET /api/health).
    if is_management_api
        && !is_health_get
        && (effective_require_local_auth || principal.is_some())
    {
        match &principal {
            Some(AuthPrincipal::LocalAdmin) => {}
            Some(AuthPrincipal::ClientKey { .. }) => {
                return GatewayError::Forbidden(
                    "management API requires local admin key".to_string(),
                )
                .into_response();
            }
            None => {
                return GatewayError::Unauthorized(
                    "management API requires authentication".to_string(),
                )
                .into_response();
            }
        }
    }

    req.extensions_mut().insert(principal);

    let mut response = next.run(req).await;

    if let Some(origin_val) = origin {
        if let Ok(hv) = HeaderValue::from_str(&origin_val) {
            response
                .headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
            response
                .headers_mut()
                .append(header::VARY, HeaderValue::from_static("Origin"));
        }
    }

    response
}

fn build_preflight_response(origin: &str) -> Response {
    let mut resp = StatusCode::NO_CONTENT.into_response();
    let headers = resp.headers_mut();
    if let Ok(hv) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Authorization, Content-Type, x-api-key, x-goog-api-key, anthropic-version, anthropic-beta, x-session-affinity, x-session-id, x-prompt-cache-key, x-pica-agent",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    resp
}

/// Checks whether a scoped `ClientKey` is allowed to access `requested_model` (and optionally
/// `resolved_provider_id`).
///
/// Returns `401 Unauthorized` when the key is missing, disabled, or expired, and
/// `403 Forbidden` when disallowed by `allowed_models` or `allowed_providers`.
pub fn enforce_client_model_access(
    state: &GatewayState,
    principal: &Option<AuthPrincipal>,
    requested_model: &str,
    resolved_provider_id: Option<&str>,
) -> Result<(), GatewayError> {
    let Some(AuthPrincipal::ClientKey { id }) = principal else {
        return Ok(());
    };

    let ck = {
        let cfg = state.config_read();
        cfg.find_client_key(id).cloned()
    };
    let Some(ck) = ck else {
        return Err(GatewayError::Unauthorized(
            "client key no longer exists".to_string(),
        ));
    };
    if !ck.enabled {
        return Err(GatewayError::Unauthorized(
            "client key is disabled".to_string(),
        ));
    }
    if ck.is_expired(Utc::now()) {
        return Err(GatewayError::Unauthorized(
            "client key has expired".to_string(),
        ));
    }
    if !ck.allows_model_request(requested_model, resolved_provider_id) {
        return Err(GatewayError::Forbidden(format!(
            "client key '{}' is not permitted to access model '{requested_model}'",
            ck.name
        )));
    }
    Ok(())
}

/// Checks expiry, configured daily/monthly USD budgets, daily/monthly token limits, and
/// sliding-window RPM limits for a `ClientKey`.
///
/// Returns `401 Unauthorized` if missing/disabled/expired, or `429 Too Many Requests` when
/// any configured budget or rate limit is exceeded.
pub async fn enforce_client_budget(
    state: &GatewayState,
    principal: &Option<AuthPrincipal>,
) -> Result<(), GatewayError> {
    let Some(AuthPrincipal::ClientKey { id }) = principal else {
        return Ok(());
    };

    let ck = {
        let cfg = state.config_read();
        cfg.find_client_key(id).cloned()
    };
    let Some(ck) = ck else {
        return Err(GatewayError::Unauthorized(
            "client key no longer exists".to_string(),
        ));
    };
    if !ck.enabled {
        return Err(GatewayError::Unauthorized(
            "client key is disabled".to_string(),
        ));
    }

    let now = Utc::now();
    if ck.is_expired(now) {
        return Err(GatewayError::Unauthorized(
            "client key has expired".to_string(),
        ));
    }

    let day_ago = now - Duration::days(1);
    let month_ago = now - Duration::days(30);

    if ck.daily_budget_usd.is_some() || ck.daily_token_limit.is_some() {
        let (spend, tokens) = state
            .client_spend_and_tokens_since_async(ck.id.clone(), day_ago)
            .await?;
        if let Some(daily_usd) = ck.daily_budget_usd {
            if spend >= daily_usd {
                return Err(GatewayError::TooManyRequests(format!(
                    "daily USD budget exceeded ({spend:.4} >= {daily_usd:.4})"
                )));
            }
        }
        if let Some(daily_tokens) = ck.daily_token_limit {
            if tokens >= daily_tokens {
                return Err(GatewayError::TooManyRequests(format!(
                    "daily token limit exceeded ({tokens} >= {daily_tokens})"
                )));
            }
        }
    }

    if ck.monthly_budget_usd.is_some() || ck.monthly_token_limit.is_some() {
        let (spend, tokens) = state
            .client_spend_and_tokens_since_async(ck.id.clone(), month_ago)
            .await?;
        if let Some(monthly_usd) = ck.monthly_budget_usd {
            if spend >= monthly_usd {
                return Err(GatewayError::TooManyRequests(format!(
                    "monthly USD budget exceeded ({spend:.4} >= {monthly_usd:.4})"
                )));
            }
        }
        if let Some(monthly_tokens) = ck.monthly_token_limit {
            if tokens >= monthly_tokens {
                return Err(GatewayError::TooManyRequests(format!(
                    "monthly token limit exceeded ({tokens} >= {monthly_tokens})"
                )));
            }
        }
    }

    if let Some(rpm) = ck.rpm_limit {
        if let Err(retry_after) = state.router.check_and_record_client_rpm(&ck.id, rpm) {
            return Err(GatewayError::TooManyRequests(format!(
                "client key RPM limit exceeded ({rpm} RPM; retry after {retry_after}s)"
            )));
        }
    }

    Ok(())
}

pub fn principal_client_key_id(principal: &Option<AuthPrincipal>) -> Option<String> {
    match principal {
        Some(AuthPrincipal::ClientKey { id }) => Some(id.clone()),
        _ => None,
    }
}

pub fn principal_session_id(principal: &Option<AuthPrincipal>) -> String {
    match principal {
        Some(AuthPrincipal::ClientKey { id }) => format!("ck:{id}"),
        Some(AuthPrincipal::LocalAdmin) => "local-admin".to_string(),
        None => "anonymous".to_string(),
    }
}
