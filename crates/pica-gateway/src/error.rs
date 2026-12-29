use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use pica_core::{CoreError, WireProtocol};
use serde_json::json;
use thiserror::Error;

/// Unified HTTP error type for the local `pica` gateway.
///
/// Serializes management API errors into a clean JSON body `{"error": "..."}` with exact
/// HTTP status codes and never includes raw secrets or credentials. Proxy routes wrap errors
/// via [`gateway_error_for_protocol`] to emit protocol-native error envelopes.
#[derive(Debug, Error)]
pub enum GatewayError {
    #[error("{0}")]
    BadRequest(String),

    #[error("{0}")]
    Unauthorized(String),

    #[error("{0}")]
    Forbidden(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Conflict(String),

    #[error("{0}")]
    TooManyRequests(String),

    #[error("{0}")]
    BadGateway(String),

    #[error("{0}")]
    ServiceUnavailable(String),

    /// Upstream HTTP error status and sanitized error metadata forwarded cleanly.
    #[error("{message}")]
    Upstream {
        status: StatusCode,
        message: String,
        error_type: Option<String>,
        error_code: Option<String>,
    },
}

impl GatewayError {
    pub fn upstream(
        status: StatusCode,
        message: impl Into<String>,
        error_type: Option<String>,
        error_code: Option<String>,
    ) -> Self {
        Self::Upstream {
            status,
            message: message.into(),
            error_type,
            error_code,
        }
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::BadGateway(_) => StatusCode::BAD_GATEWAY,
            Self::ServiceUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Upstream { status, .. } => *status,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(m)
            | Self::Unauthorized(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::TooManyRequests(m)
            | Self::BadGateway(m)
            | Self::ServiceUnavailable(m) => m,
            Self::Upstream { message, .. } => message,
        }
    }

    pub fn error_type(&self) -> Option<&str> {
        match self {
            Self::Upstream { error_type, .. } => error_type.as_deref(),
            _ => None,
        }
    }

    pub fn error_code(&self) -> Option<&str> {
        match self {
            Self::Upstream { error_code, .. } => error_code.as_deref(),
            _ => None,
        }
    }
}

/// Encodes a [`GatewayError`] as a protocol-native HTTP JSON error response for proxy endpoints
/// (OpenAI, Anthropic, or Gemini wire format).
pub fn gateway_error_for_protocol(protocol: WireProtocol, err: GatewayError) -> Response {
    let status = err.status_code();
    let payload = pica_proto::encode_protocol_error(
        protocol,
        status.as_u16(),
        err.message(),
        err.error_type(),
        err.error_code(),
    );
    (status, Json(payload)).into_response()
}

impl IntoResponse for GatewayError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let message = self.message().to_string();
        let body = Json(json!({ "error": message }));
        (status, body).into_response()
    }
}

impl From<CoreError> for GatewayError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::NotFound(msg) => Self::NotFound(msg),
            CoreError::InvalidArgument(msg) | CoreError::Config(msg) => Self::BadRequest(msg),
            CoreError::Auth(msg) => Self::Unauthorized(msg),
            CoreError::SecretStore(msg) | CoreError::Crypto(msg) => Self::ServiceUnavailable(msg),
            CoreError::Io(e) => Self::ServiceUnavailable(format!("storage I/O error: {e}")),
            CoreError::Json(e) => Self::BadRequest(format!("invalid JSON: {e}")),
            CoreError::Database(e) => Self::ServiceUnavailable(format!("database error: {e}")),
        }
    }
}

impl From<pica_agents::AgentError> for GatewayError {
    fn from(err: pica_agents::AgentError) -> Self {
        match err {
            pica_agents::AgentError::NotFound(id) => Self::NotFound(format!("agent not found: {id}")),
            pica_agents::AgentError::NotWired(id) => {
                Self::BadRequest(format!("agent is not wired: {id}"))
            }
            pica_agents::AgentError::InvalidId(msg)
            | pica_agents::AgentError::InvalidValue(msg)
            | pica_agents::AgentError::InvalidPath(msg) => Self::BadRequest(msg),
            pica_agents::AgentError::InvalidManifest { path, message } => {
                Self::BadRequest(format!("invalid agent manifest ({path}): {message}"))
            }
            pica_agents::AgentError::ParseError { path, message } => {
                Self::BadRequest(format!("agent config parse error ({path}): {message}"))
            }
            pica_agents::AgentError::Core(core) => Self::from(core),
            other => Self::ServiceUnavailable(other.to_string()),
        }
    }
}

impl From<pica_plugin::PluginError> for GatewayError {
    fn from(err: pica_plugin::PluginError) -> Self {
        match err {
            pica_plugin::PluginError::NotFound(msg) => Self::NotFound(msg),
            pica_plugin::PluginError::Disabled(_) => Self::BadRequest(err.to_string()),
            pica_plugin::PluginError::ChecksumMismatch { .. } => {
                Self::ServiceUnavailable(err.to_string())
            }
            pica_plugin::PluginError::SpawnFailed { .. }
            | pica_plugin::PluginError::RpcError { .. }
            | pica_plugin::PluginError::Timeout { .. }
            | pica_plugin::PluginError::ProtocolError(_) => Self::BadGateway(err.to_string()),
        }
    }
}
