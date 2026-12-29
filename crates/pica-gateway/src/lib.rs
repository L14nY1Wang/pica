//! Local HTTP/SSE LLM gateway and management API server for `pica`.

pub mod api;
pub mod auth_guard;
pub mod error;
pub mod icon;
pub mod models;
pub mod proxy;
pub mod quota_cards;
pub mod server;
pub mod state;
pub mod transport;
pub mod ui;

pub use auth_guard::{
    enforce_client_budget, enforce_client_model_access, extract_token, guard_middleware,
    is_origin_allowed,
};
pub use error::{gateway_error_for_protocol, GatewayError};
pub use icon::{
    delete_cached_icon, derive_candidate_origins, get_or_fetch_provider_icon, icon_cache_path,
    is_blocked_hostname, is_public_ip, normalize_and_validate_icon_url, ProviderIconResponse,
};
pub use models::{
    fetch_upstream_models, fetch_upstream_models_with_global_proxy, merge_fetched_models,
    models_probe_url, FetchedModel,
};
pub use quota_cards::{
    fetch_all_quota_cards, QuotaBalancePart, QuotaCard, QuotaCardCache, QuotaCardsResponse,
    QuotaWindowCard,
};
pub use server::{build_router, serve, ServeExit};
pub use state::{
    build_gateway_endpoint_with_listener, build_redactor_slot, catalog_models_from_config,
    gateway_base_url, normalize_local_host, GatewayState, RedactorSlot,
};
pub use transport::{
    apply_protocol_auth, build_no_redirect_http_client, probe_http_provider, sanitize_proxy_text,
    HttpProviderProbeResult,
};
