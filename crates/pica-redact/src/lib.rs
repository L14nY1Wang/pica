//! Secret and PII redaction/restoration engine for `pica`.

pub mod detectors;
pub mod engine;
pub mod error;
pub mod session;
pub mod stream;

pub use detectors::validate_custom_regex;
pub use engine::{
    safe_prefix_hint, to_event_records, RedactMatchMeta, RedactOutcome, RedactionEngine,
};
pub use error::{RedactError, Result};
pub use session::{sanitize_kind, SessionVault, MAX_MAPPINGS_PER_SESSION};
pub use stream::StreamRestorer;
