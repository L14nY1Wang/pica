//! Lightweight, zero-C-dependency shared domain types, errors, and secure
//! filesystem path helpers for `pica`.

pub mod error;
pub mod paths;
pub mod types;

pub use error::{CoreError, Result};
pub use paths::{
    ensure_dir_0700, lock_file_exclusive, lock_path_for, set_dir_perms_0700, set_file_perms_0600,
    user_home_dir, write_atomic_secure, AppPaths, FileLockGuard,
};
pub use types::{
    default_failover_on_statuses, detect_lan_ipv4_addresses, is_loopback_host, redact_proxy_url,
    resolve_proxy, validate_group_cycles, validate_proxy_url, AppConfig, ClientKeyConfig,
    CustomRule, GatewayConfig, GroupMember, ModelInfo, PluginEntry, Profile, ProviderConfig,
    ProviderKeyEntry, ProviderKind, ProxyMode, QuotaSignal, RedactConfig, RedactMode,
    RedactionEventRecord, ResolvedProxy, RoutingGroup, RoutingStrategy, StickyMode, WireProtocol,
};
