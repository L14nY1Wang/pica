//! Routing, failover, sticky session, and quota-aware selection engine for `pica`.

pub mod engine;
pub mod error;
pub mod health;
pub mod quota;
pub mod sticky;
pub mod target;

pub use engine::{RouterEngine, RoutingDecisionRecord, DEFAULT_DECISION_HISTORY_CAP};
pub use error::{Result, RouterError};
pub use health::{
    is_key_level_cooldown_status, is_transient_failure, should_failover, HealthTracker,
    MemberHealthSnapshot, BASE_COOLDOWN_SECS, MAX_COOLDOWN_SECS, MAX_TRACKED_ENTRIES,
    RPM_WINDOW_SECS,
};
pub use quota::{
    pace_score, parse_ratelimit_headers, parse_retry_after_secs, smart_score, QuotaTracker,
    EXHAUSTED_THRESHOLD_PCT, MIN_HOURS_FLOOR, PACE_HOLD_LAST_PCT, PACE_HOLD_ROOM_PCT,
    PACE_HOLD_STEP_PCT,
};
pub use sticky::{
    compute_session_fingerprint, compute_stable_session_fingerprint, vendor_cache_ttl_secs,
    vendor_cache_ttl_secs_for_model, StickyCache, StickySnapshotEntry, AUTO_CACHE_TOKEN_THRESHOLD,
    AUTO_SHORT_STICKY_TTL_SECS, DEFAULT_AUTO_CACHE_TTL_SECS, MAX_STICKY_ENTRIES,
    VENDOR_LONG_CACHE_TTL_SECS,
};
pub use target::{format_member_key, ModelTarget, RouteCandidate, RoutePlan};
