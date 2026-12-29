use thiserror::Error;

/// Errors returned by `pica-agents` discovery, wiring, backup, and profile operations.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error("agent not found: {0}")]
    NotFound(String),

    #[error("agent is not currently wired: {0}")]
    NotWired(String),

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("invalid agent identifier: {0}")]
    InvalidId(String),

    #[error("invalid manifest ({path}): {message}")]
    InvalidManifest { path: String, message: String },

    #[error("configuration parse error ({path}): {message}")]
    ParseError { path: String, message: String },

    #[error("invalid configuration value: {0}")]
    InvalidValue(String),

    #[error("core error: {0}")]
    Core(#[from] pica_types::CoreError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("YAML error: {0}")]
    Yaml(#[from] serde_yaml::Error),

    #[error("TOML edit error: {0}")]
    TomlEdit(#[from] toml_edit::TomlError),
}

pub type Result<T> = std::result::Result<T, AgentError>;
