//! System health, overview, live routing telemetry, presets, catalog match, redaction config,
//! doctor diagnostics, and gateway settings (`/api/health`, `/api/overview`, `/api/doctor`,
//! `/api/gateway`, `/api/redact`, `/api/presets`, `/api/catalog/match`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::Json;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use pica_agents::{AgentRegistry, AgentStatus};
use pica_core::{
    builtin_presets_ref, detect_lan_ipv4_addresses, infer_model_defaults, is_loopback_host,
    run_core_doctor_checks_with_verifiers, scan_json_for_secrets, validate_proxy_url, AppConfig,
    AppPaths, CoreError, GatewayConfig, ModelInfo, PluginEntry, ProviderKind, ProviderPreset,
    QuotaSignal, RedactConfig, RedactMode, RedactionEventRecord, RedactionSummary, UsageFilter,
    UsageRecord, UsageScope, UsageSummary,
};
use pica_redact::{validate_custom_regex, RedactMatchMeta, RedactionEngine};
use pica_router::{MemberHealthSnapshot, RoutingDecisionRecord};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::sync_wired_agents_for_state;
use crate::error::GatewayError;
use crate::state::{gateway_base_url, RedactorSlot};
use crate::GatewayState;

const MAX_CATALOG_MATCH_IDS: usize = 500;

fn deserialize_retention_days<'de, D>(deserializer: D) -> Result<Option<Option<u32>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<u32> = Deserialize::deserialize(deserializer)?;
    match raw {
        None | Some(0) => Ok(Some(None)),
        Some(n) => Ok(Some(Some(n))),
    }
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub version: String,
    pub auth_required: bool,
    pub instance_id: String,
}

#[derive(Debug, Serialize)]
pub struct RestartResponse {
    pub restarting: bool,
    pub instance_id: String,
    pub host: String,
    pub port: u16,
    pub runtime_host: String,
    pub runtime_port: u16,
}

