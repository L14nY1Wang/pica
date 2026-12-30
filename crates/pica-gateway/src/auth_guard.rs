use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use pica_core::{AuthPrincipal, GatewayConfig, TokenVerifyResult};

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
///   HTTP `Host` header when `<host>` is a private LAN, RFC 6598 CGNAT/VPN (`100.64.0.0/10`),
///   link-local, IPv6 ULA, or loopback IP address.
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
        let is_lan_ip = host_unbracketed
            .parse::<IpAddr>()
            .is_ok_and(is_lan_or_vpn_ip);
        if is_lan_ip {
            if let Some(host_hdr) = request_host {
                if let Some((h_host, h_port)) = parse_host_header(host_hdr) {
                    let effective_port = h_port.unwrap_or(80);
                    let same_host = match (
                        host_unbracketed.parse::<IpAddr>(),
                        h_host.parse::<IpAddr>(),
                    ) {
                        (Ok(a), Ok(b)) => a == b,
                        _ => h_host.eq_ignore_ascii_case(host_unbracketed),
                    };
                    if same_host && effective_port == origin_port {
                        return true;
                    }
                }
            }
        }
    }

    false
}

fn is_lan_or_vpn_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            // RFC 6598 shared address space (100.64.0.0/10), widely used by Tailscale/VPN overlays.
            let is_cgnat = a == 100 && (b & 0b1100_0000) == 64;
            v4.is_private() || v4.is_loopback() || v4.is_link_local() || is_cgnat
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_lan_or_vpn_ip(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            v6.is_loopback() || is_ula || is_link_local
        }
    }
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

fn parse_host_header(raw: &str) -> Option<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        let port = if after.is_empty() {
            None
        } else {
            Some(after.strip_prefix(':')?.parse::<u16>().ok()?)
        };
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
    let cfg = state.config_read();
    let runtime_host = state.runtime_host();
    let runtime_port = state.runtime_port();
    let effective_require_local_auth =
        cfg.gateway.require_local_auth || !pica_core::is_loopback_host(&runtime_host);
    let allow_lan_admin = cfg.gateway.allow_lan_admin;

    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(ref origin_val) = origin {
        let host_header = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok());
        let mut gw_cfg = cfg.gateway.clone();
        gw_cfg.host = runtime_host;
        gw_cfg.port = runtime_port;
        if !is_origin_allowed(origin_val, &gw_cfg, host_header) {
            return GatewayError::Forbidden("origin not allowed".to_string()).into_response();
        }

        if req.method() == Method::OPTIONS {
            return build_preflight_response(origin_val);
        }
    }
    drop(cfg);

    let (is_management_api, is_proxy_path, is_health_get) = {
        let path = req.uri().path();
        let is_mgmt = path == "/api" || path.starts_with("/api/");
        let is_proxy = path == "/v1"
            || path.starts_with("/v1/")
            || path == "/v1beta"
            || path.starts_with("/v1beta/");
        let is_health = path == "/api/health" && *req.method() == Method::GET;
        (is_mgmt, is_proxy, is_health)
    };

    // LAN management guardrail: restrict management API to loopback unless explicitly enabled.
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    if let Some(ip) = peer_ip {
        if !is_loopback_ip(ip) && is_management_api && !is_health_get && !allow_lan_admin {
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
    let principal: Option<AuthPrincipal> = if requires_auth {
        match extract_token(req.headers(), req.uri()) {
            Some(tok) => match state.verify_token_fast(&tok) {
                TokenVerifyResult::Valid(p) => Some(p),
                TokenVerifyResult::ExpiredClientKey => {
                    return GatewayError::Unauthorized("client key has expired".to_string())
                        .into_response();
                }
                TokenVerifyResult::Invalid => {
                    return GatewayError::Unauthorized(
                        "invalid or missing local API key".to_string(),
                    )
                    .into_response();
                }
            },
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

    let needs_daily = ck.daily_budget_usd.is_some() || ck.daily_token_limit.is_some();
    let needs_monthly = ck.monthly_budget_usd.is_some() || ck.monthly_token_limit.is_some();

    if needs_daily || needs_monthly {
        let (today_spend, today_tokens, month_spend, month_tokens) = state
            .client_budget_snapshot_async(&ck.id, now)
            .await?;

        if let Some(daily_usd) = ck.daily_budget_usd {
            if today_spend >= daily_usd {
                return Err(GatewayError::TooManyRequests(format!(
                    "daily USD budget exceeded ({today_spend:.4} >= {daily_usd:.4})"
                )));
            }
        }
        if let Some(daily_tokens) = ck.daily_token_limit {
            if today_tokens >= daily_tokens {
                return Err(GatewayError::TooManyRequests(format!(
                    "daily token limit exceeded ({today_tokens} >= {daily_tokens})"
                )));
            }
        }
        if let Some(monthly_usd) = ck.monthly_budget_usd {
            if month_spend >= monthly_usd {
                return Err(GatewayError::TooManyRequests(format!(
                    "monthly USD budget exceeded ({month_spend:.4} >= {monthly_usd:.4})"
                )));
            }
        }
        if let Some(monthly_tokens) = ck.monthly_token_limit {
            if month_tokens >= monthly_tokens {
                return Err(GatewayError::TooManyRequests(format!(
                    "monthly token limit exceeded ({month_tokens} >= {monthly_tokens})"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_host_header_handles_valid_and_rejects_malformed_bracketed_ipv6() {
        assert_eq!(parse_host_header("[::1]"), Some(("::1".to_string(), None)));
        assert_eq!(
            parse_host_header("[::1]:3426"),
            Some(("::1".to_string(), Some(3426)))
        );
        assert_eq!(
            parse_host_header("[fd00::1]:8080"),
            Some(("fd00::1".to_string(), Some(8080)))
        );

        // Fail closed on malformed suffixes / invalid ports / missing brackets / empty host.
        assert_eq!(parse_host_header("[fd00::1]:99999"), None);
        assert_eq!(parse_host_header("[fd00::1]garbage"), None);
        assert_eq!(parse_host_header("[fd00::1]:"), None);
        assert_eq!(parse_host_header("[fd00::1]:abc"), None);
        assert_eq!(parse_host_header("[fd00::1"), None);
        assert_eq!(parse_host_header("[]"), None);
        assert_eq!(parse_host_header("[] :80"), None);

        // Verify is_origin_allowed rejects malformed bracketed IPv6 Host headers (cannot fall
        // back to port 80 and match http://[fd00::1]).
        let mut cfg = GatewayConfig::default();
        cfg.host = "::".to_string();
        cfg.port = 3426;
        cfg.allow_lan_admin = true;
        assert!(is_origin_allowed(
            "http://[fd00::1]",
            &cfg,
            Some("[fd00::1]")
        ));
        assert!(is_origin_allowed(
            "http://[fd00::1]:3426",
            &cfg,
            Some("[fd00::1]:3426")
        ));
        assert!(!is_origin_allowed(
            "http://[fd00::1]",
            &cfg,
            Some("[fd00::1]:99999")
        ));
        assert!(!is_origin_allowed(
            "http://[fd00::1]",
            &cfg,
            Some("[fd00::1]garbage")
        ));
        assert!(!is_origin_allowed(
            "http://[::1]",
            &cfg,
            Some("[::1]:99999")
        ));
    }
}
