use thiserror::Error;

/// Result alias for redaction operations.
pub type Result<T> = std::result::Result<T, RedactError>;

/// Errors returned by the redaction engine.
///
/// Neither variant ever contains raw secret values.
#[derive(Debug, Error)]
pub enum RedactError {
    /// Raised when `RedactMode::Block` detects sensitive data in outbound text.
    #[error("request blocked by redaction policy: detected {count} {kind} match(es)")]
    Blocked { kind: String, count: usize },

    /// Raised on invalid enabled custom regex, poisoned lock, or vault failure.
    ///
    /// Callers MUST fail closed (never forward the raw prompt) when this error occurs.
    #[error("redaction engine failure: {0}")]
    EngineFailure(String),
}
