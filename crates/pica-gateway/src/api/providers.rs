//! Provider CRUD, live model discovery, icon cache management, and connectivity probing.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::Json;
use base64::Engine as _;
use pica_core::{
    resolve_proxy, validate_proxy_url, CoreError, ProviderConfig, ProviderKeyEntry, ProviderKind,
    ProxyMode,
};
use pica_proto::{extract_upstream_error_details, CanonicalMessage, CanonicalRequest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::api::plugins::find_plugin_entry;
use crate::api::sync_wired_agents_for_state;
use crate::error::GatewayError;
use crate::icon::{
    delete_cached_icon_async, get_or_fetch_provider_icon, normalize_and_validate_icon_url,
    ProviderIconResponse,
};
use crate::models::{
    fetch_upstream_models_with_state, merge_fetched_models, merge_plugin_fetched_models,
    FetchedModel,
};
use crate::transport::{probe_http_provider, sanitize_proxy_text};
use crate::GatewayState;

#[derive(Debug, Serialize)]
pub struct ProviderKeyStatus {
    pub key_ref: String,
    pub label: String,
    pub enabled: bool,
    pub has_secret: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_remaining_secs: Option<u64>,
    pub proxy_mode: ProxyMode,
    pub weight: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_rpm: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct ProviderWithStatus {
    #[serde(flatten)]
    pub provider: ProviderConfig,
    pub has_keys: bool,
    pub key_count: usize,
    pub key_statuses: Vec<ProviderKeyStatus>,
}

#[derive(Debug, Deserialize)]
pub struct CreateProviderRequest {
    pub provider: ProviderConfig,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub key_label: Option<String>,
    #[serde(default)]
    pub key_proxy_mode: Option<ProxyMode>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateProviderRequest {
    pub provider: ProviderConfig,
    #[serde(default)]
    pub add_api_key: Option<String>,
    #[serde(default)]
    pub add_key_label: Option<String>,
    #[serde(default)]
    pub add_key_proxy_mode: Option<ProxyMode>,
    #[serde(default)]
    pub remove_key_ref: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FetchModelsResponse {
    pub added: usize,
    pub updated_count: usize,
    pub total: usize,
    pub provider: ProviderWithStatus,
}

#[derive(Debug, Serialize)]
pub struct ProviderTestResult {
    pub ok: bool,
    pub status: u16,
    pub latency_ms: u64,
    pub message: String,
    pub resolved_proxy: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TestProviderRequest {
    #[serde(default)]
    pub key_ref: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub upstream_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct FetchProviderIconRequest {
    #[serde(default)]
    pub url: Option<String>,
}

/// `GET /api/providers`
pub async fn list_providers(
    State(state): State<Arc<GatewayState>>,
) -> Json<Vec<ProviderWithStatus>> {
    let providers = state.config_snapshot().providers.clone();
    let stored_keys = state.list_secret_keys_async().await.unwrap_or_default();
    let out: Vec<ProviderWithStatus> = providers
        .into_iter()
        .map(|provider| provider_with_status(&state, provider, &stored_keys))
        .collect();
    Json(out)
}

/// `POST /api/providers` (`{ provider, api_key?, key_label?, key_proxy_mode? }`)
pub async fn create_provider(
    State(state): State<Arc<GatewayState>>,
    Json(req): Json<CreateProviderRequest>,
) -> Result<Json<ProviderConfig>, GatewayError> {
    let mut provider = req.provider;
    provider.id = provider.id.trim().to_string();
    provider.name = provider.name.trim().to_string();
    if provider.id.is_empty() {
        return Err(GatewayError::BadRequest(
            "provider id must not be empty".to_string(),
        ));
    }
    if state.config_snapshot().find_provider(&provider.id).is_some() {
        return Err(GatewayError::Conflict(format!(
            "provider '{}' already exists",
            provider.id
        )));
    }
    if provider.name.is_empty() {
        provider.name = provider.id.clone();
    }
    if !matches!(provider.kind, ProviderKind::Plugin { .. }) && provider.base_url.trim().is_empty() {
        return Err(GatewayError::BadRequest(
            "provider base_url must not be empty".to_string(),
        ));
    }
    let allow_local_icon = state.allow_local_icon_fetch_for_test();
    if let Some(raw) = provider.icon_url.as_deref() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            provider.icon_url = None;
        } else {
            let normalized = normalize_and_validate_icon_url(trimmed, allow_local_icon)
                .map_err(|e| GatewayError::BadRequest(format!("invalid provider icon_url: {e}")))?;
            provider.icon_url = Some(normalized);
        }
    }
    validate_provider_config(&provider, allow_local_icon)?;
    if let Some(pm) = &req.key_proxy_mode {
        pm.validate()
            .map_err(|e| GatewayError::BadRequest(format!("invalid key_proxy_mode: {e}")))?;
    }

    reconcile_incoming_keys(&mut provider, None);
    provider.sync_key_refs();

    let mut pending_secret: Option<(String, Zeroizing<String>)> = None;
    if let Some(raw) = req.api_key {
        let secret = Zeroizing::new(raw.trim().to_string());
        if !secret.is_empty() {
            let key_ref = format!("provider:{}:default", provider.id);
            if let Some(entry) = provider.keys.iter_mut().find(|k| k.key_ref == key_ref) {
                if let Some(label) = req.key_label.as_deref() {
                    entry.label = label.trim().to_string();
                }
                if let Some(pm) = req.key_proxy_mode {
                    entry.proxy_mode = pm;
                }
            } else {
                provider.keys.push(ProviderKeyEntry {
                    key_ref: key_ref.clone(),
                    label: req.key_label.as_deref().unwrap_or("").trim().to_string(),
                    enabled: true,
                    proxy_mode: req.key_proxy_mode.unwrap_or_default(),
                    ..ProviderKeyEntry::default()
                });
            }
            if !provider.key_refs.iter().any(|k| k == &key_ref) {
                provider.key_refs.push(key_ref.clone());
            }
            provider.sync_key_refs();
            pending_secret = Some((key_ref, secret));
        }
    }

    // Write secret BEFORE config mutation (outside config lock); clean up on failure.
    let mut wrote_new_secret: Option<String> = None;
    if let Some((ref key_ref, ref secret)) = pending_secret {
        let already_present = state
            .get_secret_async(key_ref.clone())
            .await?
            .is_some();
        if already_present && state.config_snapshot().find_provider(&provider.id).is_some() {
            return Err(GatewayError::Conflict(format!(
                "provider '{}' already exists",
                provider.id
            )));
        }
        state
            .set_secret_async(key_ref.clone(), secret.clone())
            .await?;
        wrote_new_secret = Some(key_ref.clone());
    }

    let stored = provider.clone();
    let dup_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dup_flag_inner = Arc::clone(&dup_flag);
    let save_res = state
        .mutate_config_async(move |cfg| {
            if cfg.find_provider(&stored.id).is_some() {
                dup_flag_inner.store(true, std::sync::atomic::Ordering::Release);
                return Err(CoreError::InvalidArgument(format!(
                    "provider '{}' already exists",
                    stored.id
                )));
            }
            cfg.upsert_provider(stored);
            Ok(())
        })
        .await;

    if let Err(err) = save_res {
        let is_dup = dup_flag.load(std::sync::atomic::Ordering::Acquire);
        if !is_dup {
            if let Some(written_ref) = wrote_new_secret {
                let _ = state.delete_secret_async(written_ref).await;
            }
            return Err(err.into());
        }
        return Err(GatewayError::Conflict(format!(
            "provider '{}' already exists",
            provider.id
        )));
    }

    sync_wired_agents_for_state(&state).await;
    Ok(Json(provider))
}

/// `PUT /api/providers/{id}`
pub async fn update_provider(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateProviderRequest>,
) -> Result<Json<ProviderWithStatus>, GatewayError> {
    let existing = state.config_snapshot().find_provider(&id).cloned();
    let Some(existing) = existing else {
        return Err(GatewayError::NotFound(format!("provider not found: {id}")));
    };

    let mut provider = req.provider;
    provider.id = provider.id.trim().to_string();
    provider.name = provider.name.trim().to_string();
    if provider.id.is_empty() {
        return Err(GatewayError::BadRequest(
            "provider id must not be empty".to_string(),
        ));
    }
    if provider.id != id {
        return Err(GatewayError::BadRequest(format!(
            "provider id mismatch: body id '{}' does not match path '{id}'",
            provider.id
        )));
    }
    if provider.name.is_empty() {
        provider.name = provider.id.clone();
    }
    if !matches!(provider.kind, ProviderKind::Plugin { .. }) && provider.base_url.trim().is_empty() {
        return Err(GatewayError::BadRequest(
            "provider base_url must not be empty".to_string(),
        ));
    }
    let allow_local_icon = state.allow_local_icon_fetch_for_test();
    if let Some(raw) = provider.icon_url.as_deref() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            provider.icon_url = None;
        } else {
            let normalized = normalize_and_validate_icon_url(trimmed, allow_local_icon)
                .map_err(|e| GatewayError::BadRequest(format!("invalid provider icon_url: {e}")))?;
            provider.icon_url = Some(normalized);
        }
    } else {
        // Preserve existing icon_url when the edit payload omits it.
        provider.icon_url = existing.icon_url.clone();
    }
    validate_provider_config(&provider, allow_local_icon)?;
    if let Some(pm) = &req.add_key_proxy_mode {
        pm.validate()
            .map_err(|e| GatewayError::BadRequest(format!("invalid add_key_proxy_mode: {e}")))?;
    }

    reconcile_incoming_keys(&mut provider, Some(&existing));
    provider.sync_key_refs();

    let provider_prefix = format!("provider:{id}:");
    let mut secret_to_delete: Option<String> = None;
    if let Some(raw_remove) = req.remove_key_ref {
        let key_ref = raw_remove.trim();
        if !key_ref.is_empty() {
            if !key_ref.starts_with(&provider_prefix) {
                return Err(GatewayError::BadRequest(format!(
                    "remove_key_ref must belong to provider '{id}' ({provider_prefix}*)"
                )));
            }
            provider.keys.retain(|k| k.key_ref != key_ref);
            provider.key_refs.retain(|r| r != key_ref);
            // Defer deletion until AFTER `mutate_config_async` commits safely.
            secret_to_delete = Some(key_ref.to_string());
        }
    }

    // Reserve a unique key_ref across existing refs, secret store, and concurrent requests,
    // and persist the new secret BEFORE `mutate_config_async` (cleaning up on config error).
    let mut _reservation = None;
    let mut added_secret_ref: Option<String> = None;
    if let Some(raw_add) = req.add_api_key {
        let secret = Zeroizing::new(raw_add.trim().to_string());
        if !secret.is_empty() {
            let stored_keys = state.list_secret_keys_async().await.unwrap_or_default();
            let reservation = state.reserve_provider_key_ref(
                &provider_prefix,
                &provider.key_refs,
                &stored_keys,
            );
            let key_ref = reservation.key_ref().to_string();
            state
                .set_secret_async(key_ref.clone(), secret)
                .await?;
            added_secret_ref = Some(key_ref.clone());
            _reservation = Some(reservation);

            if !provider.key_refs.iter().any(|r| r == &key_ref) {
                provider.key_refs.push(key_ref.clone());
            }
            if let Some(entry) = provider.keys.iter_mut().find(|k| k.key_ref == key_ref) {
                if let Some(label) = req.add_key_label.as_deref() {
                    entry.label = label.trim().to_string();
                }
                if let Some(pm) = req.add_key_proxy_mode {
                    entry.proxy_mode = pm;
                }
            } else {
                provider.keys.push(ProviderKeyEntry {
                    key_ref,
                    label: req
                        .add_key_label
                        .as_deref()
                        .unwrap_or("")
                        .trim()
                        .to_string(),
                    enabled: true,
                    proxy_mode: req.add_key_proxy_mode.unwrap_or_default(),
                    ..ProviderKeyEntry::default()
                });
            }
        }
    }

    provider.sync_key_refs();

    let invalidate_icon_cache = existing.base_url.trim() != provider.base_url.trim()
        || existing.icon_url != provider.icon_url;

    let response_provider = provider.clone();
    let save_res = state
        .mutate_config_async(move |cfg| {
            cfg.upsert_provider(provider);
            Ok(())
        })
        .await;

    if let Err(err) = save_res {
        if let Some(new_ref) = added_secret_ref {
            let _ = state.delete_secret_async(new_ref).await;
        }
        return Err(err.into());
    }

    // Only delete removed secrets AFTER config persistence succeeds!
    if let Some(old_ref) = secret_to_delete {
        if let Err(err) = state.delete_secret_async(old_ref.clone()).await {
            tracing::warn!(key_ref = %old_ref, error = %err, "failed to delete removed provider secret");
        }
    }

    if invalidate_icon_cache {
        let _ = delete_cached_icon_async(state.paths.clone(), id.clone()).await;
    }
    sync_wired_agents_for_state(&state).await;

    let stored_keys = state.list_secret_keys_async().await.unwrap_or_default();
    Ok(Json(provider_with_status(
        &state,
        response_provider,
        &stored_keys,
    )))
}

async fn fetch_plugin_provider_models(
    state: &GatewayState,
    provider: &ProviderConfig,
    plugin_id: &str,
) -> Result<Vec<FetchedModel>, GatewayError> {
    let entry = find_plugin_entry(state, plugin_id)?;
    let params = json!({ "provider_id": provider.id.as_str(), "fresh": true });
    let models = state
        .plugins
        .list_models_with_params(&entry, Some(params))
        .await?;
    Ok(models
        .into_iter()
        .filter_map(|m| {
            let id = m.id.trim().to_string();
            if id.is_empty() {
                return None;
            }
            Some(FetchedModel {
                id,
                display_name: m.display_name.trim().to_string(),
                context_window: m.context_window,
                max_output_tokens: m.max_output_tokens,
                supports_vision: m.supports_vision,
                supports_reasoning: m.supports_reasoning,
                reasoning_levels: m.reasoning_levels,
                ..FetchedModel::default()
            })
        })
        .collect())
}

/// `POST /api/providers/{id}/fetch-models`
pub async fn fetch_provider_models(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<FetchModelsResponse>, GatewayError> {
    let provider = state.config_snapshot().find_provider(&id).cloned();
    let Some(provider) = provider else {
        return Err(GatewayError::NotFound(format!("provider not found: {id}")));
    };

    let (fetched, is_plugin) = match &provider.kind {
        ProviderKind::Plugin { plugin_id } => (
            fetch_plugin_provider_models(&state, &provider, plugin_id).await?,
            true,
        ),
        _ => {
            let global_default_proxy = state.config_snapshot().gateway.default_proxy.clone();
            let candidates = collect_enabled_provider_keys_async(&state, &provider).await;
            let fetched = if candidates.is_empty() {
                fetch_upstream_models_with_state(
                    &state,
                    &provider,
                    None,
                    None,
                    global_default_proxy.as_deref(),
                )
                .await?
            } else {
                let mut errors: Vec<String> = Vec::new();
                let mut last_err: Option<GatewayError> = None;
                let mut success: Option<Vec<FetchedModel>> = None;
                for (key_ref, api_key) in &candidates {
                    match fetch_upstream_models_with_state(
                        &state,
                        &provider,
                        api_key.as_deref().map(String::as_str),
                        Some(key_ref.as_str()),
                        global_default_proxy.as_deref(),
                    )
                    .await
                    {
                        Ok(models) => {
                            success = Some(models);
                            break;
                        }
                        Err(err) => {
                            errors.push(format!("{key_ref}: {err}"));
                            last_err = Some(err);
                        }
                    }
                }
                match success {
                    Some(models) => models,
                    None => {
                        if errors.len() > 1 {
                            return Err(GatewayError::BadGateway(format!(
                                "model discovery failed across {} keys: {}",
                                errors.len(),
                                errors.join("; ")
                            )));
                        }
                        return Err(last_err.unwrap_or_else(|| {
                            GatewayError::BadGateway("model discovery failed".to_string())
                        }));
                    }
                }
            };
            (fetched, false)
        }
    };
    let (updated, added, updated_count) = if is_plugin {
        merge_plugin_fetched_models(&provider, &fetched)
    } else {
        merge_fetched_models(&provider, &fetched)
    };
    let total = updated.models.len();

    let stored = updated.clone();
    state
        .mutate_config_async(move |cfg| {
            cfg.upsert_provider(stored);
            Ok(())
        })
        .await?;
    sync_wired_agents_for_state(&state).await;

    let stored_keys = state.list_secret_keys_async().await.unwrap_or_default();
    Ok(Json(FetchModelsResponse {
        added,
        updated_count,
        total,
        provider: provider_with_status(&state, updated, &stored_keys),
    }))
}

/// `DELETE /api/providers/{id}`
pub async fn delete_provider(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let key_refs: Vec<String> = state
        .config_snapshot()
        .find_provider(&id)
        .map(|p| {
            p.effective_keys()
                .into_iter()
                .map(|k| k.key_ref)
                .collect()
        })
        .unwrap_or_default();

    let id_for_cfg = id.clone();
    let removed = state
        .mutate_config_async(move |cfg| Ok(cfg.remove_provider(&id_for_cfg)))
        .await?;
    if !removed {
        return Err(GatewayError::NotFound(format!("provider not found: {id}")));
    }

    let prefix = format!("provider:{id}:");
    for key_ref in key_refs {
        if key_ref.starts_with(&prefix) {
            let _ = state.delete_secret_async(key_ref).await;
        }
    }
    let _ = delete_cached_icon_async(state.paths.clone(), id).await;
    sync_wired_agents_for_state(&state).await;

    Ok(Json(json!({ "ok": true })))
}

/// `GET /api/providers/{id}/icon`
pub async fn get_provider_icon(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<ProviderIconResponse>, GatewayError> {
    let provider = state.config_snapshot().find_provider(&id).cloned();
    let Some(provider) = provider else {
        return Err(GatewayError::NotFound(format!("provider not found: {id}")));
    };
    let resp = get_or_fetch_provider_icon(&state, &provider, None, false).await;
    Ok(Json(resp))
}

/// `POST /api/providers/{id}/fetch-icon` (optional JSON body `{ "url": "..." }`)
pub async fn fetch_provider_icon(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<ProviderIconResponse>, GatewayError> {
    let req: FetchProviderIconRequest = if body.is_empty() {
        FetchProviderIconRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| GatewayError::BadRequest(format!("invalid fetch-icon request JSON: {e}")))?
    };
    let provider = state.config_snapshot().find_provider(&id).cloned();
    let Some(mut provider) = provider else {
        return Err(GatewayError::NotFound(format!("provider not found: {id}")));
    };

    let allow_local_icon = state.allow_local_icon_fetch_for_test();
    let explicit_raw = req
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let explicit_normalized = if let Some(raw_url) = explicit_raw {
        let normalized = normalize_and_validate_icon_url(raw_url, allow_local_icon)
            .map_err(|e| GatewayError::BadRequest(format!("invalid icon URL: {e}")))?;
        let stored_url = Some(normalized.clone());
        let id_for_cfg = id.clone();
        state
            .mutate_config_async(move |cfg| {
                let target = cfg
                    .providers
                    .iter_mut()
                    .find(|p| p.id == id_for_cfg)
                    .ok_or_else(|| CoreError::NotFound(format!("provider not found: {id_for_cfg}")))?;
                target.icon_url = stored_url;
                Ok(())
            })
            .await?;
        provider.icon_url = Some(normalized.clone());
        let _ = delete_cached_icon_async(state.paths.clone(), id).await;
        Some(normalized)
    } else {
        None
    };

    let resp =
        get_or_fetch_provider_icon(&state, &provider, explicit_normalized.as_deref(), true).await;
    Ok(Json(resp))
}

/// `DELETE /api/providers/{id}/icon`
pub async fn delete_provider_icon(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let exists = state.config_snapshot().find_provider(&id).is_some();
    if !exists {
        return Err(GatewayError::NotFound(format!("provider not found: {id}")));
    }
    let id_for_cfg = id.clone();
    state
        .mutate_config_async(move |cfg| {
            if let Some(target) = cfg.providers.iter_mut().find(|p| p.id == id_for_cfg) {
                target.icon_url = None;
            }
            Ok(())
        })
        .await?;
    let _ = delete_cached_icon_async(state.paths.clone(), id).await;
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/providers/{id}/test`
/// (optional JSON body `{ "key_ref": "...", "model_id": "...", "upstream_id": "..." }`)
pub async fn test_provider(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<ProviderTestResult>, GatewayError> {
    let req: TestProviderRequest = if body.is_empty() {
        TestProviderRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| GatewayError::BadRequest(format!("invalid test request JSON: {e}")))?
    };
    let provider = state.config_snapshot().find_provider(&id).cloned();
    let Some(provider) = provider else {
        return Err(GatewayError::NotFound(format!("provider not found: {id}")));
    };

    let requested_model = req
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let requested_upstream = req
        .upstream_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let result = match &provider.kind {
        ProviderKind::Plugin { plugin_id } => {
            test_plugin_provider(
                &state,
                &provider,
                plugin_id,
                requested_model.as_deref(),
                requested_upstream.as_deref(),
            )
            .await
        }
        ProviderKind::ApiKey | ProviderKind::Local => {
            let requested_key = req
                .key_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let effective = provider.effective_keys();
            let global_default_proxy = state.config_snapshot().gateway.default_proxy.clone();
            if let Some(kr) = requested_key {
                let Some(found) = effective.into_iter().find(|k| k.key_ref == kr) else {
                    return Err(GatewayError::NotFound(format!(
                        "key_ref '{kr}' not found for provider '{id}'"
                    )));
                };
                let api_key = if !found.key_ref.is_empty() {
                    match state.get_secret_async(found.key_ref.clone()).await {
                        Ok(Some(val)) if !val.is_empty() => Some(val),
                        _ => None,
                    }
                } else {
                    None
                };
                test_http_provider(
                    &state,
                    &provider,
                    Some(&found),
                    api_key,
                    global_default_proxy.as_deref(),
                    requested_model.as_deref(),
                    requested_upstream.as_deref(),
                )
                .await
            } else {
                let mut stored_enabled_entries: Vec<(ProviderKeyEntry, Zeroizing<String>)> =
                    Vec::new();
                for entry in effective.iter().filter(|k| k.enabled && !k.key_ref.is_empty()) {
                    if let Ok(Some(val)) = state.get_secret_async(entry.key_ref.clone()).await {
                        if !val.is_empty() {
                            stored_enabled_entries.push((entry.clone(), val));
                        }
                    }
                }
                if stored_enabled_entries.is_empty() {
                    let first_enabled = effective.into_iter().find(|k| k.enabled);
                    test_http_provider(
                        &state,
                        &provider,
                        first_enabled.as_ref(),
                        None,
                        global_default_proxy.as_deref(),
                        requested_model.as_deref(),
                        requested_upstream.as_deref(),
                    )
                    .await
                } else {
                    let mut last_res: Option<ProviderTestResult> = None;
                    let mut errors: Vec<String> = Vec::new();
                    for (entry, secret) in stored_enabled_entries {
                        let key_ref_label = entry.key_ref.clone();
                        let res = test_http_provider(
                            &state,
                            &provider,
                            Some(&entry),
                            Some(secret),
                            global_default_proxy.as_deref(),
                            requested_model.as_deref(),
                            requested_upstream.as_deref(),
                        )
                        .await;
                        if res.ok {
                            last_res = Some(res);
                            break;
                        }
                        errors.push(format!("{key_ref_label}: {}", res.message));
                        last_res = Some(res);
                    }
                    let mut final_res = last_res.expect("non-empty stored_enabled_entries");
                    if !final_res.ok && errors.len() > 1 {
                        final_res.message = format!(
                            "all {} keys failed: {}",
                            errors.len(),
                            errors.join("; ")
                        );
                    }
                    final_res
                }
            }
        }
    };
    Ok(Json(result))
}

// ---------- Helpers ----------

fn provider_with_status(
    state: &GatewayState,
    provider: ProviderConfig,
    stored_keys: &HashSet<String>,
) -> ProviderWithStatus {
    let effective = provider.effective_keys();
    let mut key_statuses = Vec::with_capacity(effective.len());
    let mut key_count = 0usize;
    for entry in effective {
        let has_secret = !entry.key_ref.is_empty() && stored_keys.contains(&entry.key_ref);
        if has_secret {
            key_count += 1;
        }
        let cooldown_remaining_secs = state
            .router
            .key_cooldown_remaining_secs(&provider.id, &entry.key_ref);
        key_statuses.push(ProviderKeyStatus {
            key_ref: entry.key_ref,
            label: entry.label,
            enabled: entry.enabled,
            has_secret,
            cooldown_remaining_secs,
            proxy_mode: entry.proxy_mode,
            weight: entry.weight,
            max_rpm: entry.max_rpm,
        });
    }
    ProviderWithStatus {
        provider,
        has_keys: key_count > 0,
        key_count,
        key_statuses,
    }
}

fn reconcile_incoming_keys(provider: &mut ProviderConfig, existing: Option<&ProviderConfig>) {
    if provider.keys.is_empty() && provider.key_refs.is_empty() {
        if let Some(prev) = existing {
            if !prev.keys.is_empty() {
                provider.keys = prev.keys.clone();
            }
            if !prev.key_refs.is_empty() {
                provider.key_refs = prev.key_refs.clone();
            }
        }
        return;
    }

    if provider.keys.is_empty() && !provider.key_refs.is_empty() {
        if let Some(prev) = existing.filter(|p| !p.keys.is_empty()) {
            let mut rebuilt = Vec::with_capacity(provider.key_refs.len());
            let mut seen: HashSet<String> = HashSet::new();
            for kr in &provider.key_refs {
                let trimmed = kr.trim();
                if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
                    continue;
                }
                if let Some(prev_entry) = prev.keys.iter().find(|k| k.key_ref == trimmed) {
                    rebuilt.push(prev_entry.clone());
                } else {
                    rebuilt.push(ProviderKeyEntry {
                        key_ref: trimmed.to_string(),
                        ..ProviderKeyEntry::default()
                    });
                }
            }
            provider.keys = rebuilt;
        }
        return;
    }

    let mut seen: HashSet<String> = provider
        .keys
        .iter()
        .map(|k| k.key_ref.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    for kr in &provider.key_refs {
        let trimmed = kr.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            continue;
        }
        if let Some(prev) = existing.and_then(|p| p.keys.iter().find(|k| k.key_ref == trimmed)) {
            provider.keys.push(prev.clone());
        } else {
            provider.keys.push(ProviderKeyEntry {
                key_ref: trimmed.to_string(),
                ..ProviderKeyEntry::default()
            });
        }
    }
}

fn validate_provider_config(
    provider: &ProviderConfig,
    allow_local_icon: bool,
) -> Result<(), GatewayError> {
    if let Some(timeout) = provider.timeout_secs {
        if timeout == 0 {
            return Err(GatewayError::BadRequest(
                "provider timeout_secs must be at least 1".to_string(),
            ));
        }
    }
    if let Some(icon_url) = provider
        .icon_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        normalize_and_validate_icon_url(icon_url, allow_local_icon)
            .map_err(|e| GatewayError::BadRequest(format!("invalid provider icon_url: {e}")))?;
    }
    if let Some(legacy_proxy) = provider
        .proxy
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_proxy_url(legacy_proxy)
            .map_err(|e| GatewayError::BadRequest(format!("invalid provider proxy: {e}")))?;
    }
    provider
        .proxy_mode
        .validate()
        .map_err(|e| GatewayError::BadRequest(format!("invalid provider proxy_mode: {e}")))?;
    for entry in &provider.keys {
        if looks_like_raw_secret(&entry.key_ref) {
            return Err(GatewayError::BadRequest(
                "keys[].key_ref must contain logical secret names, never raw API keys".to_string(),
            ));
        }
        entry.proxy_mode.validate().map_err(|e| {
            GatewayError::BadRequest(format!("invalid proxy_mode for key '{}': {e}", entry.key_ref))
        })?;
    }
    if provider.key_refs.iter().any(|r| looks_like_raw_secret(r)) {
        return Err(GatewayError::BadRequest(
            "key_refs must contain logical secret names, never raw API keys".to_string(),
        ));
    }
    Ok(())
}

fn looks_like_raw_secret(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("sk-") || t.starts_with("pica-local-") || t.starts_with("pica-ck-")
}

async fn collect_enabled_provider_keys_async(
    state: &GatewayState,
    provider: &ProviderConfig,
) -> Vec<(String, Option<Zeroizing<String>>)> {
    let enabled: Vec<ProviderKeyEntry> = provider
        .effective_keys()
        .into_iter()
        .filter(|k| k.enabled && !k.key_ref.is_empty())
        .collect();
    if enabled.is_empty() {
        return Vec::new();
    }

    let mut with_secrets = Vec::new();
    for entry in &enabled {
        if let Ok(Some(val)) = state.get_secret_async(entry.key_ref.clone()).await {
            if !val.is_empty() {
                with_secrets.push((entry.key_ref.clone(), Some(val)));
            }
        }
    }
    if with_secrets.is_empty() {
        vec![(enabled[0].key_ref.clone(), None)]
    } else {
        with_secrets
    }
}

async fn test_plugin_provider(
    state: &GatewayState,
    provider: &ProviderConfig,
    plugin_id: &str,
    model_id: Option<&str>,
    upstream_id: Option<&str>,
) -> ProviderTestResult {
    let started = Instant::now();
    let echoed_model = model_id.map(str::to_string);
    let entry = state.config_snapshot().find_plugin(plugin_id).cloned();
    let Some(entry) = entry else {
        return ProviderTestResult {
            ok: false,
            status: 404,
            latency_ms: started.elapsed().as_millis() as u64,
            message: format!("plugin not registered: {plugin_id}"),
            resolved_proxy: "system".to_string(),
            model_id: echoed_model,
        };
    };

    let manifest = match state.plugins.manifest(&entry).await {
        Ok(m) => m,
        Err(err) => {
            return ProviderTestResult {
                ok: false,
                status: 503,
                latency_ms: started.elapsed().as_millis() as u64,
                message: format!("plugin check failed: {err}"),
                resolved_proxy: "system".to_string(),
                model_id: echoed_model,
            };
        }
    };

    if let Some(mid) = model_id {
        let target_model = upstream_id.unwrap_or(mid).to_string();
        if manifest.supports_http_fetch {
            let probe_req = CanonicalRequest {
                model: target_model.clone(),
                messages: vec![CanonicalMessage::user_text("hi")],
                max_tokens: Some(16),
                stream: false,
                ..CanonicalRequest::default()
            };
            let (fetch_req, _url) = match crate::proxy::plugin::build_plugin_http_fetch_request(
                provider,
                &target_model,
                &probe_req,
                20,
            ) {
                Ok(built) => built,
                Err(err) => {
                    return ProviderTestResult {
                        ok: false,
                        status: 400,
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: format!("failed to build probe request: {err}"),
                        resolved_proxy: "system".to_string(),
                        model_id: echoed_model,
                    };
                }
            };
            return match state
                .plugins
                .http_fetch_stream_with_timeout(&entry, &fetch_req, Duration::from_secs(20))
                .await
            {
                Ok(mut rx) => match rx.recv().await {
                    Some(Ok(pica_plugin::PluginHttpStreamEvent::Head { status, .. })) => {
                        // Drain remaining frames until End/Error/None so the pooled plugin worker
                        // finishes cleanly without getting SIGKILLed by an early receiver drop.
                        let is_ok = (200..300).contains(&status);
                        let mut err_buf = Vec::new();
                        let mut stream_err: Option<(u16, String)> = None;
                        while let Some(ev) = rx.recv().await {
                            match ev {
                                Ok(pica_plugin::PluginHttpStreamEvent::BodyChunk {
                                    data_base64,
                                }) => {
                                    if !is_ok && err_buf.len() < 4096 {
                                        if let Ok(bytes) =
                                            base64::engine::general_purpose::STANDARD
                                                .decode(data_base64.as_bytes())
                                        {
                                            let rem = 4096 - err_buf.len();
                                            err_buf.extend_from_slice(
                                                &bytes[..bytes.len().min(rem)],
                                            );
                                        }
                                    }
                                }
                                Ok(pica_plugin::PluginHttpStreamEvent::End) => break,
                                Ok(pica_plugin::PluginHttpStreamEvent::Error {
                                    message,
                                    status_code,
                                }) => {
                                    stream_err = Some((
                                        status_code.unwrap_or(if is_ok { 502 } else { status }),
                                        message,
                                    ));
                                    break;
                                }
                                Err(err) => {
                                    stream_err = Some((
                                        if is_ok { 502 } else { status },
                                        err.to_string(),
                                    ));
                                    break;
                                }
                                Ok(pica_plugin::PluginHttpStreamEvent::Head { .. }) => {}
                            }
                        }
                        if is_ok {
                            if let Some((err_status, message)) = stream_err {
                                ProviderTestResult {
                                    ok: false,
                                    status: err_status,
                                    latency_ms: started.elapsed().as_millis() as u64,
                                    message,
                                    resolved_proxy: "system".to_string(),
                                    model_id: echoed_model,
                                }
                            } else {
                                ProviderTestResult {
                                    ok: true,
                                    status,
                                    latency_ms: started.elapsed().as_millis() as u64,
                                    message: format!("model {mid} responded (HTTP {status})"),
                                    resolved_proxy: "system".to_string(),
                                    model_id: echoed_model,
                                }
                            }
                        } else {
                            let msg = extract_upstream_error_details(&err_buf)
                                .map(|(m, _, _)| m)
                                .or_else(|| stream_err.map(|(_, m)| m))
                                .unwrap_or_else(|| format!("upstream returned HTTP {status}"));
                            ProviderTestResult {
                                ok: false,
                                status,
                                latency_ms: started.elapsed().as_millis() as u64,
                                message: msg,
                                resolved_proxy: "system".to_string(),
                                model_id: echoed_model,
                            }
                        }
                    }
                    Some(Ok(pica_plugin::PluginHttpStreamEvent::Error {
                        message,
                        status_code,
                    })) => ProviderTestResult {
                        ok: false,
                        status: status_code.unwrap_or(502),
                        latency_ms: started.elapsed().as_millis() as u64,
                        message,
                        resolved_proxy: "system".to_string(),
                        model_id: echoed_model,
                    },
                    Some(Err(err)) => ProviderTestResult {
                        ok: false,
                        status: 502,
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: err.to_string(),
                        resolved_proxy: "system".to_string(),
                        model_id: echoed_model,
                    },
                    _ => ProviderTestResult {
                        ok: false,
                        status: 502,
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: "plugin http.fetch ended without head frame".to_string(),
                        resolved_proxy: "system".to_string(),
                        model_id: echoed_model,
                    },
                },
                Err(err) => ProviderTestResult {
                    ok: false,
                    status: 503,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: format!("plugin model probe failed: {err}"),
                    resolved_proxy: "system".to_string(),
                    model_id: echoed_model,
                },
            };
        }

        let req = pica_plugin::PluginChatRequest {
            provider_id: provider.id.clone(),
            model: target_model,
            messages: vec![pica_plugin::PluginChatMessage {
                role: "user".to_string(),
                content: json!("hi"),
            }],
            system: None,
            max_tokens: Some(16),
            temperature: None,
            stream: true,
            tools: Vec::new(),
            ..Default::default()
        };
        return match state
            .plugins
            .send_chat_stream_with_timeout(&entry, &req, Duration::from_secs(20))
            .await
        {
            Ok(mut rx) => {
                let mut got_ok = false;
                let mut err_out: Option<(u16, String)> = None;
                while let Some(ev) = rx.recv().await {
                    match ev {
                        Ok(pica_plugin::PluginStreamEvent::Error {
                            message,
                            status_code,
                        }) => {
                            err_out = Some((status_code.unwrap_or(502), message));
                            break;
                        }
                        Ok(
                            pica_plugin::PluginStreamEvent::TextDelta { .. }
                            | pica_plugin::PluginStreamEvent::ThinkingDelta { .. }
                            | pica_plugin::PluginStreamEvent::ToolCall { .. },
                        ) => {
                            got_ok = true;
                        }
                        Ok(pica_plugin::PluginStreamEvent::Done { .. }) => {
                            got_ok = true;
                            break;
                        }
                        Ok(_) => {}
                        Err(err) => {
                            err_out = Some((502, err.to_string()));
                            break;
                        }
                    }
                }
                if let Some((status, msg)) = err_out {
                    ProviderTestResult {
                        ok: false,
                        status,
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: msg,
                        resolved_proxy: "system".to_string(),
                        model_id: echoed_model,
                    }
                } else if got_ok {
                    ProviderTestResult {
                        ok: true,
                        status: 200,
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: format!("model {mid} responded (HTTP 200)"),
                        resolved_proxy: "system".to_string(),
                        model_id: echoed_model,
                    }
                } else {
                    ProviderTestResult {
                        ok: false,
                        status: 502,
                        latency_ms: started.elapsed().as_millis() as u64,
                        message: "plugin stream ended without output".to_string(),
                        resolved_proxy: "system".to_string(),
                        model_id: echoed_model,
                    }
                }
            }
            Err(err) => ProviderTestResult {
                ok: false,
                status: 503,
                latency_ms: started.elapsed().as_millis() as u64,
                message: format!("plugin model probe failed: {err}"),
                resolved_proxy: "system".to_string(),
                model_id: echoed_model,
            },
        };
    }

    ProviderTestResult {
        ok: true,
        status: 200,
        latency_ms: started.elapsed().as_millis() as u64,
        message: format!("plugin {} v{} verified", manifest.id, manifest.version),
        resolved_proxy: "system".to_string(),
        model_id: None,
    }
}

async fn test_http_provider(
    state: &GatewayState,
    provider: &ProviderConfig,
    key_entry: Option<&ProviderKeyEntry>,
    api_key: Option<Zeroizing<String>>,
    global_default_proxy: Option<&str>,
    model_id: Option<&str>,
    upstream_id: Option<&str>,
) -> ProviderTestResult {
    let started = Instant::now();
    let echoed_model = model_id.map(str::to_string);

    let key_proxy_mode = key_entry
        .map(|k| k.proxy_mode.clone())
        .unwrap_or_default();
    let resolved_proxy = resolve_proxy(
        &key_proxy_mode,
        &provider.proxy_mode,
        provider.proxy.as_deref(),
        global_default_proxy,
    );
    let resolved_proxy_label = resolved_proxy.as_str().to_string();
    let proxy_hint = resolved_proxy.custom_url().map(str::to_string);

    if provider.kind == ProviderKind::ApiKey && api_key.is_none() {
        return ProviderTestResult {
            ok: false,
            status: 401,
            latency_ms: started.elapsed().as_millis() as u64,
            message: "missing API key in secret store".to_string(),
            resolved_proxy: resolved_proxy_label,
            model_id: echoed_model,
        };
    }

    let timeout_secs = if model_id.is_some() {
        provider.timeout_secs.unwrap_or(20).clamp(5, 30)
    } else {
        provider.timeout_secs.unwrap_or(10).max(1)
    };
    let http = match state.http_client(&resolved_proxy, timeout_secs) {
        Ok(c) => c,
        Err(err) => {
            return ProviderTestResult {
                ok: false,
                status: 0,
                latency_ms: started.elapsed().as_millis() as u64,
                message: sanitize_proxy_text(err.message(), proxy_hint.as_deref()),
                resolved_proxy: resolved_proxy_label,
                model_id: echoed_model,
            };
        }
    };

    let probe = probe_http_provider(
        &http,
        provider,
        api_key.as_deref().map(String::as_str),
        model_id,
        upstream_id,
        proxy_hint.as_deref(),
    )
    .await;

    ProviderTestResult {
        ok: probe.ok,
        status: probe.status.unwrap_or(0),
        latency_ms: probe.latency_ms,
        message: probe.message,
        resolved_proxy: resolved_proxy_label,
        model_id: probe.model_tested,
    }
}
