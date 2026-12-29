use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::paths::{lock_file_exclusive, lock_path_for, write_atomic_secure, AppPaths};

fn default_true() -> bool {
    true
}

fn default_weight() -> u32 {
    1
}

fn default_sticky_ttl() -> u64 {
    300
}

fn default_redact_session_ttl() -> u64 {
    3600
}

fn default_gateway_host() -> String {
    "127.0.0.1".to_string()
}

fn default_gateway_port() -> u16 {
    3426
}

fn default_request_timeout_secs() -> u64 {
    300
}

fn default_schema_version() -> u32 {
    1
}

fn default_sticky_mode() -> StickyMode {
    StickyMode::Auto
}

fn default_quota_reserve_pct() -> f64 {
    5.0
}

fn default_max_retries() -> u32 {
    3
}

fn default_cooldown_base_secs() -> u64 {
    15
}

fn default_cooldown_max_secs() -> u64 {
    300
}

/// Default HTTP statuses that trigger failover within a routing group.
pub fn default_failover_on_statuses() -> Vec<u16> {
    vec![408, 429, 500, 502, 503, 504]
}

/// Validates an outbound proxy URL (fail-closed).
///
/// Allowed schemes: `http`, `https`, `socks5`, and `socks5h`.
/// Error messages intentionally omit userinfo/credentials.
pub fn validate_proxy_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidArgument(
            "proxy URL must not be empty".to_string(),
        ));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CoreError::InvalidArgument(
            "proxy URL must not contain whitespace or control characters".to_string(),
        ));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(CoreError::InvalidArgument(
            "proxy URL must include a scheme://".to_string(),
        ));
    };
    let scheme_lower = scheme.to_ascii_lowercase();
    if !matches!(scheme_lower.as_str(), "http" | "https" | "socks5" | "socks5h") {
        return Err(CoreError::InvalidArgument(format!(
            "unsupported proxy scheme '{scheme}'; expected http, https, socks5, or socks5h"
        )));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_userinfo, hp)| hp);
    if host_port.ends_with(':') {
        return Err(CoreError::InvalidArgument(
            "proxy URL has empty port".to_string(),
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| CoreError::InvalidArgument("proxy URL is malformed".to_string()))?;
    if !parsed.has_host() || parsed.host_str().is_none_or(str::is_empty) {
        return Err(CoreError::InvalidArgument(
            "proxy URL is missing host".to_string(),
        ));
    }
    if parsed.port() == Some(0) {
        return Err(CoreError::InvalidArgument(
            "proxy URL port must be between 1 and 65535".to_string(),
        ));
    }
    Ok(())
}

/// Masks embedded userinfo credentials in a proxy URL for safe logging/display.
pub fn redact_proxy_url(url: &str) -> String {
    let trimmed = url.trim();
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        if parsed.username().is_empty() && parsed.password().is_none() {
            return trimmed.to_string();
        }
        let _ = parsed.set_username("***");
        let _ = parsed.set_password(None);
        let rendered = parsed.to_string();
        let has_path_slash = trimmed
            .split_once("://")
            .is_some_and(|(_, rest)| rest.contains('/'));
        if !has_path_slash && rendered.ends_with('/') {
            return rendered.trim_end_matches('/').to_string();
        }
        return rendered;
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let tail = &rest[authority_end..];
        if let Some((_userinfo, host_port)) = authority.rsplit_once('@') {
            return format!("{scheme}://***@{host_port}{tail}");
        }
    }
    trimmed.to_string()
}

/// Per-key or per-provider outbound proxy override mode.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    Inherit,
    Direct,
    Custom { url: String },
}

impl ProxyMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Direct => "direct",
            Self::Custom { .. } => "custom",
        }
    }

    /// Validates that any custom proxy URL is well-formed and uses an allowed scheme.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Inherit | Self::Direct => Ok(()),
            Self::Custom { url } => validate_proxy_url(url),
        }
    }
}

impl fmt::Display for ProxyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resolved outbound proxy behavior after walking key -> provider -> legacy -> global chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedProxy {
    /// Must bypass all proxies, including `HTTP_PROXY`/`HTTPS_PROXY` environment variables.
    Direct,
    /// Use this exact proxy URL (`http://`, `https://`, `socks5://`, or `socks5h://`).
    Custom(String),
    /// No explicit proxy configured anywhere; use standard system-default client behavior.
    System,
}

impl ResolvedProxy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Custom(_) => "custom",
            Self::System => "system",
        }
    }

    pub fn custom_url(&self) -> Option<&str> {
        match self {
            Self::Custom(url) => Some(url.as_str()),
            _ => None,
        }
    }
}

impl fmt::Display for ResolvedProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resolves effective proxy behavior for a provider key / request.
///
/// Precedence:
/// 1. `key_mode == Direct` -> [`ResolvedProxy::Direct`]
/// 2. `key_mode == Custom { url }` (non-empty) -> [`ResolvedProxy::Custom`]
/// 3. `provider_mode == Direct` -> [`ResolvedProxy::Direct`]
/// 4. `provider_mode == Custom { url }` (non-empty) -> [`ResolvedProxy::Custom`]
/// 5. `legacy_provider_proxy` (non-empty) -> [`ResolvedProxy::Custom`]
/// 6. `global_default_proxy` (non-empty) -> [`ResolvedProxy::Custom`]
/// 7. Otherwise -> [`ResolvedProxy::System`]
pub fn resolve_proxy(
    key_mode: &ProxyMode,
    provider_mode: &ProxyMode,
    legacy_provider_proxy: Option<&str>,
    global_default_proxy: Option<&str>,
) -> ResolvedProxy {
    match key_mode {
        ProxyMode::Direct => return ResolvedProxy::Direct,
        ProxyMode::Custom { url } => {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                return ResolvedProxy::Custom(trimmed.to_string());
            }
        }
        ProxyMode::Inherit => {}
    }

    match provider_mode {
        ProxyMode::Direct => return ResolvedProxy::Direct,
        ProxyMode::Custom { url } => {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                return ResolvedProxy::Custom(trimmed.to_string());
            }
        }
        ProxyMode::Inherit => {}
    }

    if let Some(url) = legacy_provider_proxy.map(str::trim).filter(|s| !s.is_empty()) {
        return ResolvedProxy::Custom(url.to_string());
    }

    if let Some(url) = global_default_proxy
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return ResolvedProxy::Custom(url.to_string());
    }

    ResolvedProxy::System
}

/// Per-key metadata and routing/proxy controls for a provider credential reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderKeyEntry {
    pub key_ref: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub proxy_mode: ProxyMode,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rpm: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_secs: Option<u64>,
}

impl Default for ProviderKeyEntry {
    fn default() -> Self {
        Self {
            key_ref: String::new(),
            label: String::new(),
            enabled: true,
            proxy_mode: ProxyMode::Inherit,
            weight: default_weight(),
            max_rpm: None,
            cooldown_secs: None,
        }
    }
}

/// Wire protocol spoken by an upstream provider or downstream client endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WireProtocol {
    #[serde(rename = "openai_chat")]
    OpenAiChat,
    #[serde(rename = "openai_responses")]
    OpenAiResponses,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "gemini")]
    Gemini,
}

impl WireProtocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai_chat",
            Self::OpenAiResponses => "openai_responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }
}

impl fmt::Display for WireProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WireProtocol {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai_chat" | "openai-chat" | "openai" | "chat_completions" => Ok(Self::OpenAiChat),
            "openai_responses" | "openai-responses" | "responses" => Ok(Self::OpenAiResponses),
            "anthropic" | "claude" => Ok(Self::Anthropic),
            "gemini" | "google" => Ok(Self::Gemini),
            other => Err(CoreError::InvalidArgument(format!(
                "unknown wire protocol: {other}"
            ))),
        }
    }
}

