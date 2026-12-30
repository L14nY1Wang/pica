use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, patch, post, put};
use axum::{middleware, Router};
use pica_core::Result as CoreResult;

use crate::auth_guard::guard_middleware;
use crate::{api, proxy, ui, GatewayState};

const MAX_PROXY_BODY_BYTES: usize = 32 * 1024 * 1024;
const HOT_RELOAD_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const STICKY_AFFINITY_FLUSH_INTERVAL: Duration = Duration::from_secs(30);
const PLUGIN_MAINTENANCE_INITIAL_DELAY: Duration = Duration::from_secs(20);
const PLUGIN_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(3600);
const RESTART_GRACEFUL_DRAIN_CAP: Duration = Duration::from_secs(4);

/// Indicates why [`serve`] exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeExit {
    /// Normal graceful shutdown (SIGINT / SIGTERM).
    Shutdown,
    /// Graceful shutdown initiated by an authenticated `POST /api/restart`.
    Restart,
}

/// Builds the complete Axum HTTP router with management API, multi-protocol proxy
/// endpoints, embedded Web Console, and global security guard middleware.
pub fn build_router(state: Arc<GatewayState>) -> Router {
    let proxy_routes = Router::new()
        .route("/v1/chat/completions", post(proxy::openai_chat_completions))
        .route("/v1/responses", post(proxy::openai_responses))
        .route("/v1/messages", post(proxy::anthropic_messages))
        .route("/v1beta/models/{*rest}", post(proxy::gemini_generate))
        .route("/v1/models", get(proxy::list_models))
        .layer(DefaultBodyLimit::max(MAX_PROXY_BODY_BYTES));

    Router::new()
        // Management JSON API
        .route("/api/health", get(api::health))
        .route("/api/reload", post(api::reload_config))
        .route("/api/restart", post(api::restart_server))
        .route("/api/overview", get(api::overview))
        .route("/api/routing/live", get(api::routing_live))
        .route("/api/doctor", get(api::doctor))
        .route("/api/config/export", get(api::system::export_config))
        .route("/api/config/import", post(api::system::import_config))
        .route("/api/gateway", put(api::update_gateway))
        .route("/api/presets", get(api::presets))
        .route("/api/catalog/match", post(api::match_catalog_models))
        .route(
            "/api/providers",
            get(api::list_providers).post(api::create_provider),
        )
        .route(
            "/api/providers/{id}",
            put(api::update_provider).delete(api::delete_provider),
        )
        .route(
            "/api/providers/{id}/fetch-models",
            post(api::fetch_provider_models),
        )
        .route(
            "/api/providers/{id}/icon",
            get(api::get_provider_icon).delete(api::delete_provider_icon),
        )
        .route(
            "/api/providers/{id}/fetch-icon",
            post(api::fetch_provider_icon),
        )
        .route("/api/providers/{id}/test", post(api::test_provider))
        .route("/api/groups", get(api::list_groups).post(api::save_group))
        .route("/api/groups/{id}", delete(api::delete_group))
        .route("/api/agents", get(api::list_agents))
        .route("/api/agents/sync", post(api::sync_agents))
        .route(
            "/api/agents/declarative",
            get(api::list_declarative_agents).post(api::create_declarative_agent),
        )
        .route(
            "/api/agents/declarative/{id}",
            put(api::update_declarative_agent).delete(api::delete_declarative_agent),
        )
        .route("/api/agents/{id}/wire", post(api::wire_agent))
        .route("/api/agents/{id}/disconnect", post(api::disconnect_agent))
        .route("/api/profiles", get(api::list_profiles))
        .route("/api/profiles/capture", post(api::capture_profile))
        .route("/api/profiles/{name}", delete(api::delete_profile))
        .route("/api/profiles/{name}/apply", post(api::apply_profile))
        .route(
            "/api/redact",
            get(api::get_redact).put(api::update_redact),
        )
        .route("/api/redact/test", post(api::test_redact))
        .route("/api/usage", get(api::get_usage))
        .route("/api/usage/sync-local", post(api::sync_local_usage))
        .route("/api/usage/export", get(api::export_usage))
        .route("/api/usage/prune", post(api::prune_usage))
        .route(
            "/api/usage/requests/{id}/redactions",
            get(api::get_request_redactions),
        )
        .route("/api/quotas", get(api::get_quotas))
        .route("/api/quotas/cards", get(api::get_quota_cards))
        .route("/api/quotas/cards/refresh", post(api::refresh_quota_cards))
        .route(
            "/api/client-keys",
            get(api::list_client_keys).post(api::create_client_key),
        )
        .route(
            "/api/client-keys/local/rotate",
            post(api::rotate_local_key_endpoint),
        )
        .route(
            "/api/client-keys/{id}",
            patch(api::update_client_key).delete(api::delete_client_key),
        )
        .route(
            "/api/client-keys/{id}/reveal",
            get(api::reveal_client_key),
        )
        .route(
            "/api/client-keys/{id}/rotate",
            post(api::rotate_client_key_endpoint),
        )
        .route(
            "/api/plugins",
            get(api::list_plugins).post(api::create_plugin),
        )
        .route(
            "/api/plugins/{id}",
            patch(api::update_plugin).delete(api::delete_plugin),
        )
        .route("/api/plugins/{id}/probe", post(api::probe_plugin))
        .route("/api/plugins/{id}/login", post(api::login_plugin))
        .route(
            "/api/plugins/{id}/refresh-quotas",
            post(api::refresh_plugin_quotas),
        )
        .route("/api/plugins/{id}/models", post(api::plugin_models))
        // Multi-protocol streaming LLM proxy endpoints (32 MiB body cap)
        .merge(proxy_routes)
        // Embedded Web Console with SPA fallback
        .fallback(ui::serve_static)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            guard_middleware,
        ))
        .with_state(state)
}

