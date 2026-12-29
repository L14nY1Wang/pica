use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::StreamExt;
use pica_core::{
    resolve_proxy, AppPaths, CoreError, ProviderConfig, ProxyMode, Result as CoreResult,
};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::transport::{build_no_redirect_http_client, sanitize_proxy_text};
use crate::GatewayState;

type PinnedClientCache = HashMap<(String, Vec<SocketAddr>), reqwest::Client>;

const MAX_REDIRECTS: usize = 3;
const PER_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const OVERALL_BUDGET: Duration = Duration::from_secs(12);
const MAX_IMAGE_BYTES: usize = 512 * 1024;
const MAX_STATUS_BYTES: usize = 32 * 1024;
const MAX_HTML_BYTES: usize = 128 * 1024;
const HIT_TTL_DAYS: i64 = 14;
const MISS_TTL_HOURS: i64 = 1;

const API_SUBDOMAIN_PREFIXES: &[&str] = &[
    "api.",
    "llm.",
    "gateway.",
    "openai.",
    "anthropic.",
    "infermesh-api.",
    "chat.",
];

/// Response returned by provider icon endpoints (`GET`/`POST` `/api/providers/{id}/icon`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderIconResponse {
    pub found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    pub cached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedIcon {
    found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_url: Option<String>,
    fetched_at: DateTime<Utc>,
}

struct FetchedImage {
    content_type: String,
    data_base64: String,
    source_url: String,
}

enum FetchOutcome {
    Found(FetchedImage),
    NotFound(String),
}

struct GuardedHttpResponse {
    final_url: Url,
    content_type: Option<String>,
    body: Vec<u8>,
    status: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IconLinkCandidate {
    url: Url,
    rel: String,
    priority: u8,
}

/// Returns `true` if `ip` is a globally routable public IP address and `false` for
/// loopback, private, link-local, CGNAT, multicast, broadcast, unspecified, documentation,
/// ULA, IPv4-mapped non-public, and other reserved ranges.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _d] = ip.octets();
    // Unspecified / "this network" 0.0.0.0/8
    if a == 0 {
        return false;
    }
    // Loopback 127.0.0.0/8
    if a == 127 {
        return false;
    }
    // Private 10.0.0.0/8
    if a == 10 {
        return false;
    }
    // Private 172.16.0.0/12
    if a == 172 && (16..=31).contains(&b) {
        return false;
    }
    // Private 192.168.0.0/16
    if a == 192 && b == 168 {
        return false;
    }
    // Link-local 169.254.0.0/16
    if a == 169 && b == 254 {
        return false;
    }
    // CGNAT 100.64.0.0/10 (100.64.0.0 - 100.127.255.255)
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    // IETF protocol assignments 192.0.0.0/24
    if a == 192 && b == 0 && c == 0 {
        return false;
    }
    // Documentation TEST-NET-1 192.0.2.0/24
    if a == 192 && b == 0 && c == 2 {
        return false;
    }
    // Documentation TEST-NET-2 198.51.100.0/24
    if a == 198 && b == 51 && c == 100 {
        return false;
    }
    // Documentation TEST-NET-3 203.0.113.0/24
    if a == 203 && b == 0 && c == 113 {
        return false;
    }
    // Benchmarking 198.18.0.0/15
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    // Multicast 224.0.0.0/4
    if (224..=239).contains(&a) {
        return false;
    }
    // Reserved 240.0.0.0/4, including broadcast 255.255.255.255
    if a >= 240 {
        return false;
    }
    true
}

