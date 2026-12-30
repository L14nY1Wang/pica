//! Out-of-process JSON-RPC plugin management, probe, login, model listing, and quota refresh (`/api/plugins`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::Json;
use pica_core::{CoreError, PluginEntry, QuotaSignal};
use pica_plugin::{PluginAuthStatus, PluginManifest, PluginModel};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::clean_string_list;
use crate::error::GatewayError;
use crate::GatewayState;

#[derive(Debug, Serialize)]
pub struct PluginProbeResponse {
    pub manifest: PluginManifest,
    pub auth_status: PluginAuthStatus,
}

#[derive(Debug, Serialize)]
pub struct PluginLoginResponse {
    pub ok: bool,
    pub manifest: PluginManifest,
    pub auth_status: PluginAuthStatus,
    pub latency_ms: u64,
}

#[derive(Debug, Serialize)]
pub struct PluginQuotasResponse {
    pub updated: usize,
    pub quotas: Vec<QuotaSignal>,
}

#[derive(Debug, Serialize)]
pub struct PluginModelsResponse {
    pub models: Vec<PluginModel>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdatePluginRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub executable: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub providers: Option<Vec<String>>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub(crate) fn find_plugin_entry(state: &GatewayState, id: &str) -> Result<PluginEntry, GatewayError> {
    state
        .config_snapshot()
        .find_plugin(id)
        .cloned()
        .ok_or_else(|| GatewayError::NotFound(format!("plugin not found: {id}")))
}

async fn compute_plugin_sha256_async(executable: String) -> Result<String, GatewayError> {
    let path = PathBuf::from(executable);
    let res = tokio::task::spawn_blocking(move || pica_plugin::compute_file_sha256(&path))
        .await
        .map_err(|e| GatewayError::ServiceUnavailable(format!("plugin hash task failed: {e}")))?;

    match res {
        Ok(digest) => Ok(digest.to_ascii_lowercase()),
        Err(pica_plugin::PluginError::NotFound(msg)) => Err(GatewayError::BadRequest(format!(
            "plugin executable not found: {msg}"
        ))),
        Err(err) => Err(GatewayError::BadRequest(format!(
            "unable to compute plugin sha256: {err}"
        ))),
    }
}

/// Spawns a best-effort background `auth.status` check for an enabled plugin so plugins
/// that manage a companion runtime (e.g. a local proxy daemon) start automatically without
/// making `plugin.manifest` side-effectful or blocking HTTP responses.
pub(crate) fn spawn_plugin_warmup(state: Arc<GatewayState>, entry: PluginEntry) {
    if !entry.enabled {
        return;
    }
    tokio::spawn(async move {
        if let Err(err) = state.plugins.auth_status(&entry).await {
            tracing::debug!(
                plugin = %entry.id,
                error = %err,
                "background plugin startup warmup skipped"
            );
        }
    });
}

#[derive(Debug, Serialize)]
pub struct PluginListItem {
    #[serde(flatten)]
    pub entry: PluginEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

const MAX_PACKAGE_JSON_BYTES: u64 = 64 * 1024;

/// Reads `version` and `description` from a plugin's adjacent `package.json`
/// (`<exe_dir>/package.json` or `<exe_dir>/../package.json`), returning `(None, None)` if absent.
fn read_plugin_package_meta(executable: &str) -> (Option<String>, Option<String>) {
    let exe_path = PathBuf::from(executable.trim());
    if !exe_path.is_absolute() {
        return (None, None);
    }
    let Some(parent) = exe_path.parent() else {
        return (None, None);
    };
    let mut candidates = vec![parent.join("package.json")];
    if let Some(grandparent) = parent.parent() {
        candidates.push(grandparent.join("package.json"));
    }
    for cand in candidates {
        let Ok(meta) = std::fs::metadata(&cand) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_PACKAGE_JSON_BYTES {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&cand) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let version = val
            .get("version")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let description = val
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if version.is_some() || description.is_some() {
            return (version, description);
        }
    }
    (None, None)
}

/// `GET /api/plugins`
pub async fn list_plugins(State(state): State<Arc<GatewayState>>) -> Json<Vec<PluginListItem>> {
    let plugins = state.config_snapshot().plugins.clone();
    let items = tokio::task::spawn_blocking(move || {
        plugins
            .into_iter()
            .map(|entry| {
                let (version, description) = read_plugin_package_meta(&entry.executable);
                PluginListItem {
                    entry,
                    version,
                    description,
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    Json(items)
}

/// `POST /api/plugins`
pub async fn create_plugin(
    State(state): State<Arc<GatewayState>>,
    Json(mut entry): Json<PluginEntry>,
) -> Result<Json<PluginEntry>, GatewayError> {
    entry.id = entry.id.trim().to_string();
    entry.executable = entry.executable.trim().to_string();
    entry.sha256 = entry.sha256.trim().to_ascii_lowercase();
    if entry.id.is_empty() {
        return Err(GatewayError::BadRequest(
            "plugin id must not be empty".to_string(),
        ));
    }
    if entry.name.trim().is_empty() {
        entry.name = entry.id.clone();
    }
    if entry.executable.is_empty() {
        return Err(GatewayError::BadRequest(
            "plugin executable path must not be empty".to_string(),
        ));
    }
    if entry.sha256.is_empty() {
        entry.sha256 = compute_plugin_sha256_async(entry.executable.clone()).await?;
    }
    if entry.sha256.len() != 64 || !entry.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(GatewayError::BadRequest(
            "plugin sha256 must be a 64-character hex digest".to_string(),
        ));
    }

    let stored = entry.clone();
    state
        .mutate_config_async(move |cfg| {
            cfg.upsert_plugin(stored);
            Ok(())
        })
        .await?;

    if entry.enabled {
        spawn_plugin_warmup(Arc::clone(&state), entry.clone());
    }

    Ok(Json(entry))
}

/// `PATCH /api/plugins/{id}`
pub async fn update_plugin(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdatePluginRequest>,
) -> Result<Json<PluginEntry>, GatewayError> {
    let has_any = req.name.is_some()
        || req.executable.is_some()
        || req.args.is_some()
        || req.providers.is_some()
        || req.sha256.is_some()
        || req.enabled.is_some();
    if !has_any {
        return Err(GatewayError::BadRequest(
            "no fields provided to update".to_string(),
        ));
    }

    let existing = find_plugin_entry(&state, &id)?;
    let next_executable = match req.executable {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err(GatewayError::BadRequest(
                    "plugin executable path must not be empty".to_string(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    let effective_executable = next_executable
        .as_deref()
        .unwrap_or(existing.executable.as_str())
        .to_string();

    let next_sha256 = match req.sha256 {
        Some(raw) => {
            let mut normalized = raw.trim().to_ascii_lowercase();
            if normalized.is_empty() {
                normalized = compute_plugin_sha256_async(effective_executable).await?;
            }
            if normalized.len() != 64 || !normalized.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(GatewayError::BadRequest(
                    "plugin sha256 must be a 64-character hex digest".to_string(),
                ));
            }
            Some(normalized)
        }
        None => None,
    };

    let next_name = req
        .name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let next_providers = req.providers.map(clean_string_list);
    let has_exe_or_args_change = next_executable.is_some() || req.args.is_some();

    let updated = state
        .mutate_config_async(move |cfg| {
            let plugin = cfg
                .plugins
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or_else(|| CoreError::NotFound(format!("plugin not found: {id}")))?;
            if let Some(name) = next_name {
                plugin.name = name;
            }
            if let Some(exe) = next_executable {
                plugin.executable = exe;
            }
            if let Some(args) = req.args {
                plugin.args = args;
            }
            if let Some(providers) = next_providers {
                plugin.providers = providers;
            }
            if let Some(sha256) = next_sha256 {
                plugin.sha256 = sha256;
            }
            if let Some(enabled) = req.enabled {
                plugin.enabled = enabled;
            }
            Ok(plugin.clone())
        })
        .await?;

    let should_warmup =
        updated.enabled && (!existing.enabled || has_exe_or_args_change);
    if should_warmup {
        spawn_plugin_warmup(Arc::clone(&state), updated.clone());
    }

    Ok(Json(updated))
}

/// `POST /api/plugins/{id}/probe`
pub async fn probe_plugin(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<PluginProbeResponse>, GatewayError> {
    let entry = find_plugin_entry(&state, &id)?;
    let manifest = state.plugins.manifest(&entry).await?;
    let auth_status = state.plugins.auth_status(&entry).await?;
    Ok(Json(PluginProbeResponse {
        manifest,
        auth_status,
    }))
}

/// `POST /api/plugins/{id}/login`
pub async fn login_plugin(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<PluginLoginResponse>, GatewayError> {
    let params = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        let parsed: Value = serde_json::from_slice(&body)
            .map_err(|e| GatewayError::BadRequest(format!("invalid login payload JSON: {e}")))?;
        if !parsed.is_object() {
            return Err(GatewayError::BadRequest(
                "login payload must be a JSON object".to_string(),
            ));
        }
        Some(parsed)
    };
    let entry = find_plugin_entry(&state, &id)?;
    if !entry.enabled {
        return Err(GatewayError::BadRequest(format!(
            "plugin '{}' is disabled",
            entry.id
        )));
    }
    let manifest = state.plugins.manifest(&entry).await?;
    if !manifest.supports_login {
        return Err(GatewayError::BadRequest(format!(
            "plugin '{}' does not support interactive login",
            entry.id
        )));
    }
    let started = Instant::now();
    let auth_status = state.plugins.auth_login_with_params(&entry, params).await?;
    let latency_ms = started.elapsed().as_millis() as u64;
    Ok(Json(PluginLoginResponse {
        ok: auth_status.authenticated,
        manifest,
        auth_status,
        latency_ms,
    }))
}

/// `POST /api/plugins/{id}/refresh-quotas`
pub async fn refresh_plugin_quotas(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<PluginQuotasResponse>, GatewayError> {
    let entry = find_plugin_entry(&state, &id)?;
    let cfg = state.config_snapshot();
    let raw_quotas = state.plugins.fetch_quotas(&entry).await?;
    let mut quotas = Vec::with_capacity(raw_quotas.len());
    for signal in raw_quotas {
        let pid = crate::quota_cards::gateway::plugin_signal_provider_id(&signal, &entry.id);
        if !crate::quota_cards::gateway::is_configured_plugin_provider(&cfg, &entry.id, pid) {
            continue;
        }
        state.router.ingest_quota(signal.clone());
        quotas.push(signal);
    }
    if !quotas.is_empty() {
        let db = Arc::clone(&state.db);
        let batch = quotas.clone();
        tokio::task::spawn_blocking(move || db.upsert_quotas_batch(&batch))
            .await
            .map_err(|e| {
                GatewayError::ServiceUnavailable(format!("quota batch upsert task failed: {e}"))
            })??;
    }
    let updated = quotas.len();
    Ok(Json(PluginQuotasResponse { updated, quotas }))
}

/// `POST /api/plugins/{id}/models` (optional JSON body `{ "site": "...", "provider_id": "...", ... }`)
pub async fn plugin_models(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<PluginModelsResponse>, GatewayError> {
    let params = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        let parsed: Value = serde_json::from_slice(&body)
            .map_err(|e| GatewayError::BadRequest(format!("invalid models payload JSON: {e}")))?;
        if !parsed.is_object() {
            return Err(GatewayError::BadRequest(
                "models payload must be a JSON object".to_string(),
            ));
        }
        Some(parsed)
    };
    let entry = find_plugin_entry(&state, &id)?;
    let models = state
        .plugins
        .list_models_with_params(&entry, params)
        .await?;
    Ok(Json(PluginModelsResponse { models }))
}

/// `DELETE /api/plugins/{id}`
pub async fn delete_plugin(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let id_for_cfg = id.clone();
    let removed = state
        .mutate_config_async(move |cfg| Ok(cfg.remove_plugin(&id_for_cfg)))
        .await?;
    if !removed {
        return Err(GatewayError::NotFound(format!("plugin not found: {id}")));
    }
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_plugin_package_meta_checks_sibling_parent_and_rejects_relative_paths() {
        let tmp = tempfile::TempDir::new().expect("tempdir");

        // 1. Sibling package.json alongside executable.
        let sibling_dir = tmp.path().join("sibling-plugin");
        std::fs::create_dir_all(&sibling_dir).expect("mkdir sibling");
        let sibling_exe = sibling_dir.join("plugin.mjs");
        std::fs::write(&sibling_exe, "#!/usr/bin/env node\n").expect("write sibling exe");
        std::fs::write(
            sibling_dir.join("package.json"),
            r#"{"name":"sibling","version":"1.2.3","description":"Sibling plugin"}"#,
        )
        .expect("write sibling package.json");
        assert_eq!(
            read_plugin_package_meta(sibling_exe.to_str().expect("utf8")),
            (Some("1.2.3".to_string()), Some("Sibling plugin".to_string()))
        );

        // 2. Parent package.json (`<pkg>/bin/plugin.mjs` -> `<pkg>/package.json`).
        let parent_pkg = tmp.path().join("parent-plugin");
        let parent_bin = parent_pkg.join("bin");
        std::fs::create_dir_all(&parent_bin).expect("mkdir bin");
        let parent_exe = parent_bin.join("plugin.mjs");
        std::fs::write(&parent_exe, "#!/usr/bin/env node\n").expect("write parent exe");
        std::fs::write(
            parent_pkg.join("package.json"),
            r#"{"name":"parent","version":"2.4.0","description":"Parent plugin"}"#,
        )
        .expect("write parent package.json");
        assert_eq!(
            read_plugin_package_meta(parent_exe.to_str().expect("utf8")),
            (Some("2.4.0".to_string()), Some("Parent plugin".to_string()))
        );

        // 3. Relative executable paths must be rejected cleanly (returning `(None, None)`).
        for rel in ["plugin.mjs", "bin/plugin.mjs", "./package.json", "../web/package.json"] {
            assert_eq!(
                read_plugin_package_meta(rel),
                (None, None),
                "relative path '{rel}' must return (None, None)"
            );
        }
    }
}