#[derive(Debug, Serialize)]
pub struct GatewayInfo {
    pub host: String,
    pub port: u16,
    pub runtime_host: String,
    pub runtime_port: u16,
    pub restart_required: bool,
    pub lan_enabled: bool,
    pub lan_addresses: Vec<String>,
    pub require_local_auth: bool,
    pub allow_lan_admin: bool,
    pub allowed_origins: Vec<String>,
    pub request_timeout_secs: u64,
    pub default_proxy: Option<String>,
    pub usage_retention_days: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct OverviewResponse {
    pub version: String,
    pub gateway: GatewayInfo,
    pub secret_backend: String,
    pub providers_count: usize,
    pub groups_count: usize,
    pub wired_agents_count: usize,
    pub installed_agents_count: usize,
    pub drifted_agents_count: usize,
    pub redact_enabled: bool,
    pub redact_mode: RedactMode,
    pub usage_24h: UsageSummary,
    pub redaction_7d: RedactionSummary,
    pub quotas: Vec<QuotaSignal>,
    pub health: Vec<MemberHealthSnapshot>,
    pub recent_decisions: Vec<RoutingDecisionRecord>,
}

#[derive(Debug, Serialize)]
pub struct ReloadResponse {
    pub reloaded: bool,
}

#[derive(Debug, Serialize)]
pub struct RoutingLiveResponse {
    pub recent_decisions: Vec<RoutingDecisionRecord>,
    pub quotas: Vec<QuotaSignal>,
    pub usage_recent: Vec<UsageRecord>,
}

#[derive(Debug, Deserialize)]
pub struct RedactQuery {
    pub days: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct RedactResponse {
    pub config: RedactConfig,
    pub summary: RedactionSummary,
    pub recent_events: Vec<RedactionEventRecord>,
}

#[derive(Debug, Deserialize)]
pub struct RedactTestRequest {
    pub text: String,
    #[serde(default)]
    pub config: Option<RedactConfig>,
}

#[derive(Debug, Serialize)]
pub struct RedactTestResponse {
    pub redacted: String,
    pub restored: String,
    pub blocked: bool,
    pub matches: Vec<RedactMatchMeta>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateGatewayRequest {
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub allowed_origins: Option<Vec<String>>,
    #[serde(default)]
    pub request_timeout_secs: Option<u64>,
    #[serde(default)]
    pub require_local_auth: Option<bool>,
    #[serde(default)]
    pub default_proxy: Option<String>,
    #[serde(default)]
    pub allow_lan_admin: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_retention_days")]
    pub usage_retention_days: Option<Option<u32>>,
}

#[derive(Debug, Serialize)]
pub struct DoctorCheck {
    pub status: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct DoctorResponse {
    pub pass_count: usize,
    pub warn_count: usize,
    pub fail_count: usize,
    pub checks: Vec<DoctorCheck>,
}

#[derive(Debug, Deserialize)]
pub struct MatchCatalogRequest {
    #[serde(default)]
    pub ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct MatchCatalogResponse {
    pub models: BTreeMap<String, ModelInfo>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ConfigExportResponse {
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    pub config: AppConfig,
}

#[derive(Debug, Serialize)]
pub struct ConfigImportResponse {
    pub imported: bool,
    pub providers_count: usize,
    pub groups_count: usize,
    pub plugins_count: usize,
}

// ---------- Handlers ----------

/// `GET /api/health` (unauthenticated)
pub async fn health(State(state): State<Arc<GatewayState>>) -> Json<HealthResponse> {
    let runtime_host = state.runtime_host();
    let auth_required =
        state.config_snapshot().gateway.require_local_auth || !is_loopback_host(&runtime_host);
    Json(HealthResponse {
        ok: true,
        version: state.version.clone(),
        auth_required,
        instance_id: state.instance_id.clone(),
    })
}

/// `POST /api/restart` (LocalAdmin-only via `guard_middleware`)
///
/// Schedules graceful shutdown of the running listener after returning `200 OK` so the CLI
/// entrypoint can re-exec cleanly with updated config / binary while preserving the PID.
pub async fn restart_server(
    State(state): State<Arc<GatewayState>>,
) -> Json<RestartResponse> {
    let (runtime_host, runtime_port) = state.runtime_listener();
    let (target_host, target_port) = state.next_restart_listener();
    if state.request_restart() {
        let bg_state = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            bg_state.trigger_restart_now();
        });
    }
    Json(RestartResponse {
        restarting: true,
        instance_id: state.instance_id.clone(),
        host: target_host,
        port: target_port,
        runtime_host,
        runtime_port,
    })
}

/// `POST /api/reload`
pub async fn reload_config(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<ReloadResponse>, GatewayError> {
    let reloaded = state.reload_from_disk_async().await?;
    Ok(Json(ReloadResponse { reloaded }))
}

/// `GET /api/overview`
pub async fn overview(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<OverviewResponse>, GatewayError> {
    let cfg = state.config_snapshot();
    let now = Utc::now();
    let db = Arc::clone(&state.db);
    let paths = state.paths.clone();
    let home_dir = state.home_dir.clone();
    let (runtime_host, runtime_port) = state.runtime_listener();
    let gateway_base = gateway_base_url(&runtime_host, runtime_port);

    let (usage_24h, redaction_7d, statuses, lan_addresses) = tokio::task::spawn_blocking(move || {
        let combined = db.usage_combined(
            now - ChronoDuration::hours(24),
            1,
            0,
            UsageScope::All,
            &UsageFilter::default(),
        )?;
        let redactions = db.redaction_summary(now - ChronoDuration::days(7), 7)?;
        let reg = AgentRegistry::new(&paths).unwrap_or_else(|_| AgentRegistry::builtin_only());
        let statuses = reg
            .list_status(&home_dir, &paths, &gateway_base)
            .unwrap_or_default();
        let lan_addresses = detect_lan_ipv4_addresses();
        Ok::<_, CoreError>((combined.summary, redactions, statuses, lan_addresses))
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("overview query task failed: {e}")))??;

    let quotas = state.router.snapshot_quotas();
    let health = state.router.snapshot_health();
    let recent_decisions = state.router.recent_decisions(20);
    let wired_agents_count = statuses.iter().filter(|a| a.wired).count();
    let installed_agents_count = statuses.iter().filter(|a| a.installed).count();
    let drifted_agents_count = statuses.iter().filter(|a| a.port_drifted).count();

    Ok(Json(OverviewResponse {
        version: state.version.clone(),
        gateway: build_gateway_info(&cfg.gateway, runtime_host, runtime_port, lan_addresses),
        secret_backend: state.secrets.backend_name().to_string(),
        providers_count: cfg.providers.len(),
        groups_count: cfg.groups.len(),
        wired_agents_count,
        installed_agents_count,
        drifted_agents_count,
        redact_enabled: cfg.redaction.enabled,
        redact_mode: cfg.redaction.mode,
        usage_24h,
        redaction_7d,
        quotas,
        health,
        recent_decisions,
    }))
}

/// `GET /api/routing/live` (lightweight live telemetry; does not read agent disk files)
pub async fn routing_live(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<RoutingLiveResponse>, GatewayError> {
    let recent_decisions = state.router.recent_decisions(50);
    let quotas = state.router.snapshot_quotas();
    let db = Arc::clone(&state.db);
    let usage_recent = tokio::task::spawn_blocking(move || db.recent_requests(50))
        .await
        .map_err(|e| GatewayError::ServiceUnavailable(format!("usage query task failed: {e}")))??;
    Ok(Json(RoutingLiveResponse {
        recent_decisions,
        quotas,
        usage_recent,
    }))
}

/// `GET /api/presets`
pub async fn presets() -> Json<Vec<ProviderPreset>> {
    Json(builtin_presets_ref().to_vec())
}

/// `POST /api/catalog/match`
pub async fn match_catalog_models(
    Json(req): Json<MatchCatalogRequest>,
) -> Json<MatchCatalogResponse> {
    let mut models = BTreeMap::new();
    for raw_id in req.ids.into_iter().take(MAX_CATALOG_MATCH_IDS) {
        let trimmed = raw_id.trim();
        if trimmed.is_empty() || models.contains_key(trimmed) {
            continue;
        }
        if let Some(info) = infer_model_defaults(trimmed) {
            models.insert(trimmed.to_string(), info);
        }
    }
    Json(MatchCatalogResponse { models })
}

/// `GET /api/redact?days=7`
pub async fn get_redact(
    State(state): State<Arc<GatewayState>>,
    Query(query): Query<RedactQuery>,
) -> Result<Json<RedactResponse>, GatewayError> {
    let config = state.config_snapshot().redaction.clone();
    let days = query.days.unwrap_or(7).clamp(1, 90);
    let since = Utc::now() - ChronoDuration::days(i64::from(days));
    let db = Arc::clone(&state.db);
    let (summary, recent_events) = tokio::task::spawn_blocking(move || {
        let summary = db.redaction_summary(since, days)?;
        let recent_events = db.recent_redactions(100)?;
        Ok::<_, CoreError>((summary, recent_events))
    })
    .await
    .map_err(|e| {
        GatewayError::ServiceUnavailable(format!("redaction stats query task failed: {e}"))
    })??;
    Ok(Json(RedactResponse {
        config,
        summary,
        recent_events,
    }))
}

/// `PUT /api/redact`
pub async fn update_redact(
    State(state): State<Arc<GatewayState>>,
    Json(new_cfg): Json<RedactConfig>,
) -> Result<Json<RedactConfig>, GatewayError> {
    // Compile `RedactionEngine` ONCE off the Tokio worker and pass the prebuilt slot directly
    // into `mutate_config_with_redactor_async` so regexes are never compiled twice.
    let compile_cfg = new_cfg.clone();
    let engine = tokio::task::spawn_blocking(move || RedactionEngine::new(compile_cfg))
        .await
        .map_err(|e| {
            GatewayError::ServiceUnavailable(format!("redaction compile task failed: {e}"))
        })?
        .map_err(|e| GatewayError::BadRequest(format!("invalid redaction config: {e}")))?;

    let prebuilt_slot = RedactorSlot::Ready {
        engine: Arc::new(engine),
        config: new_cfg.clone(),
    };

    let stored = new_cfg.clone();
    state
        .mutate_config_with_redactor_async(
            move |cfg| {
                cfg.redaction = stored;
                Ok(())
            },
            Some(prebuilt_slot),
        )
        .await?;

    Ok(Json(new_cfg))
}

/// `POST /api/redact/test`
pub async fn test_redact(
    State(state): State<Arc<GatewayState>>,
    Json(req): Json<RedactTestRequest>,
) -> Result<Json<RedactTestResponse>, GatewayError> {
    let is_draft = req.config.is_some();
    let cfg = req
        .config
        .unwrap_or_else(|| state.redactor_read().config().clone());
    let input_text = req.text;

    let outcome = tokio::task::spawn_blocking(move || -> Result<RedactTestResponse, GatewayError> {
        let engine = RedactionEngine::new(cfg).map_err(|err| match err {
            pica_redact::RedactError::EngineFailure(msg) if is_draft => {
                GatewayError::BadRequest(format!("草稿规则无效: {msg}"))
            }
            pica_redact::RedactError::EngineFailure(msg) => {
                GatewayError::ServiceUnavailable(format!("redaction engine failure: {msg}"))
            }
            pica_redact::RedactError::Blocked { .. } => {
                GatewayError::ServiceUnavailable("redaction engine failed to initialize".to_string())
            }
        })?;

        let session_id = format!("__redact_test_{}", uuid::Uuid::new_v4().simple());
        match engine.redact_text(&session_id, &input_text) {
            Ok(outcome) => {
                let restored = engine.restore_text(&session_id, &outcome.text);
                Ok(RedactTestResponse {
                    redacted: outcome.text,
                    restored,
                    blocked: outcome.blocked,
                    matches: outcome.matches,
                })
            }
            Err(pica_redact::RedactError::Blocked { kind, count }) => {
                let matches = vec![
                    RedactMatchMeta {
                        kind,
                        action: "block".to_string(),
                        value_len: 0,
                        prefix_hint: "***".to_string(),
                    };
                    count.clamp(1, 64)
                ];
                Ok(RedactTestResponse {
                    redacted: input_text.clone(),
                    restored: input_text,
                    blocked: true,
                    matches,
                })
            }
            Err(pica_redact::RedactError::EngineFailure(msg)) => Err(
                GatewayError::ServiceUnavailable(format!("redaction engine failure: {msg}")),
            ),
        }
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("redact test task failed: {e}")))??;

    Ok(Json(outcome))
}

/// `GET /api/doctor`
pub async fn doctor(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<DoctorResponse>, GatewayError> {
    let cfg = state.config_snapshot();
    let local_key = state.local_key_copy();
    let paths = state.paths.clone();
    let home_dir = state.home_dir.clone();
    let secrets = Arc::clone(&state.secrets);
    let gateway_base = state.gateway_base_url();
    let version = state.version.clone();

    let checks = tokio::task::spawn_blocking(move || {
        let plugin_verifier = |entry: &PluginEntry| -> std::result::Result<(), String> {
            pica_plugin::verify_plugin_binary(entry).map_err(|e| e.to_string())
        };
        let core_checks = run_core_doctor_checks_with_verifiers(
            &paths,
            &cfg,
            Some(secrets.as_ref()),
            Some(local_key.as_str()),
            Some(&validate_custom_regex),
            Some(&plugin_verifier),
        );
        let mut checks: Vec<DoctorCheck> = core_checks
            .into_iter()
            .map(|item| DoctorCheck {
                status: item.status.as_str().to_string(),
                title: item.title,
                detail: item.detail,
            })
            .collect();

        checks.push(doctor_check(
            "pass",
            "Gateway live and healthy",
            format!("gateway responding at {gateway_base} (version {version})"),
        ));
        checks.push(check_coding_agents(&paths, &home_dir, &gateway_base));
        checks
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("doctor task failed: {e}")))?;

    let pass_count = checks.iter().filter(|c| c.status == "pass").count();
    let warn_count = checks.iter().filter(|c| c.status == "warn").count();
    let fail_count = checks.iter().filter(|c| c.status == "fail").count();

    Ok(Json(DoctorResponse {
        pass_count,
        warn_count,
        fail_count,
        checks,
    }))
}

/// `PUT /api/gateway`
pub async fn update_gateway(
    State(state): State<Arc<GatewayState>>,
    Json(req): Json<UpdateGatewayRequest>,
) -> Result<Json<GatewayInfo>, GatewayError> {
    if let Some(host) = &req.host {
        if host.trim().is_empty() {
            return Err(GatewayError::BadRequest(
                "gateway host must not be empty".to_string(),
            ));
        }
    }
    if let Some(port) = req.port {
        if port == 0 {
            return Err(GatewayError::BadRequest(
                "gateway port must be between 1 and 65535".to_string(),
            ));
        }
    }
    if let Some(timeout) = req.request_timeout_secs {
        if timeout == 0 {
            return Err(GatewayError::BadRequest(
                "request_timeout_secs must be at least 1".to_string(),
            ));
        }
    }
    let next_default_proxy: Option<Option<String>> = match &req.default_proxy {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Some(None)
            } else {
                validate_proxy_url(trimmed).map_err(|e| {
                    GatewayError::BadRequest(format!("invalid gateway default_proxy: {e}"))
                })?;
                Some(Some(trimmed.to_string()))
            }
        }
    };

    let current_host = state.config_snapshot().gateway.host.clone();
    let target_host = req
        .host
        .as_deref()
        .map(str::trim)
        .unwrap_or(current_host.as_str());
    if req.require_local_auth == Some(false) && !is_loopback_host(target_host) {
        return Err(GatewayError::BadRequest(
            "require_local_auth cannot be disabled when binding to a non-loopback host".to_string(),
        ));
    }

    let updated = state
        .mutate_config_async(move |cfg| {
            if let Some(host) = &req.host {
                cfg.gateway.host = host.trim().to_string();
            }
            if let Some(port) = req.port {
                cfg.gateway.port = port;
            }
            if let Some(origins) = &req.allowed_origins {
                cfg.gateway.allowed_origins = origins
                    .iter()
                    .map(|o| o.trim().to_string())
                    .filter(|o| !o.is_empty())
                    .collect();
            }
            if let Some(timeout) = req.request_timeout_secs {
                cfg.gateway.request_timeout_secs = timeout;
            }
            if let Some(require_local_auth) = req.require_local_auth {
                if !require_local_auth && !is_loopback_host(&cfg.gateway.host) {
                    return Err(CoreError::InvalidArgument(
                        "require_local_auth cannot be disabled when binding to a non-loopback host"
                            .to_string(),
                    ));
                }
                cfg.gateway.require_local_auth = require_local_auth;
            } else if !is_loopback_host(&cfg.gateway.host) {
                cfg.gateway.require_local_auth = true;
            }
            if let Some(allow_lan_admin) = req.allow_lan_admin {
                cfg.gateway.allow_lan_admin = allow_lan_admin;
            }
            if let Some(retention) = req.usage_retention_days {
                cfg.gateway.usage_retention_days = retention;
            }
            if let Some(dp) = next_default_proxy {
                cfg.gateway.default_proxy = dp;
            }
            Ok(cfg.gateway.clone())
        })
        .await?;

    sync_wired_agents_for_state(&state).await;
    let (runtime_host, runtime_port) = state.runtime_listener();
    let lan_addresses = tokio::task::spawn_blocking(detect_lan_ipv4_addresses)
        .await
        .unwrap_or_default();
    Ok(Json(build_gateway_info(
        &updated,
        runtime_host,
        runtime_port,
        lan_addresses,
    )))
}

/// `GET /api/config/export` (LocalAdmin-only via `guard_middleware`)
pub async fn export_config(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<ConfigExportResponse>, GatewayError> {
    let config = (*state.config_snapshot()).clone();
    let local_key = state.local_key_copy();
    let val = serde_json::to_value(&config).map_err(|e| {
        GatewayError::ServiceUnavailable(format!("failed to serialize config for export: {e}"))
    })?;
    let mut findings = Vec::new();
    scan_json_for_secrets(&val, "$", Some(local_key.as_str()), &mut findings);
    if !findings.is_empty() {
        return Err(GatewayError::ServiceUnavailable(format!(
            "config export aborted: potential raw secret(s) detected: {}",
            findings.join("; ")
        )));
    }
    Ok(Json(ConfigExportResponse {
        version: 1,
        exported_at: Utc::now(),
        config,
    }))
}

/// `POST /api/config/import` (LocalAdmin-only via `guard_middleware`)
pub async fn import_config(
    State(state): State<Arc<GatewayState>>,
    Json(raw): Json<Value>,
) -> Result<Json<ConfigImportResponse>, GatewayError> {
    let Some(obj) = raw.as_object() else {
        return Err(GatewayError::BadRequest(
            "config import payload must be a JSON object".to_string(),
        ));
    };
    let cfg_val = if let Some(inner) = obj.get("config") {
        if let Some(version_val) = obj.get("version") {
            if version_val.as_u64() != Some(1) {
                return Err(GatewayError::BadRequest(format!(
                    "unsupported config export version: {version_val}"
                )));
            }
        }
        inner.clone()
    } else {
        raw
    };

    let local_key = state.local_key_copy();
    let mut findings = Vec::new();
    scan_json_for_secrets(&cfg_val, "$", Some(local_key.as_str()), &mut findings);
    if !findings.is_empty() {
        return Err(GatewayError::BadRequest(format!(
            "config import rejected: potential raw secret(s) detected: {}",
            findings.join("; ")
        )));
    }

    let mut imported: AppConfig = serde_json::from_value(cfg_val)
        .map_err(|e| GatewayError::BadRequest(format!("invalid config JSON: {e}")))?;

    validate_imported_config(&mut imported)?;

    let compile_cfg = imported.redaction.clone();
    let engine = tokio::task::spawn_blocking(move || RedactionEngine::new(compile_cfg))
        .await
        .map_err(|e| {
            GatewayError::ServiceUnavailable(format!("redaction compile task failed: {e}"))
        })?
        .map_err(|e| GatewayError::BadRequest(format!("invalid redaction config: {e}")))?;

    let prebuilt_slot = RedactorSlot::Ready {
        engine: Arc::new(engine),
        config: imported.redaction.clone(),
    };

    let providers_count = imported.providers.len();
    let groups_count = imported.groups.len();
    let plugins_count = imported.plugins.len();

    state
        .mutate_config_with_redactor_async(
            move |cfg| {
                *cfg = imported;
                Ok(())
            },
            Some(prebuilt_slot),
        )
        .await?;

    sync_wired_agents_for_state(&state).await;

    Ok(Json(ConfigImportResponse {
        imported: true,
        providers_count,
        groups_count,
        plugins_count,
    }))
}

fn looks_like_raw_secret_ref(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("sk-") || t.starts_with("pica-local-") || t.starts_with("pica-ck-")
}

fn validate_imported_config(config: &mut AppConfig) -> Result<(), GatewayError> {
    use std::collections::HashSet;

    config.gateway.host = config.gateway.host.trim().to_string();
    if config.gateway.host.is_empty() {
        return Err(GatewayError::BadRequest(
            "gateway.host must not be empty".to_string(),
        ));
    }
    if config.gateway.port == 0 {
        return Err(GatewayError::BadRequest(
            "gateway.port must be between 1 and 65535".to_string(),
        ));
    }
    if config.gateway.request_timeout_secs == 0 {
        return Err(GatewayError::BadRequest(
            "gateway.request_timeout_secs must be at least 1".to_string(),
        ));
    }
    if !is_loopback_host(&config.gateway.host) && !config.gateway.require_local_auth {
        return Err(GatewayError::BadRequest(
            "gateway.require_local_auth cannot be disabled when binding to a non-loopback host"
                .to_string(),
        ));
    }
    if let Some(dp) = config
        .gateway
        .default_proxy
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_proxy_url(dp)
            .map_err(|e| GatewayError::BadRequest(format!("invalid gateway.default_proxy: {e}")))?;
    }

    let mut provider_ids = HashSet::new();
    for p in &mut config.providers {
        p.id = p.id.trim().to_string();
        if p.id.is_empty() {
            return Err(GatewayError::BadRequest(
                "providers[].id must not be empty".to_string(),
            ));
        }
        if !provider_ids.insert(p.id.clone()) {
            return Err(GatewayError::BadRequest(format!(
                "duplicate provider id '{}'",
                p.id
            )));
        }
        if p.name.trim().is_empty() {
            p.name = p.id.clone();
        }
        if !matches!(p.kind, ProviderKind::Plugin { .. }) && p.base_url.trim().is_empty() {
            return Err(GatewayError::BadRequest(format!(
                "provider '{}' base_url must not be empty",
                p.id
            )));
        }
        if p.timeout_secs == Some(0) {
            return Err(GatewayError::BadRequest(format!(
                "provider '{}' timeout_secs must be at least 1",
                p.id
            )));
        }
        if let Some(legacy_proxy) = p
            .proxy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_proxy_url(legacy_proxy).map_err(|e| {
                GatewayError::BadRequest(format!("invalid proxy for provider '{}': {e}", p.id))
            })?;
        }
        p.proxy_mode.validate().map_err(|e| {
            GatewayError::BadRequest(format!("invalid proxy_mode for provider '{}': {e}", p.id))
        })?;
        for k in &p.keys {
            if looks_like_raw_secret_ref(&k.key_ref) {
                return Err(GatewayError::BadRequest(format!(
                    "provider '{}' keys[].key_ref must contain logical secret names, never raw API keys",
                    p.id
                )));
            }
            k.proxy_mode.validate().map_err(|e| {
                GatewayError::BadRequest(format!(
                    "invalid proxy_mode for key '{}' on provider '{}': {e}",
                    k.key_ref, p.id
                ))
            })?;
        }
        if p.key_refs.iter().any(|r| looks_like_raw_secret_ref(r)) {
            return Err(GatewayError::BadRequest(format!(
                "provider '{}' key_refs must contain logical secret names, never raw API keys",
                p.id
            )));
        }
        p.sync_key_refs();
    }

    let mut group_ids = HashSet::new();
    for g in &mut config.groups {
        g.id = g.id.trim().to_string();
        if g.id.is_empty() {
            return Err(GatewayError::BadRequest(
                "groups[].id must not be empty".to_string(),
            ));
        }
        if !group_ids.insert(g.id.clone()) {
            return Err(GatewayError::BadRequest(format!(
                "duplicate group id '{}'",
                g.id
            )));
        }
    }
    config
        .validate_group_cycles()
        .map_err(|e| GatewayError::BadRequest(format!("invalid routing groups: {e}")))?;

    for rule in &config.redaction.custom_regexes {
        if !rule.enabled {
            continue;
        }
        let has_pattern = !rule.pattern.trim().is_empty();
        let has_prefix = rule
            .prefix
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !has_pattern && !has_prefix {
            return Err(GatewayError::BadRequest(format!(
                "redaction rule '{}' has neither pattern nor prefix",
                rule.name
            )));
        }
        if has_pattern {
            validate_custom_regex(&rule.pattern).map_err(|e| {
                GatewayError::BadRequest(format!(
                    "invalid custom regex in redaction rule '{}': {e}",
                    rule.name
                ))
            })?;
        }
    }

    let mut plugin_ids = HashSet::new();
    for plugin in &mut config.plugins {
        plugin.id = plugin.id.trim().to_string();
        plugin.sha256 = plugin.sha256.trim().to_ascii_lowercase();
        if plugin.id.is_empty() {
            return Err(GatewayError::BadRequest(
                "plugins[].id must not be empty".to_string(),
            ));
        }
        if !plugin_ids.insert(plugin.id.clone()) {
            return Err(GatewayError::BadRequest(format!(
                "duplicate plugin id '{}'",
                plugin.id
            )));
        }
        if plugin.sha256.len() != 64 || !plugin.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(GatewayError::BadRequest(format!(
                "plugin '{}' sha256 must be a 64-character hex digest",
                plugin.id
            )));
        }
    }

    let mut client_key_ids = HashSet::new();
    for ck in &config.client_keys {
        let id = ck.id.trim();
        if id.is_empty() {
            return Err(GatewayError::BadRequest(
                "client_keys[].id must not be empty".to_string(),
            ));
        }
        if !client_key_ids.insert(id.to_string()) {
            return Err(GatewayError::BadRequest(format!(
                "duplicate client_key id '{id}'"
            )));
        }
        if ck.key_hash.trim().is_empty() {
            return Err(GatewayError::BadRequest(format!(
                "client_key '{id}' key_hash must not be empty"
            )));
        }
    }

    Ok(())
}

// ---------- Helpers ----------

fn build_gateway_info(
    gw: &GatewayConfig,
    runtime_host: String,
    runtime_port: u16,
    lan_addresses: Vec<String>,
) -> GatewayInfo {
    let restart_required = gw.host != runtime_host || gw.port != runtime_port;
    let lan_enabled = !is_loopback_host(&runtime_host);
    let effective_require_local_auth =
        gw.require_local_auth || !is_loopback_host(&gw.host) || lan_enabled;
    GatewayInfo {
        host: gw.host.clone(),
        port: gw.port,
        runtime_host,
        runtime_port,
        restart_required,
        lan_enabled,
        lan_addresses,
        require_local_auth: effective_require_local_auth,
        allow_lan_admin: gw.allow_lan_admin,
        allowed_origins: gw.allowed_origins.clone(),
        request_timeout_secs: gw.request_timeout_secs,
        default_proxy: gw.default_proxy.clone(),
        usage_retention_days: gw.usage_retention_days,
    }
}

fn doctor_check(status: &str, title: impl Into<String>, detail: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        status: status.to_string(),
        title: title.into(),
        detail: detail.into(),
    }
}

fn check_coding_agents(paths: &AppPaths, home_dir: &Path, gateway_base: &str) -> DoctorCheck {
    let reg = match AgentRegistry::new(paths) {
        Ok(reg) => reg,
        Err(err) => {
            return doctor_check(
                "fail",
                "Coding agent wiring",
                format!("failed to load agent registry: {err}"),
            );
        }
    };
    let statuses = match reg.list_status(home_dir, paths, gateway_base) {
        Ok(list) => list,
        Err(err) => {
            return doctor_check(
                "fail",
                "Coding agent wiring",
                format!("failed to inspect coding agents: {err}"),
            );
        }
    };

    let drifted: Vec<&AgentStatus> = statuses.iter().filter(|a| a.port_drifted).collect();
    if !drifted.is_empty() {
        let details: Vec<String> = drifted
            .iter()
            .take(4)
            .map(|a| {
                let wired_url = a
                    .wired_gateway_url
                    .as_deref()
                    .unwrap_or("unknown gateway URL");
                format!(
                    "{} installed, wired to {wired_url} (port drifted from {gateway_base})",
                    a.name
                )
            })
            .collect();
        return doctor_check(
            "warn",
            "Coding agent wiring",
            format!(
                "{} agent(s) wired to outdated gateway URL: {}",
                drifted.len(),
                details.join("; ")
            ),
        );
    }

    let wired_count = statuses.iter().filter(|a| a.wired).count();
    if wired_count > 0 {
        return doctor_check(
            "pass",
            "Coding agent wiring",
            format!("{wired_count} coding agent(s) wired to active gateway {gateway_base}"),
        );
    }

    let installed_count = statuses.iter().filter(|a| a.installed).count();
    if installed_count > 0 {
        doctor_check(
            "warn",
            "Coding agent wiring",
            format!(
                "{installed_count} coding agent(s) installed but none wired to pica ({gateway_base})"
            ),
        )
    } else {
        doctor_check(
            "warn",
            "Coding agent wiring",
            "No supported coding agents detected in home directory",
        )
    }
}
