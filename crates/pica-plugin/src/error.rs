use thiserror::Error;

/// Errors returned by `pica-plugin` verification and out-of-process RPC execution.
#[derive(Debug, Error)]
pub enum PluginError {
    #[error("plugin not found: {0}")]
    NotFound(String),

    #[error("plugin is disabled: {0}")]
    Disabled(String),

    #[error("plugin checksum mismatch for '{plugin_id}': expected {expected}, actual {actual}")]
    ChecksumMismatch {
        plugin_id: String,
        expected: String,
        actual: String,
    },

    #[error("failed to spawn plugin '{plugin_id}': {reason}")]
    SpawnFailed { plugin_id: String, reason: String },

    #[error("plugin RPC error (code {code}): {message}")]
    RpcError {
        code: i64,
        message: String,
        data: Option<serde_json::Value>,
    },

    #[error("plugin request timed out after {timeout_ms}ms")]
    Timeout { timeout_ms: u64 },

    #[error("plugin protocol error: {0}")]
    ProtocolError(String),
}

pub type Result<T> = std::result::Result<T, PluginError>;
