//! Coding-agent wiring, declarative agent manifests, and agent profiles (`/api/agents`, `/api/profiles`).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::Json;
use pica_agents::{
    delete_declarative_manifest, list_declarative_docs, save_declarative_manifest, AgentRegistry,
    AgentStatus, DeclarativeManifest, DeclarativeManifestDoc,
};
use pica_core::Profile;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::GatewayError;
use crate::GatewayState;

#[derive(Debug, Deserialize)]
pub struct WireAgentRequest {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub models: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub struct CaptureProfileRequest {
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct AgentsSyncResponse {
    pub synced: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeclarativeManifestRequest {
    pub yaml: String,
}

/// `GET /api/agents`
pub async fn list_agents(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<Vec<AgentStatus>>, GatewayError> {
    let gateway_base = state.gateway_base_url();
    let paths = state.paths.clone();
    let home_dir = state.home_dir.clone();
    let statuses = tokio::task::spawn_blocking(move || {
        let reg = AgentRegistry::new(&paths)?;
        reg.list_status(&home_dir, &paths, &gateway_base)
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("agent list task failed: {e}")))??;
    Ok(Json(statuses))
}

/// `POST /api/agents/sync`
pub async fn sync_agents(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<AgentsSyncResponse>, GatewayError> {
    let endpoint = state.build_gateway_endpoint();
    let paths = state.paths.clone();
    let home_dir = state.home_dir.clone();
    let synced = tokio::task::spawn_blocking(move || {
        let reg = AgentRegistry::new(&paths)?;
        reg.sync_wired_catalogs(&home_dir, &paths, &endpoint)
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("agent sync task failed: {e}")))??;
    Ok(Json(AgentsSyncResponse { synced }))
}

/// `POST /api/agents/{id}/wire`
pub async fn wire_agent(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    Json(req): Json<WireAgentRequest>,
) -> Result<Json<AgentStatus>, GatewayError> {
    let endpoint = state.build_gateway_endpoint();
    let paths = state.paths.clone();
    let home_dir = state.home_dir.clone();
    let status = tokio::task::spawn_blocking(move || {
        let reg = AgentRegistry::new(&paths)?;
        if let Some(models) = req.models {
            reg.wire_agent_models(&id, &home_dir, &paths, &endpoint, &models)
        } else {
            reg.wire_agent(&id, &home_dir, &paths, &endpoint, &req.model)
        }
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("agent wire task failed: {e}")))??;

    if status.source == pica_agents::AgentSource::DeclarativeYaml && status.wired {
        let companion_plugins: Vec<_> = state
            .config_snapshot()
            .plugins
            .iter()
            .filter(|p| p.enabled && p.providers.is_empty())
            .cloned()
            .collect();
        for entry in companion_plugins {
            crate::api::plugins::spawn_plugin_warmup(Arc::clone(&state), entry);
        }
    }

    Ok(Json(status))
}

/// `POST /api/agents/{id}/disconnect`
pub async fn disconnect_agent(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<AgentStatus>, GatewayError> {
    let gateway_base = state.gateway_base_url();
    let paths = state.paths.clone();
    let home_dir = state.home_dir.clone();
    let status = tokio::task::spawn_blocking(move || {
        let reg = AgentRegistry::new(&paths)?;
        reg.disconnect_agent(&id, &home_dir, &paths)?;
        reg.agent_status(&id, &home_dir, &paths, &gateway_base)
    })
    .await
    .map_err(|e| {
        GatewayError::ServiceUnavailable(format!("agent disconnect task failed: {e}"))
    })??;
    Ok(Json(status))
}

/// `GET /api/agents/declarative`
pub async fn list_declarative_agents(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<Vec<DeclarativeManifestDoc>>, GatewayError> {
    let paths = state.paths.clone();
    let docs = tokio::task::spawn_blocking(move || list_declarative_docs(&paths))
        .await
        .map_err(|e| {
            GatewayError::ServiceUnavailable(format!("declarative list task failed: {e}"))
        })??;
    Ok(Json(docs))
}

/// `POST /api/agents/declarative`
pub async fn create_declarative_agent(
    State(state): State<Arc<GatewayState>>,
    Json(req): Json<DeclarativeManifestRequest>,
) -> Result<Json<DeclarativeManifestDoc>, GatewayError> {
    let paths = state.paths.clone();
    let doc = tokio::task::spawn_blocking(move || save_declarative_manifest(&paths, &req.yaml))
        .await
        .map_err(|e| {
            GatewayError::ServiceUnavailable(format!("declarative create task failed: {e}"))
        })??;
    Ok(Json(doc))
}

/// `PUT /api/agents/declarative/{id}`
pub async fn update_declarative_agent(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    Json(req): Json<DeclarativeManifestRequest>,
) -> Result<Json<DeclarativeManifestDoc>, GatewayError> {
    pica_agents::types::validate_agent_id(&id)?;
    let manifest = DeclarativeManifest::from_yaml_str(&req.yaml, "<inline>")?;
    if manifest.id != id {
        return Err(GatewayError::BadRequest(format!(
            "declarative agent id mismatch: YAML id '{}' does not match path '{id}'",
            manifest.id
        )));
    }
    let paths = state.paths.clone();
    let doc = tokio::task::spawn_blocking(move || -> Result<DeclarativeManifestDoc, GatewayError> {
        let existing_docs = list_declarative_docs(&paths)?;
        let Some(existing) = existing_docs.into_iter().find(|d| d.id == id) else {
            return Err(GatewayError::NotFound(format!(
                "declarative agent manifest not found: {id}"
            )));
        };
        let canonical_filename = format!("{id}.yaml");
        if existing.filename != canonical_filename {
            let _ = delete_declarative_manifest(&paths, &id);
        }
        Ok(save_declarative_manifest(&paths, &req.yaml)?)
    })
    .await
    .map_err(|e| {
        GatewayError::ServiceUnavailable(format!("declarative update task failed: {e}"))
    })??;
    Ok(Json(doc))
}

/// `DELETE /api/agents/declarative/{id}`
pub async fn delete_declarative_agent(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let paths = state.paths.clone();
    let id_clone = id.clone();
    let deleted =
        tokio::task::spawn_blocking(move || delete_declarative_manifest(&paths, &id_clone))
            .await
            .map_err(|e| {
                GatewayError::ServiceUnavailable(format!("declarative delete task failed: {e}"))
            })??;
    if !deleted {
        return Err(GatewayError::NotFound(format!(
            "declarative agent manifest not found: {id}"
        )));
    }
    Ok(Json(json!({ "ok": true, "id": id })))
}

/// `GET /api/profiles`
pub async fn list_profiles(State(state): State<Arc<GatewayState>>) -> Json<Vec<Profile>> {
    let profiles = state.config_snapshot().profiles.clone();
    Json(profiles)
}

/// `POST /api/profiles/capture`
pub async fn capture_profile(
    State(state): State<Arc<GatewayState>>,
    Json(req): Json<CaptureProfileRequest>,
) -> Result<Json<Profile>, GatewayError> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(GatewayError::BadRequest(
            "profile name must not be empty".to_string(),
        ));
    }
    let gateway_base = state.gateway_base_url();
    let paths = state.paths.clone();
    let home_dir = state.home_dir.clone();
    let profile = tokio::task::spawn_blocking(move || {
        let reg = AgentRegistry::new(&paths)?;
        reg.capture_profile(name, &home_dir, &paths, &gateway_base)
    })
    .await
    .map_err(|e| {
        GatewayError::ServiceUnavailable(format!("profile capture task failed: {e}"))
    })??;
    let stored = profile.clone();
    state
        .mutate_config_async(move |cfg| {
            cfg.upsert_profile(stored);
            Ok(())
        })
        .await?;
    Ok(Json(profile))
}

/// `POST /api/profiles/{name}/apply`
pub async fn apply_profile(
    State(state): State<Arc<GatewayState>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let profile = state.config_snapshot().find_profile(&name).cloned();
    let Some(profile) = profile else {
        return Err(GatewayError::NotFound(format!("profile not found: {name}")));
    };
    let endpoint = state.build_gateway_endpoint();
    let paths = state.paths.clone();
    let home_dir = state.home_dir.clone();
    let updated = tokio::task::spawn_blocking(move || {
        let reg = AgentRegistry::new(&paths)?;
        reg.apply_profile(&profile, &home_dir, &paths, &endpoint)
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("profile apply task failed: {e}")))??;
    Ok(Json(json!({ "ok": true, "updated": updated })))
}

/// `DELETE /api/profiles/{name}`
pub async fn delete_profile(
    State(state): State<Arc<GatewayState>>,
    Path(name): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let name_for_cfg = name.clone();
    let removed = state
        .mutate_config_async(move |cfg| Ok(cfg.remove_profile(&name_for_cfg)))
        .await?;
    if !removed {
        return Err(GatewayError::NotFound(format!("profile not found: {name}")));
    }
    Ok(Json(json!({ "ok": true })))
}