/// Binds the TCP listener and serves the gateway with graceful SIGINT / SIGTERM / API restart
/// shutdown, peer `ConnectInfo<SocketAddr>` extraction, and background hot-reload polling.
pub async fn serve(state: Arc<GatewayState>, host: &str, port: u16) -> CoreResult<ServeExit> {
    let bind_host = host.trim().trim_start_matches('[').trim_end_matches(']');
    let listener = tokio::net::TcpListener::bind((bind_host, port)).await?;
    let local_addr = listener.local_addr()?;
    state.set_runtime_listener(host.trim(), local_addr.port());
    tracing::info!(addr = %local_addr, "pica gateway listening");

    let watch_state = Arc::clone(&state);
    let watch_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(HOT_RELOAD_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume immediate first tick so startup does not re-read files just loaded.
        interval.tick().await;
        loop {
            interval.tick().await;
            if watch_state.has_disk_changes_async().await {
                match watch_state.reload_from_disk_async().await {
                    Ok(true) => tracing::info!("hot-reloaded gateway configuration from disk"),
                    Ok(false) => {}
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "background hot-reload from disk failed; keeping active configuration"
                        );
                    }
                }
            }
        }
    });

    let local_sync_state = Arc::clone(&state);
    let local_sync_handle = tokio::spawn(async move {
        match local_sync_state.sync_local_sessions_now().await {
            Ok(report) => {
                tracing::info!(
                    discovered_files = report.discovered_files,
                    scanned_files = report.scanned_files,
                    skipped_unchanged = report.skipped_unchanged,
                    deleted_files = report.deleted_files,
                    calls_upserted = report.calls_upserted,
                    duration_ms = report.duration_ms,
                    "initial local session usage sync completed"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "initial local session usage sync failed"
                );
            }
        }
    });

    let startup_plugin_state = Arc::clone(&state);
    let startup_plugin_handle = tokio::spawn(async move {
        let entries: Vec<_> = startup_plugin_state
            .config_snapshot()
            .plugins
            .iter()
            .filter(|p| p.enabled)
            .cloned()
            .collect();
        for entry in entries {
            if let Err(err) = startup_plugin_state.plugins.auth_status(&entry).await {
                tracing::debug!(
                    plugin = %entry.id,
                    error = %err,
                    "initial plugin runtime warmup skipped"
                );
            }
        }
    });

    let affinity_state = Arc::clone(&state);
    let affinity_stop = Arc::new(tokio::sync::Notify::new());
    let affinity_stop_rx = Arc::clone(&affinity_stop);
    let affinity_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(STICKY_AFFINITY_FLUSH_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                biased;
                _ = affinity_stop_rx.notified() => break,
                _ = interval.tick() => {}
            }
            if let Err(err) = affinity_state.flush_sticky_affinity_async().await {
                tracing::warn!(error = %err, "periodic sticky affinity flush failed");
            }
        }
    });

    let maintenance_state = Arc::clone(&state);
    let maintenance_handle = tokio::spawn(async move {
        tokio::time::sleep(PLUGIN_MAINTENANCE_INITIAL_DELAY).await;
        let mut interval = tokio::time::interval(PLUGIN_MAINTENANCE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            run_usage_retention_prune(&maintenance_state).await;

            // Refresh quotas only for configured, enabled plugin and coding-plan providers.
            crate::quota_cards::refresh_configured_quota_signals(&maintenance_state).await;

            // Keep companion runtime plugins (no direct provider bindings) warm via auth.status.
            let companion_plugins: Vec<_> = maintenance_state
                .config_snapshot()
                .plugins
                .iter()
                .filter(|p| p.enabled && p.providers.is_empty())
                .cloned()
                .collect();
            for entry in companion_plugins {
                if let Err(err) = maintenance_state.plugins.auth_status(&entry).await {
                    tracing::debug!(
                        plugin = %entry.id,
                        error = %err,
                        "periodic companion plugin runtime keepalive skipped"
                    );
                }
            }
        }
    });

    let shutdown_state = Arc::clone(&state);
    let drain_state = Arc::clone(&state);
    let exit_state = Arc::clone(&state);
    let app = build_router(state);
    let shutdown_fut = async move {
        tokio::select! {
            _ = shutdown_signal() => {}
            _ = shutdown_state.wait_restart() => {
                tracing::info!("received API restart request, initiating graceful shutdown");
            }
        }
    };
    let serve_fut = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_fut);

    let serve_res = tokio::select! {
        res = serve_fut => Some(res),
        _ = async move {
            drain_state.wait_restart().await;
            tokio::time::sleep(RESTART_GRACEFUL_DRAIN_CAP).await;
        } => {
            tracing::warn!(
                timeout_secs = RESTART_GRACEFUL_DRAIN_CAP.as_secs(),
                "graceful drain timed out during restart; forcing listener shutdown"
            );
            None
        }
    };

    watch_handle.abort();
    local_sync_handle.abort();
    startup_plugin_handle.abort();
    maintenance_handle.abort();
    affinity_stop.notify_one();
    let _ = affinity_handle.await;
    if let Err(err) = exit_state.flush_sticky_affinity_async().await {
        tracing::warn!(error = %err, "shutdown sticky affinity flush failed");
    }
    if let Some(res) = serve_res {
        res?;
    }
    Ok(if exit_state.is_restart_requested() {
        ServeExit::Restart
    } else {
        ServeExit::Shutdown
    })
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            tracing::info!("received Ctrl-C, initiating graceful shutdown");
        }
        _ = terminate => {
            tracing::info!("received SIGTERM, initiating graceful shutdown");
        }
    }
}