/// How a provider is authenticated / invoked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderKind {
    ApiKey,
    Local,
    Plugin { plugin_id: String },
}

/// Static or discovered metadata and pricing for a single model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub context_window: u64,
    pub max_output_tokens: u64,
    #[serde(default)]
    pub input_price_per_m: f64,
    #[serde(default)]
    pub output_price_per_m: f64,
    #[serde(default)]
    pub cached_input_price_per_m: f64,
    #[serde(default)]
    pub cache_write_price_per_m: f64,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default)]
    pub supports_reasoning: bool,
    #[serde(default = "default_true")]
    pub supports_tools: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_id: Option<String>,
    #[serde(default)]
    pub user_modified: bool,
}

impl ModelInfo {
    /// Returns the upstream wire model identifier to forward to the provider, falling back to
    /// `self.id` when `upstream_id` is unset or blank.
    pub fn effective_upstream_id(&self) -> &str {
        self.upstream_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.id)
    }
}

/// Provider configuration stored in `config.json`.
///
/// Raw API keys are NEVER stored in this struct; `key_refs` and `keys` hold logical reference
/// names looked up in `SecretStore`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub protocol: WireProtocol,
    pub base_url: String,
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    #[serde(default)]
    pub key_refs: Vec<String>,
    #[serde(default)]
    pub keys: Vec<ProviderKeyEntry>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    #[serde(default)]
    pub proxy_mode: ProxyMode,
    #[serde(default)]
    pub key_strategy: RoutingStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_query_params: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_redaction: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

impl ProviderConfig {
    /// Returns whether outbound prompt redaction should be bypassed for this provider.
    ///
    /// Explicit `skip_redaction` takes precedence; otherwise defaults to `true` for
    /// [`ProviderKind::Local`] providers and `false` for remote providers.
    pub fn effective_skip_redaction(&self) -> bool {
        self.skip_redaction
            .unwrap_or(matches!(self.kind, ProviderKind::Local))
    }
    /// Returns the effective key entries for this provider.
    ///
    /// Uses `self.keys` when populated (preserving disabled entries and per-key metadata),
    /// reconciling any logical `key_ref` listed in `self.key_refs` that does not yet have a
    /// `ProviderKeyEntry`. When `self.keys` is empty, synthesizes default enabled entries
    /// from `self.key_refs` for 100% backward compatibility with legacy `config.json`.
    pub fn effective_keys(&self) -> Vec<ProviderKeyEntry> {
        let mut out: Vec<ProviderKeyEntry> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for entry in &self.keys {
            let kr = entry.key_ref.trim();
            if kr.is_empty() || !seen.insert(kr.to_string()) {
                continue;
            }
            let mut normalized = entry.clone();
            normalized.key_ref = kr.to_string();
            out.push(normalized);
        }

        for kr in &self.key_refs {
            let kr = kr.trim();
            if kr.is_empty() || !seen.insert(kr.to_string()) {
                continue;
            }
            out.push(ProviderKeyEntry {
                key_ref: kr.to_string(),
                ..ProviderKeyEntry::default()
            });
        }

        out
    }

    /// Synchronizes `self.key_refs` and `self.keys` bidirectionally.
    ///
    /// When `self.keys` is populated, `self.key_refs` is updated to match the ordered logical
    /// key refs in `self.keys`. When `self.keys` is empty but `self.key_refs` is populated,
    /// default-enabled `ProviderKeyEntry` items are synthesized for each key ref.
    pub fn sync_key_refs(&mut self) {
        if !self.keys.is_empty() {
            let mut seen = HashSet::new();
            let mut clean_keys = Vec::with_capacity(self.keys.len());
            let mut clean_refs = Vec::with_capacity(self.keys.len());
            for entry in std::mem::take(&mut self.keys) {
                let kr = entry.key_ref.trim().to_string();
                if kr.is_empty() || !seen.insert(kr.clone()) {
                    continue;
                }
                let mut normalized = entry;
                normalized.key_ref = kr.clone();
                clean_refs.push(kr);
                clean_keys.push(normalized);
            }
            self.keys = clean_keys;
            self.key_refs = clean_refs;
        } else if !self.key_refs.is_empty() {
            let mut seen = HashSet::new();
            let mut clean_refs = Vec::with_capacity(self.key_refs.len());
            let mut clean_keys = Vec::with_capacity(self.key_refs.len());
            for kr in std::mem::take(&mut self.key_refs) {
                let kr = kr.trim().to_string();
                if kr.is_empty() || !seen.insert(kr.clone()) {
                    continue;
                }
                clean_refs.push(kr.clone());
                clean_keys.push(ProviderKeyEntry {
                    key_ref: kr,
                    ..ProviderKeyEntry::default()
                });
            }
            self.key_refs = clean_refs;
            self.keys = clean_keys;
        }
    }

    /// Looks up the metadata entry for `key_ref` (falling back to synthesized defaults from
    /// `key_refs` when `keys` is empty).
    pub fn find_key_entry(&self, key_ref: &str) -> Option<ProviderKeyEntry> {
        let target = key_ref.trim();
        if target.is_empty() {
            return None;
        }
        self.effective_keys()
            .into_iter()
            .find(|k| k.key_ref == target)
    }
}

/// Member selection strategy for a `RoutingGroup` or `ProviderConfig`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingStrategy {
    #[default]
    Order,
    Rotate,
    Weighted,
    Usage,
    Smart,
    Pace,
}

impl RoutingStrategy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Order => "order",
            Self::Rotate => "rotate",
            Self::Weighted => "weighted",
            Self::Usage => "usage",
            Self::Smart => "smart",
            Self::Pace => "pace",
        }
    }
}

impl fmt::Display for RoutingStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RoutingStrategy {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "order" => Ok(Self::Order),
            "rotate" => Ok(Self::Rotate),
            "weighted" => Ok(Self::Weighted),
            "usage" => Ok(Self::Usage),
            "smart" => Ok(Self::Smart),
            "pace" => Ok(Self::Pace),
            other => Err(CoreError::InvalidArgument(format!(
                "unknown routing strategy: {other}"
            ))),
        }
    }
}

/// One candidate upstream target inside a `RoutingGroup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMember {
    pub provider_id: String,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_ref: Option<String>,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rpm: Option<u32>,
    /// Optional nested routing group reference (can also be expressed as provider_id="group", model_id=<group_id>).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_group: Option<String>,
}

impl GroupMember {
    /// Returns the referenced child routing group id, if this member represents a nested group.
    pub fn nested_group_id(&self) -> Option<&str> {
        if let Some(tg) = self
            .target_group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(tg);
        }
        if self.provider_id.trim() == "group" {
            let child = self.model_id.trim();
            if !child.is_empty() {
                return Some(child);
            }
        }
        None
    }
}

/// Sticky session affinity behavior for a `RoutingGroup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StickyMode {
    #[default]
    Auto,
    On,
    Off,
}

impl StickyMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

impl fmt::Display for StickyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StickyMode {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            other => Err(CoreError::InvalidArgument(format!(
                "unknown sticky mode: {other}"
            ))),
        }
    }
}

/// Named model routing group exposed as a virtual model name in the gateway.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub strategy: RoutingStrategy,
    #[serde(default = "default_sticky_ttl")]
    pub sticky_ttl_secs: u64,
    #[serde(default)]
    pub members: Vec<GroupMember>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_sticky_mode")]
    pub sticky_mode: StickyMode,
    #[serde(default = "default_quota_reserve_pct")]
    pub quota_reserve_pct: f64,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_cooldown_base_secs")]
    pub cooldown_base_secs: u64,
    #[serde(default = "default_cooldown_max_secs")]
    pub cooldown_max_secs: u64,
    #[serde(default = "default_failover_on_statuses")]
    pub failover_on_statuses: Vec<u16>,
    #[serde(default)]
    pub pace_hold: bool,
}

