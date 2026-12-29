//! Usage analytics, local session sync, CSV/JSON export, retention prune, and quota card endpoints.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use pica_core::{
    render_usage_csv, CoreError, LocalSessionSyncReport, QuotaSignal, RedactionEventRecord,
    UsageBucket, UsageFilter, UsageRecord, UsageScope, UsageSummary,
};
use serde::{Deserialize, Serialize};

use crate::error::GatewayError;
use crate::GatewayState;

const LOCAL_SYNC_STALE_INTERVAL: Duration = Duration::from_secs(20);

#[derive(Debug, Default, Deserialize)]
pub struct UsageQuery {
    #[serde(default)]
    pub hours: Option<u32>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub client_key: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UsageExportQuery {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub hours: Option<u32>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub client_key: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SyncLocalUsageResponse {
    pub report: LocalSessionSyncReport,
    pub scanned_files: u64,
    pub last_scan_at: Option<DateTime<Utc>>,
    pub agents_detected: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct UsagePruneRequest {
    pub days: u32,
}

#[derive(Debug, Serialize)]
pub struct UsagePruneResponse {
    pub deleted: u64,
}

#[derive(Debug, Serialize)]
pub struct UsageResponse {
    pub summary: UsageSummary,
    pub series: Vec<UsageBucket>,
    pub recent_requests: Vec<UsageRecord>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RefreshQuotaCardsRequest {
    #[serde(default)]
    pub card_id: Option<String>,
}

/// `GET /api/usage?hours=168&source=all|gateway|local&provider=...&model=...&group=...&client_key=...&agent=...`
pub async fn get_usage(
    State(state): State<Arc<GatewayState>>,
    Query(query): Query<UsageQuery>,
) -> Result<Json<UsageResponse>, GatewayError> {
    let scope = parse_usage_scope(query.source.as_deref())?;
    // Trigger background refresh when stale without blocking the HTTP response.
    if scope != UsageScope::Gateway {
        let _ = state.trigger_local_session_sync_if_stale(LOCAL_SYNC_STALE_INTERVAL);
    }

    let requested_hours = query.hours.unwrap_or(168);
    let now = Utc::now();
    let since = usage_since_from_hours(requested_hours, now);
    let bucket_hours = if requested_hours != 0 && requested_hours <= 48 {
        1
    } else {
        24
    };
    let filter = build_usage_filter(
        query.provider,
        query.model,
        query.group,
        query.client_key,
        query.agent,
    );

    let db = Arc::clone(&state.db);
    // Single-pass query: `UsageDb::usage_combined` natively handles `since == UNIX_EPOCH`.
    let combined = tokio::task::spawn_blocking(move || {
        db.usage_combined(since, bucket_hours, 100, scope, &filter)
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("usage query task failed: {e}")))??;

    Ok(Json(UsageResponse {
        summary: combined.summary,
        series: combined.series,
        recent_requests: combined.recent_requests,
    }))
}

/// `POST /api/usage/sync-local`
pub async fn sync_local_usage(
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<SyncLocalUsageResponse>, GatewayError> {
    let report = state.sync_local_sessions_now().await?;
    let db = Arc::clone(&state.db);
    let (scanned_files, last_scan_at, agents_detected) =
        tokio::task::spawn_blocking(move || db.local_session_scan_meta())
            .await
            .map_err(|e| {
                GatewayError::ServiceUnavailable(format!("local session meta task failed: {e}"))
            })??;
    Ok(Json(SyncLocalUsageResponse {
        report,
        scanned_files,
        last_scan_at,
        agents_detected,
    }))
}

/// `GET /api/usage/export?format=csv|json&source=all|gateway|local&hours=...&provider=...&model=...&group=...&client_key=...&agent=...`
pub async fn export_usage(
    State(state): State<Arc<GatewayState>>,
    Query(query): Query<UsageExportQuery>,
) -> Result<Response, GatewayError> {
    let format = query
        .format
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("json")
        .to_ascii_lowercase();
    if format != "csv" && format != "json" {
        return Err(GatewayError::BadRequest(format!(
            "unsupported export format '{format}'; expected 'csv' or 'json'"
        )));
    }

    let scope = parse_usage_scope(query.source.as_deref())?;
    if scope != UsageScope::Gateway {
        let _ = state.trigger_local_session_sync_if_stale(LOCAL_SYNC_STALE_INTERVAL);
    }

    let requested_hours = query.hours.unwrap_or(168);
    let since = usage_since_from_hours(requested_hours, Utc::now());
    let filter = build_usage_filter(
        query.provider,
        query.model,
        query.group,
        query.client_key,
        query.agent,
    );

    let db = Arc::clone(&state.db);
    let records = tokio::task::spawn_blocking(move || {
        Ok::<_, CoreError>(
            db.usage_combined(since, 24, 10_000, scope, &filter)?
                .recent_requests,
        )
    })
    .await
    .map_err(|e| GatewayError::ServiceUnavailable(format!("usage export task failed: {e}")))??;

    if format == "csv" {
        let csv_body = render_usage_csv(&records);
        let resp = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/csv; charset=utf-8")
            .header(
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"pica-usage.csv\"",
            )
            .body(axum::body::Body::from(csv_body))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        Ok(resp)
    } else {
        let json_bytes = serde_json::to_vec_pretty(&records).map_err(|e| {
            GatewayError::ServiceUnavailable(format!("failed serializing usage JSON: {e}"))
        })?;
        let resp = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
            .header(
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"pica-usage.json\"",
            )
            .body(axum::body::Body::from(json_bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        Ok(resp)
    }
}

/// `POST /api/usage/prune` (`{ "days": u32 }`)
pub async fn prune_usage(
    State(state): State<Arc<GatewayState>>,
    Json(req): Json<UsagePruneRequest>,
) -> Result<Json<UsagePruneResponse>, GatewayError> {
    let db = Arc::clone(&state.db);
    let days = req.days;
    let deleted = tokio::task::spawn_blocking(move || db.prune_older_than(days))
        .await
        .map_err(|e| GatewayError::ServiceUnavailable(format!("usage prune task failed: {e}")))??;
    Ok(Json(UsagePruneResponse { deleted }))
}

/// `GET /api/usage/requests/{id}/redactions`
pub async fn get_request_redactions(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Result<Json<Vec<RedactionEventRecord>>, GatewayError> {
    let db = Arc::clone(&state.db);
    let events = tokio::task::spawn_blocking(move || db.redaction_events_for_request(&id))
        .await
        .map_err(|e| {
            GatewayError::ServiceUnavailable(format!("request redactions task failed: {e}"))
        })??;
    Ok(Json(events))
}

/// `GET /api/quotas`
pub async fn get_quotas(State(state): State<Arc<GatewayState>>) -> Json<Vec<QuotaSignal>> {
    Json(state.router.snapshot_quotas())
}

/// `GET /api/quotas/cards`
pub async fn get_quota_cards(
    State(state): State<Arc<GatewayState>>,
) -> Json<crate::quota_cards::QuotaCardsResponse> {
    Json(state.quota_cards.get_or_refresh(&state, false, None).await)
}

/// `POST /api/quotas/cards/refresh`
pub async fn refresh_quota_cards(
    State(state): State<Arc<GatewayState>>,
    body: Option<Json<RefreshQuotaCardsRequest>>,
) -> Json<crate::quota_cards::QuotaCardsResponse> {
    let card_id = body.and_then(|Json(req)| req.card_id);
    Json(
        state
            .quota_cards
            .get_or_refresh(&state, true, card_id.as_deref())
            .await,
    )
}

// ---------- Helpers ----------

fn parse_usage_scope(raw: Option<&str>) -> Result<UsageScope, GatewayError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(UsageScope::All),
        Some(value) => UsageScope::parse(value).ok_or_else(|| {
            GatewayError::BadRequest(format!(
                "invalid source '{value}'; expected 'all', 'gateway', or 'local'"
            ))
        }),
    }
}

fn usage_since_from_hours(requested_hours: u32, now: DateTime<Utc>) -> DateTime<Utc> {
    if requested_hours == 0 {
        DateTime::<Utc>::UNIX_EPOCH
    } else {
        let clamped = requested_hours.clamp(1, 24 * 365 * 10);
        now - ChronoDuration::hours(i64::from(clamped))
    }
}

fn build_usage_filter(
    provider: Option<String>,
    model: Option<String>,
    group: Option<String>,
    client_key: Option<String>,
    agent: Option<String>,
) -> UsageFilter {
    let clean = |opt: Option<String>| opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    UsageFilter {
        provider_id: clean(provider),
        model_id: clean(model),
        group_id: clean(group),
        client_key_id: clean(client_key),
        agent_id: clean(agent),
    }
}
