//! Management JSON API handlers, split by domain.

pub mod agents;
pub mod client_keys;
pub mod groups;
pub mod plugins;
pub mod providers;
pub mod system;
pub mod usage;

use pica_agents::AgentRegistry;
use serde::Deserialize;

use crate::GatewayState;

pub use agents::{
    apply_profile, capture_profile, create_declarative_agent, delete_declarative_agent,
    delete_profile, disconnect_agent, list_agents, list_declarative_agents, list_profiles,
    sync_agents, update_declarative_agent, wire_agent, AgentsSyncResponse, CaptureProfileRequest,
    DeclarativeManifestRequest, WireAgentRequest,
};
pub use client_keys::{
    create_client_key, delete_client_key, list_client_keys, reveal_client_key,
    rotate_client_key_endpoint, rotate_local_key_endpoint, update_client_key, ClientKeyCreated,
    ClientKeyRevealed, ClientKeyWithUsage, CreateClientKeyRequest, LocalKeyRotated,
    UpdateClientKeyRequest,
};
pub use groups::{delete_group, list_groups, save_group};
pub use plugins::{
    create_plugin, delete_plugin, list_plugins, login_plugin, plugin_models, probe_plugin,
    refresh_plugin_quotas, update_plugin, PluginLoginResponse, PluginModelsResponse,
    PluginProbeResponse, PluginQuotasResponse, UpdatePluginRequest,
};
pub use providers::{
    create_provider, delete_provider, delete_provider_icon, fetch_provider_icon,
    fetch_provider_models, get_provider_icon, list_providers, test_provider, update_provider,
    CreateProviderRequest, FetchModelsResponse, FetchProviderIconRequest, ProviderKeyStatus,
    ProviderTestResult, ProviderWithStatus, TestProviderRequest, UpdateProviderRequest,
};
pub use system::{
    doctor, get_redact, health, match_catalog_models, overview, presets, reload_config,
    restart_server, routing_live, test_redact, update_gateway, update_redact, DoctorCheck,
    DoctorResponse, GatewayInfo, HealthResponse, MatchCatalogRequest, MatchCatalogResponse,
    OverviewResponse, RedactQuery, RedactResponse, RedactTestRequest, RedactTestResponse,
    ReloadResponse, RestartResponse, RoutingLiveResponse, UpdateGatewayRequest,
};
pub use usage::{
    export_usage, get_quota_cards, get_quotas, get_request_redactions, get_usage, prune_usage,
    refresh_quota_cards, sync_local_usage, RefreshQuotaCardsRequest, SyncLocalUsageResponse,
    UsageExportQuery, UsagePruneRequest, UsagePruneResponse, UsageQuery, UsageResponse,
};

pub(crate) fn deserialize_double_option<'de, T, D>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

pub(crate) fn clean_string_list(items: Vec<String>) -> Vec<String> {
    items
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Offloads best-effort synchronization of wired coding agents to `spawn_blocking`.
pub(crate) async fn sync_wired_agents_for_state(state: &GatewayState) {
    let endpoint = state.build_gateway_endpoint();
    let paths = state.paths.clone();
    let home_dir = state.home_dir.clone();
    let res = tokio::task::spawn_blocking(move || {
        let reg = match AgentRegistry::new(&paths) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "auto agent sync skipped: failed to load agent registry"
                );
                return;
            }
        };
        if let Err(err) = reg.sync_wired_catalogs(&home_dir, &paths, &endpoint) {
            tracing::warn!(error = %err, "best-effort wired agent catalog sync failed");
        }
    })
    .await;
    if let Err(err) = res {
        tracing::warn!(error = %err, "auto agent sync task panicked or was cancelled");
    }
}
