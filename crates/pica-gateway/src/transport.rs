//! Shared outbound HTTP transport primitives, credential-safe error redaction,
//! bounded response readers, and provider connectivity probing.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::http::{header, HeaderValue};
use futures_util::StreamExt;
use pica_core::{redact_proxy_url, ProviderConfig, ProviderKind, ResolvedProxy, WireProtocol};
use pica_proto::{
    encode_request, extract_upstream_error_details, models_probe_url, upstream_path,
    CanonicalMessage, CanonicalRequest,
};

use crate::error::GatewayError;

/// Maximum response body size buffered for non-streaming upstream/plugin responses (32 MiB).
pub const MAX_NON_STREAM_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Result of a live HTTP provider connectivity or per-model probe.
#[derive(Debug, Clone)]
pub struct HttpProviderProbeResult {
    pub ok: bool,
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub message: String,
    pub model_tested: Option<String>,
    pub proxy_used: Option<String>,
    pub via_proxy: bool,
}

/// Reads an HTTP response body while enforcing a strict upper bound in bytes,
/// aborting immediately on oversized `Content-Length` or streaming chunk overflow.
pub async fn read_response_bytes_capped(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!(
                "response body too large ({len} bytes > {max_bytes} bytes limit)"
            ));
        }
    }
    let initial_cap = resp
        .content_length()
        .and_then(|l| usize::try_from(l).ok())
        .map(|l| l.min(max_bytes).min(64 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| e.without_url().to_string())?;
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("response body exceeded {max_bytes} bytes limit"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Reads an HTTP response body as lossy UTF-8 text while enforcing a strict byte limit.
pub async fn read_response_text_capped(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    let bytes = read_response_bytes_capped(resp, max_bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads at most `max_bytes` from an HTTP response body (stopping cleanly if the body is larger).
pub async fn read_response_prefix_capped(resp: reqwest::Response, max_bytes: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(max_bytes.min(4096));
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let Ok(chunk) = chunk_res else {
            break;
        };
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= max_bytes {
            break;
        }
    }
    buf
}

/// Appends configured `extra_query_params` onto `raw_url`, preserving existing query parameters.
pub fn apply_extra_query_params(raw_url: &str, params: &BTreeMap<String, String>) -> String {
    if params.is_empty() {
        return raw_url.to_string();
    }
    let Ok(mut parsed) = url::Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    {
        let mut pairs = parsed.query_pairs_mut();
        for (k, v) in params {
            let key = k.trim();
            if !key.is_empty() {
                pairs.append_pair(key, v);
            }
        }
    }
    parsed.into()
}

/// Builds deduplicated outbound HTTP headers combining base headers, provider `extra_headers`,
/// and protocol-appropriate authentication headers so `Authorization` / `x-api-key` never
/// append twice.
pub fn build_outbound_headers(
    provider: &ProviderConfig,
    api_key: Option<&str>,
    base_headers: &[(header::HeaderName, &'static str)],
) -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, val) in base_headers {
        map.insert(name.clone(), HeaderValue::from_static(val));
    }
    for (k, v) in &provider.extra_headers {
        if let (Ok(name), Ok(val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            map.insert(name, val);
        }
    }
    apply_protocol_auth_map(&mut map, provider.protocol, api_key);
    map
}

fn apply_protocol_auth_map(
    map: &mut reqwest::header::HeaderMap,
    protocol: WireProtocol,
    api_key: Option<&str>,
) {
    if let Some(key) = api_key.filter(|k| !k.is_empty()) {
        match protocol {
            WireProtocol::OpenAiChat | WireProtocol::OpenAiResponses => {
                if let Ok(v) = HeaderValue::from_str(&format!("Bearer {key}")) {
                    map.insert(header::AUTHORIZATION, v);
                }
            }
            WireProtocol::Anthropic => {
                if let Ok(v) = HeaderValue::from_str(key) {
                    map.insert("x-api-key", v);
                }
                if !map.contains_key("anthropic-version") {
                    map.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
                }
            }
            WireProtocol::Gemini => {
                if let Ok(v) = HeaderValue::from_str(key) {
                    map.insert("x-goog-api-key", v);
                }
            }
        }
    } else if protocol == WireProtocol::Anthropic && !map.contains_key("anthropic-version") {
        map.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    }
}

/// Attaches protocol-appropriate authentication headers to an outbound provider request,
/// replacing any pre-existing auth header key rather than appending a duplicate.
pub fn apply_protocol_auth(
    rb: reqwest::RequestBuilder,
    protocol: WireProtocol,
    api_key: Option<&str>,
) -> reqwest::RequestBuilder {
    let mut map = reqwest::header::HeaderMap::new();
    apply_protocol_auth_map(&mut map, protocol, api_key);
    rb.headers(map)
}

/// Masks any proxy URL or embedded userinfo credentials inside error/log text.
pub fn sanitize_proxy_text(raw: &str, custom_proxy_url: Option<&str>) -> String {
    let mut out = raw.to_string();
    if let Some(proxy_raw) = custom_proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let redacted = redact_proxy_url(proxy_raw);
        if proxy_raw != redacted {
            out = out.replace(proxy_raw, &redacted);
        }
        if let Some((_, rest)) = proxy_raw.split_once("://") {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            if let Some((userinfo, _)) = authority.rsplit_once('@') {
                if !userinfo.is_empty() {
                    out = out.replace(userinfo, "***");
                }
            }
        }
    }
    out
}

/// Formats a `reqwest::Error` with its request URL stripped (preventing leakage of
/// `extra_query_params` secrets) and any custom proxy credentials redacted.
pub fn sanitize_reqwest_error(err: reqwest::Error, custom_proxy_url: Option<&str>) -> String {
    sanitize_proxy_text(&err.without_url().to_string(), custom_proxy_url)
}

/// Builds a reqwest HTTP client honoring the resolved outbound proxy behavior with
/// automatic redirects disabled (`redirect::Policy::none()`) so credentials and custom
/// headers are never forwarded across cross-origin redirects.
pub fn build_no_redirect_http_client(
    resolved: &ResolvedProxy,
    timeout_secs: u64,
) -> Result<reqwest::Client, GatewayError> {
    let connect_timeout = Duration::from_secs(timeout_secs.clamp(1, 15));
    let redirect_policy = reqwest::redirect::Policy::none();
    match resolved {
        ResolvedProxy::Direct => reqwest::Client::builder()
            .no_proxy()
            .redirect(redirect_policy)
            .connect_timeout(connect_timeout)
            .build()
            .map_err(|e| {
                GatewayError::BadGateway(format!(
                    "failed to build direct HTTP client: {}",
                    sanitize_reqwest_error(e, None)
                ))
            }),
        ResolvedProxy::Custom(url) => {
            let trimmed = url.trim();
            pica_core::validate_proxy_url(trimmed).map_err(|e| {
                GatewayError::BadRequest(sanitize_proxy_text(&e.to_string(), Some(trimmed)))
            })?;
            let proxy = reqwest::Proxy::all(trimmed).map_err(|e| {
                GatewayError::BadRequest(format!(
                    "invalid proxy URL: {}",
                    sanitize_reqwest_error(e, Some(trimmed))
                ))
            })?;
            reqwest::Client::builder()
                .no_proxy()
                .proxy(proxy)
                .redirect(redirect_policy)
                .connect_timeout(connect_timeout)
                .build()
                .map_err(|e| {
                    GatewayError::BadGateway(format!(
                        "failed to build proxied HTTP client: {}",
                        sanitize_reqwest_error(e, Some(trimmed))
                    ))
                })
        }
        ResolvedProxy::System => reqwest::Client::builder()
            .redirect(redirect_policy)
            .connect_timeout(connect_timeout)
            .build()
            .map_err(|e| {
                GatewayError::BadGateway(format!(
                    "failed to build HTTP client: {}",
                    sanitize_reqwest_error(e, None)
                ))
            }),
    }
}

/// Probes an HTTP/local upstream provider either by hitting its models list endpoint
/// (falling back to a minimal chat probe on `404`/`405` when an enabled model exists)
/// or by directly probing `model_id` (optionally mapped to `upstream_id`).
///
/// Honors `provider.extra_headers`, `provider.extra_query_params`, and protocol auth,
/// and strips URLs + proxy credentials from all transport errors.
pub async fn probe_http_provider(
    client: &reqwest::Client,
    provider: &ProviderConfig,
    api_key: Option<&str>,
    model_id: Option<&str>,
    upstream_id: Option<&str>,
    proxy_hint: Option<&str>,
) -> HttpProviderProbeResult {
    let started = Instant::now();
    let echoed_model = model_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_proxy_hint = proxy_hint.map(str::trim).filter(|s| !s.is_empty());
    let via_proxy = clean_proxy_hint.is_some();
    let proxy_used = clean_proxy_hint.map(redact_proxy_url);

    let effective_key = api_key.filter(|k| !k.is_empty());
    if provider.kind == ProviderKind::ApiKey && effective_key.is_none() {
        return HttpProviderProbeResult {
            ok: false,
            status: Some(401),
            latency_ms: started.elapsed().as_millis() as u64,
            message: "missing API key in secret store".to_string(),
            model_tested: echoed_model,
            proxy_used,
            via_proxy,
        };
    }

    let timeout_secs = if echoed_model.is_some() {
        provider.timeout_secs.unwrap_or(20).clamp(5, 30)
    } else {
        provider.timeout_secs.unwrap_or(10).max(1)
    };

    if let Some(mid) = echoed_model.as_deref() {
        let probe_model_id = upstream_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                provider
                    .models
                    .iter()
                    .find(|m| m.id == mid)
                    .map(|m| m.effective_upstream_id().to_string())
            })
            .unwrap_or_else(|| mid.to_string());
        return probe_http_chat_model(
            client,
            provider,
            effective_key,
            echoed_model,
            &probe_model_id,
            timeout_secs,
            clean_proxy_hint,
            proxy_used,
            via_proxy,
            started,
        )
        .await;
    }

    let models_url = apply_extra_query_params(
        &models_probe_url(provider.protocol, &provider.base_url),
        &provider.extra_query_params,
    );
    let get_headers = build_outbound_headers(provider, effective_key, &[]);
    let resp = match client
        .get(&models_url)
        .timeout(Duration::from_secs(timeout_secs))
        .headers(get_headers)
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return HttpProviderProbeResult {
                ok: false,
                status: None,
                latency_ms: started.elapsed().as_millis() as u64,
                message: format!(
                    "request failed: {}",
                    sanitize_reqwest_error(err, clean_proxy_hint)
                ),
                model_tested: None,
                proxy_used,
                via_proxy,
            };
        }
    };

    let status = resp.status().as_u16();
    if matches!(status, 404 | 405) {
        if let Some(enabled_model) = provider.models.iter().find(|m| m.enabled) {
            let probe_model_id = enabled_model.effective_upstream_id().to_string();
            return probe_http_chat_model(
                client,
                provider,
                effective_key,
                Some(enabled_model.id.clone()),
                &probe_model_id,
                timeout_secs,
                clean_proxy_hint,
                proxy_used,
                via_proxy,
                started,
            )
            .await;
        }
    }

    let ok = resp.status().is_success();
    let latency_ms = started.elapsed().as_millis() as u64;
    let message = if ok {
        format!("upstream reachable (HTTP {status})")
    } else {
        let err_bytes = read_response_prefix_capped(resp, 2048).await;
        match extract_upstream_error_details(&err_bytes) {
            Some((msg, _, _)) => format!(
                "upstream returned HTTP {status}: {}",
                sanitize_proxy_text(&msg, clean_proxy_hint)
            ),
            None => format!("upstream returned HTTP {status}"),
        }
    };

    HttpProviderProbeResult {
        ok,
        status: Some(status),
        latency_ms,
        message,
        model_tested: None,
        proxy_used,
        via_proxy,
    }
}

