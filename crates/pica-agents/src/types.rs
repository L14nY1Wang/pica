use std::fmt;
use std::path::{Path, PathBuf};

use pica_types::{AppPaths, WireProtocol};
use serde::{Deserialize, Serialize};

use crate::error::{AgentError, Result};

/// Origin of an agent adapter registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSource {
    Builtin,
    DeclarativeYaml,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Discovery and wiring status snapshot for a single coding agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub wired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub supports_multi_model: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub current_models: Vec<String>,
    pub config_paths: Vec<PathBuf>,
    pub protocol: WireProtocol,
    pub source: AgentSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wired_gateway_url: Option<String>,
    #[serde(default)]
    pub port_drifted: bool,
}

/// Model metadata exposed through the local `pica` gateway catalog.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub provider_id: String,
    pub model_id: String,
    pub display_name: String,
    pub context_window: u64,
    pub max_output_tokens: u64,
    #[serde(default)]
    pub input_price_per_1m: f64,
    #[serde(default)]
    pub output_price_per_1m: f64,
    #[serde(default)]
    pub cache_read_price_per_1m: f64,
    #[serde(default)]
    pub cache_write_price_per_1m: f64,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default)]
    pub supports_reasoning: bool,
    #[serde(default)]
    pub supports_tools: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<String>,
}

/// Local gateway connection parameters passed when wiring an agent.
///
/// Custom `Debug` redacts `api_key` so raw credentials are never accidentally logged.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayEndpoint {
    pub base_url: String,
    pub api_key: String,
    #[serde(default)]
    pub catalog_models: Vec<CatalogEntry>,
}

impl GatewayEndpoint {
    /// Returns `base_url` with any trailing slashes stripped.
    pub fn normalized_base_url(&self) -> String {
        normalize_base_url(&self.base_url)
    }

    /// Returns `<base_url>/v1` (without double `/v1`).
    pub fn openai_v1_url(&self) -> String {
        let base = self.normalized_base_url();
        if base.ends_with("/v1") {
            base
        } else {
            format!("{base}/v1")
        }
    }
}

impl fmt::Debug for GatewayEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatewayEndpoint")
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .field("catalog_models", &self.catalog_models)
            .finish()
    }
}

/// Launch command, environment, and arguments for running Antigravity CLI (`agy`)
/// against the local `pica` gateway without mutating the user's `settings.json`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyLaunchSpec {
    pub program: String,
    pub env: Vec<(String, String)>,
    pub args: Vec<String>,
    pub settings_path: PathBuf,
    pub model: String,
}

impl fmt::Debug for AgyLaunchSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_env: Vec<(&str, &str)> = self
            .env
            .iter()
            .map(|(k, v)| {
                let upper = k.to_ascii_uppercase();
                if upper.contains("KEY") || upper.contains("TOKEN") || upper.contains("SECRET") {
                    (k.as_str(), "[REDACTED]")
                } else {
                    (k.as_str(), v.as_str())
                }
            })
            .collect();
        f.debug_struct("AgyLaunchSpec")
            .field("program", &self.program)
            .field("env", &redacted_env)
            .field("args", &self.args)
            .field("settings_path", &self.settings_path)
            .field("model", &self.model)
            .finish()
    }
}

/// Adapter contract for inspecting, wiring, and losslessly disconnecting a coding agent.
pub trait AgentAdapter: Send + Sync {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn protocol(&self) -> WireProtocol;

    fn source(&self) -> AgentSource {
        AgentSource::Builtin
    }

    fn detect(&self, home: &Path) -> bool;

    fn status(&self, home: &Path, paths: &AppPaths, gateway_base: &str) -> Result<AgentStatus>;

    fn wire(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
        model_ref: &str,
    ) -> Result<AgentStatus>;

    /// Wires an agent with an explicit list of selected model references.
    ///
    /// Adapters that only support a single model default to wiring the first entry.
    fn wire_models(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
        models: &[String],
    ) -> Result<AgentStatus> {
        let first = models.first().map(String::as_str).unwrap_or("");
        self.wire(home, paths, endpoint, first)
    }

    fn disconnect(&self, home: &Path, paths: &AppPaths) -> Result<()>;

    /// Refreshes cached models and endpoint credentials for an already-wired agent.
    ///
    /// Returns `Ok(true)` when the agent was wired and its configuration was updated.
    fn sync_catalog(
        &self,
        _home: &Path,
        _paths: &AppPaths,
        _endpoint: &GatewayEndpoint,
    ) -> Result<bool> {
        Ok(false)
    }
}

/// Resolves the current user's home directory for production CLI/gateway callers.
///
/// Tests should pass an isolated `TempDir` path directly instead of calling this function.
pub fn default_home_dir() -> Result<PathBuf> {
    dirs::home_dir().ok_or_else(|| {
        AgentError::InvalidPath("unable to resolve current user home directory".to_string())
    })
}

