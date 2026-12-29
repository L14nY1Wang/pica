use thiserror::Error;

/// Errors returned by the routing and scheduling engine.
#[derive(Debug, Error)]
pub enum RouterError {
    #[error("requested model identifier is empty")]
    EmptyModel,

    #[error("invalid model target: {0}")]
    InvalidTarget(String),

    #[error("routing group not found or disabled: {0}")]
    GroupNotFound(String),

    #[error("provider not found or disabled: {0}")]
    ProviderNotFound(String),

    #[error("no routing group or provider found for model: {0}")]
    TargetNotFound(String),

    #[error("no enabled members available for target: {0}")]
    NoEligibleMembers(String),
}

pub type Result<T> = std::result::Result<T, RouterError>;