#[allow(clippy::too_many_arguments)]
async fn probe_http_chat_model(
    client: &reqwest::Client,
    provider: &ProviderConfig,
    api_key: Option<&str>,
    echoed_model: Option<String>,
    probe_model_id: &str,
    timeout_secs: u64,
    proxy_hint: Option<&str>,
    proxy_used: Option<String>,
    via_proxy: bool,
    started: Instant,
) -> HttpProviderProbeResult {
    let probe_req = CanonicalRequest {
        model: probe_model_id.to_string(),
        messages: vec![CanonicalMessage::user_text("hi")],
        max_tokens: Some(16),
        stream: false,
        ..CanonicalRequest::default()
    };
    let encoded_body = match encode_request(provider.protocol, &probe_req) {
        Ok(b) => b,
        Err(err) => {
            return HttpProviderProbeResult {
                ok: false,
                status: Some(400),
                latency_ms: started.elapsed().as_millis() as u64,
                message: format!("failed to encode probe request: {err}"),
                model_tested: echoed_model,
                proxy_used,
                via_proxy,
            };
        }
    };
    let raw_chat_url = match upstream_path(
        provider.protocol,
        &provider.base_url,
        probe_model_id,
        false,
    ) {
        Ok(u) => u,
        Err(err) => {
            return HttpProviderProbeResult {
                ok: false,
                status: Some(400),
                latency_ms: started.elapsed().as_millis() as u64,
                message: format!("invalid probe model path: {err}"),
                model_tested: echoed_model,
                proxy_used,
                via_proxy,
            };
        }
    };
    let chat_url = apply_extra_query_params(&raw_chat_url, &provider.extra_query_params);
    let post_headers = build_outbound_headers(
        provider,
        api_key,
        &[
            (header::CONTENT_TYPE, "application/json"),
            (header::ACCEPT, "application/json"),
        ],
    );

    match client
        .post(&chat_url)
        .timeout(Duration::from_secs(timeout_secs))
        .headers(post_headers)
        .body(encoded_body)
        .send()
        .await
    {
        Ok(chat_resp) => {
            let chat_status = chat_resp.status().as_u16();
            let body_bytes = read_response_prefix_capped(chat_resp, 4096).await;
            if (200..300).contains(&chat_status) {
                if let Some((err_msg, _, _)) = extract_upstream_error_details(&body_bytes) {
                    return HttpProviderProbeResult {
                        ok: false,
                        status: Some(502),
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: sanitize_proxy_text(&err_msg, proxy_hint),
                        model_tested: echoed_model,
                        proxy_used,
                        via_proxy,
                    };
                }
                HttpProviderProbeResult {
                    ok: true,
                    status: Some(chat_status),
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: format!("model {probe_model_id} reachable (HTTP {chat_status})"),
                    model_tested: echoed_model,
                    proxy_used,
                    via_proxy,
                }
            } else {
                let detail = match extract_upstream_error_details(&body_bytes) {
                    Some((msg, _, _)) => format!(
                        "HTTP {chat_status}: {}",
                        sanitize_proxy_text(&msg, proxy_hint)
                    ),
                    None => format!("upstream returned HTTP {chat_status}"),
                };
                HttpProviderProbeResult {
                    ok: false,
                    status: Some(chat_status),
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: detail,
                    model_tested: echoed_model,
                    proxy_used,
                    via_proxy,
                }
            }
        }
        Err(err) => HttpProviderProbeResult {
            ok: false,
            status: None,
            latency_ms: started.elapsed().as_millis() as u64,
            message: format!(
                "probe request failed: {}",
                sanitize_reqwest_error(err, proxy_hint)
            ),
            model_tested: echoed_model,
            proxy_used,
            via_proxy,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_core::{ProxyMode, RoutingStrategy};

    #[test]
    fn build_no_redirect_http_client_builds_direct_http_https_socks_and_system() {
        assert!(build_no_redirect_http_client(&ResolvedProxy::Direct, 15).is_ok());
        assert!(build_no_redirect_http_client(&ResolvedProxy::System, 15).is_ok());
        assert!(build_no_redirect_http_client(
            &ResolvedProxy::Custom("http://127.0.0.1:7890".to_string()),
            15
        )
        .is_ok());
        assert!(build_no_redirect_http_client(
            &ResolvedProxy::Custom("https://proxy.example.com:8443".to_string()),
            15
        )
        .is_ok());
        assert!(build_no_redirect_http_client(
            &ResolvedProxy::Custom("socks5://127.0.0.1:1080".to_string()),
            15
        )
        .is_ok());
        assert!(build_no_redirect_http_client(
            &ResolvedProxy::Custom("socks5h://127.0.0.1:1080".to_string()),
            15
        )
        .is_ok());
        assert!(build_no_redirect_http_client(
            &ResolvedProxy::Custom("socks5h://demo:demo-pass@127.0.0.1:1080".to_string()),
            15
        )
        .is_ok());
    }

    #[test]
    fn invalid_custom_proxy_fails_closed_and_redacts_credentials() {
        let bad_url = "ftp://alice:super-secret-credential@127.0.0.1:21";
        let err = build_no_redirect_http_client(&ResolvedProxy::Custom(bad_url.to_string()), 15)
            .expect_err("invalid proxy must fail closed");
        assert!(matches!(err, GatewayError::BadRequest(_)));
        assert!(
            !err.message().contains("super-secret-credential"),
            "credentials leaked: {}",
            err.message()
        );
        assert!(
            !err.message().contains(bad_url),
            "raw proxy URL leaked: {}",
            err.message()
        );

        let missing_host = "http://user:secret-pass@:8080";
        let err2 =
            build_no_redirect_http_client(&ResolvedProxy::Custom(missing_host.to_string()), 15)
                .expect_err("malformed proxy must fail closed");
        assert!(!err2.message().contains("secret-pass"));
    }

    #[test]
    fn sanitize_proxy_text_masks_full_url_and_userinfo() {
        let raw = "socks5h://alice:topsecret@127.0.0.1:1080";
        let msg = format!("connect error via {raw} ({raw}) with userinfo alice:topsecret");
        let sanitized = sanitize_proxy_text(&msg, Some(raw));
        assert!(!sanitized.contains("topsecret"));
        assert!(!sanitized.contains(raw));
        assert!(sanitized.contains("socks5h://***@127.0.0.1:1080"));
    }

    #[tokio::test]
    async fn probe_http_provider_strips_query_secret_on_transport_error() {
        let secret_param = "super-secret-query-token-98765";
        let mut extra_query_params = BTreeMap::new();
        extra_query_params.insert("api-key".to_string(), secret_param.to_string());
        let provider = ProviderConfig {
            id: "unreachable".to_string(),
            name: "Unreachable".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: "http://127.0.0.1:1/v1".to_string(),
            models: Vec::new(),
            key_refs: Vec::new(),
            keys: Vec::new(),
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::Direct,
            key_strategy: RoutingStrategy::default(),
            timeout_secs: Some(2),
            extra_headers: BTreeMap::new(),
            extra_query_params,
            skip_redaction: None,
            icon_url: None,
        };
        let client =
            build_no_redirect_http_client(&ResolvedProxy::Direct, 2).expect("direct client");
        let res = probe_http_provider(&client, &provider, Some("dummy-key"), None, None, None).await;
        assert!(!res.ok);
        assert!(res.status.is_none());
        assert!(
            !res.message.contains(secret_param),
            "query secret leaked in probe message: {}",
            res.message
        );
    }
}