/// Normalizes a gateway base URL by trimming whitespace and trailing slashes.
pub fn normalize_base_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// Returns `true` when `configured_url` points to `gateway_base` (either exact match or
/// sub-path such as `<gateway_base>/v1`).
pub fn url_matches_gateway(configured_url: &str, gateway_base: &str) -> bool {
    let gw = normalize_base_url(gateway_base);
    if gw.is_empty() {
        return false;
    }
    let cfg = normalize_base_url(configured_url);
    cfg == gw
        || cfg
            .strip_prefix(&gw)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Returns `true` when `raw` is an `http://` URL targeting a local loopback host
/// (`127.0.0.1`, `localhost`, `::1`, or `0.0.0.0`), which indicates a configured local
/// gateway that may have drifted to an outdated port.
pub fn is_local_gateway_url(raw: &str) -> bool {
    let trimmed = normalize_base_url(raw);
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "0.0.0.0"
    )
}

/// Computes `(wired_gateway_url, port_drifted)` from a configured gateway URL.
///
/// Returns `(Some(url), drifted)` only when `wired_url` is a local loopback gateway URL,
/// where `drifted` is `true` if that URL no longer matches `current_gateway_base`.
pub(crate) fn local_gateway_drift(
    wired_url: Option<&str>,
    current_gateway_base: &str,
) -> (Option<String>, bool) {
    match wired_url {
        Some(url) if is_local_gateway_url(url) => (
            Some(url.to_string()),
            !url_matches_gateway(url, current_gateway_base),
        ),
        _ => (None, false),
    }
}

/// Strips a leading `pica/` prefix if present.
pub fn strip_pica_prefix(model_ref: &str) -> &str {
    model_ref
        .trim()
        .strip_prefix("pica/")
        .unwrap_or_else(|| model_ref.trim())
}

/// Splits an optional trailing thinking/effort level suffix (`:low`, `:medium`, `:high`, ...)
/// from a model reference, returning `(bare_model, optional_level)`.
pub(crate) fn split_model_level_suffix<'a>(
    model_ref: &'a str,
    allowed: &[&str],
) -> (&'a str, Option<String>) {
    if let Some((base, suffix)) = model_ref.rsplit_once(':') {
        if !base.is_empty() {
            let lower = suffix.to_ascii_lowercase();
            if allowed.contains(&lower.as_str()) {
                return (base, Some(lower));
            }
        }
    }
    (model_ref, None)
}

/// Splits an optional oh-my-pi thinking level suffix (`:off`, `:auto`, `:minimal`, `:low`,
/// `:medium`, `:high`, `:xhigh`, `:max`) from a model reference.
pub(crate) fn split_thinking_level_suffix(model_ref: &str) -> (&str, Option<String>) {
    const THINKING_LEVELS: &[&str] = &[
        "off", "auto", "minimal", "low", "medium", "high", "xhigh", "max",
    ];
    split_model_level_suffix(model_ref, THINKING_LEVELS)
}

/// Splits an optional Claude Code / Codex effort level suffix (`:low`, `:medium`, `:high`,
/// `:xhigh`, `:max`) from a model reference.
pub(crate) fn split_effort_level_suffix(model_ref: &str) -> (&str, Option<String>) {
    const EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
    split_model_level_suffix(model_ref, EFFORT_LEVELS)
}

/// Validates an agent identifier for safe use in backup filenames and registry lookups.
pub fn validate_agent_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(AgentError::InvalidId(id.to_string()));
    }
    Ok(())
}

/// Validates that a model reference is non-empty and contains no control characters.
pub fn validate_model_ref(model_ref: &str) -> Result<&str> {
    let trimmed = model_ref.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err(AgentError::InvalidValue(
            "model reference must be non-empty and contain no control characters".to_string(),
        ));
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_entry_deserializes_legacy_json_with_defaults() {
        let legacy = r#"{
            "provider_id": "anthropic",
            "model_id": "claude-sonnet-4",
            "display_name": "Claude Sonnet 4",
            "context_window": 200000,
            "max_output_tokens": 16384
        }"#;
        let entry: CatalogEntry = serde_json::from_str(legacy).expect("deserialize");
        assert_eq!(entry.input_price_per_1m, 0.0);
        assert_eq!(entry.output_price_per_1m, 0.0);
        assert!(!entry.supports_vision);
        assert!(!entry.supports_reasoning);
        assert!(!entry.supports_tools);
        assert!(entry.reasoning_levels.is_empty());
    }

    #[test]
    fn level_suffix_splitting_handles_known_and_unknown_suffixes() {
        assert_eq!(
            split_thinking_level_suffix("claude-sonnet-4:high"),
            ("claude-sonnet-4", Some("high".to_string()))
        );
        assert_eq!(
            split_thinking_level_suffix("claude-sonnet-4:AUTO"),
            ("claude-sonnet-4", Some("auto".to_string()))
        );
        assert_eq!(
            split_effort_level_suffix("gpt-5:xhigh"),
            ("gpt-5", Some("xhigh".to_string()))
        );
        assert_eq!(split_effort_level_suffix("gpt-5:off"), ("gpt-5:off", None));
    }
}
