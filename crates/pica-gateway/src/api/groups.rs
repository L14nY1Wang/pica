//! Routing group CRUD endpoints (`/api/groups`).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::Json;
use pica_core::{validate_group_cycles, RoutingGroup};
use serde_json::{json, Value};

use crate::api::sync_wired_agents_for_state;
use crate::error::GatewayError;
use crate::GatewayState;

/// `GET /api/groups`
pub async fn list_groups(State(state): State<Arc<GatewayState>>) -> Json<Vec<RoutingGroup>> {
    let groups = state.config_snapshot().groups.clone();
    Json(groups)
}

/// `POST /api/groups`
pub async fn save_group(
    State(state): State<Arc<GatewayState>>,
    Json(mut group): Json<RoutingGroup>,
) -> Result<Json<RoutingGroup>, GatewayError> {
    group.id = group.id.trim().to_string();
    if group.id.is_empty() {
        return Err(GatewayError::BadRequest(
            "group id must not be empty".to_string(),
        ));
    }
    if group.name.trim().is_empty() {
        group.name = group.id.clone();
    }
    if !group.quota_reserve_pct.is_finite() {
        return Err(GatewayError::BadRequest(
            "quota_reserve_pct must be a finite number".to_string(),
        ));
    }
    group.quota_reserve_pct = group.quota_reserve_pct.clamp(0.0, 95.0);
    validate_group_cycles(&state.config_snapshot().groups, &group)?;

    let stored = group.clone();
    state
        .mutate_config_async(move |cfg| {
            validate_group_cycles(&cfg.groups, &stored)?;
            cfg.upsert_group(stored);
            Ok(())
        })
        .await?;
    sync_wired_agents_for_state(&state).await;
    Ok(Json(group))
}

/// `DELETE /api/groups/{id}`
pub async fn delete_group(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let id_for_cfg = id.clone();
    let removed = state
        .mutate_config_async(move |cfg| Ok(cfg.remove_group(&id_for_cfg)))
        .await?;
    if !removed {
        return Err(GatewayError::NotFound(format!("group not found: {id}")));
    }
    sync_wired_agents_for_state(&state).await;
    Ok(Json(json!({ "ok": true })))
}
