//! Lossless coding-agent discovery, wiring, backup/restore, declarative YAML extensions,
//! and profile management for `pica`.

pub mod backup;
pub mod builtin;
pub mod declarative;
pub mod error;
mod format;
pub mod registry;
pub mod types;

pub use backup::{BackupRecord, BackupStore, StashedField, StashedFile};
pub use builtin::{
    build_agy_launch_spec, builtin_adapters, AgyCliAdapter, AgyDesktopAdapter, ClaudeCodeAdapter,
    CodexAdapter, GeminiCliAdapter, OmpAdapter, OpenCodeAdapter,
};
pub use declarative::{
    delete_declarative_manifest, list_declarative_docs, load_declarative_adapters, resolve_safe_path,
    save_declarative_manifest, ConfigFormat, DeclarativeAgentAdapter, DeclarativeFileOp,
    DeclarativeManifest, DeclarativeManifestDoc,
};
pub use error::{AgentError, Result};
pub use registry::AgentRegistry;
pub use types::{
    default_home_dir, AgentAdapter, AgentSource, AgentStatus, AgyLaunchSpec, CatalogEntry,
    GatewayEndpoint,
};
