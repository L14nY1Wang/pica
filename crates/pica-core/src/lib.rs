//! Core domain models, configuration, secret storage, local authentication,
//! SQLite usage/redaction auditing, and provider presets for `pica`.

pub mod auth;
pub mod catalog;
pub mod db;
pub mod doctor;
pub mod local_sessions;
pub mod presets;
pub mod secrets;

pub use pica_types::{error, paths, types};

pub use auth::{
    extract_bearer_token, hash_token, rotate_client_key, AuthPrincipal, ClientKeyIndex,
    ClientKeySpec, LocalAuthManager, TokenVerifyResult,
};
pub use catalog::{is_non_chat_model_id, lookup_catalog_model};
pub use db::{
    render_usage_csv, AgentUsageStat, ClientKeyUsageSnapshot, ClientKeyUsageStat,
    CombinedUsageResult, DailyCount, GroupUsageStat, LocalSessionCallRow, LocalSessionFileRow,
    ModelUsageStat, ProviderModelTokenTotals, ProviderUsageStat, RedactionSummary, SourceTotals,
    UsageBucket, UsageDb, UsageFilter, UsageRecord, UsageScope, UsageSourceBreakdown,
    UsageSummary,
};
pub use doctor::{
    run_core_doctor_checks, run_core_doctor_checks_with_verifiers, scan_json_for_secrets,
    DoctorCheckItem, DoctorStatus, PluginBinaryVerifier, RegexValidator,
};
pub use local_sessions::{
    discover_local_session_files, parse_local_session_file, resolve_call_cost,
    sync_local_sessions_into_db, DiscoveredSessionFile, LocalSessionSyncReport, ParsedLocalCall,
};
pub use pica_types::{
    default_failover_on_statuses, detect_lan_ipv4_addresses, ensure_dir_0700, is_loopback_host,
    lock_file_exclusive, lock_path_for, redact_proxy_url, resolve_proxy, set_dir_perms_0700,
    set_file_perms_0600, user_home_dir, validate_group_cycles, validate_proxy_url,
    write_atomic_secure, AppConfig, AppPaths, ClientKeyConfig, CoreError, CustomRule,
    FileLockGuard, GatewayConfig, GroupMember, ModelInfo, PluginEntry, Profile, ProviderConfig,
    ProviderKeyEntry, ProviderKind, ProxyMode, QuotaSignal, RedactConfig, RedactMode,
    RedactionEventRecord, ResolvedProxy, Result, RoutingGroup, RoutingStrategy, StickyMode,
    WireProtocol,
};
pub use presets::{
    builtin_presets, builtin_presets_ref, estimate_cost_usd, find_preset, infer_model_defaults,
    lookup_model_info, provider_from_preset, ProviderPreset,
};
pub use secrets::{
    open_secret_store, uses_encrypted_vault_backend, EncryptedFileVault, KeychainSecretStore,
    MemorySecretStore, SecretStore, KEYCHAIN_SERVICE,
};