impl Default for RoutingGroup {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            strategy: RoutingStrategy::default(),
            sticky_ttl_secs: default_sticky_ttl(),
            members: Vec::new(),
            enabled: true,
            sticky_mode: default_sticky_mode(),
            quota_reserve_pct: default_quota_reserve_pct(),
            max_retries: default_max_retries(),
            cooldown_base_secs: default_cooldown_base_secs(),
            cooldown_max_secs: default_cooldown_max_secs(),
            failover_on_statuses: default_failover_on_statuses(),
            pace_hold: false,
        }
    }
}

impl RoutingGroup {
    /// Returns `quota_reserve_pct` clamped to `0.0..=95.0` (falling back to 5.0 if non-finite).
    pub fn clamped_quota_reserve_pct(&self) -> f64 {
        if self.quota_reserve_pct.is_finite() {
            self.quota_reserve_pct.clamp(0.0, 95.0)
        } else {
            default_quota_reserve_pct()
        }
    }
}

/// Validates that `candidate` (which replaces any existing group with the same id) does not
/// introduce or participate in a cyclic nested group graph.
pub fn validate_group_cycles(
    existing_groups: &[RoutingGroup],
    candidate: &RoutingGroup,
) -> Result<()> {
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for g in existing_groups {
        if g.id == candidate.id {
            continue;
        }
        let targets: Vec<String> = g
            .members
            .iter()
            .filter_map(|m| m.nested_group_id().map(str::to_string))
            .collect();
        graph.insert(g.id.clone(), targets);
    }
    let candidate_targets: Vec<String> = candidate
        .members
        .iter()
        .filter_map(|m| m.nested_group_id().map(str::to_string))
        .collect();
    graph.insert(candidate.id.clone(), candidate_targets);

    fn dfs(
        node: &str,
        graph: &BTreeMap<String, Vec<String>>,
        visiting: &mut HashSet<String>,
        visited: &mut HashSet<String>,
    ) -> Result<()> {
        if visited.contains(node) {
            return Ok(());
        }
        if !visiting.insert(node.to_string()) {
            return Err(CoreError::InvalidArgument(format!(
                "cyclic routing group reference detected involving '{node}'"
            )));
        }
        if let Some(neighbors) = graph.get(node) {
            for next in neighbors {
                if visiting.contains(next) {
                    return Err(CoreError::InvalidArgument(format!(
                        "cyclic routing group reference: '{node}' -> '{next}'"
                    )));
                }
                dfs(next, graph, visiting, visited)?;
            }
        }
        visiting.remove(node);
        visited.insert(node.to_string());
        Ok(())
    }

    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    dfs(&candidate.id, &graph, &mut visiting, &mut visited)
}

/// Observed or reported remaining quota window for a group member / credential.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSignal {
    pub member_key: String,
    pub window_name: String,
    pub remaining_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_usd: Option<f64>,
    pub updated_at: DateTime<Utc>,
}

/// Enforcement behavior when sensitive data is detected in an outbound prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedactMode {
    Off,
    #[default]
    Redact,
    Warn,
    Block,
}

impl RedactMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Redact => "redact",
            Self::Warn => "warn",
            Self::Block => "block",
        }
    }
}

impl fmt::Display for RedactMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RedactMode {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "redact" => Ok(Self::Redact),
            "warn" => Ok(Self::Warn),
            "block" => Ok(Self::Block),
            other => Err(CoreError::InvalidArgument(format!(
                "unknown redaction mode: {other}"
            ))),
        }
    }
}

/// User-defined regex or simple prefix redaction rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomRule {
    pub name: String,
    #[serde(default)]
    pub pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    pub kind: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Configuration for secret & PII redaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub mode: RedactMode,
    #[serde(default = "default_true")]
    pub detect_secrets: bool,
    #[serde(default = "default_true")]
    pub detect_pii: bool,
    #[serde(default = "default_true")]
    pub detect_private_ips: bool,
    #[serde(default)]
    pub detect_file_paths: bool,
    #[serde(default)]
    pub custom_terms: Vec<String>,
    #[serde(default)]
    pub custom_regexes: Vec<CustomRule>,
    #[serde(default)]
    pub never_redact: Vec<String>,
    #[serde(default = "default_redact_session_ttl")]
    pub session_ttl_secs: u64,
}

impl Default for RedactConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: RedactMode::Redact,
            detect_secrets: true,
            detect_pii: true,
            detect_private_ips: true,
            detect_file_paths: false,
            custom_terms: Vec::new(),
            custom_regexes: Vec::new(),
            never_redact: Vec::new(),
            session_ttl_secs: default_redact_session_ttl(),
        }
    }
}

/// Metadata-only audit record for a redaction/warn/block event.
///
/// NEVER stores raw secret text — only kind, action, byte length, and a bounded safe prefix hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionEventRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub ts: DateTime<Utc>,
    pub request_id: String,
    pub kind: String,
    pub action: String,
    pub value_len: u32,
    pub prefix_hint: String,
}

/// Scoped downstream client API key metadata (only SHA-256 hash + short prefix stored).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientKeyConfig {
    pub id: String,
    pub name: String,
    pub key_hash: String,
    pub prefix: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_token_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_token_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpm_limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_providers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl ClientKeyConfig {
    /// Returns `true` if this client key has an `expires_at` timestamp at or before `now`.
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|exp| now >= exp)
    }

    /// Checks whether this client key is permitted to call `requested_model` (optionally with an
    /// already-resolved `resolved_provider_id`).
    ///
    /// Both `allowed_providers` and `allowed_models` constraints (when non-empty) must pass.
    pub fn allows_model_request(
        &self,
        requested_model: &str,
        resolved_provider_id: Option<&str>,
    ) -> bool {
        let requested = requested_model.trim();
        let resolved_pid = resolved_provider_id
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if !self.allowed_providers.is_empty() {
            let effective_provider = resolved_pid.or_else(|| {
                let (prefix, rest) = requested.split_once('/')?;
                let prefix = prefix.trim();
                if !prefix.is_empty()
                    && !rest.trim().is_empty()
                    && !prefix.eq_ignore_ascii_case("group")
                {
                    Some(prefix)
                } else {
                    None
                }
            });

            if let Some(pid) = effective_provider {
                let provider_allowed = self.allowed_providers.iter().any(|allowed| {
                    let allowed = allowed.trim();
                    !allowed.is_empty() && allowed.eq_ignore_ascii_case(pid)
                });
                if !provider_allowed {
                    return false;
                }
            }
        }

        if !self.allowed_models.is_empty() {
            if requested.is_empty() {
                return false;
            }
            let req_lower = requested.to_ascii_lowercase();
            let is_group = req_lower.starts_with("group/");

            // Bare model extracted from `<provider>/<bare>` (never stripping `group/`).
            let bare_lower: Option<String> = if is_group {
                None
            } else if let Some(pid) = resolved_pid {
                let pid_prefix = format!("{}/", pid.to_ascii_lowercase());
                if let Some(rest) = req_lower.strip_prefix(&pid_prefix) {
                    if !rest.is_empty() {
                        Some(rest.to_string())
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else if let Some((prefix, rest)) = req_lower.split_once('/') {
                if !prefix.is_empty() && !rest.is_empty() {
                    Some(rest.to_string())
                } else {
                    None
                }
            } else {
                None
            };

            // Provider-qualified form when `resolved_provider_id` is known and `requested`
            // does not already carry `<pid>/` (and is not `group/...`).
            let qualified_lower: Option<String> = if is_group {
                None
            } else if let Some(pid) = resolved_pid {
                let pid_prefix = format!("{}/", pid.to_ascii_lowercase());
                if req_lower.starts_with(&pid_prefix) {
                    None
                } else {
                    Some(format!("{pid_prefix}{req_lower}"))
                }
            } else {
                None
            };

            let model_allowed = self.allowed_models.iter().any(|rule| {
                let rule_trimmed = rule.trim();
                if rule_trimmed.is_empty() {
                    return false;
                }
                let rule_lower = rule_trimmed.to_ascii_lowercase();
                matches_model_rule(&req_lower, &rule_lower)
                    || bare_lower
                        .as_deref()
                        .is_some_and(|bare| matches_model_rule(bare, &rule_lower))
                    || qualified_lower
                        .as_deref()
                        .is_some_and(|qual| matches_model_rule(qual, &rule_lower))
            });
            if !model_allowed {
                return false;
            }
        }

        true
    }

    /// Checks whether a `/v1/models` catalog entry should be visible to this client key.
    pub fn allows_catalog_model(&self, full_id: &str, provider_id: Option<&str>) -> bool {
        self.allows_model_request(full_id, provider_id)
    }
}

fn matches_model_rule(candidate_lower: &str, rule_lower: &str) -> bool {
    if rule_lower == "*" {
        return !candidate_lower.is_empty();
    }
    if let Some(prefix) = rule_lower.strip_suffix('*') {
        return candidate_lower.starts_with(prefix);
    }
    candidate_lower == rule_lower
}

/// Verified external provider plugin registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginEntry {
    pub id: String,
    pub name: String,
    pub executable: String,
    pub sha256: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
}

/// Named profile mapping coding-agent names to target model/group identifiers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub agent_models: BTreeMap<String, String>,
    pub updated_at: DateTime<Utc>,
}

