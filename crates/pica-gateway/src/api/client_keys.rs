//! Scoped client key & local admin key management (`/api/client-keys`).

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::{Extension, Path, State};
use axum::Json;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use pica_core::{
    rotate_client_key, AuthPrincipal, ClientKeyConfig, ClientKeySpec, ClientKeyUsageSnapshot,
    CoreError, LocalAuthManager,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::api::{clean_string_list, deserialize_double_option, sync_wired_agents_for_state};
use crate::error::GatewayError;
use crate::state::read_file_signature;
use crate::GatewayState;

#[derive(Debug, Serialize)]
pub struct ClientKeyWithUsage {
    #[serde(flatten)]
    pub config: ClientKeyConfig,
    pub usage: ClientKeyUsageSnapshot,
    pub can_reveal: bool,
}

#[derive(Debug, Serialize)]
pub struct ClientKeyRevealed {
    pub id: String,
    pub raw_key: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateClientKeyRequest {
    pub name: String,
    #[serde(default)]
    pub daily_budget_usd: Option<f64>,
    #[serde(default)]
    pub monthly_budget_usd: Option<f64>,
    #[serde(default)]
    pub daily_token_limit: Option<u64>,
    #[serde(default)]
    pub monthly_token_limit: Option<u64>,
    #[serde(default)]
    pub rpm_limit: Option<u32>,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub allowed_providers: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateClientKeyRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub daily_budget_usd: Option<Option<f64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub monthly_budget_usd: Option<Option<f64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub daily_token_limit: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub monthly_token_limit: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub rpm_limit: Option<Option<u32>>,
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_providers: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub expires_at: Option<Option<DateTime<Utc>>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub notes: Option<Option<String>>,
}

#[derive(Debug, Serialize)]
pub struct ClientKeyCreated {
    pub raw_key: String,
    pub config: ClientKeyConfig,
}

#[derive(Debug, Serialize)]
pub struct LocalKeyRotated {
    pub raw_key: String,
}

fn client_key_secret_ref(id: &str) -> String {
    format!("client_key:{id}")
}

fn validate_optional_budget(field: &str, val: Option<f64>) -> Result<(), GatewayError> {
    if let Some(v) = val {
        if !v.is_finite() || v < 0.0 {
            return Err(GatewayError::BadRequest(format!(
                "{field} must be a finite non-negative number"
            )));
        }
    }
    Ok(())
}

/// `GET /api/client-keys`
pub async fn list_client_keys(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<Vec<ClientKeyWithUsage>>, GatewayError> {
    let keys = state.config_snapshot().client_keys.clone();
    let secrets = Arc::clone(&state.secrets);
    let db = Arc::clone(&state.db);
    let now = Utc::now();
    let day_since = now - ChronoDuration::days(1);
    let month_since = now - ChronoDuration::days(30);

    let out = tokio::task::spawn_blocking(move || {
        let stored_keys: HashSet<String> = secrets
            .list_keys()
            .unwrap_or_default()
            .into_iter()
            .collect();
        let mut items = Vec::with_capacity(keys.len());
        for config in keys {
            let usage = db.client_key_usage_snapshot(&config.id, day_since, month_since)?;
            let can_reveal = stored_keys.contains(&client_key_secret_ref(&config.id));
            items.push(ClientKeyWithUsage {
                config,
                usage,
                can_reveal,
            });
        }
        Ok::<_, CoreError>(items)
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("client keys query task failed: {e}")))??;

    Ok(Json(out))
}

/// `GET /api/client-keys/{id}/reveal` (LocalAdmin only)
pub async fn reveal_client_key(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<ClientKeyRevealed>, GatewayError> {
    let exists = state.config_snapshot().find_client_key(&id).is_some();
    if !exists {
        return Err(GatewayError::NotFound(format!("client key not found: {id}")));
    }
    let raw = state
        .get_secret_async(client_key_secret_ref(&id))
        .await?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            GatewayError::NotFound(
                "该旧密钥创建于升级前未保存原文，请点击「轮换」生成新密钥后即可随时复制".to_string(),
            )
        })?;
    Ok(Json(ClientKeyRevealed {
        id,
        raw_key: raw.as_str().to_string(),
    }))
}

/// `POST /api/client-keys`
pub async fn create_client_key(
    State(state): State<Arc<GatewayState>>,
    Json(req): Json<CreateClientKeyRequest>,
) -> Result<Json<ClientKeyCreated>, GatewayError> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(GatewayError::BadRequest(
            "client key name must not be empty".to_string(),
        ));
    }
    validate_optional_budget("daily_budget_usd", req.daily_budget_usd)?;
    validate_optional_budget("monthly_budget_usd", req.monthly_budget_usd)?;

    let allowed_models = clean_string_list(req.allowed_models);
    let allowed_providers = clean_string_list(req.allowed_providers);
    let notes = req
        .notes
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (raw_key, cfg_key) = state.issue_scoped_client_key(ClientKeySpec {
        name,
        daily_budget_usd: req.daily_budget_usd,
        monthly_budget_usd: req.monthly_budget_usd,
        daily_token_limit: req.daily_token_limit,
        monthly_token_limit: req.monthly_token_limit,
        rpm_limit: req.rpm_limit,
        allowed_models,
        allowed_providers,
        expires_at: req.expires_at,
        notes,
    });

    let stored = cfg_key.clone();
    state
        .mutate_config_async(move |cfg| {
            cfg.upsert_client_key(stored);
            Ok(())
        })
        .await?;

    if let Err(err) = state
        .set_secret_async(client_key_secret_ref(&cfg_key.id), raw_key.clone())
        .await
    {
        tracing::warn!(
            client_key_id = %cfg_key.id,
            error = %err,
            "failed to store newly created client key in secret store for reveal"
        );
    }

    Ok(Json(ClientKeyCreated {
        raw_key: raw_key.as_str().to_string(),
        config: cfg_key,
    }))
}