fn is_public_ipv6(ip: std::net::Ipv6Addr) -> bool {
    let s = ip.segments();
    // Unspecified `::`, loopback `::1`, and deprecated IPv4-compatible `::a.b.c.d`
    if s[0..6] == [0, 0, 0, 0, 0, 0] {
        return false;
    }
    // IPv4-mapped `::ffff:a.b.c.d`
    if s[0..5] == [0, 0, 0, 0, 0] && s[5] == 0xffff {
        let v4 = ipv4_from_last32(s[6], s[7]);
        return is_public_ipv4(v4);
    }
    // NAT64 `64:ff9b::/96`
    if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        let v4 = ipv4_from_last32(s[6], s[7]);
        return is_public_ipv4(v4);
    }
    // Unique local addresses (ULA) `fc00::/7`
    if (s[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // Link-local unicast `fe80::/10`
    if (s[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // Deprecated site-local `fec0::/10`
    if (s[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    // Multicast `ff00::/8`
    if (s[0] & 0xff00) == 0xff00 {
        return false;
    }
    // Documentation `2001:db8::/32`
    if s[0] == 0x2001 && s[1] == 0x0db8 {
        return false;
    }
    // Discard-only `100::/64`
    if s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0 {
        return false;
    }
    true
}

fn ipv4_from_last32(hi: u16, lo: u16) -> Ipv4Addr {
    Ipv4Addr::new(
        (hi >> 8) as u8,
        (hi & 0xff) as u8,
        (lo >> 8) as u8,
        (lo & 0xff) as u8,
    )
}

/// Returns `true` for blocked local/internal hostnames (`localhost`, `*.localhost`,
/// `*.local`, `*.internal`, `*.lan`, `*.home.arpa`).
pub fn is_blocked_hostname(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return true;
    }
    let normalized = trimmed
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }
    matches!(
        normalized.as_str(),
        "localhost" | "local" | "internal" | "lan" | "home.arpa" | "localhost.localdomain"
    ) || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
        || normalized.ends_with(".lan")
        || normalized.ends_with(".home.arpa")
}

/// Derives ordered candidate HTTPS website origins from an upstream provider's `base_url`.
///
/// Returns an empty list for blocked hostnames (`localhost`, `*.local`, etc.), IP literals,
/// bare public suffixes, or unparseable URLs.
pub fn derive_candidate_origins(base_url: &str) -> Vec<String> {
    derive_candidate_origins_inner(base_url, false)
}

fn derive_candidate_origins_inner(base_url: &str, allow_local: bool) -> Vec<String> {
    let Ok(url) = Url::parse(base_url.trim()) else {
        return Vec::new();
    };
    let Some(host) = url.host() else {
        return Vec::new();
    };

    if allow_local {
        match &host {
            Host::Ipv4(ip) => {
                if !is_public_ip(IpAddr::V4(*ip)) {
                    let mut origin = format!("{}://{}", url.scheme(), ip);
                    if let Some(port) = url.port() {
                        let _ = write!(origin, ":{port}");
                    }
                    return vec![origin];
                }
            }
            Host::Ipv6(ip) => {
                if !is_public_ip(IpAddr::V6(*ip)) {
                    let mut origin = format!("{}://[{}]", url.scheme(), ip);
                    if let Some(port) = url.port() {
                        let _ = write!(origin, ":{port}");
                    }
                    return vec![origin];
                }
            }
            Host::Domain(domain) => {
                if is_blocked_hostname(domain) {
                    let mut origin = format!("{}://{}", url.scheme(), domain.to_ascii_lowercase());
                    if let Some(port) = url.port() {
                        let _ = write!(origin, ":{port}");
                    }
                    return vec![origin];
                }
            }
        }
    }

    if matches!(host, Host::Ipv4(_) | Host::Ipv6(_)) {
        return Vec::new();
    }
    let Some(domain) = url.host_str() else {
        return Vec::new();
    };
    derive_https_origins_from_domain(domain, url.port())
}

fn derive_https_origins_from_domain(domain: &str, port: Option<u16>) -> Vec<String> {
    let normalized = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty()
        || is_blocked_hostname(&normalized)
        || normalized.parse::<IpAddr>().is_ok()
    {
        return Vec::new();
    }
    let labels: Vec<&str> = normalized.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() < 2 {
        return Vec::new();
    }

    let registrable_labels = if is_two_part_cctld(labels[labels.len() - 2], labels[labels.len() - 1])
    {
        3
    } else {
        2
    };
    if labels.len() < registrable_labels {
        return Vec::new();
    }

    let port_suffix = port.map(|p| format!(":{p}")).unwrap_or_default();
    let mut out = Vec::new();
    let mut push_host = |h: String| {
        let h_labels: Vec<&str> = h.split('.').filter(|s| !s.is_empty()).collect();
        if h_labels.len() < 2 || is_blocked_hostname(&h) {
            return;
        }
        let suffix_len = if is_two_part_cctld(
            h_labels[h_labels.len() - 2],
            h_labels[h_labels.len() - 1],
        ) {
            3
        } else {
            2
        };
        if h_labels.len() < suffix_len {
            return;
        }
        let origin = format!("https://{h}{port_suffix}");
        if !out.contains(&origin) {
            out.push(origin);
        }
    };

    // 1. Exact origin.
    push_host(normalized.clone());

    // 2. Strip common API subdomain prefixes (including stacked prefixes like chat.api.example.com).
    let mut stripped = normalized.clone();
    for _ in 0..3 {
        let mut matched = false;
        for prefix in API_SUBDOMAIN_PREFIXES {
            if let Some(rest) = stripped.strip_prefix(prefix) {
                if !rest.is_empty() {
                    stripped = rest.to_string();
                    push_host(stripped.clone());
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            break;
        }
    }

    // 3. Walk parent domains down to the registrable domain (never bare public suffix).
    for len in (registrable_labels..labels.len()).rev() {
        let sub = labels[labels.len() - len..].join(".");
        push_host(sub);
    }

    out
}

fn is_two_part_cctld(sld: &str, tld: &str) -> bool {
    let suffix = format!(
        "{}.{}",
        sld.to_ascii_lowercase(),
        tld.to_ascii_lowercase()
    );
    matches!(
        suffix.as_str(),
        "com.cn"
            | "org.cn"
            | "net.cn"
            | "gov.cn"
            | "edu.cn"
            | "ac.cn"
            | "co.uk"
            | "org.uk"
            | "ac.uk"
            | "gov.uk"
            | "co.jp"
            | "or.jp"
            | "ne.jp"
            | "ac.jp"
            | "go.jp"
            | "com.hk"
            | "org.hk"
            | "edu.hk"
            | "gov.hk"
            | "com.tw"
            | "org.tw"
            | "edu.tw"
            | "gov.tw"
            | "co.kr"
            | "or.kr"
            | "ac.kr"
            | "go.kr"
            | "com.au"
            | "org.au"
            | "net.au"
            | "edu.au"
            | "gov.au"
    )
}

/// Normalizes (prepending `https://` if no scheme is present) and validates a user-supplied
/// or configured explicit icon URL against the SSRF guard (without performing DNS lookup).
pub fn normalize_and_validate_icon_url(raw: &str, allow_local: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("icon URL must not be empty".to_string());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("icon URL must not contain whitespace or control characters".to_string());
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).map_err(|e| format!("invalid icon URL: {e}"))?;
    validate_url_static(&parsed, allow_local)?;
    Ok(parsed.to_string())
}

fn validate_url_static(url: &Url, allow_local: bool) -> Result<(), String> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err("icon URL must not contain credentials".to_string());
    }
    match url.scheme() {
        "https" => {}
        "http" if allow_local => {}
        other => {
            return Err(format!(
                "unsupported icon URL scheme '{other}'; only https:// is allowed"
            ));
        }
    }
    let Some(host) = url.host() else {
        return Err("icon URL is missing host".to_string());
    };
    match host {
        Host::Ipv4(ip) => {
            if !allow_local && !is_public_ip(IpAddr::V4(ip)) {
                return Err(format!("blocked non-public IP address: {ip}"));
            }
        }
        Host::Ipv6(ip) => {
            if !allow_local && !is_public_ip(IpAddr::V6(ip)) {
                return Err(format!("blocked non-public IP address: {ip}"));
            }
        }
        Host::Domain(domain) => {
            if !allow_local {
                if is_blocked_hostname(domain) {
                    return Err(format!("blocked hostname: {domain}"));
                }
                if let Ok(ip) = domain.parse::<IpAddr>() {
                    if !is_public_ip(ip) {
                        return Err(format!("blocked non-public IP address: {ip}"));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Returns `true` for the RFC 2544 benchmarking range (`198.18.0.0/15`), which macOS
/// TUN proxies (Clash/Mihomo/Surge/Sing-box) use for Fake-IP virtual DNS routing of public domains.
fn is_tun_fake_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if matches!(v4.octets(), [198, 18 | 19, ..]))
}

fn validate_resolved_addrs(
    domain: &str,
    lookup: impl IntoIterator<Item = SocketAddr>,
) -> Result<Vec<SocketAddr>, String> {
    let mut addrs = Vec::new();
    for addr in lookup {
        if !is_public_ip(addr.ip()) && !is_tun_fake_ip(addr.ip()) {
            return Err(format!(
                "blocked host '{domain}': resolved to non-public IP {}",
                addr.ip()
            ));
        }
        addrs.push(addr);
    }
    if addrs.is_empty() {
        return Err(format!("host '{domain}' resolved to no addresses"));
    }
    Ok(addrs)
}

async fn verify_resolved_host_is_public(
    url: &Url,
    allow_local: bool,
    deadline: tokio::time::Instant,
) -> Result<Vec<SocketAddr>, String> {
    if allow_local {
        return Ok(Vec::new());
    }
    match url.host() {
        Some(Host::Ipv4(ip)) => {
            if !is_public_ip(IpAddr::V4(ip)) {
                return Err(format!("blocked non-public IP address: {ip}"));
            }
            let port = url.port_or_known_default().unwrap_or(443);
            Ok(vec![SocketAddr::new(IpAddr::V4(ip), port)])
        }
        Some(Host::Ipv6(ip)) => {
            if !is_public_ip(IpAddr::V6(ip)) {
                return Err(format!("blocked non-public IP address: {ip}"));
            }
            let port = url.port_or_known_default().unwrap_or(443);
            Ok(vec![SocketAddr::new(IpAddr::V6(ip), port)])
        }
        Some(Host::Domain(domain)) => {
            let port = url.port_or_known_default().unwrap_or(443);
            let lookup = tokio::time::timeout_at(
                deadline,
                tokio::net::lookup_host((domain, port)),
            )
            .await
            .map_err(|_| "icon fetch DNS lookup timed out".to_string())?
            .map_err(|e| format!("unable to resolve host '{domain}': {e}"))?;

            validate_resolved_addrs(domain, lookup)
        }
        None => Err("icon URL is missing host".to_string()),
    }
}

fn build_pinned_icon_client(
    resolved_proxy: &pica_core::ResolvedProxy,
    domain: &str,
    addrs: &[SocketAddr],
) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(PER_REQUEST_TIMEOUT)
        .resolve_to_addrs(domain, addrs)
        .build()
        .map_err(|e| {
            format!(
                "failed to build pinned icon HTTP client: {}",
                sanitize_proxy_text(&e.without_url().to_string(), resolved_proxy.custom_url())
            )
        })
}

async fn read_body_capped(
    resp: reqwest::Response,
    max_bytes: usize,
    deadline: tokio::time::Instant,
) -> Result<Vec<u8>, String> {
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    while let Some(chunk_res) = tokio::time::timeout_at(deadline, stream.next())
        .await
        .map_err(|_| "icon response body read timed out".to_string())?
    {
        let chunk =
            chunk_res.map_err(|e| format!("icon response read failed: {}", e.without_url()))?;
        if buf.len() + chunk.len() > max_bytes {
            return Err(format!("response body exceeded {max_bytes} bytes limit"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn fetch_with_guarded_redirects(
    client: &reqwest::Client,
    pinned_clients: &mut PinnedClientCache,
    start_url: &Url,
    allow_local: bool,
    resolved_proxy: &pica_core::ResolvedProxy,
    deadline: tokio::time::Instant,
    max_body_bytes: usize,
) -> Result<GuardedHttpResponse, String> {
    let mut current_url = start_url.clone();
    let mut redirects = 0usize;

    loop {
        validate_url_static(&current_url, allow_local)?;
        let validated_addrs =
            verify_resolved_host_is_public(&current_url, allow_local, deadline).await?;

        let pinned_client = if !allow_local
            && resolved_proxy.custom_url().is_none()
            && !validated_addrs.is_empty()
        {
            if let Some(Host::Domain(domain)) = current_url.host() {
                let cache_key = (domain.to_ascii_lowercase(), validated_addrs.clone());
                if let Some(existing) = pinned_clients.get(&cache_key) {
                    Some(existing.clone())
                } else {
                    let built = build_pinned_icon_client(resolved_proxy, domain, &validated_addrs)?;
                    pinned_clients.insert(cache_key, built.clone());
                    Some(built)
                }
            } else {
                None
            }
        } else {
            None
        };
        let active_client = pinned_client.as_ref().unwrap_or(client);

        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err("icon fetch timed out".to_string());
        }
        let req_timeout = PER_REQUEST_TIMEOUT.min(deadline.saturating_duration_since(now));

        let resp = tokio::time::timeout(
            req_timeout,
            active_client
                .get(current_url.clone())
                .header(
                    reqwest::header::ACCEPT,
                    "image/*,text/html,application/json;q=0.5,*/*;q=0.1",
                )
                .timeout(req_timeout)
                .send(),
        )
        .await
        .map_err(|_| "icon request timed out".to_string())?
        .map_err(|e| {
            format!(
                "icon request failed: {}",
                sanitize_proxy_text(&e.without_url().to_string(), resolved_proxy.custom_url())
            )
        })?;

        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "redirect response missing Location header".to_string())?;
            if redirects >= MAX_REDIRECTS {
                return Err(format!("too many redirects (max {MAX_REDIRECTS})"));
            }
            let next_url = current_url
                .join(location)
                .map_err(|_| "invalid redirect Location URL".to_string())?;
            validate_url_static(&next_url, allow_local)?;
            redirects += 1;
            current_url = next_url;
            continue;
        }

        if !resp.status().is_success() {
            return Ok(GuardedHttpResponse {
                final_url: current_url,
                content_type: None,
                body: Vec::new(),
                status,
            });
        }

        if let Some(len) = resp.content_length() {
            if len > max_body_bytes as u64 {
                return Err(format!(
                    "response body too large ({len} bytes > {max_body_bytes} limit)"
                ));
            }
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| raw.split(';').next())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let body = read_body_capped(resp, max_body_bytes, deadline).await?;
        return Ok(GuardedHttpResponse {
            final_url: current_url,
            content_type,
            body,
            status,
        });
    }
}

fn origin_root(url: &Url) -> Url {
    let mut origin = url.clone();
    origin.set_path("/");
    origin.set_query(None);
    origin.set_fragment(None);
    origin
}

fn is_generic_logo(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or("");
    path == "/logo.png" || path == "logo.png" || path.ends_with("/logo.png")
}

fn detect_magic_image(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        return Some("image/png");
    }
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 4 && &bytes[0..3] == b"\xFF\xD8\xFF" {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 6 && bytes[0..4] == [0x00, 0x00, 0x01, 0x00] {
        return Some("image/x-icon");
    }
    None
}

fn detect_svg_prefix(bytes: &[u8]) -> bool {
    let prefix_len = bytes.len().min(512);
    let slice = &bytes[..prefix_len];
    let text = match std::str::from_utf8(slice) {
        Ok(s) => s,
        Err(e) => match std::str::from_utf8(&slice[..e.valid_up_to()]) {
            Ok(s) => s,
            Err(_) => return false,
        },
    };
    let mut s = text.trim_start_matches('\u{feff}').trim_start();
    for _ in 0..4 {
        if s.starts_with("<?") {
            if let Some(end) = s.find("?>") {
                s = s[end + 2..].trim_start();
                continue;
            }
            return false;
        }
        if s.starts_with("<!--") {
            if let Some(end) = s.find("-->") {
                s = s[end + 3..].trim_start();
                continue;
            }
            return false;
        }
        break;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("<!doctype svg") {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("<svg") {
        return rest.is_empty()
            || rest.starts_with('>')
            || rest.starts_with('/')
            || rest.starts_with(char::is_whitespace);
    }
    false
}

fn svg_contains_dangerous_content(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("<script")
        || lower.contains("javascript:")
        || lower.contains("<foreignobject")
    {
        return true;
    }
    contains_event_handler_attribute(&lower)
}

fn contains_event_handler_attribute(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'o' && bytes[i + 1] == b'n' {
            let prev_is_word = i > 0 && is_regex_word_char(bytes[i - 1]);
            let first_attr_char = bytes[i + 2];
            if !prev_is_word && first_attr_char.is_ascii_lowercase() {
                let mut j = i + 3;
                while j < bytes.len() && bytes[j].is_ascii_lowercase() {
                    j += 1;
                }
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'=' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn is_regex_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn sniff_image_content_type(content_type: &Option<String>, body: &[u8]) -> Result<String, String> {
    if body.is_empty() {
        return Err("empty image response".to_string());
    }
    if let Some(ct) = detect_magic_image(body) {
        return Ok(ct.to_string());
    }
    if detect_svg_prefix(body) {
        let text =
            std::str::from_utf8(body).map_err(|_| "invalid UTF-8 in SVG icon".to_string())?;
        if svg_contains_dangerous_content(text) {
            return Err("SVG icon rejected for containing unsafe content".to_string());
        }
        return Ok("image/svg+xml".to_string());
    }
    if content_type.as_deref() == Some("image/svg+xml") {
        let text = String::from_utf8_lossy(body);
        if svg_contains_dangerous_content(&text) {
            return Err("SVG icon rejected for containing unsafe content".to_string());
        }
        return Err("invalid SVG icon payload".to_string());
    }
    let ct_label = content_type.as_deref().unwrap_or("unknown");
    Err(format!(
        "unsupported or non-image response (content-type: {ct_label})"
    ))
}

fn looks_like_html(content_type: &Option<String>, body: &[u8]) -> bool {
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower == "text/html" || lower == "application/xhtml+xml" {
            return true;
        }
        if lower.starts_with("image/")
            && !lower.contains("svg")
            && detect_magic_image(body).is_some()
        {
            return false;
        }
    }
    if body.is_empty() {
        return false;
    }
    let prefix_len = body.len().min(1024);
    let slice = &body[..prefix_len];
    let text = match std::str::from_utf8(slice) {
        Ok(s) => s,
        Err(e) => match std::str::from_utf8(&slice[..e.valid_up_to()]) {
            Ok(s) => s,
            Err(_) => return false,
        },
    };
    let trimmed = text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_lowercase();
    trimmed.starts_with("<!doctype html")
        || trimmed.starts_with("<html")
        || trimmed.starts_with("<head")
        || trimmed.contains("<link ")
        || trimmed.contains("<link\t")
        || trimmed.contains("<link\n")
        || trimmed.contains("<body")
        || trimmed.contains("</head>")
}

fn find_link_tags(html: &str) -> Vec<&str> {
    let mut tags = Vec::new();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }

        // Skip HTML comments `<!-- ... -->`
        if bytes[i..].starts_with(b"<!--") {
            if let Some(end_rel) = html[i + 4..].find("-->") {
                i = i + 4 + end_rel + 3;
                continue;
            }
            break;
        }

        // Skip `<script ...> ... </script>` bodies so inline JS strings are never parsed as links.
        if i + 7 <= len
            && bytes[i + 1].eq_ignore_ascii_case(&b's')
            && bytes[i + 2].eq_ignore_ascii_case(&b'c')
            && bytes[i + 3].eq_ignore_ascii_case(&b'r')
            && bytes[i + 4].eq_ignore_ascii_case(&b'i')
            && bytes[i + 5].eq_ignore_ascii_case(&b'p')
            && bytes[i + 6].eq_ignore_ascii_case(&b't')
            && (i + 7 == len
                || bytes[i + 7].is_ascii_whitespace()
                || bytes[i + 7] == b'>'
                || bytes[i + 7] == b'/')
        {
            let mut after_open = None;
            let mut quote: Option<u8> = None;
            let mut j = i + 7;
            while j < len {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    after_open = Some(j + 1);
                    break;
                }
                j += 1;
            }
            let Some(content_start) = after_open else {
                break;
            };
            let rest = &bytes[content_start..];
            let mut k = 0usize;
            let mut found_close = None;
            while k + 8 <= rest.len() {
                if rest[k] == b'<'
                    && rest[k + 1] == b'/'
                    && rest[k + 2].eq_ignore_ascii_case(&b's')
                    && rest[k + 3].eq_ignore_ascii_case(&b'c')
                    && rest[k + 4].eq_ignore_ascii_case(&b'r')
                    && rest[k + 5].eq_ignore_ascii_case(&b'i')
                    && rest[k + 6].eq_ignore_ascii_case(&b'p')
                    && rest[k + 7].eq_ignore_ascii_case(&b't')
                {
                    if let Some(gt) = rest[k + 8..].iter().position(|b| *b == b'>') {
                        found_close = Some(content_start + k + 8 + gt + 1);
                    }
                    break;
                }
                k += 1;
            }
            if let Some(next_i) = found_close {
                i = next_i;
                continue;
            }
            break;
        }

        // Match `<link ...>`
        if i + 5 < len
            && bytes[i + 1].eq_ignore_ascii_case(&b'l')
            && bytes[i + 2].eq_ignore_ascii_case(&b'i')
            && bytes[i + 3].eq_ignore_ascii_case(&b'n')
            && bytes[i + 4].eq_ignore_ascii_case(&b'k')
            && (bytes[i + 5].is_ascii_whitespace()
                || bytes[i + 5] == b'>'
                || bytes[i + 5] == b'/')
        {
            let attr_start = i + 5;
            let mut j = attr_start;
            let mut quote: Option<u8> = None;
            let mut closed = false;
            while j < len {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    tags.push(&html[attr_start..j]);
                    i = j + 1;
                    closed = true;
                    break;
                }
                j += 1;
            }
            if closed {
                continue;
            }
            break;
        }

        i += 1;
    }
    tags
}

fn parse_link_attributes(attr_src: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = attr_src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'/' {
            i += 1;
            continue;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let name = attr_src[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() {
                match bytes[i] {
                    b'"' | b'\'' => {
                        let quote = bytes[i];
                        i += 1;
                        let val_start = i;
                        while i < bytes.len() && bytes[i] != quote {
                            i += 1;
                        }
                        value = attr_src[val_start..i].to_string();
                        if i < bytes.len() && bytes[i] == quote {
                            i += 1;
                        }
                    }
                    _ => {
                        let val_start = i;
                        while i < bytes.len()
                            && !bytes[i].is_ascii_whitespace()
                            && bytes[i] != b'>'
                        {
                            i += 1;
                        }
                        value = attr_src[val_start..i].to_string();
                    }
                }
            }
        }
        if !name.is_empty() {
            out.push((name, value));
        }
    }
    out
}

fn icon_link_priority(rel_lower: &str, url: &Url) -> u8 {
    if rel_lower.contains("apple-touch-icon") {
        return 10;
    }
    let ext = url
        .path()
        .rsplit('/')
        .next()
        .and_then(|seg| seg.rsplit_once('.').map(|(_, e)| e))
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "svg" => 20,
        "png" => 30,
        "webp" => 40,
        "ico" => 80,
        _ => 50,
    }
}

fn extract_icon_links(html: &str, base_url: &Url) -> Vec<IconLinkCandidate> {
    let mut candidates = Vec::new();
    for tag in find_link_tags(html) {
        let attrs = parse_link_attributes(tag);
        let mut rel: Option<String> = None;
        let mut href: Option<String> = None;
        for (name, val) in attrs {
            if name == "rel" && rel.is_none() {
                rel = Some(val);
            } else if name == "href" && href.is_none() {
                href = Some(val);
            }
        }
        let (Some(rel_raw), Some(href_raw)) = (rel, href) else {
            continue;
        };
        let rel_lower = rel_raw.trim().to_ascii_lowercase();
        if rel_lower.is_empty() {
            continue;
        }
        let contains_icon = rel_lower
            .split_ascii_whitespace()
            .any(|token| token.contains("icon"));
        if !contains_icon {
            continue;
        }
        let href_cleaned = href_raw
            .trim()
            .replace("&amp;", "&")
            .replace("&#38;", "&");
        if href_cleaned.is_empty() {
            continue;
        }
        let Ok(resolved) = base_url.join(&href_cleaned) else {
            continue;
        };
        if !matches!(resolved.scheme(), "http" | "https") {
            continue;
        }
        let priority = icon_link_priority(&rel_lower, &resolved);
        candidates.push(IconLinkCandidate {
            url: resolved,
            rel: rel_lower,
            priority,
        });
    }
    candidates.sort_by_key(|c| c.priority);
    let mut seen = HashSet::new();
    candidates.retain(|c| seen.insert(c.url.as_str().to_string()));
    candidates
}

fn extract_icon_link_urls(html: &str, base_url: &Url) -> Vec<Url> {
    extract_icon_links(html, base_url)
        .into_iter()
        .map(|c| c.url)
        .collect()
}

async fn try_icon_urls(
    client: &reqwest::Client,
    pinned_clients: &mut PinnedClientCache,
    urls: &[Url],
    allow_local: bool,
    resolved_proxy: &pica_core::ResolvedProxy,
    deadline: tokio::time::Instant,
) -> Option<FetchedImage> {
    let mut seen = HashSet::new();
    for url in urls {
        if !seen.insert(url.as_str().to_string()) {
            continue;
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        if let Ok(resp) = fetch_with_guarded_redirects(
            client,
            pinned_clients,
            url,
            allow_local,
            resolved_proxy,
            deadline,
            MAX_IMAGE_BYTES,
        )
        .await
        {
            if resp.status >= 200 && resp.status < 300 {
                if let Ok(ct) = sniff_image_content_type(&resp.content_type, &resp.body) {
                    return Some(FetchedImage {
                        content_type: ct,
                        data_base64: B64.encode(&resp.body),
                        source_url: resp.final_url.to_string(),
                    });
                }
            }
        }
    }
    None
}

async fn try_explicit_html_page(
    client: &reqwest::Client,
    pinned_clients: &mut PinnedClientCache,
    page_url: &Url,
    html_bytes: &[u8],
    allow_local: bool,
    resolved_proxy: &pica_core::ResolvedProxy,
    deadline: tokio::time::Instant,
) -> Option<FetchedImage> {
    let html = String::from_utf8_lossy(html_bytes);
    let mut urls = extract_icon_link_urls(&html, page_url);
    let origin = origin_root(page_url);
    if let Ok(u) = origin.join("apple-touch-icon.png") {
        urls.push(u);
    }
    if let Ok(u) = origin.join("favicon.ico") {
        urls.push(u);
    }
    try_icon_urls(
        client,
        pinned_clients,
        &urls,
        allow_local,
        resolved_proxy,
        deadline,
    )
    .await
}

async fn discover_icon_on_origin(
    client: &reqwest::Client,
    pinned_clients: &mut PinnedClientCache,
    origin_url: &Url,
    allow_local: bool,
    resolved_proxy: &pica_core::ResolvedProxy,
    deadline: tokio::time::Instant,
) -> Option<FetchedImage> {
    if tokio::time::Instant::now() >= deadline {
        return None;
    }

    // 1. `<origin>/api/status` (new-api / one-api convention, max 32 KiB JSON).
    if let Ok(status_url) = origin_url.join("api/status") {
        if let Ok(resp) = fetch_with_guarded_redirects(
            client,
            pinned_clients,
            &status_url,
            allow_local,
            resolved_proxy,
            deadline,
            MAX_STATUS_BYTES,
        )
        .await
        {
            if resp.status >= 200 && resp.status < 300 {
                if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&resp.body) {
                    if let Some(logo_raw) = json
                        .get("data")
                        .and_then(|d| d.get("logo"))
                        .and_then(|v| v.as_str())
                    {
                        let trimmed = logo_raw.trim();
                        if !trimmed.is_empty() && !is_generic_logo(trimmed) {
                            let logo_url_res = if trimmed.contains("://") {
                                Url::parse(trimmed)
                            } else {
                                resp.final_url.join(trimmed)
                            };
                            if let Ok(logo_url) = logo_url_res {
                                if validate_url_static(&logo_url, allow_local).is_ok() {
                                    if let Some(img) = try_icon_urls(
                                        client,
                                        pinned_clients,
                                        std::slice::from_ref(&logo_url),
                                        allow_local,
                                        resolved_proxy,
                                        deadline,
                                    )
                                    .await
                                    {
                                        return Some(img);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. `<origin>/` HTML -> `<link ...>` rel contains icon, ranked against post-redirect `final_url`.
    if tokio::time::Instant::now() < deadline {
        if let Ok(resp) = fetch_with_guarded_redirects(
            client,
            pinned_clients,
            origin_url,
            allow_local,
            resolved_proxy,
            deadline,
            MAX_HTML_BYTES,
        )
        .await
        {
            if resp.status >= 200
                && resp.status < 300
                && looks_like_html(&resp.content_type, &resp.body)
            {
                let html = String::from_utf8_lossy(&resp.body);
                let link_urls = extract_icon_link_urls(&html, &resp.final_url);
                if let Some(img) = try_icon_urls(
                    client,
                    pinned_clients,
                    &link_urls,
                    allow_local,
                    resolved_proxy,
                    deadline,
                )
                .await
                {
                    return Some(img);
                }
            }
        }
    }

    // 3. Fallback paths on candidate origin.
    for path in [
        "apple-touch-icon.png",
        "favicon.svg",
        "favicon.png",
        "favicon.ico",
    ] {
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        if let Ok(url) = origin_url.join(path) {
            if let Some(img) = try_icon_urls(
                client,
                pinned_clients,
                std::slice::from_ref(&url),
                allow_local,
                resolved_proxy,
                deadline,
            )
            .await
            {
                return Some(img);
            }
        }
    }

    None
}

async fn fetch_provider_icon_inner(
    provider: &ProviderConfig,
    global_default_proxy: Option<&str>,
    explicit_url: Option<&str>,
    allow_local: bool,
) -> FetchOutcome {
    let key_proxy_mode = provider
        .effective_keys()
        .into_iter()
        .find(|k| k.enabled)
        .map(|k| k.proxy_mode)
        .unwrap_or(ProxyMode::Inherit);
    let resolved_proxy = resolve_proxy(
        &key_proxy_mode,
        &provider.proxy_mode,
        provider.proxy.as_deref(),
        global_default_proxy,
    );

    let client = match build_no_redirect_http_client(&resolved_proxy, 5) {
        Ok(c) => c,
        Err(err) => {
            return FetchOutcome::NotFound(format!(
                "failed to build icon fetch HTTP client: {}",
                err.message()
            ));
        }
    };
    let mut pinned_clients = PinnedClientCache::new();
    let deadline = tokio::time::Instant::now() + OVERALL_BUDGET;

    let explicit_raw = explicit_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            provider
                .icon_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    if let Some(raw) = explicit_raw {
        let normalized = match normalize_and_validate_icon_url(raw, allow_local) {
            Ok(u) => u,
            Err(msg) => return FetchOutcome::NotFound(format!("invalid explicit icon URL: {msg}")),
        };
        let Ok(url) = Url::parse(&normalized) else {
            return FetchOutcome::NotFound("invalid explicit icon URL".to_string());
        };
        match fetch_with_guarded_redirects(
            &client,
            &mut pinned_clients,
            &url,
            allow_local,
            &resolved_proxy,
            deadline,
            MAX_IMAGE_BYTES,
        )
        .await
        {
            Ok(resp) => {
                if resp.status >= 200 && resp.status < 300 {
                    match sniff_image_content_type(&resp.content_type, &resp.body) {
                        Ok(ct) => {
                            return FetchOutcome::Found(FetchedImage {
                                content_type: ct,
                                data_base64: B64.encode(&resp.body),
                                source_url: resp.final_url.to_string(),
                            });
                        }
                        Err(img_err) => {
                            if looks_like_html(&resp.content_type, &resp.body) {
                                if let Some(img) = try_explicit_html_page(
                                    &client,
                                    &mut pinned_clients,
                                    &resp.final_url,
                                    &resp.body,
                                    allow_local,
                                    &resolved_proxy,
                                    deadline,
                                )
                                .await
                                {
                                    return FetchOutcome::Found(img);
                                }
                                return FetchOutcome::NotFound(
                                    "no valid icon found on explicit HTML page or its origin"
                                        .to_string(),
                                );
                            }
                            return FetchOutcome::NotFound(format!(
                                "explicit icon URL did not return a valid image: {img_err}"
                            ));
                        }
                    }
                }
                return FetchOutcome::NotFound(format!(
                    "explicit icon URL returned HTTP {}",
                    resp.status
                ));
            }
            Err(err) => {
                return FetchOutcome::NotFound(format!(
                    "failed to fetch explicit icon URL: {err}"
                ));
            }
        }
    }

    let candidates = derive_candidate_origins_inner(&provider.base_url, allow_local);
    if candidates.is_empty() {
        return FetchOutcome::NotFound(
            "unable to derive a public website origin from provider base_url".to_string(),
        );
    }

    for origin in candidates {
        if tokio::time::Instant::now() >= deadline {
            return FetchOutcome::NotFound("icon fetch timed out".to_string());
        }
        let Ok(origin_url) = Url::parse(&format!("{origin}/")) else {
            continue;
        };
        if let Some(img) = discover_icon_on_origin(
            &client,
            &mut pinned_clients,
            &origin_url,
            allow_local,
            &resolved_proxy,
            deadline,
        )
        .await
        {
            return FetchOutcome::Found(img);
        }
    }

    FetchOutcome::NotFound("no website icon found at candidate origins".to_string())
}

fn cache_file_name(provider_id: &str) -> Option<String> {
    let trimmed = provider_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.starts_with('.')
        && trimmed.len() <= 80
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        Some(format!("{trimmed}.json"))
    } else {
        Some(format!("~{}.json", pica_core::hash_token(trimmed)))
    }
}

/// Returns the on-disk cache path for `provider_id` inside `paths.icons_dir()`, using a
/// path-traversal-safe filename.
pub fn icon_cache_path(paths: &AppPaths, provider_id: &str) -> Option<PathBuf> {
    cache_file_name(provider_id).map(|name| paths.icons_dir().join(name))
}

/// Deletes the cached icon JSON file for `provider_id` if present.
pub fn delete_cached_icon(paths: &AppPaths, provider_id: &str) -> CoreResult<bool> {
    let Some(path) = icon_cache_path(paths, provider_id) else {
        return Ok(false);
    };
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(CoreError::Io(err)),
    }
}

/// Non-blocking wrapper offloading [`delete_cached_icon`] to `spawn_blocking`.
pub(crate) async fn delete_cached_icon_async(
    paths: AppPaths,
    provider_id: String,
) -> CoreResult<bool> {
    tokio::task::spawn_blocking(move || delete_cached_icon(&paths, &provider_id))
        .await
        .map_err(|e| {
            CoreError::Io(std::io::Error::other(format!(
                "icon cache delete task failed: {e}"
            )))
        })?
}

fn read_cached_icon(paths: &AppPaths, provider_id: &str) -> Option<CachedIcon> {
    let path = icon_cache_path(paths, provider_id)?;
    let raw = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str::<CachedIcon>(&raw).ok()
}

async fn read_cached_icon_async(paths: &AppPaths, provider_id: &str) -> Option<CachedIcon> {
    let paths = paths.clone();
    let pid = provider_id.to_string();
    tokio::task::spawn_blocking(move || read_cached_icon(&paths, &pid))
        .await
        .ok()
        .flatten()
}

fn write_cached_icon(paths: &AppPaths, provider_id: &str, cached: &CachedIcon) -> CoreResult<()> {
    let Some(path) = icon_cache_path(paths, provider_id) else {
        return Ok(());
    };
    pica_core::ensure_dir_0700(&paths.icons_dir())?;
    let bytes = serde_json::to_vec_pretty(cached)?;
    pica_core::write_atomic_secure(&path, &bytes)
}

async fn write_cached_icon_async(
    paths: &AppPaths,
    provider_id: &str,
    cached: CachedIcon,
) -> CoreResult<()> {
    let paths = paths.clone();
    let pid = provider_id.to_string();
    tokio::task::spawn_blocking(move || write_cached_icon(&paths, &pid, &cached))
        .await
        .map_err(|e| {
            CoreError::Io(std::io::Error::other(format!(
                "icon cache write task failed: {e}"
            )))
        })?
}

fn is_cache_fresh(cached: &CachedIcon, now: DateTime<Utc>) -> bool {
    let age = now.signed_duration_since(cached.fetched_at);
    if age < ChronoDuration::seconds(-60) {
        return false;
    }
    let ttl = if cached.found {
        ChronoDuration::days(HIT_TTL_DAYS)
    } else {
        ChronoDuration::hours(MISS_TTL_HOURS)
    };
    age < ttl
}

fn cached_to_response(cached: &CachedIcon, was_cached: bool) -> ProviderIconResponse {
    if cached.found {
        match (&cached.content_type, &cached.data_base64) {
            (Some(ct), Some(b64)) if !b64.is_empty() => ProviderIconResponse {
                found: true,
                data_url: Some(format!("data:{ct};base64,{b64}")),
                source_url: cached.source_url.clone(),
                cached: was_cached,
                message: None,
            },
            _ => ProviderIconResponse {
                found: false,
                data_url: None,
                source_url: None,
                cached: was_cached,
                message: Some("cached icon entry is incomplete".to_string()),
            },
        }
    } else {
        ProviderIconResponse {
            found: false,
            data_url: None,
            source_url: None,
            cached: was_cached,
            message: Some("no website icon found".to_string()),
        }
    }
}

/// Returns a cached icon response if fresh, otherwise performs one guarded singleflight fetch,
/// writes the disk cache (`0600`) via `spawn_blocking`, and returns the result.
pub async fn get_or_fetch_provider_icon(
    state: &GatewayState,
    provider: &ProviderConfig,
    explicit_url: Option<&str>,
    force_refresh: bool,
) -> ProviderIconResponse {
    if !force_refresh {
        if let Some(cached) = read_cached_icon_async(&state.paths, &provider.id).await {
            if is_cache_fresh(&cached, Utc::now()) {
                return cached_to_response(&cached, true);
            }
        }
    }

    // Coalesce concurrent cache misses per provider_id so simultaneous UI requests never
    // trigger duplicate upstream TLS handshakes or redundant disk writes.
    let sf_lock = state.icon_fetch_lock(&provider.id);
    let _sf_guard = sf_lock.lock().await;

    if !force_refresh {
        if let Some(cached) = read_cached_icon_async(&state.paths, &provider.id).await {
            if is_cache_fresh(&cached, Utc::now()) {
                return cached_to_response(&cached, true);
            }
        }
    }

    let global_default_proxy = state.config_snapshot().gateway.default_proxy.clone();
    let allow_local = state.allow_local_icon_fetch_for_test();
    let outcome = fetch_provider_icon_inner(
        provider,
        global_default_proxy.as_deref(),
        explicit_url,
        allow_local,
    )
    .await;

    let fetched_at = Utc::now();
    match outcome {
        FetchOutcome::Found(img) => {
            let cached = CachedIcon {
                found: true,
                content_type: Some(img.content_type),
                data_base64: Some(img.data_base64),
                source_url: Some(img.source_url),
                fetched_at,
            };
            if let Err(err) =
                write_cached_icon_async(&state.paths, &provider.id, cached.clone()).await
            {
                tracing::warn!(
                    provider_id = %provider.id,
                    error = %err,
                    "failed to persist provider icon cache"
                );
            }
            cached_to_response(&cached, false)
        }
        FetchOutcome::NotFound(message) => {
            let cached = CachedIcon {
                found: false,
                content_type: None,
                data_base64: None,
                source_url: None,
                fetched_at,
            };
            if let Err(err) = write_cached_icon_async(&state.paths, &provider.id, cached).await {
                tracing::warn!(
                    provider_id = %provider.id,
                    error = %err,
                    "failed to persist provider icon miss cache"
                );
            }
            ProviderIconResponse {
                found: false,
                data_url: None,
                source_url: None,
                cached: false,
                message: Some(message),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{header, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::Router;
    use pica_core::{
        AppConfig, LocalAuthManager, MemorySecretStore, ProviderKind, RoutingStrategy, UsageDb,
        WireProtocol,
    };
    use tempfile::TempDir;
    use tokio::net::TcpListener;

    const TEST_LOCAL_KEY: &str = "{{SECRET_4k9m2x7p}}";

    // Minimal valid-looking image magic payloads for tests.
    const TINY_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    const TINY_ICO: &[u8] = &[0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x10, 0x10];
    const TINY_GIF: &[u8] = b"GIF89a\x01\x00\x01\x00";
    const TINY_JPEG: &[u8] = b"\xFF\xD8\xFF\xE0\x00\x10JFIF";
    const TINY_WEBP: &[u8] = b"RIFF\x10\x00\x00\x00WEBPVP8 ";
    const CLEAN_SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\"><circle cx=\"8\" cy=\"8\" r=\"6\"/></svg>";

    fn sample_provider(id: &str, base_url: &str) -> ProviderConfig {
        ProviderConfig {
            id: id.to_string(),
            name: id.to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: base_url.to_string(),
            models: Vec::new(),
            key_refs: Vec::new(),
            keys: Vec::new(),
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::Direct,
            key_strategy: RoutingStrategy::default(),
            timeout_secs: None,
            extra_headers: BTreeMap::new(),
            extra_query_params: BTreeMap::new(),
            skip_redaction: None,
            icon_url: None,
        }
    }

    #[test]
    fn is_public_ip_rejects_all_non_public_ranges() {
        let blocked_v4 = [
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "10.255.255.254",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.0.1",
            "192.168.255.254",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.254",
            "192.0.0.1",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "198.18.0.1",
            "198.19.255.254",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
        ];
        for raw in blocked_v4 {
            let ip: IpAddr = raw.parse().expect("v4 parse");
            assert!(!is_public_ip(ip), "IPv4 {raw} must be rejected");
        }

        let blocked_v6 = [
            "::",
            "::1",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "febf::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "100::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:192.168.1.1",
            "::ffff:100.64.0.1",
            "::127.0.0.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b::10.0.0.1",
        ];
        for raw in blocked_v6 {
            let ip: IpAddr = raw.parse().expect("v6 parse");
            assert!(!is_public_ip(ip), "IPv6 {raw} must be rejected");
        }

        let public_v4 = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "172.32.0.1",
            "100.128.0.1",
            "192.167.0.1",
            "198.51.101.1",
            "203.0.114.1",
        ];
        for raw in public_v4 {
            let ip: IpAddr = raw.parse().expect("v4 parse");
            assert!(is_public_ip(ip), "IPv4 {raw} should be public");
        }

        let public_v6 = [
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "::ffff:93.184.216.34",
            "::ffff:8.8.8.8",
            "64:ff9b::8.8.8.8",
        ];
        for raw in public_v6 {
            let ip: IpAddr = raw.parse().expect("v6 parse");
            assert!(is_public_ip(ip), "IPv6 {raw} should be public");
        }

        assert!(!is_public_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!is_public_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    }

    #[test]
    fn is_blocked_hostname_enforces_local_internal_rules() {
        for blocked in [
            "localhost",
            "LOCALHOST",
            "localhost.",
            "api.localhost",
            "printer.local",
            "box.local.",
            "metadata.internal",
            "router.lan",
            "device.home.arpa",
            "home.arpa",
            "",
        ] {
            assert!(
                is_blocked_hostname(blocked),
                "hostname '{blocked}' should be blocked"
            );
        }

        for allowed in [
            "example.com",
            "api.openai.com",
            "test.tokenca.ke",
            "infermesh-api.jinan.opencomputing.cn",
            "opencomputing.cn",
        ] {
            assert!(
                !is_blocked_hostname(allowed),
                "hostname '{allowed}' should not be blocked"
            );
        }
    }

    #[test]
    fn candidate_domain_derivation_matches_expected_origins() {
        assert_eq!(
            derive_candidate_origins("https://api.test.tokenca.ke/v1"),
            vec![
                "https://api.test.tokenca.ke",
                "https://test.tokenca.ke",
                "https://tokenca.ke",
            ]
        );
        assert_eq!(
            derive_candidate_origins("https://infermesh-api.jinan.opencomputing.cn/v1"),
            vec![
                "https://infermesh-api.jinan.opencomputing.cn",
                "https://jinan.opencomputing.cn",
                "https://opencomputing.cn",
            ]
        );
        assert_eq!(
            derive_candidate_origins("https://api.foo.com.cn/v1"),
            vec!["https://api.foo.com.cn", "https://foo.com.cn"]
        );
        assert_eq!(
            derive_candidate_origins("https://api.service.co.uk/v1"),
            vec!["https://api.service.co.uk", "https://service.co.uk"]
        );
        assert_eq!(
            derive_candidate_origins("https://llm.chat.example.com/v1"),
            vec![
                "https://llm.chat.example.com",
                "https://chat.example.com",
                "https://example.com",
            ]
        );
        assert_eq!(
            derive_candidate_origins("https://gateway.example.com/v1"),
            vec!["https://gateway.example.com", "https://example.com"]
        );
        assert_eq!(
            derive_candidate_origins("https://api.openai.com/v1"),
            vec!["https://api.openai.com", "https://openai.com"]
        );
        // Must never walk up to bare public suffixes or local/blocked hosts.
        assert!(derive_candidate_origins("http://localhost:8080/v1").is_empty());
        assert!(derive_candidate_origins("https://127.0.0.1:8080/v1").is_empty());
        assert!(derive_candidate_origins("https://com.cn/v1").is_empty());
        assert!(derive_candidate_origins("https://ke/v1").is_empty());
        assert!(derive_candidate_origins("https://sub.home.arpa/v1").is_empty());
    }

    #[test]
    fn explicit_icon_url_normalization_and_ssrf_validation() {
        assert_eq!(
            normalize_and_validate_icon_url("bake.test.tokenca.ke", false).expect("normalized"),
            "https://bake.test.tokenca.ke/"
        );
        assert_eq!(
            normalize_and_validate_icon_url("https://example.com/logo.svg", false).expect("ok"),
            "https://example.com/logo.svg"
        );

        for bad in [
            "http://example.com/icon.png",
            "https://localhost/icon.png",
            "https://sub.local/icon.png",
            "https://127.0.0.1/icon.png",
            "https://127.1/icon.png",
            "https://2130706433/icon.png",
            "https://10.0.0.1/icon.png",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/icon.png",
            "https://[::ffff:127.0.0.1]/icon.png",
            "https://[fc00::1]/icon.png",
            "ftp://example.com/icon.png",
            "javascript:alert(1)",
            "https://user:pass@example.com/icon.png",
        ] {
            assert!(
                normalize_and_validate_icon_url(bad, false).is_err(),
                "expected SSRF/static validation rejection for: {bad}"
            );
        }

        // Test-only hook allows loopback http URLs.
        assert_eq!(
            normalize_and_validate_icon_url("http://127.0.0.1:8080/icon.png", true)
                .expect("local test ok"),
            "http://127.0.0.1:8080/icon.png"
        );
    }

    #[test]
    fn html_link_extraction_ranks_and_resolves_relative_urls() {
        let html = r#"
<!doctype html>
<html>
<head>
  <link rel="stylesheet" href="/style.css">
  <link rel="shortcut icon" href="/favicon.ico">
  <link rel="icon" type="image/webp" href="icons/site.webp">
  <link rel="icon" type="image/png" href="./assets/icon.png">
  <link rel="icon" type="image/svg+xml" href="/vectors/logo.svg">
  <link rel="apple-touch-icon" href="touch-180.png">
  <link rel="mask-icon" href="mask.svg">
  <script>
    const fake = '<link rel="icon" href="/from-script.png">';
  </script>
  <!-- <link rel="icon" href="/from-comment.png"> -->
</head>
</html>
"#;
        let base = Url::parse("https://example.com/app/").expect("base url");
        let links = extract_icon_links(html, &base);
        let urls: Vec<&str> = links.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://example.com/app/touch-180.png",
                "https://example.com/vectors/logo.svg",
                "https://example.com/app/mask.svg",
                "https://example.com/app/assets/icon.png",
                "https://example.com/app/icons/site.webp",
                "https://example.com/favicon.ico",
            ]
        );
        assert!(links
            .iter()
            .all(|c| !c.url.as_str().contains("from-script") && !c.url.as_str().contains("from-comment")));

        // apple-touch-icon / svg / png / webp all outrank .ico.
        let ico = links.last().expect("ico link");
        assert_eq!(ico.priority, 80);
        for c in &links[..5] {
            assert!(c.priority < ico.priority);
        }
    }

    #[test]
    fn svg_sanitization_and_image_magic_sniffing() {
        assert_eq!(
            sniff_image_content_type(&None, TINY_PNG).expect("png"),
            "image/png"
        );
        assert_eq!(
            sniff_image_content_type(&Some("application/octet-stream".into()), TINY_GIF)
                .expect("gif"),
            "image/gif"
        );
        assert_eq!(
            sniff_image_content_type(&None, TINY_JPEG).expect("jpeg"),
            "image/jpeg"
        );
        assert_eq!(
            sniff_image_content_type(&None, TINY_WEBP).expect("webp"),
            "image/webp"
        );
        assert_eq!(
            sniff_image_content_type(&None, TINY_ICO).expect("ico"),
            "image/x-icon"
        );
        assert_eq!(
            sniff_image_content_type(&Some("image/svg+xml".into()), CLEAN_SVG).expect("svg"),
            "image/svg+xml"
        );
        // SVG with XML declaration and doctype accepted.
        let xml_svg = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- icon -->\n<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"1\" height=\"1\"/></svg>";
        assert_eq!(
            sniff_image_content_type(&Some("image/svg+xml".into()), xml_svg).expect("xml svg"),
            "image/svg+xml"
        );

        // Dangerous SVGs must fail closed.
        let dangerous = [
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>".as_slice(),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><a href=\"javascript:alert(1)\"><rect/></a></svg>".as_slice(),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><foreignObject><div>x</div></foreignObject></svg>".as_slice(),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"><rect/></svg>".as_slice(),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect ONCLICK = \"alert(1)\"/></svg>".as_slice(),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect onmouseover\n=\n\"x\"/></svg>".as_slice(),
        ];
        for payload in dangerous {
            let res = sniff_image_content_type(&Some("image/svg+xml".into()), payload);
            assert!(
                res.is_err(),
                "expected dangerous SVG to be rejected: {}",
                String::from_utf8_lossy(payload)
            );
        }

        // Non-image HTML rejected even if content-type claims image/png.
        assert!(sniff_image_content_type(
            &Some("image/png".into()),
            b"<!doctype html><html><body>404</body></html>"
        )
        .is_err());
    }

    #[test]
    fn disk_cache_0600_perms_ttl_and_invalidation() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");

        let now = Utc::now();
        let hit = CachedIcon {
            found: true,
            content_type: Some("image/png".into()),
            data_base64: Some("QUJD".into()),
            source_url: Some("https://example.com/apple-touch-icon.png".into()),
            fetched_at: now - ChronoDuration::days(13),
        };
        assert!(is_cache_fresh(&hit, now));
        let stale_hit = CachedIcon {
            fetched_at: now - ChronoDuration::days(15),
            ..hit.clone()
        };
        assert!(!is_cache_fresh(&stale_hit, now));

        let miss = CachedIcon {
            found: false,
            content_type: None,
            data_base64: None,
            source_url: None,
            fetched_at: now - ChronoDuration::minutes(30),
        };
        assert!(is_cache_fresh(&miss, now));
        let stale_miss = CachedIcon {
            fetched_at: now - ChronoDuration::hours(2),
            ..miss
        };
        assert!(!is_cache_fresh(&stale_miss, now));

        write_cached_icon(&paths, "openai", &hit).expect("write cache");
        let cache_path = icon_cache_path(&paths, "openai").expect("path");
        assert_eq!(cache_path, paths.icons_dir().join("openai.json"));
        let raw_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cache_path).expect("read"))
                .expect("json");
        assert_eq!(raw_json["found"], true);
        assert_eq!(raw_json["content_type"], "image/png");
        assert_eq!(raw_json["data_base64"], "QUJD");
        assert_eq!(raw_json["source_url"], "https://example.com/apple-touch-icon.png");
        assert!(raw_json["fetched_at"].is_string());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(paths.icons_dir())
                .expect("dir meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = std::fs::metadata(&cache_path)
                .expect("file meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }

        // Path traversal / unusual provider ID is safely hashed inside icons_dir.
        let weird_path = icon_cache_path(&paths, "../etc/passwd").expect("safe weird path");
        assert_eq!(weird_path.parent(), Some(paths.icons_dir().as_path()));
        let weird_name = weird_path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        assert!(weird_name.starts_with('~') && weird_name.ends_with(".json"));
        assert!(!weird_name.contains("..") && !weird_name.contains('/'));

        assert!(delete_cached_icon(&paths, "openai").expect("delete 1"));
        assert!(!cache_path.exists());
        assert!(!delete_cached_icon(&paths, "openai").expect("delete 2"));
    }

    #[tokio::test]
    async fn mock_http_server_discovery_redirects_and_api_routes_e2e() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_status = Arc::clone(&hits);

        let mock_app = Router::new()
            .route(
                "/api/status",
                get(move || {
                    let hits_status = Arc::clone(&hits_status);
                    async move {
                        hits_status.fetch_add(1, Ordering::SeqCst);
                        // Generic /logo.png should be skipped; custom SVG logo used instead.
                        axum::Json(serde_json::json!({
                            "success": true,
                            "data": { "logo": "/assets/custom-logo.svg" }
                        }))
                    }
                }),
            )
            .route(
                "/assets/custom-logo.svg",
                get(|| async { Response::builder().header(header::CONTENT_TYPE, "image/svg+xml").body(Body::from(CLEAN_SVG)).expect("svg resp") }),
            )
            .route(
                "/",
                get(|| async {
                    let html = r#"<!doctype html><html><head>
                        <link rel="shortcut icon" href="/favicon.ico">
                        <link rel="apple-touch-icon" href="/touch.png">
                    </head></html>"#;
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                        .body(Body::from(html))
                        .expect("html resp")
                }),
            )
            .route(
                "/touch.png",
                get(|| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "image/png")
                        .body(Body::from(TINY_PNG))
                        .expect("png resp")
                }),
            )
            .route(
                "/favicon.ico",
                get(|| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "image/x-icon")
                        .body(Body::from(TINY_ICO))
                        .expect("ico resp")
                }),
            )
            .route(
                "/custom-landing",
                get(|| async {
                    let html = r#"<!doctype html><html><head><link rel="icon" href="/tiny.gif"></head></html>"#;
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/html")
                        .body(Body::from(html))
                        .expect("landing html")
                }),
            )
            .route(
                "/tiny.gif",
                get(|| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "image/gif")
                        .body(Body::from(TINY_GIF))
                        .expect("gif resp")
                }),
            )
            .route(
                "/fallback-only",
                get(|| async {
                    // Intercept tests that explicitly point here: no HTML, no image.
                    (StatusCode::NOT_FOUND, "not found").into_response()
                }),
            )
            .route(
                "/bad-svg",
                get(|| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "image/svg+xml")
                        .body(Body::from("<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"></svg>"))
                        .expect("bad svg")
                }),
            )
            .route(
                "/huge",
                get(|| async {
                    // 600 KiB payload > 512 KiB limit.
                    let payload = vec![0x89u8, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
                    let mut big = payload;
                    big.resize(600 * 1024, 0xAA);
                    Response::builder()
                        .header(header::CONTENT_TYPE, "image/png")
                        .body(Body::from(big))
                        .expect("huge resp")
                }),
            )
            .route(
                "/redirect-loop",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/redirect-loop")]).into_response() }),
            );

        let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let mock_addr = mock_listener.local_addr().expect("mock addr");
        tokio::spawn(async move {
            let _ = axum::serve(mock_listener, mock_app).await;
        });
        let mock_origin = format!("http://127.0.0.1:{}", mock_addr.port());

        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&home_dir).expect("home");

        let mut cfg = AppConfig::default();
        let provider = sample_provider("local-prov", &format!("{mock_origin}/v1"));
        cfg.upsert_provider(provider.clone());

        let secrets = Arc::new(MemorySecretStore::new());
        let auth = Arc::new(LocalAuthManager::from_key(TEST_LOCAL_KEY).expect("auth"));
        let db = Arc::new(UsageDb::open_in_memory().expect("db"));
        let state = GatewayState::new_custom(paths, home_dir, cfg, secrets, auth, db)
            .expect("state");
        state.set_allow_local_icon_fetch_for_test(true);

        let api_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind api");
        let api_addr = api_listener.local_addr().expect("api addr");
        let app = crate::build_router(Arc::clone(&state));
        tokio::spawn(async move {
            let _ = axum::serve(api_listener, app).await;
        });
        let api_base = format!("http://127.0.0.1:{}", api_addr.port());
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("client");

        // 1. Unauthenticated icon API request must be rejected with 401.
        let unauth = client
            .get(format!("{api_base}/api/providers/local-prov/icon"))
            .send()
            .await
            .expect("unauth req");
        assert_eq!(unauth.status(), 401);

        // 2. Authenticated GET fetches from origin discovery (/api/status -> custom-logo.svg).
        let auth_header = format!("Bearer {TEST_LOCAL_KEY}");
        let first = client
            .get(format!("{api_base}/api/providers/local-prov/icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .send()
            .await
            .expect("get icon 1");
        assert_eq!(first.status(), 200);
        let first_json: ProviderIconResponse = first.json().await.expect("json 1");
        assert!(first_json.found);
        assert!(!first_json.cached);
        assert_eq!(
            first_json.source_url.as_deref(),
            Some(format!("{mock_origin}/assets/custom-logo.svg").as_str())
        );
        let data_url = first_json.data_url.as_deref().expect("data_url");
        assert!(data_url.starts_with("data:image/svg+xml;base64,"));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Disk cache exists with 0600 permissions.
        let cache_file = icon_cache_path(&state.paths, "local-prov").expect("cache path");
        assert!(cache_file.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&cache_file)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 3. Second GET returns cached hit without hitting /api/status again.
        let second = client
            .get(format!("{api_base}/api/providers/local-prov/icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .send()
            .await
            .expect("get icon 2");
        assert_eq!(second.status(), 200);
        let second_json: ProviderIconResponse = second.json().await.expect("json 2");
        assert!(second_json.found);
        assert!(second_json.cached);
        assert_eq!(second_json.data_url.as_deref(), Some(data_url));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 4. POST /fetch-icon with explicit HTML URL saves icon_url & fetches fresh (<link rel="icon">).
        let explicit_url = format!("{mock_origin}/custom-landing");
        let post_res = client
            .post(format!("{api_base}/api/providers/local-prov/fetch-icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .json(&serde_json::json!({ "url": explicit_url }))
            .send()
            .await
            .expect("post fetch icon");
        assert_eq!(post_res.status(), 200);
        let post_json: ProviderIconResponse = post_res.json().await.expect("post json");
        assert!(post_json.found);
        assert!(!post_json.cached);
        assert!(post_json
            .data_url
            .as_deref()
            .is_some_and(|u| u.starts_with("data:image/gif;base64,")));
        assert_eq!(
            post_json.source_url.as_deref(),
            Some(format!("{mock_origin}/tiny.gif").as_str())
        );
        // Saved to config.json.
        assert_eq!(
            state
                .config_read()
                .find_provider("local-prov")
                .and_then(|p| p.icon_url.clone()),
            Some(explicit_url.clone())
        );

        // 5. POST /fetch-icon with bad SVG or bad URL reports found=false with human message.
        let bad_svg_res = client
            .post(format!("{api_base}/api/providers/local-prov/fetch-icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .json(&serde_json::json!({ "url": format!("{mock_origin}/bad-svg") }))
            .send()
            .await
            .expect("post bad svg");
        assert_eq!(bad_svg_res.status(), 200);
        let bad_svg_json: ProviderIconResponse = bad_svg_res.json().await.expect("bad svg json");
        assert!(!bad_svg_json.found);
        assert!(!bad_svg_json.cached);
        assert!(bad_svg_json
            .message
            .as_deref()
            .is_some_and(|m| m.to_lowercase().contains("unsafe") || m.to_lowercase().contains("svg")));

        // 6. Redirect loop exceeding 3 redirects is rejected.
        let loop_res = client
            .post(format!("{api_base}/api/providers/local-prov/fetch-icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .json(&serde_json::json!({ "url": format!("{mock_origin}/redirect-loop") }))
            .send()
            .await
            .expect("post loop");
        assert_eq!(loop_res.status(), 200);
        let loop_json: ProviderIconResponse = loop_res.json().await.expect("loop json");
        assert!(!loop_json.found);
        assert!(loop_json
            .message
            .as_deref()
            .is_some_and(|m| m.contains("too many redirects")));

        // 7. Oversized body (> 512 KiB) is aborted immediately.
        let huge_res = client
            .post(format!("{api_base}/api/providers/local-prov/fetch-icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .json(&serde_json::json!({ "url": format!("{mock_origin}/huge") }))
            .send()
            .await
            .expect("post huge");
        assert_eq!(huge_res.status(), 200);
        let huge_json: ProviderIconResponse = huge_res.json().await.expect("huge json");
        assert!(!huge_json.found);
        assert!(huge_json
            .message
            .as_deref()
            .is_some_and(|m| m.contains("too large") || m.contains("exceeded")));

        // 8. Miss is cached and returned as cached=true on next GET.
        let miss_get = client
            .get(format!("{api_base}/api/providers/local-prov/icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .send()
            .await
            .expect("get cached miss");
        assert_eq!(miss_get.status(), 200);
        let miss_json: ProviderIconResponse = miss_get.json().await.expect("miss json");
        assert!(!miss_json.found);
        assert!(miss_json.cached);
        assert!(miss_json.message.is_some());

        // 9. DELETE /icon clears icon_url and removes cache file.
        let del_icon = client
            .delete(format!("{api_base}/api/providers/local-prov/icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .send()
            .await
            .expect("delete icon");
        assert_eq!(del_icon.status(), 200);
        assert!(!cache_file.exists());
        assert_eq!(
            state
                .config_read()
                .find_provider("local-prov")
                .and_then(|p| p.icon_url.clone()),
            None
        );

        // 10. PUT /api/providers/{id} changing base_url invalidates cache file.
        let _ = client
            .post(format!("{api_base}/api/providers/local-prov/fetch-icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .json(&serde_json::json!({ "url": format!("{mock_origin}/custom-landing") }))
            .send()
            .await
            .expect("refetch before put");
        assert!(cache_file.exists());
        let mut edited = state
            .config_read()
            .find_provider("local-prov")
            .cloned()
            .expect("provider exists");
        edited.base_url = format!("{mock_origin}/v2");
        // Omit icon_url (None) to verify PUT preserves existing icon_url while invalidating cache.
        edited.icon_url = None;
        let put_res = client
            .put(format!("{api_base}/api/providers/local-prov"))
            .header(header::AUTHORIZATION, &auth_header)
            .json(&serde_json::json!({ "provider": &edited }))
            .send()
            .await
            .expect("put provider");
        assert_eq!(put_res.status(), 200);
        assert!(!cache_file.exists(), "cache must be invalidated when base_url changes");
        assert_eq!(
            state
                .config_read()
                .find_provider("local-prov")
                .and_then(|p| p.icon_url.clone()),
            Some(explicit_url)
        );

        // 11. DELETE /api/providers/{id} deletes cached icon too.
        let _ = client
            .post(format!("{api_base}/api/providers/local-prov/fetch-icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .send()
            .await
            .expect("refetch before delete provider");
        assert!(cache_file.exists());
        let del_prov = client
            .delete(format!("{api_base}/api/providers/local-prov"))
            .header(header::AUTHORIZATION, &auth_header)
            .send()
            .await
            .expect("delete provider");
        assert_eq!(del_prov.status(), 200);
        assert!(!cache_file.exists(), "provider deletion must remove cached icon");
    }

    #[tokio::test]
    async fn production_mode_blocks_loopback_fetch_and_invalid_explicit_urls() {
        let mock_hits = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&mock_hits);
        let mock_app = Router::new().route(
            "/",
            get(move || {
                let hits = Arc::clone(&hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Response::builder()
                        .header(header::CONTENT_TYPE, "image/png")
                        .body(Body::from(TINY_PNG))
                        .expect("png")
                }
            }),
        );
        let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let mock_addr = mock_listener.local_addr().expect("mock addr");
        tokio::spawn(async move {
            let _ = axum::serve(mock_listener, mock_app).await;
        });
        let mock_origin = format!("http://127.0.0.1:{}", mock_addr.port());

        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&home_dir).expect("home");

        let mut cfg = AppConfig::default();
        cfg.upsert_provider(sample_provider("loopback-prov", &format!("{mock_origin}/v1")));
        let secrets = Arc::new(MemorySecretStore::new());
        let auth = Arc::new(LocalAuthManager::from_key(TEST_LOCAL_KEY).expect("auth"));
        let db = Arc::new(UsageDb::open_in_memory().expect("db"));
        let state = GatewayState::new_custom(paths, home_dir, cfg, secrets, auth, db)
            .expect("state");
        // Production default: allow_local_icon_fetch_for_test must be false.
        assert!(!state.allow_local_icon_fetch_for_test());

        let api_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind api");
        let api_addr = api_listener.local_addr().expect("api addr");
        let app = crate::build_router(Arc::clone(&state));
        tokio::spawn(async move {
            let _ = axum::serve(api_listener, app).await;
        });
        let api_base = format!("http://127.0.0.1:{}", api_addr.port());
        let client = reqwest::Client::new();
        let auth_header = format!("Bearer {TEST_LOCAL_KEY}");

        // GET icon on loopback base_url refuses to fetch in production mode.
        let get_res = client
            .get(format!("{api_base}/api/providers/loopback-prov/icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .send()
            .await
            .expect("get icon");
        assert_eq!(get_res.status(), 200);
        let get_json: ProviderIconResponse = get_res.json().await.expect("json");
        assert!(!get_json.found);
        assert_eq!(mock_hits.load(Ordering::SeqCst), 0);

        // POST /fetch-icon with loopback/blocked http URL rejects with 400 and never hits server.
        let post_res = client
            .post(format!("{api_base}/api/providers/loopback-prov/fetch-icon"))
            .header(header::AUTHORIZATION, &auth_header)
            .json(&serde_json::json!({ "url": format!("{mock_origin}/") }))
            .send()
            .await
            .expect("post bad icon");
        assert_eq!(post_res.status(), 400);
        assert_eq!(mock_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn custom_proxy_does_not_bypass_dns_ssrf_guard_and_ip_pinning_validates_addrs() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        // 1. Real OS DNS resolution of loopback-resolving domain is always rejected.
        let loopback_url = Url::parse("https://localhost/icon.png").expect("url");
        let err = verify_resolved_host_is_public(&loopback_url, false, deadline)
            .await
            .expect_err("loopback-resolving domain must be rejected");
        assert!(
            err.contains("non-public IP"),
            "unexpected error for loopback domain: {err}"
        );

        // 2. Address validation rejects loopback/private/link-local and returns pinned public/TUN addrs.
        let loopback_err = validate_resolved_addrs(
            "rebind.example.com",
            [SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 443)],
        )
        .expect_err("loopback must fail");
        assert!(loopback_err.contains("non-public IP"));

        let private_err = validate_resolved_addrs(
            "rebind.example.com",
            [
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 443),
            ],
        )
        .expect_err("mixed public + link-local must fail closed");
        assert!(private_err.contains("169.254.169.254"));

        let public_addrs = validate_resolved_addrs(
            "example.com",
            [
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)), 443),
            ],
        )
        .expect("public and macOS TUN Fake-IP addrs must succeed");
        assert_eq!(public_addrs.len(), 2);
        assert!(build_pinned_icon_client(
            &pica_core::ResolvedProxy::Direct,
            "example.com",
            &public_addrs
        )
        .is_ok());

        // 3. Custom proxy must NOT bypass DNS validation in fetch_provider_icon_inner:
        //    start a mock TCP listener as custom proxy and assert 0 connections reach it.
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&proxy_hits);
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
        let proxy_task = tokio::spawn(async move {
            while let Ok((_stream, _)) = proxy_listener.accept().await {
                hits_clone.fetch_add(1, Ordering::SeqCst);
            }
        });

        let mut provider = sample_provider("custom-proxy-prov", "https://example.com/v1");
        provider.proxy_mode = ProxyMode::Custom {
            url: format!("http://127.0.0.1:{}", proxy_addr.port()),
        };

        // Even with a custom proxy configured, loopback/link-local targets are rejected
        // before ever dialing the custom proxy.
        for target in [
            "https://localhost/icon.png",
            "https://127.0.0.1/icon.png",
            "https://169.254.169.254/latest/meta-data",
        ] {
            let outcome =
                fetch_provider_icon_inner(&provider, None, Some(target), false).await;
            assert!(
                matches!(outcome, FetchOutcome::NotFound(_)),
                "target {target} must be rejected under custom proxy"
            );
        }
        assert_eq!(
            proxy_hits.load(Ordering::SeqCst),
            0,
            "custom proxy must not be contacted when SSRF guard rejects target"
        );
        proxy_task.abort();
    }

    #[tokio::test]
    async fn post_redirect_relative_icon_link_resolves_against_final_url_and_singleflight_coalesces() {
        let root_hits = Arc::new(AtomicUsize::new(0));
        let root_hits_clone = Arc::clone(&root_hits);

        let mock_app = Router::new()
            .route(
                "/",
                get(move || {
                    let hits = Arc::clone(&root_hits_clone);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        // Delay slightly so concurrent callers overlap inside singleflight.
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        (StatusCode::FOUND, [(header::LOCATION, "/portal/app/")]).into_response()
                    }
                }),
            )
            .route(
                "/portal/app/",
                get(|| async {
                    let html = r#"<!doctype html><html><head>
                        <link rel="icon" type="image/png" href="assets/brand.png">
                    </head></html>"#;
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                        .body(Body::from(html))
                        .expect("html")
                }),
            )
            .route(
                "/portal/app/assets/brand.png",
                get(|| async {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "image/png")
                        .body(Body::from(TINY_PNG))
                        .expect("png")
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });
        let origin = format!("http://127.0.0.1:{}", addr.port());

        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&home_dir).expect("home");

        let provider = sample_provider("redir-prov", &format!("{origin}/v1"));
        let mut cfg = AppConfig::default();
        cfg.upsert_provider(provider.clone());
        let state = GatewayState::new_custom(
            paths,
            home_dir,
            cfg,
            Arc::new(MemorySecretStore::new()),
            Arc::new(LocalAuthManager::from_key(TEST_LOCAL_KEY).expect("auth")),
            Arc::new(UsageDb::open_in_memory().expect("db")),
        )
        .expect("state");
        state.set_allow_local_icon_fetch_for_test(true);

        // Fire 4 concurrent cache-miss fetches for the same provider_id -> singleflight must
        // coalesce into 1 upstream root hit, and relative href="assets/brand.png" must resolve
        // against post-redirect `/portal/app/` -> `/portal/app/assets/brand.png`!
        let futs = (0..4).map(|_| {
            let st = Arc::clone(&state);
            let prov = provider.clone();
            async move { get_or_fetch_provider_icon(&st, &prov, None, false).await }
        });
        let results = futures_util::future::join_all(futs).await;
        for r in &results {
            assert!(r.found, "icon should be found after redirect: {r:?}");
            assert_eq!(
                r.source_url.as_deref(),
                Some(format!("{origin}/portal/app/assets/brand.png").as_str())
            );
        }
        assert_eq!(
            root_hits.load(Ordering::SeqCst),
            1,
            "singleflight must coalesce concurrent icon misses into 1 upstream fetch"
        );
        assert!(
            results.iter().filter(|r| r.cached).count() >= 3,
            "coalesced waiters must receive cached=true hits"
        );
    }
}