/// Returns `true` if `host` refers to a local loopback interface (`127.0.0.1`, `127.*`,
/// `localhost`, `::1`, `[::1]`, or IPv4-mapped IPv6 loopback).
pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return false;
    }
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if inner.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match inner.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    let oct = ip.octets();
    let is_benchmark_or_fake_ip = oct[0] == 198 && (oct[1] == 18 || oct[1] == 19);
    !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_unspecified()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !is_benchmark_or_fake_ip
}

fn is_virtual_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("lo")
        || lower.starts_with("utun")
        || lower.starts_with("tun")
        || lower.starts_with("tap")
        || lower.starts_with("docker")
        || lower.starts_with("veth")
        || lower.starts_with("br-")
        || lower.starts_with("bridge")
        || lower.starts_with("awdl")
        || lower.starts_with("llw")
        || lower.starts_with("anpi")
}

/// Detects non-loopback local LAN IPv4 addresses, preferring physical LAN interfaces
/// (e.g. `en0`/`eth0`/`wlan0`) over proxy TUN/virtual interfaces, and excluding loopback
/// (`127.*`), link-local (`169.254.*`), and RFC 2544 / fake-IP TUN ranges (`198.18.0.0/15`).
pub fn detect_lan_ipv4_addresses() -> Vec<String> {
    let mut primary: BTreeSet<Ipv4Addr> = BTreeSet::new();
    let mut secondary: BTreeSet<Ipv4Addr> = BTreeSet::new();

    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/sbin/ifconfig").output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                let mut current_iface = String::new();
                for line in text.lines() {
                    if !line.starts_with('\t') && !line.starts_with(' ') {
                        if let Some((iface, _)) = line.split_once(':') {
                            current_iface = iface.trim().to_string();
                        }
                        continue;
                    }
                    let trimmed = line.trim();
                    if let Some(rest) = trimmed.strip_prefix("inet ") {
                        if let Some(ip_str) = rest.split_whitespace().next() {
                            if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                                if is_usable_lan_ipv4(ip) {
                                    if is_virtual_interface_name(&current_iface) {
                                        secondary.insert(ip);
                                    } else {
                                        primary.insert(ip);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("ip")
            .args(["-4", "-o", "addr", "show", "up"])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 4 {
                        let iface = parts[1];
                        if let Some(ip_str) = parts[3].split('/').next() {
                            if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                                if is_usable_lan_ipv4(ip) {
                                    if is_virtual_interface_name(iface) {
                                        secondary.insert(ip);
                                    } else {
                                        primary.insert(ip);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if primary.is_empty() {
        const PROBE_TARGETS: &[&str] = &[
            "192.0.2.1:80",
            "10.255.255.1:80",
            "172.16.0.1:80",
            "192.168.1.1:80",
        ];
        for target in PROBE_TARGETS {
            let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
                continue;
            };
            if sock.connect(target).is_err() {
                continue;
            }
            if let Ok(SocketAddr::V4(v4_addr)) = sock.local_addr() {
                let ip = *v4_addr.ip();
                if is_usable_lan_ipv4(ip) {
                    primary.insert(ip);
                }
            }
        }
    }

    let mut result: Vec<String> = primary.into_iter().map(|ip| ip.to_string()).collect();
    for ip in secondary {
        let s = ip.to_string();
        if !result.contains(&s) {
            result.push(s);
        }
    }
    result
}

/// Local HTTP gateway listener and security settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayConfig {
    #[serde(default = "default_gateway_host")]
    pub host: String,
    #[serde(default = "default_gateway_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub require_local_auth: bool,
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    #[serde(default = "default_request_timeout_secs")]
    pub request_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_proxy: Option<String>,
    #[serde(default)]
    pub allow_lan_admin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_retention_days: Option<u32>,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            host: default_gateway_host(),
            port: default_gateway_port(),
            require_local_auth: true,
            allowed_origins: Vec::new(),
            request_timeout_secs: default_request_timeout_secs(),
            default_proxy: None,
            allow_lan_admin: false,
            usage_retention_days: None,
        }
    }
}

impl GatewayConfig {
    /// Returns `true` when the gateway bind host is not a loopback address.
    pub fn is_lan_exposed(&self) -> bool {
        !is_loopback_host(&self.host)
    }
}

/// Root persisted application configuration (`config.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub gateway: GatewayConfig,
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub groups: Vec<RoutingGroup>,
    #[serde(default)]
    pub redaction: RedactConfig,
    #[serde(default)]
    pub client_keys: Vec<ClientKeyConfig>,
    #[serde(default)]
    pub plugins: Vec<PluginEntry>,
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_group: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: default_schema_version(),
            gateway: GatewayConfig::default(),
            providers: Vec::new(),
            groups: Vec::new(),
            redaction: RedactConfig::default(),
            client_keys: Vec::new(),
            plugins: Vec::new(),
            profiles: Vec::new(),
            default_group: None,
        }
    }
}

impl AppConfig {
    /// Loads `config.json` from `paths`. Returns `AppConfig::default()` if the file does not exist yet.
    pub fn load(paths: &AppPaths) -> Result<Self> {
        let path = paths.config_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)?;
        let cfg: Self = serde_json::from_str(&raw)?;
        Ok(cfg)
    }

    /// Atomically persists `config.json` with `0600` permissions on Unix,
    /// serialized with a cross-process advisory file lock.
    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        let lock_path = lock_path_for(&paths.config_file());
        let _lock = lock_file_exclusive(&lock_path)?;
        self.save_unlocked(paths)
    }

    /// Atomically performs a locked read-modify-write update of `config.json`.
    ///
    /// Acquires a cross-process advisory lock on `config.json.lock`, loads the latest
    /// config from disk, runs `f(&mut cfg)`, and atomically saves the updated config.
    pub fn update<F, R>(paths: &AppPaths, f: F) -> Result<R>
    where
        F: FnOnce(&mut AppConfig) -> Result<R>,
    {
        let lock_path = lock_path_for(&paths.config_file());
        let _lock = lock_file_exclusive(&lock_path)?;
        let mut cfg = Self::load(paths)?;
        let res = f(&mut cfg)?;
        cfg.save_unlocked(paths)?;
        Ok(res)
    }

    fn save_unlocked(&self, paths: &AppPaths) -> Result<()> {
        paths.ensure_dirs()?;
        let json = serde_json::to_vec_pretty(self)?;
        write_atomic_secure(&paths.config_file(), &json)
    }

    pub fn find_provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == id)
    }

    pub fn find_provider_mut(&mut self, id: &str) -> Option<&mut ProviderConfig> {
        self.providers.iter_mut().find(|p| p.id == id)
    }

    pub fn upsert_provider(&mut self, provider: ProviderConfig) {
        if let Some(existing) = self.find_provider_mut(&provider.id) {
            *existing = provider;
        } else {
            self.providers.push(provider);
        }
    }

    pub fn remove_provider(&mut self, id: &str) -> bool {
        let before = self.providers.len();
        self.providers.retain(|p| p.id != id);
        self.providers.len() != before
    }

    pub fn find_group(&self, id: &str) -> Option<&RoutingGroup> {
        self.groups.iter().find(|g| g.id == id)
    }

    pub fn find_group_mut(&mut self, id: &str) -> Option<&mut RoutingGroup> {
        self.groups.iter_mut().find(|g| g.id == id)
    }

    pub fn upsert_group(&mut self, group: RoutingGroup) {
        if let Some(existing) = self.find_group_mut(&group.id) {
            *existing = group;
        } else {
            self.groups.push(group);
        }
    }

    pub fn remove_group(&mut self, id: &str) -> bool {
        let before = self.groups.len();
        self.groups.retain(|g| g.id != id);
        if self.default_group.as_deref() == Some(id) {
            self.default_group = None;
        }
        self.groups.len() != before
    }

    pub fn find_profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    pub fn upsert_profile(&mut self, profile: Profile) {
        if let Some(existing) = self.profiles.iter_mut().find(|p| p.name == profile.name) {
            *existing = profile;
        } else {
            self.profiles.push(profile);
        }
    }

    pub fn remove_profile(&mut self, name: &str) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|p| p.name != name);
        self.profiles.len() != before
    }

    pub fn find_client_key(&self, id: &str) -> Option<&ClientKeyConfig> {
        self.client_keys.iter().find(|k| k.id == id)
    }

    pub fn upsert_client_key(&mut self, key: ClientKeyConfig) {
        if let Some(existing) = self.client_keys.iter_mut().find(|k| k.id == key.id) {
            *existing = key;
        } else {
            self.client_keys.push(key);
        }
    }

    pub fn remove_client_key(&mut self, id: &str) -> bool {
        let before = self.client_keys.len();
        self.client_keys.retain(|k| k.id != id);
        self.client_keys.len() != before
    }

    pub fn find_plugin(&self, id: &str) -> Option<&PluginEntry> {
        self.plugins.iter().find(|p| p.id == id)
    }

    pub fn upsert_plugin(&mut self, plugin: PluginEntry) {
        if let Some(existing) = self.plugins.iter_mut().find(|p| p.id == plugin.id) {
            *existing = plugin;
        } else {
            self.plugins.push(plugin);
        }
    }

    pub fn remove_plugin(&mut self, id: &str) -> bool {
        let before = self.plugins.len();
        self.plugins.retain(|p| p.id != id);
        self.plugins.len() != before
    }

    /// Validates that no routing group in `self.groups` participates in a nested group cycle.
    pub fn validate_group_cycles(&self) -> Result<()> {
        for group in &self.groups {
            validate_group_cycles(&self.groups, group)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn wire_protocol_roundtrip_and_parse() {
        for proto in [
            WireProtocol::OpenAiChat,
            WireProtocol::OpenAiResponses,
            WireProtocol::Anthropic,
            WireProtocol::Gemini,
        ] {
            let s = proto.as_str();
            assert_eq!(WireProtocol::from_str(s).expect("parse"), proto);
            let json = serde_json::to_string(&proto).expect("ser");
            assert_eq!(json, format!("\"{s}\""));
            let de: WireProtocol = serde_json::from_str(&json).expect("de");
            assert_eq!(de, proto);
        }
        assert!(WireProtocol::from_str("unknown").is_err());
    }

    #[test]
    fn app_config_defaults_and_atomic_save_load() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());

        let initial = AppConfig::load(&paths).expect("default load");
        assert_eq!(initial.gateway.host, "127.0.0.1");
        assert_eq!(initial.gateway.port, 3426);
        assert!(initial.gateway.require_local_auth);
        assert_eq!(initial.gateway.request_timeout_secs, 300);
        assert!(initial.redaction.enabled);
        assert_eq!(initial.redaction.mode, RedactMode::Redact);

        let mut cfg = initial;
        cfg.upsert_provider(ProviderConfig {
            id: "openai".to_string(),
            name: "OpenAI".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            base_url: "https://api.openai.com/v1".to_string(),
            models: vec![ModelInfo {
                id: "gpt-4o".to_string(),
                display_name: "GPT-4o".to_string(),
                context_window: 128_000,
                max_output_tokens: 16_384,
                input_price_per_m: 2.5,
                output_price_per_m: 10.0,
                cached_input_price_per_m: 1.25,
                cache_write_price_per_m: 0.0,
                supports_vision: true,
                supports_reasoning: false,
                supports_tools: true,
                reasoning_levels: Vec::new(),
                enabled: true,
                upstream_id: None,
                user_modified: false,
            }],
            key_refs: vec!["provider:openai:default".to_string()],
            keys: Vec::new(),
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::Inherit,
            key_strategy: RoutingStrategy::Order,
            timeout_secs: None,
            extra_headers: BTreeMap::new(),
            extra_query_params: BTreeMap::new(),
            skip_redaction: None,
            icon_url: None,
        });

        cfg.upsert_group(RoutingGroup {
            id: "coding".to_string(),
            name: "Coding".to_string(),
            strategy: RoutingStrategy::Smart,
            sticky_ttl_secs: 600,
            members: vec![GroupMember {
                provider_id: "openai".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:openai:default".to_string()),
                weight: 10,
                enabled: true,
                max_rpm: None,
                target_group: None,
            }],
            enabled: true,
            sticky_mode: StickyMode::Auto,
            quota_reserve_pct: 5.0,
            max_retries: 3,
            cooldown_base_secs: 15,
            cooldown_max_secs: 300,
            failover_on_statuses: default_failover_on_statuses(),
            pace_hold: false,
        });

        let mut agent_models = BTreeMap::new();
        agent_models.insert("claude-code".to_string(), "coding".to_string());
        cfg.upsert_profile(Profile {
            name: "work".to_string(),
            agent_models,
            updated_at: Utc::now(),
        });

        cfg.save(&paths).expect("save config");

        // Verify config file has 0600 permissions and contains only key_refs, never raw secrets.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(paths.config_file())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let raw_text = fs::read_to_string(paths.config_file()).expect("read raw");
        assert!(raw_text.contains("provider:openai:default"));
        assert!(!raw_text.contains("sk-"));

        let loaded = AppConfig::load(&paths).expect("reload");
        assert_eq!(loaded, cfg);
        assert!(loaded.find_provider("openai").is_some());
        assert!(loaded.find_group("coding").is_some());
        assert!(loaded.find_profile("work").is_some());
    }

    #[test]
    fn config_crud_helpers_upsert_and_remove() {
        let mut cfg = AppConfig::default();
        let mut prov = ProviderConfig {
            id: "p1".into(),
            name: "First".into(),
            kind: ProviderKind::Local,
            protocol: WireProtocol::OpenAiChat,
            base_url: "http://127.0.0.1:11434/v1".into(),
            models: vec![],
            key_refs: vec![],
            keys: vec![],
            enabled: true,
            proxy: None,
            proxy_mode: ProxyMode::Inherit,
            key_strategy: RoutingStrategy::Order,
            timeout_secs: None,
            extra_headers: BTreeMap::new(),
            extra_query_params: BTreeMap::new(),
            skip_redaction: None,
            icon_url: None,
        };
        cfg.upsert_provider(prov.clone());
        assert_eq!(cfg.providers.len(), 1);

        prov.name = "Updated".into();
        cfg.upsert_provider(prov);
        assert_eq!(cfg.providers.len(), 1);
        assert_eq!(cfg.find_provider("p1").expect("found").name, "Updated");

        assert!(cfg.remove_provider("p1"));
        assert!(!cfg.remove_provider("p1"));
        assert!(cfg.providers.is_empty());

        cfg.upsert_group(RoutingGroup {
            id: "g1".into(),
            name: "Default".into(),
            strategy: RoutingStrategy::Order,
            sticky_ttl_secs: 300,
            members: vec![],
            enabled: true,
            ..RoutingGroup::default()
        });
        cfg.default_group = Some("g1".into());
        assert!(cfg.remove_group("g1"));
        assert!(cfg.default_group.is_none());
    }

    #[test]
    fn routing_strategy_redact_mode_and_sticky_mode() {
        for strategy in [
            RoutingStrategy::Order,
            RoutingStrategy::Rotate,
            RoutingStrategy::Weighted,
            RoutingStrategy::Usage,
            RoutingStrategy::Smart,
            RoutingStrategy::Pace,
        ] {
            assert_eq!(
                RoutingStrategy::from_str(strategy.as_str()).expect("parse"),
                strategy
            );
        }
        assert!(RoutingStrategy::from_str("bogus").is_err());

        for mode in [
            RedactMode::Off,
            RedactMode::Redact,
            RedactMode::Warn,
            RedactMode::Block,
        ] {
            assert_eq!(RedactMode::from_str(mode.as_str()).expect("parse"), mode);
        }
        assert!(RedactMode::from_str("bogus").is_err());

        for sticky in [StickyMode::Auto, StickyMode::On, StickyMode::Off] {
            assert_eq!(StickyMode::from_str(sticky.as_str()).expect("parse"), sticky);
        }
        assert!(StickyMode::from_str("bogus").is_err());
    }

    #[test]
    fn proxy_resolution_chain_and_validation() {
        let global = "socks5h://127.0.0.1:1080";
        let provider = "http://127.0.0.1:7890";
        let key_custom = "socks5://10.0.0.1:1080";

        // Key direct overrides provider and global proxies.
        assert_eq!(
            resolve_proxy(
                &ProxyMode::Direct,
                &ProxyMode::Custom { url: provider.into() },
                Some("http://legacy:8080"),
                Some(global),
            ),
            ResolvedProxy::Direct
        );

        // Key custom overrides provider.
        assert_eq!(
            resolve_proxy(
                &ProxyMode::Custom { url: key_custom.into() },
                &ProxyMode::Direct,
                Some("http://legacy:8080"),
                Some(global),
            ),
            ResolvedProxy::Custom(key_custom.into())
        );

        // Key inherit -> provider direct overrides legacy/global.
        assert_eq!(
            resolve_proxy(
                &ProxyMode::Inherit,
                &ProxyMode::Direct,
                Some("http://legacy:8080"),
                Some(global),
            ),
            ResolvedProxy::Direct
        );

        // Key inherit -> provider custom.
        assert_eq!(
            resolve_proxy(
                &ProxyMode::Inherit,
                &ProxyMode::Custom { url: provider.into() },
                Some("http://legacy:8080"),
                Some(global),
            ),
            ResolvedProxy::Custom(provider.into())
        );

        // Key inherit -> provider inherit -> legacy provider proxy.
        assert_eq!(
            resolve_proxy(
                &ProxyMode::Inherit,
                &ProxyMode::Inherit,
                Some("http://legacy:8080"),
                Some(global),
            ),
            ResolvedProxy::Custom("http://legacy:8080".into())
        );

        // Falls through to global default proxy.
        assert_eq!(
            resolve_proxy(&ProxyMode::Inherit, &ProxyMode::Inherit, None, Some(global)),
            ResolvedProxy::Custom(global.into())
        );

        // Nothing configured -> System.
        assert_eq!(
            resolve_proxy(&ProxyMode::Inherit, &ProxyMode::Inherit, None, None),
            ResolvedProxy::System
        );

        // URL validation accepts http/https/socks5/socks5h and rejects invalid schemes/hosts/ports.
        for valid in [
            "http://127.0.0.1:7890",
            "https://proxy.example.com:8443",
            "socks5://127.0.0.1:1080",
            "socks5h://user:pass@proxy.example.com:1080",
            "http://[::1]:7890",
        ] {
            assert!(
                validate_proxy_url(valid).is_ok(),
                "expected valid proxy URL: {valid}"
            );
        }
        for invalid in [
            "",
            "127.0.0.1:7890",
            "ftp://proxy.example.com",
            "file:///etc/passwd",
            "http://",
            "http://:8080",
            "socks5h://",
            "http://host:0",
            "http://host:99999",
            "http://host:abc",
            "http://bad host:8080",
        ] {
            assert!(
                validate_proxy_url(invalid).is_err(),
                "expected invalid proxy URL: {invalid}"
            );
        }

        assert_eq!(
            redact_proxy_url("socks5h://user:secret@127.0.0.1:1080"),
            "socks5h://***@127.0.0.1:1080"
        );
        assert_eq!(
            redact_proxy_url("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
    }

    #[test]
    fn provider_effective_keys_sync_and_legacy_deserialize() {
        // Legacy config JSON without new fields deserializes cleanly with defaults.
        let legacy_json = r#"{
            "id": "openai",
            "name": "OpenAI",
            "kind": {"type": "api_key"},
            "protocol": "openai_chat",
            "base_url": "https://api.openai.com/v1",
            "models": [{
                "id": "gpt-4o",
                "display_name": "GPT-4o",
                "context_window": 128000,
                "max_output_tokens": 16384
            }],
            "key_refs": ["provider:openai:default", "provider:openai:k1"]
        }"#;
        let parsed: ProviderConfig = serde_json::from_str(legacy_json).expect("legacy provider");
        assert_eq!(parsed.keys.len(), 0);
        assert_eq!(parsed.proxy_mode, ProxyMode::Inherit);
        assert_eq!(parsed.key_strategy, RoutingStrategy::Order);
        assert_eq!(parsed.timeout_secs, None);
        assert_eq!(parsed.icon_url, None);
        assert!(parsed.models[0].enabled);
        assert!(!parsed.models[0].supports_vision);
        assert!(parsed.models[0].reasoning_levels.is_empty());
        let serialized_none = serde_json::to_string(&parsed).expect("serialize none");
        assert!(!serialized_none.contains("icon_url"));
        assert!(!serialized_none.contains("reasoning_levels"));

        let mut with_icon = parsed.clone();
        with_icon.icon_url = Some("https://openai.com/favicon.ico".to_string());
        let serialized_some = serde_json::to_string(&with_icon).expect("serialize some");
        let roundtrip: ProviderConfig =
            serde_json::from_str(&serialized_some).expect("roundtrip provider");
        assert_eq!(
            roundtrip.icon_url.as_deref(),
            Some("https://openai.com/favicon.ico")
        );
        let effective = parsed.effective_keys();
        assert_eq!(effective.len(), 2);
        assert!(effective.iter().all(|k| k.enabled));
        assert_eq!(effective[0].key_ref, "provider:openai:default");
        assert_eq!(effective[1].key_ref, "provider:openai:k1");
        assert_eq!(
            parsed
                .find_key_entry("provider:openai:k1")
                .expect("find")
                .key_ref,
            "provider:openai:k1"
        );

        let legacy_group_json = r#"{
            "id": "coding",
            "name": "Coding",
            "strategy": "order",
            "sticky_ttl_secs": 300,
            "members": [{"provider_id": "openai", "model_id": "gpt-4o"}]
        }"#;
        let group: RoutingGroup = serde_json::from_str(legacy_group_json).expect("legacy group");
        assert_eq!(group.sticky_mode, StickyMode::Auto);
        assert_eq!(group.quota_reserve_pct, 5.0);
        assert_eq!(group.max_retries, 3);
        assert_eq!(group.cooldown_base_secs, 15);
        assert_eq!(group.cooldown_max_secs, 300);
        assert_eq!(group.failover_on_statuses, vec![408, 429, 500, 502, 503, 504]);
        assert_eq!(group.members[0].max_rpm, None);
        assert_eq!(group.members[0].target_group, None);

        // sync_key_refs reconciles both directions and effective_keys preserves disabled entries.
        let mut prov = parsed.clone();
        prov.sync_key_refs();
        assert_eq!(prov.keys.len(), 2);
        assert_eq!(prov.key_refs.len(), 2);
        prov.keys[1].enabled = false;
        prov.keys[1].label = "personal".into();
        prov.keys[1].proxy_mode = ProxyMode::Direct;
        prov.keys[1].weight = 3;
        prov.keys[1].max_rpm = Some(12);
        prov.keys[1].cooldown_secs = Some(20);
        prov.sync_key_refs();
        let eff = prov.effective_keys();
        assert_eq!(eff.len(), 2);
        assert!(!eff[1].enabled, "disabled key must stay disabled during effective_keys reconciliation");
        // Adding an extra logical key_ref gets reconciled as a default enabled entry.
        prov.key_refs.push("provider:openai:k2".into());
        let eff2 = prov.effective_keys();
        assert_eq!(eff2.len(), 3);
        assert!(eff2[2].enabled);
    }

    #[test]
    fn group_cycle_validation_detects_direct_and_indirect_cycles() {
        let leaf = RoutingGroup {
            id: "leaf".into(),
            name: "Leaf".into(),
            members: vec![],
            ..RoutingGroup::default()
        };
        let mut parent = RoutingGroup {
            id: "parent".into(),
            name: "Parent".into(),
            members: vec![GroupMember {
                provider_id: "group".into(),
                model_id: "leaf".into(),
                key_ref: None,
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: Some("leaf".into()),
            }],
            ..RoutingGroup::default()
        };
        assert!(validate_group_cycles(std::slice::from_ref(&leaf), &parent).is_ok());

        // Self-cycle rejected.
        parent.members.push(GroupMember {
            provider_id: "group".into(),
            model_id: "parent".into(),
            key_ref: None,
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: None,
        });
        assert!(validate_group_cycles(std::slice::from_ref(&leaf), &parent).is_err());

        // Indirect cycle: leaf references parent when parent references leaf.
        let mut parent2 = parent.clone();
        parent2.members.pop();
        let leaf_cycle = RoutingGroup {
            id: "leaf".into(),
            name: "Leaf".into(),
            members: vec![GroupMember {
                provider_id: "group".into(),
                model_id: "parent".into(),
                key_ref: None,
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: Some("parent".into()),
            }],
            ..RoutingGroup::default()
        };
        assert!(validate_group_cycles(&[leaf_cycle], &parent2).is_err());
    }

    #[test]
    fn app_config_concurrent_update_preserves_all_mutations() {
        use std::sync::{Arc, Barrier};

        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path());
        let threads = 8usize;
        let barrier = Arc::new(Barrier::new(threads));

        let mut handles = Vec::with_capacity(threads);
        for i in 0..threads {
            let paths = paths.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                AppConfig::update(&paths, |cfg| {
                    cfg.upsert_provider(ProviderConfig {
                        id: format!("prov-{i}"),
                        name: format!("Provider {i}"),
                        kind: ProviderKind::Local,
                        protocol: WireProtocol::OpenAiChat,
                        base_url: format!("http://127.0.0.1:{}", 11400 + i),
                        models: vec![],
                        key_refs: vec![],
                        keys: vec![],
                        enabled: true,
                        proxy: None,
                        proxy_mode: ProxyMode::Inherit,
                        key_strategy: RoutingStrategy::Order,
                        timeout_secs: None,
                        extra_headers: BTreeMap::new(),
                        extra_query_params: BTreeMap::new(),
                        skip_redaction: None,
                        icon_url: None,
                    });
                    Ok(i)
                })
                .expect("concurrent update")
            }));
        }

        for handle in handles {
            handle.join().expect("thread join");
        }

        let loaded = AppConfig::load(&paths).expect("load final");
        assert_eq!(loaded.providers.len(), threads);
        for i in 0..threads {
            assert!(
                loaded.find_provider(&format!("prov-{i}")).is_some(),
                "missing prov-{i} after concurrent updates"
            );
        }
    }

    #[test]
    fn model_provider_group_redact_gateway_wave1_fields_and_defaults() {
        // ModelInfo effective_upstream_id and serde defaults.
        let legacy_model: ModelInfo = serde_json::from_str(
            r#"{
                "id": "fast-alias",
                "display_name": "Fast Alias",
                "context_window": 128000,
                "max_output_tokens": 8192
            }"#,
        )
        .expect("legacy model");
        assert_eq!(legacy_model.upstream_id, None);
        assert!(!legacy_model.user_modified);
        assert_eq!(legacy_model.effective_upstream_id(), "fast-alias");

        let mut aliased = legacy_model.clone();
        aliased.upstream_id = Some("   ".into());
        assert_eq!(aliased.effective_upstream_id(), "fast-alias");
        aliased.upstream_id = Some("gpt-4.1-mini".into());
        assert_eq!(aliased.effective_upstream_id(), "gpt-4.1-mini");

        // ProviderConfig effective_skip_redaction defaults true for Local and false for ApiKey.
        let mut local_prov: ProviderConfig = serde_json::from_str(
            r#"{
                "id": "ollama",
                "name": "Ollama",
                "kind": {"type": "local"},
                "protocol": "openai_chat",
                "base_url": "http://127.0.0.1:11434/v1"
            }"#,
        )
        .expect("local prov");
        assert!(local_prov.extra_query_params.is_empty());
        assert_eq!(local_prov.skip_redaction, None);
        assert!(local_prov.effective_skip_redaction());
        local_prov.skip_redaction = Some(false);
        assert!(!local_prov.effective_skip_redaction());

        let mut remote_prov: ProviderConfig = serde_json::from_str(
            r#"{
                "id": "openai",
                "name": "OpenAI",
                "kind": {"type": "api_key"},
                "protocol": "openai_chat",
                "base_url": "https://api.openai.com/v1"
            }"#,
        )
        .expect("remote prov");
        assert!(!remote_prov.effective_skip_redaction());
        remote_prov.skip_redaction = Some(true);
        assert!(remote_prov.effective_skip_redaction());

        // RoutingGroup pace_hold defaults to false.
        let group: RoutingGroup = serde_json::from_str(
            r#"{"id": "g", "name": "G"}"#,
        )
        .expect("legacy group");
        assert!(!group.pace_hold);

        // RedactConfig & CustomRule defaults.
        let redact = RedactConfig::default();
        assert!(redact.detect_private_ips);
        assert!(!redact.detect_file_paths);
        let redact_legacy: RedactConfig = serde_json::from_str("{}").expect("empty redact");
        assert!(redact_legacy.detect_private_ips);
        assert!(!redact_legacy.detect_file_paths);
        let prefix_rule: CustomRule = serde_json::from_str(
            r#"{"name": "corp", "prefix": "CORP_", "kind": "corp_token"}"#,
        )
        .expect("prefix rule");
        assert_eq!(prefix_rule.prefix.as_deref(), Some("CORP_"));
        assert!(prefix_rule.pattern.is_empty());
        assert!(prefix_rule.enabled);

        // GatewayConfig LAN helpers.
        let gw = GatewayConfig::default();
        assert!(!gw.allow_lan_admin);
        assert_eq!(gw.usage_retention_days, None);
        assert!(!gw.is_lan_exposed());
        for host in [
            "127.0.0.1",
            "127.0.1.1",
            "127.255.255.1",
            "localhost",
            "LOCALHOST",
            "::1",
            "[::1]",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_loopback_host(host), "expected loopback: {host}");
        }
        for host in ["0.0.0.0", "::", "[::]", "192.168.1.10", "10.0.0.5", "example.com", ""] {
            assert!(!is_loopback_host(host), "expected non-loopback: {host}");
        }
        let lan_gw = GatewayConfig {
            host: "0.0.0.0".to_string(),
            ..GatewayConfig::default()
        };
        assert!(lan_gw.is_lan_exposed());

        // detect_lan_ipv4_addresses never returns loopback or link-local addresses and is sorted/deduped.
        let addrs = detect_lan_ipv4_addresses();
        for addr in &addrs {
            let parsed: Ipv4Addr = addr.parse().expect("valid ipv4");
            assert!(!parsed.is_loopback(), "loopback leaked: {addr}");
            assert!(!parsed.is_link_local(), "link-local leaked: {addr}");
        }
        let mut deduped = addrs.clone();
        deduped.sort();
        deduped.dedup();
        assert_eq!(addrs.len(), deduped.len());
    }

    #[test]
    fn client_key_scoping_and_expiry_rules() {
        use chrono::Duration;

        let now = Utc::now();
        let base_key = || ClientKeyConfig {
            id: "ck_test".into(),
            name: "scoped".into(),
            key_hash: "0".repeat(64),
            prefix: "pica-ck-01234567".into(),
            enabled: true,
            daily_budget_usd: None,
            monthly_budget_usd: None,
            daily_token_limit: None,
            monthly_token_limit: None,
            rpm_limit: None,
            allowed_models: Vec::new(),
            allowed_providers: Vec::new(),
            expires_at: None,
            notes: None,
            created_at: now,
        };

        // Unconstrained key allows everything and never expires.
        let unrestricted = base_key();
        assert!(!unrestricted.is_expired(now));
        assert!(unrestricted.allows_model_request("openai/gpt-4o", Some("openai")));
        assert!(unrestricted.allows_model_request("group/daily", None));
        assert!(unrestricted.allows_catalog_model("anthropic/claude-sonnet-4", Some("anthropic")));

        // Expiry check.
        let mut expiring = base_key();
        expiring.expires_at = Some(now + Duration::minutes(5));
        assert!(!expiring.is_expired(now));
        assert!(expiring.is_expired(now + Duration::minutes(5)));
        assert!(expiring.is_expired(now + Duration::minutes(10)));

        // Provider-only restriction.
        let mut prov_only = base_key();
        prov_only.allowed_providers = vec!["OpenAI".into(), "TokenCake".into()];
        assert!(prov_only.allows_model_request("openai/gpt-4o", Some("openai")));
        assert!(prov_only.allows_model_request("openai/gpt-4o", None));
        assert!(prov_only.allows_model_request("TokenCake/deepseek/deepseek-v4.1-flash", None));
        assert!(prov_only.allows_model_request("deepseek/deepseek-v4.1-flash", Some("TokenCake")));
        assert!(!prov_only.allows_model_request("anthropic/claude-sonnet-4", Some("anthropic")));
        assert!(!prov_only.allows_model_request("anthropic/claude-sonnet-4", None));
        assert!(!prov_only.allows_model_request("group/daily", Some("anthropic")));
        assert!(prov_only.allows_model_request("group/daily", Some("openai")));
        // Pre-resolution group call (provider unknown yet) passes provider check until resolved.
        assert!(prov_only.allows_model_request("group/daily", None));

        // Exact, wildcard, group, and bare/qualified model rules.
        let mut model_scoped = base_key();
        model_scoped.allowed_models = vec![
            "group/daily".into(),
            "TokenCake/deepseek/deepseek-v4.1-flash".into(),
            "gpt-4o".into(),
            "anthropic/*".into(),
        ];
        assert!(model_scoped.allows_model_request("group/daily", None));
        assert!(model_scoped.allows_model_request("GROUP/DAILY", Some("openai")));
        assert!(!model_scoped.allows_model_request("group/other", None));
        assert!(!model_scoped.allows_model_request("daily", None));
        assert!(model_scoped.allows_model_request("TokenCake/deepseek/deepseek-v4.1-flash", Some("TokenCake")));
        assert!(model_scoped.allows_model_request("deepseek/deepseek-v4.1-flash", Some("TokenCake")));
        assert!(!model_scoped.allows_model_request("deepseek/deepseek-v4.1-flash", Some("other")));
        assert!(model_scoped.allows_model_request("openai/gpt-4o", Some("openai")));
        assert!(model_scoped.allows_model_request("openai/gpt-4o", None));
        assert!(model_scoped.allows_model_request("gpt-4o", None));
        assert!(model_scoped.allows_model_request("anthropic/claude-sonnet-4", Some("anthropic")));
        assert!(model_scoped.allows_model_request("claude-sonnet-4", Some("anthropic")));
        assert!(!model_scoped.allows_model_request("openai/gpt-4.1", Some("openai")));

        // Combined provider + model constraints require BOTH to pass.
        let mut combined = base_key();
        combined.allowed_providers = vec!["openai".into()];
        combined.allowed_models = vec!["gpt-4o".into(), "anthropic/*".into()];
        assert!(combined.allows_model_request("openai/gpt-4o", Some("openai")));
        assert!(!combined.allows_model_request("anthropic/claude-sonnet-4", Some("anthropic")));
        assert!(!combined.allows_model_request("openai/gpt-4.1", Some("openai")));
        assert!(combined.allows_catalog_model("openai/gpt-4o", Some("openai")));
        assert!(!combined.allows_catalog_model("anthropic/claude-sonnet-4", Some("anthropic")));

        // Wildcard "*" allows any non-empty model.
        let mut star = base_key();
        star.allowed_models = vec!["*".into()];
        assert!(star.allows_model_request("anything/model", None));
        assert!(!star.allows_model_request("", None));

        // Legacy ClientKeyConfig JSON deserializes cleanly with defaults for all new fields.
        let legacy_ck: ClientKeyConfig = serde_json::from_str(
            r#"{
                "id": "ck_1",
                "name": "legacy",
                "key_hash": "abc",
                "prefix": "pica-ck-12345678",
                "created_at": "2026-01-01T00:00:00Z"
            }"#,
        )
        .expect("legacy ck");
        assert!(legacy_ck.enabled);
        assert_eq!(legacy_ck.monthly_token_limit, None);
        assert_eq!(legacy_ck.rpm_limit, None);
        assert!(legacy_ck.allowed_models.is_empty());
        assert!(legacy_ck.allowed_providers.is_empty());
        assert_eq!(legacy_ck.expires_at, None);
        assert_eq!(legacy_ck.notes, None);
    }
}