/// `PATCH /api/client-keys/{id}`
pub async fn update_client_key(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateClientKeyRequest>,
) -> Result<Json<ClientKeyConfig>, GatewayError> {
    let has_any = req.name.is_some()
        || req.enabled.is_some()
        || req.daily_budget_usd.is_some()
        || req.monthly_budget_usd.is_some()
        || req.daily_token_limit.is_some()
        || req.monthly_token_limit.is_some()
        || req.rpm_limit.is_some()
        || req.allowed_models.is_some()
        || req.allowed_providers.is_some()
        || req.expires_at.is_some()
        || req.notes.is_some();
    if !has_any {
        return Err(GatewayError::BadRequest(
            "no fields provided to update".to_string(),
        ));
    }

    let next_name = match req.name {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err(GatewayError::BadRequest(
                    "client key name must not be empty".to_string(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    if let Some(daily) = req.daily_budget_usd {
        validate_optional_budget("daily_budget_usd", daily)?;
    }
    if let Some(monthly) = req.monthly_budget_usd {
        validate_optional_budget("monthly_budget_usd", monthly)?;
    }

    let next_allowed_models = req.allowed_models.map(clean_string_list);
    let next_allowed_providers = req.allowed_providers.map(clean_string_list);
    let next_notes = req.notes.map(|opt| {
        opt.map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    });

    let updated = state
        .mutate_config_async(move |cfg| {
            let key = cfg
                .client_keys
                .iter_mut()
                .find(|k| k.id == id)
                .ok_or_else(|| CoreError::NotFound(format!("client key not found: {id}")))?;
            if let Some(name) = next_name {
                key.name = name;
            }
            if let Some(enabled) = req.enabled {
                key.enabled = enabled;
            }
            if let Some(daily_budget_usd) = req.daily_budget_usd {
                key.daily_budget_usd = daily_budget_usd;
            }
            if let Some(monthly_budget_usd) = req.monthly_budget_usd {
                key.monthly_budget_usd = monthly_budget_usd;
            }
            if let Some(daily_token_limit) = req.daily_token_limit {
                key.daily_token_limit = daily_token_limit;
            }
            if let Some(monthly_token_limit) = req.monthly_token_limit {
                key.monthly_token_limit = monthly_token_limit;
            }
            if let Some(rpm_limit) = req.rpm_limit {
                key.rpm_limit = rpm_limit;
            }
            if let Some(allowed_models) = next_allowed_models {
                key.allowed_models = allowed_models;
            }
            if let Some(allowed_providers) = next_allowed_providers {
                key.allowed_providers = allowed_providers;
            }
            if let Some(expires_at) = req.expires_at {
                key.expires_at = expires_at;
            }
            if let Some(notes) = next_notes {
                key.notes = notes;
            }
            Ok(key.clone())
        })
        .await?;

    Ok(Json(updated))
}

/// `POST /api/client-keys/{id}/rotate`
pub async fn rotate_client_key_endpoint(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<ClientKeyCreated>, GatewayError> {
    let (raw_key, config) = state
        .mutate_config_async(move |cfg| {
            let key = cfg
                .client_keys
                .iter_mut()
                .find(|k| k.id == id)
                .ok_or_else(|| CoreError::NotFound(format!("client key not found: {id}")))?;
            let raw = rotate_client_key(key);
            Ok((raw, key.clone()))
        })
        .await?;

    let secret_ref = client_key_secret_ref(&config.id);
    if let Err(err) = state
        .set_secret_async(secret_ref.clone(), raw_key.clone())
        .await
    {
        tracing::warn!(
            client_key_id = %config.id,
            error = %err,
            "failed to store rotated client key in secret store; deleting stale reveal entry so revoked key is never exposed"
        );
        if let Err(del_err) = state.delete_secret_async(secret_ref).await {
            tracing::warn!(
                client_key_id = %config.id,
                error = %del_err,
                "failed to clean up stale client key reveal entry after vault write failure"
            );
        }
    }

    Ok(Json(ClientKeyCreated {
        raw_key: raw_key.as_str().to_string(),
        config,
    }))
}

/// `POST /api/client-keys/local/rotate` (LocalAdmin only)
pub async fn rotate_local_key_endpoint(
    State(state): State<Arc<GatewayState>>,
    Extension(principal): Extension<Option<AuthPrincipal>>,
) -> Result<Json<LocalKeyRotated>, GatewayError> {
    if matches!(principal, Some(AuthPrincipal::ClientKey { .. })) {
        return Err(GatewayError::Forbidden(
            "rotating local admin key requires local admin privileges".to_string(),
        ));
    }
    let paths = state.paths.clone();
    let (new_auth, key_sig) = tokio::task::spawn_blocking(move || {
        let auth = LocalAuthManager::rotate_local_key(&paths)?;
        let sig = read_file_signature(&paths.local_key_file());
        Ok::<_, CoreError>((auth, sig))
    })
    .await
    .map_err(|e| {
        GatewayError::ServiceUnavailable(format!("local key rotation task failed: {e}"))
    })??;

    let raw_key = Zeroizing::new(new_auth.local_key().to_string());
    state.replace_auth_with_sig(new_auth, key_sig);
    sync_wired_agents_for_state(&state).await;
    Ok(Json(LocalKeyRotated {
        raw_key: raw_key.as_str().to_string(),
    }))
}

/// `DELETE /api/client-keys/{id}`
pub async fn delete_client_key(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, GatewayError> {
    let id_for_cfg = id.clone();
    let removed = state
        .mutate_config_async(move |cfg| Ok(cfg.remove_client_key(&id_for_cfg)))
        .await?;
    if !removed {
        return Err(GatewayError::NotFound(format!("client key not found: {id}")));
    }
    let _ = state.delete_secret_async(client_key_secret_ref(&id)).await;
    Ok(Json(json!({ "ok": true })))
}