/// Enforces configured `gateway.usage_retention_days` by pruning expired rows off the Tokio
/// worker via `spawn_blocking`. Returns `Some(deleted)` when pruning executed.
pub(crate) async fn run_usage_retention_prune(state: &GatewayState) -> Option<u64> {
    let retention_days = state
        .config_snapshot()
        .gateway
        .usage_retention_days
        .filter(|&d| d > 0)?;
    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || db.prune_older_than(retention_days)).await {
        Ok(Ok(deleted)) => {
            if deleted > 0 {
                tracing::info!(
                    retention_days,
                    deleted,
                    "periodic usage retention prune completed"
                );
            }
            Some(deleted)
        }
        Ok(Err(err)) => {
            tracing::warn!(
                retention_days,
                error = %err,
                "periodic usage retention prune failed"
            );
            None
        }
        Err(err) => {
            tracing::warn!(
                retention_days,
                error = %err,
                "periodic usage retention prune task failed"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use pica_core::{
        AppConfig, AppPaths, LocalAuthManager, MemorySecretStore, UsageDb, UsageRecord,
    };

    #[tokio::test]
    async fn usage_retention_prune_enforces_configured_days() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("home");

        let mut cfg = AppConfig::default();
        cfg.gateway.usage_retention_days = Some(30);
        let db = Arc::new(UsageDb::open_in_memory().expect("db"));
        let now = Utc::now();

        for (id, age_days) in [("old-rec", 45i64), ("fresh-rec", 2i64)] {
            db.record_request(&UsageRecord {
                id: id.to_string(),
                ts: now - ChronoDuration::days(age_days),
                client_key_id: None,
                provider_id: "openai".to_string(),
                model_id: "gpt-4o".to_string(),
                group_id: None,
                protocol: "openai_chat".to_string(),
                status_code: 200,
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.001,
                latency_ms: 50,
                ttft_ms: None,
                redacted_count: 0,
                streamed: false,
                error_kind: None,
                agent_id: None,
                source: Some("gateway".to_string()),
            })
            .expect("insert");
        }

        let state = GatewayState::new_custom(
            paths,
            home,
            cfg,
            Arc::new(MemorySecretStore::new()),
            Arc::new(
                LocalAuthManager::from_key("pica-local-test-key-0123456789abcdef").expect("auth"),
            ),
            Arc::clone(&db),
        )
        .expect("state");

        let deleted = run_usage_retention_prune(&state).await;
        assert_eq!(deleted, Some(1));
        let remaining = db.recent_requests(10).expect("recent");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "fresh-rec");
    }

    #[tokio::test]
    async fn api_restart_requires_local_admin_and_exits_serve_with_restart() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("home");

        let mut cfg = AppConfig::default();
        cfg.gateway.host = "127.0.0.1".to_string();
        cfg.gateway.port = 0;
        cfg.gateway.require_local_auth = true;
        let admin_key = "pica-local-test-key-0123456789abcdef";
        let auth = Arc::new(LocalAuthManager::from_key(admin_key).expect("auth"));
        let (client_raw, client_cfg) = auth.issue_client_key("scoped-client", None, None, None);
        cfg.client_keys.push(client_cfg);

        let db = Arc::new(UsageDb::open_in_memory().expect("db"));
        let state = GatewayState::new_custom(
            paths,
            home,
            cfg,
            Arc::new(MemorySecretStore::new()),
            auth,
            db,
        )
        .expect("state");
        let expected_instance = state.instance_id.clone();

        // Bind ephemeral port via serve() so we exercise the real graceful restart signal.
        let probe_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("probe bind");
        let port = probe_listener.local_addr().expect("addr").port();
        drop(probe_listener);

        let serve_state = Arc::clone(&state);
        let serve_task = tokio::spawn(async move { serve(serve_state, "127.0.0.1", port).await });

        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let base = format!("http://127.0.0.1:{port}");

        // Wait until listener is ready and exposes instance_id on /api/health.
        let mut health_json: serde_json::Value = serde_json::Value::Null;
        for _ in 0..40 {
            if let Ok(resp) = client.get(format!("{base}/api/health")).send().await {
                if resp.status().is_success() {
                    health_json = resp.json().await.expect("health json");
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(health_json["ok"], true);
        assert_eq!(health_json["instance_id"], expected_instance);

        // Unauthenticated POST /api/restart must be rejected (401).
        let unauth = client
            .post(format!("{base}/api/restart"))
            .send()
            .await
            .expect("unauth req");
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Scoped client key must be rejected (403).
        let client_resp = client
            .post(format!("{base}/api/restart"))
            .bearer_auth(client_raw.as_str())
            .send()
            .await
            .expect("client req");
        assert_eq!(client_resp.status(), reqwest::StatusCode::FORBIDDEN);
        assert!(!state.is_restart_requested());

        // LocalAdmin POST /api/restart must return 200 and exit serve() with ServeExit::Restart.
        let admin_resp = client
            .post(format!("{base}/api/restart"))
            .bearer_auth(admin_key)
            .send()
            .await
            .expect("admin req");
        assert_eq!(admin_resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = admin_resp.json().await.expect("restart json");
        assert_eq!(body["restarting"], true);
        assert_eq!(body["instance_id"], expected_instance);
        assert_eq!(body["runtime_port"], port);

        let exit = tokio::time::timeout(Duration::from_secs(5), serve_task)
            .await
            .expect("serve exited timely")
            .expect("serve task joined")
            .expect("serve returned ok");
        assert_eq!(exit, ServeExit::Restart);
    }
}
