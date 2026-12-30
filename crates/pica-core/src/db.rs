use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use chrono::{DateTime, Duration, NaiveDate, SecondsFormat, Utc};
use rusqlite::{
    params, params_from_iter, types::Value as SqlValue, Connection, OpenFlags, OptionalExtension,
};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::paths::{ensure_dir_0700, set_file_perms_0600};
use crate::types::QuotaSignal;

const MAX_PREFIX_HINT_CHARS: usize = 16;
const MAX_MEDIAN_SAMPLES: usize = 10_000;
const DEDUP_WINDOW_SECS: i64 = 30;
const DEDUP_LOOKBACK_SECS: i64 = 600;
const READ_POOL_SIZE: usize = 4;

const INSERT_REQUEST_SQL: &str = "INSERT OR REPLACE INTO requests (
    id, ts, client_key_id, provider_id, model_id, group_id, protocol,
    status_code, input_tokens, output_tokens, cache_read_tokens,
    cache_write_tokens, reasoning_tokens, cost_usd, latency_ms,
    ttft_ms, redacted_count, streamed, error_kind, agent_id
 ) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6, ?7,
    ?8, ?9, ?10, ?11,
    ?12, ?13, ?14, ?15,
    ?16, ?17, ?18, ?19, ?20
 )";

const UPSERT_QUOTA_SQL: &str = "INSERT INTO quota_snapshots (
    member_key, window_name, remaining_pct, resets_at, remaining_usd, updated_at
 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
 ON CONFLICT(member_key, window_name) DO UPDATE SET
    remaining_pct = excluded.remaining_pct,
    resets_at = excluded.resets_at,
    remaining_usd = excluded.remaining_usd,
    updated_at = excluded.updated_at";

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS requests (
    id TEXT PRIMARY KEY,
    ts TEXT NOT NULL,
    client_key_id TEXT,
    provider_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    group_id TEXT,
    protocol TEXT NOT NULL,
    status_code INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens INTEGER NOT NULL DEFAULT 0,
    cost_usd REAL NOT NULL DEFAULT 0.0,
    latency_ms INTEGER NOT NULL DEFAULT 0,
    ttft_ms INTEGER,
    redacted_count INTEGER NOT NULL DEFAULT 0,
    streamed INTEGER NOT NULL DEFAULT 0,
    error_kind TEXT,
    agent_id TEXT
);

CREATE INDEX IF NOT EXISTS idx_requests_ts ON requests(ts);
CREATE INDEX IF NOT EXISTS idx_requests_provider_ts ON requests(provider_id, ts);
CREATE INDEX IF NOT EXISTS idx_requests_model_ts ON requests(model_id, ts);

CREATE TABLE IF NOT EXISTS redaction_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,
    request_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    action TEXT NOT NULL,
    value_len INTEGER NOT NULL,
    prefix_hint TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_redaction_events_ts ON redaction_events(ts);
CREATE INDEX IF NOT EXISTS idx_redaction_events_req ON redaction_events(request_id);

CREATE TABLE IF NOT EXISTS quota_snapshots (
    member_key TEXT NOT NULL,
    window_name TEXT NOT NULL,
    remaining_pct REAL NOT NULL,
    resets_at TEXT,
    remaining_usd REAL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (member_key, window_name)
);

CREATE TABLE IF NOT EXISTS local_session_files (
    path TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL,
    mtime_ns INTEGER NOT NULL,
    size_bytes INTEGER NOT NULL,
    scanned_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS local_session_calls (
    id TEXT PRIMARY KEY,
    source_file TEXT NOT NULL,
    ts TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens INTEGER NOT NULL DEFAULT 0,
    cost_usd REAL NOT NULL DEFAULT 0.0,
    latency_ms INTEGER NOT NULL DEFAULT 0,
    ttft_ms INTEGER,
    session_id TEXT,
    via_pica INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_local_calls_ts ON local_session_calls(ts);
CREATE INDEX IF NOT EXISTS idx_local_calls_file ON local_session_calls(source_file);
CREATE INDEX IF NOT EXISTS idx_local_calls_agent_ts ON local_session_calls(agent_id, ts);
"#;

const WORKBUDDY_CACHE_DOUBLE_COUNT_MIGRATION_VERSION: i64 = 1;

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_SQL).map_err(db_err)?;

    // Safe migration for pre-existing databases that lack `requests.agent_id`.
    let has_agent_id = {
        let mut stmt = conn.prepare("PRAGMA table_info(requests)").map_err(db_err)?;
        let mut rows = stmt.query([]).map_err(db_err)?;
        let mut found = false;
        while let Some(row) = rows.next().map_err(db_err)? {
            let col_name: String = row.get(1).map_err(db_err)?;
            if col_name.eq_ignore_ascii_case("agent_id") {
                found = true;
                break;
            }
        }
        found
    };

    if !has_agent_id {
        conn.execute("ALTER TABLE requests ADD COLUMN agent_id TEXT", []).map_err(db_err)?;
    }

    conn.execute_batch(
        "DROP INDEX IF EXISTS idx_requests_client_ts;
         CREATE INDEX IF NOT EXISTS idx_requests_agent_ts ON requests(agent_id, ts);
         CREATE INDEX IF NOT EXISTS idx_requests_client_ts_budget
             ON requests(client_key_id, ts, cost_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens);",
    )
    .map_err(db_err)?;

    // One-time repair for pre-fix pica-workbuddy rows where prompt_tokens (already
    // inclusive of cached tokens) was persisted directly into input_tokens.
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db_err)?;
    if user_version < WORKBUDDY_CACHE_DOUBLE_COUNT_MIGRATION_VERSION {
        let tx = conn.unchecked_transaction().map_err(db_err)?;
        tx.execute(
            "UPDATE requests
             SET input_tokens = MAX(
                 0,
                 input_tokens - cache_read_tokens - cache_write_tokens
             )
             WHERE provider_id IN ('workbuddy', 'workbuddy-ai')
               AND LOWER(model_id) NOT LIKE 'claude-%'
               AND cache_read_tokens > 0
               AND input_tokens >= cache_read_tokens + cache_write_tokens",
            [],
        )
        .map_err(db_err)?;
        tx.execute_batch("PRAGMA user_version = 1;")
            .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
    }
    Ok(())
}

/// Single gateway request usage/latency/cost record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub id: String,
    pub ts: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key_id: Option<String>,
    pub provider_id: String,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    pub protocol: String,
    pub status_code: u16,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    pub redacted_count: u32,
    pub streamed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Per-model aggregated token and recorded-cost totals for a single provider since a timestamp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderModelTokenTotals {
    pub model_id: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub recorded_cost_usd: f64,
}

/// Filter controlling whether combined usage queries include gateway, local, or both sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageScope {
    #[default]
    All,
    Gateway,
    Local,
}

impl UsageScope {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "gateway" | "through" => Some(Self::Gateway),
            "local" | "direct" => Some(Self::Local),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Gateway => "gateway",
            Self::Local => "local",
        }
    }
}

/// Aggregate request/token/cost totals for a single usage source.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SourceTotals {
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
}

/// Side-by-side totals comparing gateway traffic and deduplicated local agent sessions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSourceBreakdown {
    pub gateway: SourceTotals,
    pub local: SourceTotals,
    pub scanned_files: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents_detected: Vec<String>,
}

/// Metadata row for a cached local agent session file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSessionFileRow {
    pub path: String,
    pub agent_id: String,
    pub mtime_ns: i64,
    pub size_bytes: u64,
}

/// Parsed usage call extracted from a local agent session file.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalSessionCallRow {
    pub id: String,
    pub source_file: String,
    pub ts: DateTime<Utc>,
    pub agent_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
    pub latency_ms: u64,
    pub ttft_ms: Option<u64>,
    pub session_id: Option<String>,
    pub via_pica: bool,
}

/// Combined summary, time series, and recent records from `UsageDb::usage_combined`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CombinedUsageResult {
    pub summary: UsageSummary,
    pub series: Vec<UsageBucket>,
    pub recent_requests: Vec<UsageRecord>,
}

/// Optional dimension filter for combined usage queries (`UsageDb::usage_combined`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

impl UsageFilter {
    /// Returns `true` when no dimension filter is active.
    pub fn is_empty(&self) -> bool {
        self.provider_id.as_deref().map(str::trim).is_none_or(str::is_empty)
            && self.model_id.as_deref().map(str::trim).is_none_or(str::is_empty)
            && self.group_id.as_deref().map(str::trim).is_none_or(str::is_empty)
            && self.client_key_id.as_deref().map(str::trim).is_none_or(str::is_empty)
            && self.agent_id.as_deref().map(str::trim).is_none_or(str::is_empty)
    }
}

/// Point-in-time usage & spend snapshot for a single client API key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientKeyUsageSnapshot {
    pub today_cost_usd: f64,
    pub today_tokens: u64,
    pub today_requests: u64,
    pub month_cost_usd: f64,
    pub month_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<DateTime<Utc>>,
}

pub use pica_types::RedactionEventRecord;

fn db_err(e: rusqlite::Error) -> CoreError {
    CoreError::Database(e.to_string())
}

fn from_sql_err(e: rusqlite::types::FromSqlError) -> CoreError {
    CoreError::Database(e.to_string())
}

/// Aggregated per-provider usage breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderUsageStat {
    pub provider_id: String,
    pub request_count: u64,
    pub error_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
}

/// Aggregated per-model usage breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelUsageStat {
    pub provider_id: String,
    pub model_id: String,
    pub request_count: u64,
    pub error_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
}

/// Aggregated per-routing-group usage breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupUsageStat {
    pub group_id: String,
    pub request_count: u64,
    pub error_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
}

/// Aggregated per-client-key usage breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientKeyUsageStat {
    pub client_key_id: String,
    pub request_count: u64,
    pub error_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
}

/// Aggregated per-coding-agent usage breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentUsageStat {
    pub agent_id: String,
    pub request_count: u64,
    pub error_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
    pub avg_latency_ms: f64,
}

/// Aggregated gateway usage summary starting from `since`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub since: DateTime<Utc>,
    pub total_requests: u64,
    pub error_requests: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_read_tokens: u64,
    #[serde(default)]
    pub total_cache_write_tokens: u64,
    #[serde(default)]
    pub total_reasoning_tokens: u64,
    pub total_cost_usd: f64,
    pub total_redactions: u64,
    #[serde(default)]
    pub avg_ttft_ms: f64,
    #[serde(default)]
    pub median_ttft_ms: f64,
    #[serde(default)]
    pub median_tps: f64,
    pub by_provider: Vec<ProviderUsageStat>,
    #[serde(default)]
    pub by_model: Vec<ModelUsageStat>,
    #[serde(default)]
    pub by_group: Vec<GroupUsageStat>,
    #[serde(default)]
    pub by_client_key: Vec<ClientKeyUsageStat>,
    #[serde(default)]
    pub by_agent: Vec<AgentUsageStat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_breakdown: Option<UsageSourceBreakdown>,
}

/// One continuous time-series bucket for usage charts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageBucket {
    pub label: String,
    pub start_ts: DateTime<Utc>,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
}

/// Single daily bucket for redaction activity charts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyCount {
    pub label: String,
    pub count: u64,
}

/// Aggregated summary of redaction events starting from `since`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionSummary {
    pub since: DateTime<Utc>,
    pub total_events: u64,
    pub unique_requests: u64,
    pub by_kind: BTreeMap<String, u64>,
    pub daily_counts: Vec<DailyCount>,
}

/// Thread-safe local SQLite usage, quota, and redaction-audit store.
///
/// File-backed databases open in WAL mode with a dedicated writer connection plus a pool of
/// read-only connections so management/budget reads never stall concurrent proxy writes.
pub struct UsageDb {
    // Rust drops fields in declaration order: close read-only connections before the writer so SQLite can cleanly checkpoint the WAL on close.
    read_conns: Vec<Mutex<Connection>>,
    conn: Mutex<Connection>,
    read_rr: AtomicUsize,
    budget_dirty_gen: AtomicU64,
}

impl std::fmt::Debug for UsageDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UsageDb")
            .field("read_pool_size", &self.read_conns.len())
            .finish_non_exhaustive()
    }
}

impl UsageDb {
    /// Opens (or creates) the SQLite database at `path` in WAL mode with `0600` permissions on Unix.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                ensure_dir_0700(parent)?;
            }
        }

        let conn = Connection::open(path).map_err(db_err)?;
        set_file_perms_0600(path)?;

        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(db_err)?;
        init_schema(&conn)?;

        // Open independent read-only connections to leverage SQLite WAL concurrent readers
        // without contending on the single writer connection mutex.
        let read_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut read_conns = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            let rconn = Connection::open_with_flags(path, read_flags).map_err(db_err)?;
            rconn
                .execute_batch("PRAGMA busy_timeout = 5000; PRAGMA query_only = ON;")
                .map_err(db_err)?;
            read_conns.push(Mutex::new(rconn));
        }

        // Ensure main db and WAL sidecars carry 0600 permissions if present.
        set_file_perms_0600(path)?;
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let sidecar_path = Path::new(&sidecar);
            if sidecar_path.exists() {
                let _ = set_file_perms_0600(sidecar_path);
            }
        }

        Ok(Self {
            read_conns,
            conn: Mutex::new(conn),
            read_rr: AtomicUsize::new(0),
            budget_dirty_gen: AtomicU64::new(0),
        })
    }

    /// Opens an isolated in-memory SQLite database (for deterministic unit/integration tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(db_err)?;
        init_schema(&conn)?;
        Ok(Self {
            read_conns: Vec::new(),
            conn: Mutex::new(conn),
            read_rr: AtomicUsize::new(0),
            budget_dirty_gen: AtomicU64::new(0),
        })
    }

    /// Monotonic generation counter bumped whenever `requests` budget-relevant rows are written
    /// directly via [`Self::record_request`], [`Self::record_requests_batch_with_dirty`], or pruned
    /// via [`Self::prune_older_than`]. Used by gateway-side budget caches for immediate invalidation.
    pub fn budget_dirty_generation(&self) -> u64 {
        self.budget_dirty_gen.load(Ordering::Acquire)
    }

    fn lock_write_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| CoreError::Config("usage db mutex poisoned".to_string()))
    }

    fn lock_read_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        let len = self.read_conns.len();
        if len == 0 {
            return self.lock_write_conn();
        }
        let start = self.read_rr.fetch_add(1, Ordering::Relaxed) % len;
        for offset in 0..len {
            let idx = (start + offset) % len;
            match self.read_conns[idx].try_lock() {
                Ok(guard) => return Ok(guard),
                Err(std::sync::TryLockError::WouldBlock) => continue,
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return Err(CoreError::Config("usage db read mutex poisoned".to_string()));
                }
            }
        }
        self.read_conns[start]
            .lock()
            .map_err(|_| CoreError::Config("usage db read mutex poisoned".to_string()))
    }

    pub fn record_request(&self, rec: &UsageRecord) -> Result<()> {
        let conn = self.lock_write_conn()?;
        let mut stmt = conn.prepare_cached(INSERT_REQUEST_SQL).map_err(db_err)?;
        exec_insert_request(&mut stmt, rec)?;
        if rec.client_key_id.is_some() {
            self.budget_dirty_gen.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    /// Inserts a batch of request usage records in a single SQLite transaction, optionally
    /// skipping the `budget_dirty_gen` bump when the caller updates its in-memory budget cache
    /// directly after commit.
    pub fn record_requests_batch_with_dirty(
        &self,
        records: &[UsageRecord],
        bump_budget_dirty: bool,
    ) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_write_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        let mut has_client_key = false;
        {
            let mut stmt = tx.prepare_cached(INSERT_REQUEST_SQL).map_err(db_err)?;
            for rec in records {
                if rec.client_key_id.is_some() {
                    has_client_key = true;
                }
                exec_insert_request(&mut stmt, rec)?;
            }
        }
        tx.commit().map_err(db_err)?;
        if bump_budget_dirty && has_client_key {
            self.budget_dirty_gen.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    pub fn record_redaction_event(&self, ev: &RedactionEventRecord) -> Result<i64> {
        let conn = self.lock_write_conn()?;
        let safe_hint: String = ev.prefix_hint.chars().take(MAX_PREFIX_HINT_CHARS).collect();
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO redaction_events (
                    ts, request_id, kind, action, value_len, prefix_hint
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(db_err)?;
        stmt.execute(params![
            format_ts(ev.ts),
            ev.request_id,
            ev.kind,
            ev.action,
            i64::from(ev.value_len),
            safe_hint,
        ])
        .map_err(db_err)?;
        Ok(conn.last_insert_rowid())
    }

    /// Inserts a batch of redaction audit events in a single SQLite transaction.
    pub fn record_redaction_events(&self, events: &[RedactionEventRecord]) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_write_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO redaction_events (
                        ts, request_id, kind, action, value_len, prefix_hint
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(db_err)?;
            for ev in events {
                let safe_hint: String =
                    ev.prefix_hint.chars().take(MAX_PREFIX_HINT_CHARS).collect();
                stmt.execute(params![
                    format_ts(ev.ts),
                    ev.request_id,
                    ev.kind,
                    ev.action,
                    i64::from(ev.value_len),
                    safe_hint,
                ])
                .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub fn upsert_quota(&self, signal: &QuotaSignal) -> Result<()> {
        let conn = self.lock_write_conn()?;
        let mut stmt = conn.prepare_cached(UPSERT_QUOTA_SQL).map_err(db_err)?;
        exec_upsert_quota(&mut stmt, signal)
    }

    /// Upserts a batch of quota snapshots in a single SQLite transaction.
    pub fn upsert_quotas_batch(&self, signals: &[QuotaSignal]) -> Result<()> {
        if signals.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_write_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        {
            let mut stmt = tx.prepare_cached(UPSERT_QUOTA_SQL).map_err(db_err)?;
            for signal in signals {
                exec_upsert_quota(&mut stmt, signal)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub fn list_quotas(&self) -> Result<Vec<QuotaSignal>> {
        let conn = self.lock_read_conn()?;
        let mut stmt = conn.prepare(
            "SELECT member_key, window_name, remaining_pct, resets_at, remaining_usd, updated_at
             FROM quota_snapshots
             ORDER BY member_key ASC, window_name ASC",
        ).map_err(db_err)?;
        let rows = stmt.query_map([], |row| {
            let resets_str: Option<String> = row.get(3)?;
            let updated_str: String = row.get(5)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, f64>(2)?,
                resets_str,
                row.get::<_, Option<f64>>(4)?,
                updated_str,
            ))
        }).map_err(db_err)?;

        let mut out = Vec::new();
        for item in rows {
            let (member_key, window_name, remaining_pct, resets_str, remaining_usd, updated_str) =
                item.map_err(db_err)?;
            let resets_at = match resets_str {
                Some(s) => Some(parse_ts(&s)?),
                None => None,
            };
            let updated_at = parse_ts(&updated_str)?;
            out.push(QuotaSignal {
                member_key,
                window_name,
                remaining_pct,
                resets_at,
                remaining_usd,
                updated_at,
            });
        }
        Ok(out)
    }

    pub fn usage_summary(&self, since_utc: DateTime<Utc>) -> Result<UsageSummary> {
        Ok(self
            .usage_combined(since_utc, 24, 0, UsageScope::Gateway, &UsageFilter::default())?
            .summary)
    }

    /// Aggregates successful (`2xx`) gateway token totals and recorded USD cost per model
    /// for a single `provider_id` starting at `since_utc` (uses `idx_requests_provider_ts`).
    pub fn provider_model_usage_since(
        &self,
        provider_id: &str,
        since_utc: DateTime<Utc>,
    ) -> Result<Vec<ProviderModelTokenTotals>> {
        let since_str = format_ts(since_utc);
        let conn = self.lock_read_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT model_id,
                        COUNT(*),
                        COALESCE(SUM(input_tokens), 0),
                        COALESCE(SUM(output_tokens), 0),
                        COALESCE(SUM(cache_read_tokens), 0),
                        COALESCE(SUM(cache_write_tokens), 0),
                        COALESCE(SUM(cost_usd), 0.0)
                 FROM requests
                 WHERE provider_id = ?1
                   AND ts >= ?2
                   AND status_code >= 200 AND status_code < 300
                 GROUP BY model_id",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![provider_id, &since_str], |row| {
                Ok(ProviderModelTokenTotals {
                    model_id: row.get(0)?,
                    requests: row.get::<_, i64>(1)?.max(0) as u64,
                    input_tokens: row.get::<_, i64>(2)?.max(0) as u64,
                    output_tokens: row.get::<_, i64>(3)?.max(0) as u64,
                    cache_read_tokens: row.get::<_, i64>(4)?.max(0) as u64,
                    cache_write_tokens: row.get::<_, i64>(5)?.max(0) as u64,
                    recorded_cost_usd: row.get::<_, f64>(6)?.max(0.0),
                })
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    /// Builds aggregated redaction event statistics and continuous `days` daily counts via SQL
    /// aggregation (skipping out-of-range days instead of clamping).
    pub fn redaction_summary(&self, since: DateTime<Utc>, days: u32) -> Result<RedactionSummary> {
        let days_norm = i64::from(days.clamp(1, 366));
        let today = Utc::now().date_naive();
        let first_day = today - Duration::days(days_norm - 1);

        let mut daily_counts = Vec::with_capacity(days_norm as usize);
        for offset in 0..days_norm {
            let day = first_day + Duration::days(offset);
            daily_counts.push(DailyCount {
                label: day.format("%m-%d").to_string(),
                count: 0,
            });
        }

        let since_str = format_ts(since);
        let (total_events, unique_requests, by_kind, day_rows) = {
            let conn = self.lock_read_conn()?;
            let _tx = conn.unchecked_transaction().map_err(db_err)?;

            let (total, unique): (i64, i64) = conn
                .query_row(
                    "SELECT COUNT(*), COUNT(DISTINCT request_id)
                     FROM redaction_events
                     WHERE ts >= ?1",
                    params![&since_str],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(db_err)?;

            let mut by_kind = BTreeMap::new();
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT kind, COUNT(*)
                         FROM redaction_events
                         WHERE ts >= ?1
                         GROUP BY kind
                         ORDER BY kind ASC",
                    )
                    .map_err(db_err)?;
                let rows = stmt
                    .query_map(params![&since_str], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })
                    .map_err(db_err)?;
                for row in rows {
                    let (kind, count) = row.map_err(db_err)?;
                    by_kind.insert(kind, count.max(0) as u64);
                }
            }

            let mut day_rows = Vec::new();
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT substr(ts, 1, 10) AS day_str, COUNT(*)
                         FROM redaction_events
                         WHERE ts >= ?1
                         GROUP BY day_str
                         ORDER BY day_str ASC",
                    )
                    .map_err(db_err)?;
                let rows = stmt
                    .query_map(params![&since_str], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })
                    .map_err(db_err)?;
                for row in rows {
                    day_rows.push(row.map_err(db_err)?);
                }
            }

            (total.max(0) as u64, unique.max(0) as u64, by_kind, day_rows)
        };

        for (day_str, count) in day_rows {
            if let Ok(day) = NaiveDate::parse_from_str(&day_str, "%Y-%m-%d") {
                let idx = (day - first_day).num_days();
                if idx >= 0 && idx < days_norm {
                    if let Some(slot) = daily_counts.get_mut(idx as usize) {
                        slot.count = slot.count.saturating_add(count.max(0) as u64);
                    }
                }
            }
        }

        Ok(RedactionSummary {
            since,
            total_events,
            unique_requests,
            by_kind,
            daily_counts,
        })
    }

    /// Returns `(spend_usd, total_tokens)` for `client_key_id` since `since_utc`.
    pub fn client_spend_and_tokens_since(
        &self,
        client_key_id: &str,
        since_utc: DateTime<Utc>,
    ) -> Result<(f64, u64)> {
        let conn = self.lock_read_conn()?;
        let since_str = format_ts(since_utc);
        let mut stmt = conn
            .prepare_cached(
                "SELECT
                    COALESCE(SUM(cost_usd), 0.0),
                    COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens), 0)
                 FROM requests
                 WHERE client_key_id = ?1 AND ts >= ?2",
            )
            .map_err(db_err)?;
        let row: Option<(f64, i64)> = stmt
            .query_row(params![client_key_id, since_str], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(db_err)?;
        let (cost, tokens) = row.unwrap_or((0.0, 0));
        Ok((cost, tokens.max(0) as u64))
    }

    /// Returns today/month usage metrics and last-used timestamp for a single client key
    /// using a bounded covering-index aggregate scan plus an O(log N) `MAX(ts)` probe
    /// under a single WAL read snapshot.
    pub fn client_key_usage_snapshot(
        &self,
        client_key_id: &str,
        day_since: DateTime<Utc>,
        month_since: DateTime<Utc>,
    ) -> Result<ClientKeyUsageSnapshot> {
        let conn = self.lock_read_conn()?;
        let _tx = conn.unchecked_transaction().map_err(db_err)?;
        let day_str = format_ts(day_since);
        let month_str = format_ts(month_since);
        let floor_str = if day_since < month_since {
            &day_str
        } else {
            &month_str
        };

        let mut stmt = conn
            .prepare_cached(
                "SELECT
                    COALESCE(SUM(CASE WHEN ts >= ?2 THEN cost_usd ELSE 0.0 END), 0.0),
                    COALESCE(SUM(CASE WHEN ts >= ?2 THEN input_tokens + output_tokens + cache_read_tokens + cache_write_tokens ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN ts >= ?2 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN ts >= ?3 THEN cost_usd ELSE 0.0 END), 0.0),
                    COALESCE(SUM(CASE WHEN ts >= ?3 THEN input_tokens + output_tokens + cache_read_tokens + cache_write_tokens ELSE 0 END), 0)
                 FROM requests
                 WHERE client_key_id = ?1 AND ts >= ?4",
            )
            .map_err(db_err)?;

        let (today_cost_usd, today_tokens, today_requests, month_cost_usd, month_tokens): (
            f64,
            i64,
            i64,
            f64,
            i64,
        ) = stmt
            .query_row(params![client_key_id, &day_str, &month_str, floor_str], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            })
            .map_err(db_err)?;

        let mut last_stmt = conn
            .prepare_cached("SELECT MAX(ts) FROM requests WHERE client_key_id = ?1")
            .map_err(db_err)?;
        let last_used_raw: Option<String> = last_stmt
            .query_row(params![client_key_id], |r| r.get(0))
            .map_err(db_err)?;

        let last_used_at = match last_used_raw {
            Some(ts) => Some(parse_ts(&ts)?),
            None => None,
        };

        Ok(ClientKeyUsageSnapshot {
            today_cost_usd,
            today_tokens: today_tokens.max(0) as u64,
            today_requests: today_requests.max(0) as u64,
            month_cost_usd,
            month_tokens: month_tokens.max(0) as u64,
            last_used_at,
        })
    }

    pub fn recent_requests(&self, limit: usize) -> Result<Vec<UsageRecord>> {
        let conn = self.lock_read_conn()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT
                    id, ts, client_key_id, provider_id, model_id, group_id, protocol,
                    status_code, input_tokens, output_tokens, cache_read_tokens,
                    cache_write_tokens, reasoning_tokens, cost_usd, latency_ms,
                    ttft_ms, redacted_count, streamed, error_kind, agent_id
                 FROM requests
                 ORDER BY ts DESC
                 LIMIT ?1",
            )
            .map_err(db_err)?;

        let rows = stmt.query_map(params![limit as i64], row_to_usage_record).map_err(db_err)?;
        collect_usage_records(rows)
    }

    /// Returns all metadata-only redaction events recorded for `request_id`.
    pub fn redaction_events_for_request(
        &self,
        request_id: &str,
    ) -> Result<Vec<RedactionEventRecord>> {
        let conn = self.lock_read_conn()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, ts, request_id, kind, action, value_len, prefix_hint
                 FROM redaction_events
                 WHERE request_id = ?1
                 ORDER BY id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt.query_map(params![request_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
            ))
        }).map_err(db_err)?;
        collect_redaction_events(rows)
    }

    pub fn recent_redactions(&self, limit: usize) -> Result<Vec<RedactionEventRecord>> {
        let conn = self.lock_read_conn()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, ts, request_id, kind, action, value_len, prefix_hint
                 FROM redaction_events
                 ORDER BY ts DESC, id DESC
                 LIMIT ?1",
            )
            .map_err(db_err)?;

        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
            ))
        }).map_err(db_err)?;
        collect_redaction_events(rows)
    }

    /// Deletes `requests`, `redaction_events`, and `local_session_calls` older than `days` days
    /// and checkpoints the WAL. Leaves `local_session_files` intact so unchanged historical files
    /// are not re-imported.
    ///
    /// Returns the total number of rows removed across all three tables.
    pub fn prune_older_than(&self, days: u32) -> Result<u64> {
        let conn = self.lock_write_conn()?;
        let clamped_days = i64::from(days.min(36_500));
        let cutoff = Utc::now() - Duration::days(clamped_days);
        let cutoff_str = format_ts(cutoff);

        let req_deleted = conn
            .execute("DELETE FROM requests WHERE ts < ?1", params![&cutoff_str])
            .map_err(db_err)?;
        if req_deleted > 0 {
            self.budget_dirty_gen.fetch_add(1, Ordering::Release);
        }
        let ev_deleted = conn
            .execute(
                "DELETE FROM redaction_events WHERE ts < ?1",
                params![&cutoff_str],
            )
            .map_err(db_err)?;
        let local_deleted = conn
            .execute(
                "DELETE FROM local_session_calls WHERE ts < ?1",
                params![&cutoff_str],
            )
            .map_err(db_err)?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        Ok((req_deleted + ev_deleted + local_deleted) as u64)
    }

    /// Lists cached local session files as `path -> (mtime_ns, size_bytes)` for incremental sync.
    pub fn list_local_session_files(&self) -> Result<HashMap<String, (i64, u64)>> {
        let conn = self.lock_read_conn()?;
        let mut stmt = conn
            .prepare_cached("SELECT path, mtime_ns, size_bytes FROM local_session_files")
            .map_err(db_err)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        }).map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let (path, mtime_ns, size_bytes) = row.map_err(db_err)?;
            out.insert(path, (mtime_ns, size_bytes.max(0) as u64));
        }
        Ok(out)
    }

    /// Atomically applies a batch of local session file updates and deletes vanished files.
    ///
    /// Returns `(calls_written, files_deleted)`.
    pub fn replace_local_files_batch(
        &self,
        updates: &[(LocalSessionFileRow, Vec<LocalSessionCallRow>)],
        deleted_paths: &[String],
    ) -> Result<(usize, usize)> {
        let mut conn = self.lock_write_conn()?;
        let scanned_at = format_ts(Utc::now());
        let tx = conn.transaction().map_err(db_err)?;

        let mut calls_written = 0usize;
        for (file, calls) in updates {
            calls_written += replace_single_file_in_tx(&tx, file, calls, &scanned_at)?;
        }

        let mut files_deleted = 0usize;
        if !deleted_paths.is_empty() {
            let mut del_calls =
                tx.prepare_cached("DELETE FROM local_session_calls WHERE source_file = ?1").map_err(db_err)?;
            let mut del_file =
                tx.prepare_cached("DELETE FROM local_session_files WHERE path = ?1").map_err(db_err)?;
            for path in deleted_paths {
                del_calls.execute(params![path]).map_err(db_err)?;
                files_deleted += del_file.execute(params![path]).map_err(db_err)?;
            }
        }

        tx.commit().map_err(db_err)?;
        Ok((calls_written, files_deleted))
    }

    /// Returns `(scanned_files_count, max_scanned_at, distinct_agent_ids)` for cached local files.
    pub fn local_session_scan_meta(&self) -> Result<(u64, Option<DateTime<Utc>>, Vec<String>)> {
        let conn = self.lock_read_conn()?;
        let _tx = conn.unchecked_transaction().map_err(db_err)?;
        local_session_scan_meta_conn(&conn)
    }

    /// Queries gateway requests and deduplicated local agent session calls together,
    /// returning combined summary (with side-by-side `source_breakdown`), continuous time series,
    /// and recent records scoped to `scope`.
    ///
    /// Uses the read-only WAL connection pool so concurrent proxy writes are never stalled.
    /// When no local session rows require deduplication, aggregates gateway rows via a single
    /// streaming zero-allocation pass instead of materializing all `UsageRecord` structs in RAM.
    pub fn usage_combined(
        &self,
        since: DateTime<Utc>,
        bucket_hours: u32,
        recent_limit: usize,
        scope: UsageScope,
        filter: &UsageFilter,
    ) -> Result<CombinedUsageResult> {
        let since_str = format_ts(since);
        // Local calls have no client_key_id or group_id, so exclude them when those filters are set.
        let has_gateway_only_filter =
            filter_is_set(&filter.group_id) || filter_is_set(&filter.client_key_id);
        let push_gw_sql_filter = scope == UsageScope::Gateway || has_gateway_only_filter;

        let gw_since = if has_gateway_only_filter || since == DateTime::<Utc>::UNIX_EPOCH {
            since
        } else {
            (since - Duration::seconds(DEDUP_LOOKBACK_SECS)).max(DateTime::<Utc>::UNIX_EPOCH)
        };
        let gw_since_str = format_ts(gw_since);

        let (
            mut gw_all,
            raw_locals,
            scanned_files,
            last_scan_at,
            agents_detected,
            event_redactions,
        ) = {
            let conn = self.lock_read_conn()?;
            let _tx = conn.unchecked_transaction().map_err(db_err)?;

            let raw_locals = if has_gateway_only_filter {
                Vec::new()
            } else {
                load_raw_local_calls(&conn, &since_str, filter)?
            };

            // Runs unconditionally inside `_tx` on every scope/filter path, starting the
            // deferred WAL read snapshot BEFORE `usage_combined_gateway_only_fast` samples `Utc::now()`.
            let (scanned_files, last_scan_at, agents_detected) =
                local_session_scan_meta_conn(&conn)?;

            // Fast path: when no local session calls require deduplication against gateway rows,
            // aggregate directly while streaming SQLite rows without materializing `Vec<UsageRecord>`.
            if raw_locals.is_empty() {
                return usage_combined_gateway_only_fast(
                    &conn,
                    since,
                    &since_str,
                    bucket_hours,
                    recent_limit,
                    scope,
                    filter,
                    scanned_files,
                    last_scan_at,
                    agents_detected,
                );
            }

            let gw_all = if push_gw_sql_filter {
                let (gw_where, gw_values) = build_filter_where(&gw_since_str, filter);
                let gw_sql = format!(
                    "SELECT
                        id, ts, client_key_id, provider_id, model_id, group_id, protocol,
                        status_code, input_tokens, output_tokens, cache_read_tokens,
                        cache_write_tokens, reasoning_tokens, cost_usd, latency_ms,
                        ttft_ms, redacted_count, streamed, error_kind, agent_id
                     FROM requests
                     WHERE {gw_where}
                     ORDER BY ts ASC"
                );
                let mut gw_stmt = conn.prepare(&gw_sql).map_err(db_err)?;
                let gw_rows = gw_stmt
                    .query_map(params_from_iter(gw_values.iter()), row_to_usage_record)
                    .map_err(db_err)?;
                collect_usage_records(gw_rows)?
            } else {
                let mut gw_stmt = conn
                    .prepare_cached(
                        "SELECT
                            id, ts, client_key_id, provider_id, model_id, group_id, protocol,
                            status_code, input_tokens, output_tokens, cache_read_tokens,
                            cache_write_tokens, reasoning_tokens, cost_usd, latency_ms,
                            ttft_ms, redacted_count, streamed, error_kind, agent_id
                         FROM requests
                         WHERE ts >= ?1
                         ORDER BY ts ASC",
                    )
                    .map_err(db_err)?;
                let gw_rows = gw_stmt
                    .query_map(params![&gw_since_str], row_to_usage_record)
                    .map_err(db_err)?;
                collect_usage_records(gw_rows)?
            };

            let event_redactions = query_event_redactions_count(&conn, &since_str, scope, filter)?;

            (
                gw_all,
                raw_locals,
                scanned_files,
                last_scan_at,
                agents_detected,
                event_redactions,
            )
        };

        // SQLite MutexGuard is released here; all remaining work runs lock-free.
        for rec in &mut gw_all {
            rec.source = Some("gateway".to_string());
        }

        let local_deduped = dedup_local_against_gateway(&gw_all, raw_locals);

        let gw_filtered: Vec<UsageRecord> = gw_all
            .into_iter()
            .filter(|r| r.ts >= since && (push_gw_sql_filter || matches_gateway_filter(r, filter)))
            .collect();

        let source_breakdown = UsageSourceBreakdown {
            gateway: source_totals_from_records(&gw_filtered),
            local: source_totals_from_records(&local_deduped),
            scanned_files,
            last_scan_at,
            agents_detected,
        };

        let total_redactions = if scope == UsageScope::Local {
            0
        } else {
            let req_redacted_sum: u64 = gw_filtered
                .iter()
                .map(|r| u64::from(r.redacted_count))
                .sum();
            event_redactions.max(req_redacted_sum)
        };

        let active: Vec<UsageRecord> = match scope {
            UsageScope::All => {
                let mut combined = Vec::with_capacity(gw_filtered.len() + local_deduped.len());
                combined.extend(gw_filtered);
                combined.extend(local_deduped);
                combined
            }
            UsageScope::Gateway => gw_filtered,
            UsageScope::Local => local_deduped,
        };

        let summary = aggregate_combined_summary(since, &active, total_redactions, source_breakdown);

        let now = Utc::now();
        let effective_series_since = if since == DateTime::<Utc>::UNIX_EPOCH {
            let default_365d = now - Duration::days(365);
            let min_floor = now - Duration::days(3650);
            match active
                .iter()
                .map(|r| r.ts)
                .min()
                .filter(|&ts| ts < default_365d)
            {
                Some(earliest) => earliest.max(min_floor),
                None => default_365d,
            }
        } else {
            since
        };

        let series = match init_usage_buckets(effective_series_since, now, bucket_hours)? {
            Some((aligned_since_secs, step_secs, mut buckets)) => {
                let last_idx = (buckets.len() - 1) as i64;
                for rec in &active {
                    let idx = (rec.ts.timestamp() - aligned_since_secs).div_euclid(step_secs);
                    if idx < 0 || idx > last_idx {
                        continue;
                    }
                    let bucket = &mut buckets[idx as usize];
                    bucket.requests = bucket.requests.saturating_add(1);
                    bucket.input_tokens = bucket.input_tokens.saturating_add(rec.input_tokens);
                    bucket.output_tokens = bucket.output_tokens.saturating_add(rec.output_tokens);
                    bucket.cache_read_tokens =
                        bucket.cache_read_tokens.saturating_add(rec.cache_read_tokens);
                    bucket.reasoning_tokens =
                        bucket.reasoning_tokens.saturating_add(rec.reasoning_tokens);
                    bucket.cost_usd += rec.cost_usd;
                }
                buckets
            }
            None => Vec::new(),
        };

        let recent_requests = select_top_recent(active, recent_limit);

        Ok(CombinedUsageResult {
            summary,
            series,
            recent_requests,
        })
    }
}

fn exec_upsert_quota(
    stmt: &mut rusqlite::CachedStatement<'_>,
    signal: &QuotaSignal,
) -> Result<()> {
    stmt.execute(params![
        signal.member_key,
        signal.window_name,
        signal.remaining_pct,
        signal.resets_at.map(format_ts),
        signal.remaining_usd,
        format_ts(signal.updated_at),
    ])
    .map_err(db_err)?;
    Ok(())
}

fn exec_insert_request(
    stmt: &mut rusqlite::CachedStatement<'_>,
    rec: &UsageRecord,
) -> Result<()> {
    stmt.execute(params![
        rec.id,
        format_ts(rec.ts),
        rec.client_key_id,
        rec.provider_id,
        rec.model_id,
        rec.group_id,
        rec.protocol,
        i64::from(rec.status_code),
        rec.input_tokens as i64,
        rec.output_tokens as i64,
        rec.cache_read_tokens as i64,
        rec.cache_write_tokens as i64,
        rec.reasoning_tokens as i64,
        rec.cost_usd,
        rec.latency_ms as i64,
        rec.ttft_ms.map(|v| v as i64),
        i64::from(rec.redacted_count),
        i64::from(rec.streamed),
        rec.error_kind,
        rec.agent_id,
    ])
    .map_err(db_err)?;
    Ok(())
}

fn load_raw_local_calls(
    conn: &Connection,
    since_str: &str,
    filter: &UsageFilter,
) -> Result<Vec<UsageRecord>> {
    let (local_where, local_values) = build_local_filter_where(since_str, filter);
    let local_sql = format!(
        "SELECT
            id, ts, agent_id, provider_id, model_id,
            input_tokens, output_tokens, cache_read_tokens,
            cache_write_tokens, reasoning_tokens, cost_usd,
            latency_ms, ttft_ms
         FROM local_session_calls
         WHERE {local_where} AND via_pica = 0
         ORDER BY ts ASC"
    );
    let mut local_stmt = conn.prepare_cached(&local_sql).map_err(db_err)?;
    let local_rows = local_stmt
        .query_map(params_from_iter(local_values.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, f64>(10)?,
                row.get::<_, i64>(11)?,
                row.get::<_, Option<i64>>(12)?,
            ))
        })
        .map_err(db_err)?;

    let mut out = Vec::new();
    for row in local_rows {
        let (
            id,
            ts_str,
            agent_id,
            provider_id,
            model_id,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            cost_usd,
            latency_ms,
            ttft_ms,
        ) = row.map_err(db_err)?;
        out.push(UsageRecord {
            id,
            ts: parse_ts(&ts_str)?,
            client_key_id: None,
            provider_id,
            model_id,
            group_id: None,
            protocol: "local_session".to_string(),
            status_code: 200,
            input_tokens: input_tokens.max(0) as u64,
            output_tokens: output_tokens.max(0) as u64,
            cache_read_tokens: cache_read_tokens.max(0) as u64,
            cache_write_tokens: cache_write_tokens.max(0) as u64,
            reasoning_tokens: reasoning_tokens.max(0) as u64,
            cost_usd,
            latency_ms: latency_ms.max(0) as u64,
            ttft_ms: ttft_ms.map(|v| v.max(0) as u64),
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: if agent_id.trim().is_empty() {
                None
            } else {
                Some(agent_id)
            },
            source: Some("local".to_string()),
        });
    }
    Ok(out)
}

fn query_event_redactions_count(
    conn: &Connection,
    since_str: &str,
    scope: UsageScope,
    filter: &UsageFilter,
) -> Result<u64> {
    if scope == UsageScope::Local {
        return Ok(0);
    }
    let count: i64 = if filter.is_empty() {
        let mut stmt = conn
            .prepare_cached("SELECT COUNT(*) FROM redaction_events WHERE ts >= ?1")
            .map_err(db_err)?;
        stmt.query_row(params![since_str], |row| row.get(0))
            .map_err(db_err)?
    } else {
        let (where_sql, values) = build_filter_where(since_str, filter);
        let red_sql = format!(
            "SELECT COUNT(*) FROM redaction_events
             WHERE ts >= ?1 AND request_id IN (SELECT id FROM requests WHERE {where_sql})"
        );
        let mut stmt = conn.prepare_cached(&red_sql).map_err(db_err)?;
        stmt.query_row(params_from_iter(values.iter()), |row| row.get(0))
            .map_err(db_err)?
    };
    Ok(count.max(0) as u64)
}

#[allow(clippy::too_many_arguments)]
fn usage_combined_gateway_only_fast(
    conn: &Connection,
    since: DateTime<Utc>,
    since_str: &str,
    bucket_hours: u32,
    recent_limit: usize,
    scope: UsageScope,
    filter: &UsageFilter,
    scanned_files: u64,
    last_scan_at: Option<DateTime<Utc>>,
    agents_detected: Vec<String>,
) -> Result<CombinedUsageResult> {
    let (gw_where, gw_values) = build_filter_where(since_str, filter);
    let now = Utc::now();

    if scope == UsageScope::Local {
        let totals_sql = format!(
            "SELECT
                COUNT(*),
                COALESCE(SUM(MAX(input_tokens, 0)), 0),
                COALESCE(SUM(MAX(output_tokens, 0)), 0),
                COALESCE(SUM(MAX(cache_read_tokens, 0)), 0),
                COALESCE(SUM(MAX(cache_write_tokens, 0)), 0),
                COALESCE(SUM(MAX(reasoning_tokens, 0)), 0),
                COALESCE(SUM(cost_usd), 0.0)
             FROM requests
             WHERE {gw_where}"
        );
        let mut stmt = conn.prepare_cached(&totals_sql).map_err(db_err)?;
        let (req_cnt, in_t, out_t, cr_t, cw_t, rs_t, cost): (i64, i64, i64, i64, i64, i64, f64) =
            stmt.query_row(params_from_iter(gw_values.iter()), |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .map_err(db_err)?;
        let source_breakdown = UsageSourceBreakdown {
            gateway: SourceTotals {
                requests: req_cnt.max(0) as u64,
                input_tokens: in_t.max(0) as u64,
                output_tokens: out_t.max(0) as u64,
                cache_read_tokens: cr_t.max(0) as u64,
                cache_write_tokens: cw_t.max(0) as u64,
                reasoning_tokens: rs_t.max(0) as u64,
                cost_usd: cost,
            },
            local: SourceTotals::default(),
            scanned_files,
            last_scan_at,
            agents_detected,
        };
        let effective_series_since = if since == DateTime::<Utc>::UNIX_EPOCH {
            now - Duration::days(365)
        } else {
            since
        };
        let series = init_usage_buckets(effective_series_since, now, bucket_hours)?
            .map(|(_, _, b)| b)
            .unwrap_or_default();
        return Ok(CombinedUsageResult {
            summary: aggregate_combined_summary(since, &[], 0, source_breakdown),
            series,
            recent_requests: Vec::new(),
        });
    }

    let effective_series_since = if since == DateTime::<Utc>::UNIX_EPOCH {
        let default_365d = now - Duration::days(365);
        let min_floor = now - Duration::days(3650);
        let min_sql = format!("SELECT MIN(ts) FROM requests WHERE {gw_where}");
        let mut min_stmt = conn.prepare_cached(&min_sql).map_err(db_err)?;
        let min_raw: Option<String> = min_stmt
            .query_row(params_from_iter(gw_values.iter()), |r| r.get(0))
            .map_err(db_err)?;
        match min_raw
            .as_deref()
            .and_then(|s| parse_ts(s).ok())
            .filter(|&ts| ts < default_365d)
        {
            Some(earliest) => earliest.max(min_floor),
            None => default_365d,
        }
    } else {
        since
    };

    let mut bucket_state = init_usage_buckets(effective_series_since, now, bucket_hours)?;

    let mut gw_totals = SourceTotals::default();
    let mut error_requests = 0u64;
    let mut req_redacted_sum = 0u64;
    let mut ttft_sum = 0.0f64;
    let mut ttft_count = 0u64;
    let mut ttft_samples = BoundedNewestSamples::new(MAX_MEDIAN_SAMPLES);
    let mut tps_samples = BoundedNewestSamples::new(MAX_MEDIAN_SAMPLES);

    let mut by_provider_map: BTreeMap<String, DimAccum> = BTreeMap::new();
    let mut by_model_nested: BTreeMap<String, BTreeMap<String, DimAccum>> = BTreeMap::new();
    let mut by_group_map: BTreeMap<String, DimAccum> = BTreeMap::new();
    let mut by_client_key_map: BTreeMap<String, DimAccum> = BTreeMap::new();
    let mut by_agent_map: BTreeMap<String, DimAccum> = BTreeMap::new();

    let agg_sql = format!(
        "SELECT
            ts, provider_id, model_id, group_id, client_key_id, agent_id,
            status_code, error_kind, input_tokens, output_tokens,
            cache_read_tokens, cache_write_tokens, reasoning_tokens,
            cost_usd, latency_ms, ttft_ms, redacted_count, streamed
         FROM requests
         WHERE {gw_where}"
    );
    {
        let mut stmt = conn.prepare_cached(&agg_sql).map_err(db_err)?;
        let mut rows = stmt
            .query(params_from_iter(gw_values.iter()))
            .map_err(db_err)?;
        while let Some(row) = rows.next().map_err(db_err)? {
            let ts_str = row.get_ref(0).map_err(db_err)?.as_str().map_err(from_sql_err)?;
            let ts = parse_ts(ts_str)?;
            let provider_id = row.get_ref(1).map_err(db_err)?.as_str().map_err(from_sql_err)?;
            let model_id = row.get_ref(2).map_err(db_err)?.as_str().map_err(from_sql_err)?;
            let group_id = row
                .get_ref(3)
                .map_err(db_err)?
                .as_str_or_null()
                .map_err(from_sql_err)?;
            let client_key_id = row
                .get_ref(4)
                .map_err(db_err)?
                .as_str_or_null()
                .map_err(from_sql_err)?;
            let agent_id = row
                .get_ref(5)
                .map_err(db_err)?
                .as_str_or_null()
                .map_err(from_sql_err)?;
            let status_code = row
                .get::<_, i64>(6)
                .map_err(db_err)?
                .clamp(0, u16::MAX as i64) as u16;
            let error_kind = row
                .get_ref(7)
                .map_err(db_err)?
                .as_str_or_null()
                .map_err(from_sql_err)?;
            let input_tokens = row.get::<_, i64>(8).map_err(db_err)?.max(0) as u64;
            let output_tokens = row.get::<_, i64>(9).map_err(db_err)?.max(0) as u64;
            let cache_read_tokens = row.get::<_, i64>(10).map_err(db_err)?.max(0) as u64;
            let cache_write_tokens = row.get::<_, i64>(11).map_err(db_err)?.max(0) as u64;
            let reasoning_tokens = row.get::<_, i64>(12).map_err(db_err)?.max(0) as u64;
            let cost_usd: f64 = row.get(13).map_err(db_err)?;
            let latency_ms = row.get::<_, i64>(14).map_err(db_err)?.max(0) as u64;
            let ttft_ms = row
                .get::<_, Option<i64>>(15)
                .map_err(db_err)?
                .map(|v| v.max(0) as u64);
            let redacted_count = row.get::<_, i64>(16).map_err(db_err)?.max(0) as u32;
            let streamed = row.get::<_, i64>(17).map_err(db_err)? != 0;

            let is_err = status_code >= 400
                || error_kind.is_some_and(|k| k != "client_disconnected");

            gw_totals.requests = gw_totals.requests.saturating_add(1);
            if is_err {
                error_requests = error_requests.saturating_add(1);
            }
            gw_totals.input_tokens = gw_totals.input_tokens.saturating_add(input_tokens);
            gw_totals.output_tokens = gw_totals.output_tokens.saturating_add(output_tokens);
            gw_totals.cache_read_tokens =
                gw_totals.cache_read_tokens.saturating_add(cache_read_tokens);
            gw_totals.cache_write_tokens =
                gw_totals.cache_write_tokens.saturating_add(cache_write_tokens);
            gw_totals.reasoning_tokens =
                gw_totals.reasoning_tokens.saturating_add(reasoning_tokens);
            gw_totals.cost_usd += cost_usd;
            req_redacted_sum = req_redacted_sum.saturating_add(u64::from(redacted_count));

            if let Some(ttft) = ttft_ms.filter(|&v| v > 0) {
                let ttft_f = ttft as f64;
                ttft_sum += ttft_f;
                ttft_count = ttft_count.saturating_add(1);
                ttft_samples.push(ts, ttft_f);
            }
            if streamed && output_tokens >= 16 {
                let ttft = ttft_ms.unwrap_or(0);
                if latency_ms > ttft {
                    let decode_ms = latency_ms - ttft;
                    let tps = (output_tokens as f64) * 1000.0 / (decode_ms as f64);
                    if tps.is_finite() {
                        tps_samples.push(ts, tps);
                    }
                }
            }

            if let Some((aligned_since_secs, step_secs, ref mut buckets)) = bucket_state {
                let last_idx = (buckets.len() - 1) as i64;
                let idx = (ts.timestamp() - aligned_since_secs).div_euclid(step_secs);
                if idx >= 0 && idx <= last_idx {
                    let bucket = &mut buckets[idx as usize];
                    bucket.requests = bucket.requests.saturating_add(1);
                    bucket.input_tokens = bucket.input_tokens.saturating_add(input_tokens);
                    bucket.output_tokens = bucket.output_tokens.saturating_add(output_tokens);
                    bucket.cache_read_tokens =
                        bucket.cache_read_tokens.saturating_add(cache_read_tokens);
                    bucket.reasoning_tokens =
                        bucket.reasoning_tokens.saturating_add(reasoning_tokens);
                    bucket.cost_usd += cost_usd;
                }
            }

            let row_metrics = RowMetrics {
                is_err,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                reasoning_tokens,
                cost_usd,
                latency_ms,
            };

            add_dim_str(&mut by_provider_map, provider_id, &row_metrics);
            add_nested_dim_str(&mut by_model_nested, provider_id, model_id, &row_metrics);
            if let Some(gid) = group_id.filter(|s| !s.trim().is_empty()) {
                add_dim_str(&mut by_group_map, gid, &row_metrics);
            }
            if let Some(ck) = client_key_id.filter(|s| !s.trim().is_empty()) {
                add_dim_str(&mut by_client_key_map, ck, &row_metrics);
            }
            if let Some(aid) = agent_id.filter(|s| !s.trim().is_empty()) {
                add_dim_str(&mut by_agent_map, aid, &row_metrics);
            }
        }
    }

    let event_redactions = query_event_redactions_count(conn, since_str, scope, filter)?;
    let total_redactions = event_redactions.max(req_redacted_sum);

    let recent_requests = if recent_limit == 0 {
        Vec::new()
    } else {
        let mut recent_values = gw_values;
        let limit_idx = recent_values.len() + 1;
        recent_values.push(SqlValue::Integer(recent_limit as i64));
        let recent_sql = format!(
            "SELECT
                id, ts, client_key_id, provider_id, model_id, group_id, protocol,
                status_code, input_tokens, output_tokens, cache_read_tokens,
                cache_write_tokens, reasoning_tokens, cost_usd, latency_ms,
                ttft_ms, redacted_count, streamed, error_kind, agent_id
             FROM requests
             WHERE {gw_where}
             ORDER BY ts DESC, id DESC
             LIMIT ?{limit_idx}"
        );
        let mut recent_stmt = conn.prepare_cached(&recent_sql).map_err(db_err)?;
        let rows = recent_stmt
            .query_map(params_from_iter(recent_values.iter()), row_to_usage_record)
            .map_err(db_err)?;
        let mut recs = collect_usage_records(rows)?;
        for rec in &mut recs {
            rec.source = Some("gateway".to_string());
        }
        recs.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| b.id.cmp(&a.id)));
        recs
    };

    let by_model_map: BTreeMap<(String, String), DimAccum> = by_model_nested
        .into_iter()
        .flat_map(|(prov, models)| {
            models
                .into_iter()
                .map(move |(model, acc)| ((prov.clone(), model), acc))
        })
        .collect();

    let source_breakdown = UsageSourceBreakdown {
        gateway: gw_totals.clone(),
        local: SourceTotals::default(),
        scanned_files,
        last_scan_at,
        agents_detected,
    };

    let avg_ttft_ms = if ttft_count == 0 {
        0.0
    } else {
        ttft_sum / ttft_count as f64
    };
    let summary = finalize_usage_summary(
        since,
        gw_totals.requests,
        error_requests,
        gw_totals.input_tokens,
        gw_totals.output_tokens,
        gw_totals.cache_read_tokens,
        gw_totals.cache_write_tokens,
        gw_totals.reasoning_tokens,
        gw_totals.cost_usd,
        total_redactions,
        avg_ttft_ms,
        ttft_samples.into_median(),
        tps_samples.into_median(),
        by_provider_map,
        by_model_map,
        by_group_map,
        by_client_key_map,
        by_agent_map,
        source_breakdown,
    );

    let series = bucket_state.map(|(_, _, b)| b).unwrap_or_default();

    Ok(CombinedUsageResult {
        summary,
        series,
        recent_requests,
    })
}

fn replace_single_file_in_tx(
    tx: &rusqlite::Transaction<'_>,
    file: &LocalSessionFileRow,
    calls: &[LocalSessionCallRow],
    scanned_at: &str,
) -> Result<usize> {
    tx.prepare_cached("DELETE FROM local_session_calls WHERE source_file = ?1").map_err(db_err)?
        .execute(params![&file.path]).map_err(db_err)?;

    {
        let mut insert_call = tx.prepare_cached(
            "INSERT OR REPLACE INTO local_session_calls (
                id, source_file, ts, agent_id, provider_id, model_id,
                input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                reasoning_tokens, cost_usd, latency_ms, ttft_ms, session_id, via_pica
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14, ?15, ?16
             )",
        ).map_err(db_err)?;
        for call in calls {
            insert_call.execute(params![
                call.id,
                call.source_file,
                format_ts(call.ts),
                call.agent_id,
                call.provider_id,
                call.model_id,
                call.input_tokens.min(i64::MAX as u64) as i64,
                call.output_tokens.min(i64::MAX as u64) as i64,
                call.cache_read_tokens.min(i64::MAX as u64) as i64,
                call.cache_write_tokens.min(i64::MAX as u64) as i64,
                call.reasoning_tokens.min(i64::MAX as u64) as i64,
                call.cost_usd,
                call.latency_ms.min(i64::MAX as u64) as i64,
                call.ttft_ms.map(|v| v.min(i64::MAX as u64) as i64),
                call.session_id,
                i64::from(call.via_pica),
            ]).map_err(db_err)?;
        }
    }

    tx.prepare_cached(
        "INSERT OR REPLACE INTO local_session_files (
            path, agent_id, mtime_ns, size_bytes, scanned_at
         ) VALUES (?1, ?2, ?3, ?4, ?5)",
    ).map_err(db_err)?
    .execute(params![
        file.path,
        file.agent_id,
        file.mtime_ns,
        file.size_bytes.min(i64::MAX as u64) as i64,
        scanned_at,
    ]).map_err(db_err)?;

    Ok(calls.len())
}

fn local_session_scan_meta_conn(
    conn: &Connection,
) -> Result<(u64, Option<DateTime<Utc>>, Vec<String>)> {
    let (count, max_scanned_raw): (i64, Option<String>) = conn.query_row(
        "SELECT COUNT(*), MAX(scanned_at) FROM local_session_files",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(db_err)?;
    let last_scan_at = match max_scanned_raw {
        Some(raw) => Some(parse_ts(&raw)?),
        None => None,
    };

    let mut stmt =
        conn.prepare("SELECT DISTINCT agent_id FROM local_session_files ORDER BY agent_id ASC").map_err(db_err)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0)).map_err(db_err)?;
    let mut agents = Vec::new();
    for row in rows {
        agents.push(row.map_err(db_err)?);
    }

    Ok((count.max(0) as u64, last_scan_at, agents))
}

fn init_usage_buckets(
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    bucket_hours: u32,
) -> Result<Option<(i64, i64, Vec<UsageBucket>)>> {
    const MAX_BUCKETS: usize = 10_000;
    if since > now {
        return Ok(None);
    }

    let step_hours = bucket_hours.max(1) as i64;
    let step_secs = step_hours * 3600;
    let align_secs = if step_hours >= 24 {
        86_400
    } else if step_hours == 1 {
        3_600
    } else {
        step_secs
    };

    let aligned_since_secs = since.timestamp().div_euclid(align_secs) * align_secs;
    let now_secs = now.timestamp();

    let mut buckets = Vec::new();
    let mut cursor = aligned_since_secs;
    while cursor <= now_secs && buckets.len() < MAX_BUCKETS {
        let start_ts = DateTime::from_timestamp(cursor, 0)
            .ok_or_else(|| CoreError::Config(format!("invalid bucket timestamp: {cursor}")))?;
        let label = if step_hours >= 24 {
            start_ts.format("%m-%d").to_string()
        } else if step_hours == 1 {
            start_ts.format("%H:00").to_string()
        } else {
            start_ts.format("%H:%M").to_string()
        };
        buckets.push(UsageBucket {
            label,
            start_ts,
            requests: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.0,
        });
        cursor = match cursor.checked_add(step_secs) {
            Some(next) => next,
            None => break,
        };
    }

    if buckets.is_empty() {
        Ok(None)
    } else {
        Ok(Some((aligned_since_secs, step_secs, buckets)))
    }
}

fn filter_is_set(opt: &Option<String>) -> bool {
    opt.as_deref().map(str::trim).is_some_and(|s| !s.is_empty())
}

fn build_local_filter_where(since_str: &str, filter: &UsageFilter) -> (String, Vec<SqlValue>) {
    let mut clauses = vec!["ts >= ?1".to_string()];
    let mut values = vec![SqlValue::Text(since_str.to_string())];

    let mut push_eq = |column: &str, value: &Option<String>| {
        if let Some(v) = value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let idx = values.len() + 1;
            clauses.push(format!("{column} = ?{idx}"));
            values.push(SqlValue::Text(v.to_string()));
        }
    };

    push_eq("provider_id", &filter.provider_id);
    push_eq("model_id", &filter.model_id);
    push_eq("agent_id", &filter.agent_id);

    (clauses.join(" AND "), values)
}

fn matches_gateway_filter(rec: &UsageRecord, filter: &UsageFilter) -> bool {
    let eq_opt = |actual: Option<&str>, expected: &Option<String>| -> bool {
        match expected.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => true,
            Some(exp) => actual == Some(exp),
        }
    };
    eq_opt(Some(rec.provider_id.as_str()), &filter.provider_id)
        && eq_opt(Some(rec.model_id.as_str()), &filter.model_id)
        && eq_opt(rec.group_id.as_deref(), &filter.group_id)
        && eq_opt(rec.client_key_id.as_deref(), &filter.client_key_id)
        && eq_opt(rec.agent_id.as_deref(), &filter.agent_id)
}

fn bare_model_id(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let after_slash = lower.rsplit('/').next().unwrap_or(&lower);
    after_slash
        .rsplit(':')
        .next()
        .unwrap_or(after_slash)
        .to_string()
}

struct GatewayDedupEntry {
    ts_secs: i64,
    end_ts_secs: i64,
    bare_model: String,
    in_total: u64,
    output_tokens: u64,
    agent_id: Option<String>,
    used: bool,
}

fn dedup_local_against_gateway(
    gateway_rows: &[UsageRecord],
    local_rows: Vec<UsageRecord>,
) -> Vec<UsageRecord> {
    if gateway_rows.is_empty() || local_rows.is_empty() {
        return local_rows;
    }

    let mut entries = Vec::with_capacity(gateway_rows.len());
    for gw in gateway_rows {
        if gw.output_tokens == 0 {
            continue;
        }
        let ts_secs = gw.ts.timestamp();
        let dur_secs = (gw.latency_ms / 1000).min(i64::MAX as u64) as i64;
        entries.push(GatewayDedupEntry {
            ts_secs,
            end_ts_secs: ts_secs.saturating_add(dur_secs),
            bare_model: bare_model_id(&gw.model_id),
            in_total: gw.input_tokens.saturating_add(gw.cache_read_tokens),
            output_tokens: gw.output_tokens,
            agent_id: gw
                .agent_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            used: false,
        });
    }

    // `gw_all` comes ordered by `ts ASC`; enforce the invariant defensively before binary search.
    if entries.windows(2).any(|w| w[0].ts_secs > w[1].ts_secs) {
        entries.sort_by_key(|e| e.ts_secs);
    }

    // Per output_tokens bucket: indices ordered by ts_secs ASC + monotonic prefix max of end_ts_secs
    // so both bounds of `[entry.ts_secs - 30, entry.end_ts_secs + 30]` narrow via `partition_point`.
    let mut by_output_tokens: HashMap<u64, (Vec<usize>, Vec<i64>)> = HashMap::new();
    for (idx, entry) in entries.iter().enumerate() {
        let (indices, prefix_max_end) = by_output_tokens.entry(entry.output_tokens).or_default();
        let next_max_end = prefix_max_end
            .last()
            .copied()
            .map_or(entry.end_ts_secs, |prev| prev.max(entry.end_ts_secs));
        indices.push(idx);
        prefix_max_end.push(next_max_end);
    }

    let mut kept = Vec::with_capacity(local_rows.len());
    for local in local_rows {
        if local.output_tokens > 0 {
            if let Some((candidates, prefix_max_end)) = by_output_tokens.get(&local.output_tokens) {
                let local_ts = local.ts.timestamp();
                let local_model = bare_model_id(&local.model_id);
                let local_in_total = local.input_tokens.saturating_add(local.cache_read_tokens);
                let local_agent = local
                    .agent_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let lower = prefix_max_end
                    .partition_point(|&max_end| max_end < local_ts.saturating_sub(DEDUP_WINDOW_SECS));
                let upper = candidates.partition_point(|&idx| {
                    entries[idx].ts_secs <= local_ts.saturating_add(DEDUP_WINDOW_SECS)
                });

                let mut best: Option<((u64, u64), usize)> = None;
                if lower < upper {
                    for &idx in &candidates[lower..upper] {
                        let entry = &entries[idx];
                        if entry.used {
                            continue;
                        }
                        let interval_dist = if local_ts < entry.ts_secs {
                            entry.ts_secs.abs_diff(local_ts)
                        } else if local_ts > entry.end_ts_secs {
                            local_ts.abs_diff(entry.end_ts_secs)
                        } else {
                            0
                        };
                        if interval_dist > DEDUP_WINDOW_SECS as u64 {
                            continue;
                        }

                        if let (Some(la), Some(ga)) = (local_agent, entry.agent_id.as_deref()) {
                            if !la.eq_ignore_ascii_case(ga) {
                                continue;
                            }
                        }

                        let model_matches = !local_model.is_empty() && local_model == entry.bare_model;
                        let input_matches = local_in_total > 0 && local_in_total == entry.in_total;
                        if !(model_matches || input_matches) {
                            continue;
                        }

                        let endpoint_dist = local_ts
                            .abs_diff(entry.end_ts_secs)
                            .min(local_ts.abs_diff(entry.ts_secs));
                        let score = (interval_dist, endpoint_dist);
                        match best {
                            None => best = Some((score, idx)),
                            Some((best_score, _)) if score < best_score => {
                                best = Some((score, idx));
                            }
                            _ => {}
                        }
                    }
                }
                if let Some((_, matched_idx)) = best {
                    entries[matched_idx].used = true;
                    continue;
                }
            }
        }
        kept.push(local);
    }

    kept
}

struct MinRecentRecord(UsageRecord);

impl PartialEq for MinRecentRecord {
    fn eq(&self, other: &Self) -> bool {
        self.0.ts == other.0.ts && self.0.id == other.0.id
    }
}

impl Eq for MinRecentRecord {}

impl PartialOrd for MinRecentRecord {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MinRecentRecord {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reverse order so BinaryHeap::peek() holds the oldest of the top-K newest records.
        other
            .0
            .ts
            .cmp(&self.0.ts)
            .then_with(|| other.0.id.cmp(&self.0.id))
    }
}

fn select_top_recent(mut active: Vec<UsageRecord>, limit: usize) -> Vec<UsageRecord> {
    if limit == 0 || active.is_empty() {
        return Vec::new();
    }
    if active.len() <= limit {
        active.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| b.id.cmp(&a.id)));
        return active;
    }

    let mut heap: BinaryHeap<MinRecentRecord> = BinaryHeap::with_capacity(limit);
    // Iterate in reverse since SQL queries return `ts ASC`; older entries skip in O(1).
    for rec in active.into_iter().rev() {
        if heap.len() < limit {
            heap.push(MinRecentRecord(rec));
        } else if let Some(mut oldest) = heap.peek_mut() {
            let is_newer = rec.ts > oldest.0.ts
                || (rec.ts == oldest.0.ts && rec.id > oldest.0.id);
            if is_newer {
                *oldest = MinRecentRecord(rec);
            }
        }
    }

    let mut out: Vec<UsageRecord> = heap.into_iter().map(|r| r.0).collect();
    out.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| b.id.cmp(&a.id)));
    out
}

#[derive(Clone, Copy)]
struct TimedSample {
    ts: DateTime<Utc>,
    value: f64,
}

impl PartialEq for TimedSample {
    fn eq(&self, other: &Self) -> bool {
        self.ts == other.ts && self.value.total_cmp(&other.value).is_eq()
    }
}

impl Eq for TimedSample {}

impl PartialOrd for TimedSample {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimedSample {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reverse ts so BinaryHeap::peek() holds the oldest sample to evict first.
        other
            .ts
            .cmp(&self.ts)
            .then_with(|| other.value.total_cmp(&self.value))
    }
}

struct BoundedNewestSamples {
    cap: usize,
    heap: BinaryHeap<TimedSample>,
}

impl BoundedNewestSamples {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            heap: BinaryHeap::new(),
        }
    }

    fn push(&mut self, ts: DateTime<Utc>, value: f64) {
        if self.cap == 0 || !value.is_finite() {
            return;
        }
        if self.heap.len() < self.cap {
            self.heap.push(TimedSample { ts, value });
        } else if let Some(mut oldest) = self.heap.peek_mut() {
            if ts > oldest.ts {
                *oldest = TimedSample { ts, value };
            }
        }
    }

    fn into_median(self) -> f64 {
        let mut values: Vec<f64> = self.heap.into_iter().map(|s| s.value).collect();
        compute_median(&mut values)
    }
}

fn csv_escape_field(raw: &str) -> String {
    if raw.contains([',', '"', '\n', '\r']) {
        let escaped = raw.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        raw.to_string()
    }
}

/// Renders usage records as RFC-4180 CSV with the canonical pica header.
pub fn render_usage_csv(records: &[UsageRecord]) -> String {
    let mut out = String::from(
        "id,ts,client_key_id,provider_id,model_id,group_id,agent_id,protocol,status_code,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,reasoning_tokens,cost_usd,latency_ms,ttft_ms,redacted_count,streamed,error_kind,source\n",
    );
    for rec in records {
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:.6},{},{},{},{},{},{}",
            csv_escape_field(&rec.id),
            csv_escape_field(&rec.ts.to_rfc3339()),
            csv_escape_field(rec.client_key_id.as_deref().unwrap_or("")),
            csv_escape_field(&rec.provider_id),
            csv_escape_field(&rec.model_id),
            csv_escape_field(rec.group_id.as_deref().unwrap_or("")),
            csv_escape_field(rec.agent_id.as_deref().unwrap_or("")),
            csv_escape_field(&rec.protocol),
            rec.status_code,
            rec.input_tokens,
            rec.output_tokens,
            rec.cache_read_tokens,
            rec.cache_write_tokens,
            rec.reasoning_tokens,
            rec.cost_usd,
            rec.latency_ms,
            rec.ttft_ms.map(|v| v.to_string()).unwrap_or_default(),
            rec.redacted_count,
            rec.streamed,
            csv_escape_field(rec.error_kind.as_deref().unwrap_or("")),
            csv_escape_field(rec.source.as_deref().unwrap_or("gateway")),
        );
    }
    out
}

fn source_totals_from_records(records: &[UsageRecord]) -> SourceTotals {
    let mut totals = SourceTotals::default();
    for rec in records {
        totals.requests = totals.requests.saturating_add(1);
        totals.input_tokens = totals.input_tokens.saturating_add(rec.input_tokens);
        totals.output_tokens = totals.output_tokens.saturating_add(rec.output_tokens);
        totals.cache_read_tokens = totals.cache_read_tokens.saturating_add(rec.cache_read_tokens);
        totals.cache_write_tokens =
            totals.cache_write_tokens.saturating_add(rec.cache_write_tokens);
        totals.reasoning_tokens = totals.reasoning_tokens.saturating_add(rec.reasoning_tokens);
        totals.cost_usd += rec.cost_usd;
    }
    totals
}

#[derive(Default)]
struct DimAccum {
    request_count: u64,
    error_count: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    reasoning_tokens: u64,
    cost_usd: f64,
    latency_sum: u128,
}

struct RowMetrics {
    is_err: bool,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    reasoning_tokens: u64,
    cost_usd: f64,
    latency_ms: u64,
}

fn add_dim_str(map: &mut BTreeMap<String, DimAccum>, key: &str, m: &RowMetrics) {
    if let Some(acc) = map.get_mut(key) {
        acc.add_metrics(m);
    } else {
        let mut acc = DimAccum::default();
        acc.add_metrics(m);
        map.insert(key.to_string(), acc);
    }
}

fn add_nested_dim_str(
    map: &mut BTreeMap<String, BTreeMap<String, DimAccum>>,
    outer: &str,
    inner: &str,
    m: &RowMetrics,
) {
    if let Some(inner_map) = map.get_mut(outer) {
        add_dim_str(inner_map, inner, m);
    } else {
        let mut inner_map = BTreeMap::new();
        let mut acc = DimAccum::default();
        acc.add_metrics(m);
        inner_map.insert(inner.to_string(), acc);
        map.insert(outer.to_string(), inner_map);
    }
}

impl DimAccum {
    fn add_metrics(&mut self, m: &RowMetrics) {
        self.request_count = self.request_count.saturating_add(1);
        if m.is_err {
            self.error_count = self.error_count.saturating_add(1);
        }
        self.input_tokens = self.input_tokens.saturating_add(m.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(m.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(m.cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(m.cache_write_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(m.reasoning_tokens);
        self.cost_usd += m.cost_usd;
        self.latency_sum = self.latency_sum.saturating_add(u128::from(m.latency_ms));
    }

    fn add(&mut self, rec: &UsageRecord, is_err: bool) {
        self.add_metrics(&RowMetrics {
            is_err,
            input_tokens: rec.input_tokens,
            output_tokens: rec.output_tokens,
            cache_read_tokens: rec.cache_read_tokens,
            cache_write_tokens: rec.cache_write_tokens,
            reasoning_tokens: rec.reasoning_tokens,
            cost_usd: rec.cost_usd,
            latency_ms: rec.latency_ms,
        });
    }

    fn avg_latency_ms(&self) -> f64 {
        if self.request_count == 0 {
            0.0
        } else {
            self.latency_sum as f64 / self.request_count as f64
        }
    }
}

fn is_error_record(rec: &UsageRecord) -> bool {
    rec.status_code >= 400
        || rec
            .error_kind
            .as_deref()
            .is_some_and(|k| k != "client_disconnected")
}

fn aggregate_combined_summary(
    since: DateTime<Utc>,
    records: &[UsageRecord],
    total_redactions: u64,
    source_breakdown: UsageSourceBreakdown,
) -> UsageSummary {
    let mut total_requests = 0u64;
    let mut error_requests = 0u64;
    let mut total_input_tokens = 0u64;
    let mut total_output_tokens = 0u64;
    let mut total_cache_read_tokens = 0u64;
    let mut total_cache_write_tokens = 0u64;
    let mut total_reasoning_tokens = 0u64;
    let mut total_cost_usd = 0.0f64;

    let mut ttft_sum = 0.0f64;
    let mut ttft_count = 0u64;
    let mut ttft_samples = BoundedNewestSamples::new(MAX_MEDIAN_SAMPLES);
    let mut tps_samples = BoundedNewestSamples::new(MAX_MEDIAN_SAMPLES);

    let mut by_provider_map: BTreeMap<String, DimAccum> = BTreeMap::new();
    let mut by_model_map: BTreeMap<(String, String), DimAccum> = BTreeMap::new();
    let mut by_group_map: BTreeMap<String, DimAccum> = BTreeMap::new();
    let mut by_client_key_map: BTreeMap<String, DimAccum> = BTreeMap::new();
    let mut by_agent_map: BTreeMap<String, DimAccum> = BTreeMap::new();

    for rec in records {
        let is_err = is_error_record(rec);
        total_requests = total_requests.saturating_add(1);
        if is_err {
            error_requests = error_requests.saturating_add(1);
        }
        total_input_tokens = total_input_tokens.saturating_add(rec.input_tokens);
        total_output_tokens = total_output_tokens.saturating_add(rec.output_tokens);
        total_cache_read_tokens = total_cache_read_tokens.saturating_add(rec.cache_read_tokens);
        total_cache_write_tokens = total_cache_write_tokens.saturating_add(rec.cache_write_tokens);
        total_reasoning_tokens = total_reasoning_tokens.saturating_add(rec.reasoning_tokens);
        total_cost_usd += rec.cost_usd;

        if let Some(ttft) = rec.ttft_ms.filter(|&v| v > 0) {
            let ttft_f = ttft as f64;
            ttft_sum += ttft_f;
            ttft_count = ttft_count.saturating_add(1);
            ttft_samples.push(rec.ts, ttft_f);
        }
        if rec.streamed && rec.output_tokens >= 16 {
            let ttft = rec.ttft_ms.unwrap_or(0);
            if rec.latency_ms > ttft {
                let decode_ms = rec.latency_ms - ttft;
                let tps = (rec.output_tokens as f64) * 1000.0 / (decode_ms as f64);
                if tps.is_finite() {
                    tps_samples.push(rec.ts, tps);
                }
            }
        }

        by_provider_map
            .entry(rec.provider_id.clone())
            .or_default()
            .add(rec, is_err);
        by_model_map
            .entry((rec.provider_id.clone(), rec.model_id.clone()))
            .or_default()
            .add(rec, is_err);
        if let Some(gid) = rec.group_id.as_deref().filter(|s| !s.trim().is_empty()) {
            by_group_map
                .entry(gid.to_string())
                .or_default()
                .add(rec, is_err);
        }
        if let Some(ck) = rec
            .client_key_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            by_client_key_map
                .entry(ck.to_string())
                .or_default()
                .add(rec, is_err);
        }
        if let Some(aid) = rec.agent_id.as_deref().filter(|s| !s.trim().is_empty()) {
            by_agent_map
                .entry(aid.to_string())
                .or_default()
                .add(rec, is_err);
        }
    }

    let avg_ttft_ms = if ttft_count == 0 {
        0.0
    } else {
        ttft_sum / ttft_count as f64
    };
    finalize_usage_summary(
        since,
        total_requests,
        error_requests,
        total_input_tokens,
        total_output_tokens,
        total_cache_read_tokens,
        total_cache_write_tokens,
        total_reasoning_tokens,
        total_cost_usd,
        total_redactions,
        avg_ttft_ms,
        ttft_samples.into_median(),
        tps_samples.into_median(),
        by_provider_map,
        by_model_map,
        by_group_map,
        by_client_key_map,
        by_agent_map,
        source_breakdown,
    )
}

#[allow(clippy::too_many_arguments)]
fn finalize_usage_summary(
    since: DateTime<Utc>,
    total_requests: u64,
    error_requests: u64,
    total_input_tokens: u64,
    total_output_tokens: u64,
    total_cache_read_tokens: u64,
    total_cache_write_tokens: u64,
    total_reasoning_tokens: u64,
    total_cost_usd: f64,
    total_redactions: u64,
    avg_ttft_ms: f64,
    median_ttft_ms: f64,
    median_tps: f64,
    by_provider_map: BTreeMap<String, DimAccum>,
    by_model_map: BTreeMap<(String, String), DimAccum>,
    by_group_map: BTreeMap<String, DimAccum>,
    by_client_key_map: BTreeMap<String, DimAccum>,
    by_agent_map: BTreeMap<String, DimAccum>,
    source_breakdown: UsageSourceBreakdown,
) -> UsageSummary {
    let by_provider: Vec<ProviderUsageStat> = by_provider_map
        .into_iter()
        .map(|(provider_id, a)| ProviderUsageStat {
            provider_id,
            request_count: a.request_count,
            error_count: a.error_count,
            input_tokens: a.input_tokens,
            output_tokens: a.output_tokens,
            cache_read_tokens: a.cache_read_tokens,
            cost_usd: a.cost_usd,
            avg_latency_ms: a.avg_latency_ms(),
        })
        .collect();

    let mut by_model: Vec<ModelUsageStat> = by_model_map
        .into_iter()
        .map(|((provider_id, model_id), a)| ModelUsageStat {
            provider_id,
            model_id,
            request_count: a.request_count,
            error_count: a.error_count,
            input_tokens: a.input_tokens,
            output_tokens: a.output_tokens,
            cache_read_tokens: a.cache_read_tokens,
            cache_write_tokens: a.cache_write_tokens,
            reasoning_tokens: a.reasoning_tokens,
            cost_usd: a.cost_usd,
            avg_latency_ms: a.avg_latency_ms(),
        })
        .collect();
    by_model.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.request_count.cmp(&a.request_count))
            .then_with(|| a.provider_id.cmp(&b.provider_id))
            .then_with(|| a.model_id.cmp(&b.model_id))
    });

    let mut by_group: Vec<GroupUsageStat> = by_group_map
        .into_iter()
        .map(|(group_id, a)| GroupUsageStat {
            group_id,
            request_count: a.request_count,
            error_count: a.error_count,
            input_tokens: a.input_tokens,
            output_tokens: a.output_tokens,
            cache_read_tokens: a.cache_read_tokens,
            cache_write_tokens: a.cache_write_tokens,
            reasoning_tokens: a.reasoning_tokens,
            cost_usd: a.cost_usd,
            avg_latency_ms: a.avg_latency_ms(),
        })
        .collect();
    by_group.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.request_count.cmp(&a.request_count))
            .then_with(|| a.group_id.cmp(&b.group_id))
    });

    let mut by_client_key: Vec<ClientKeyUsageStat> = by_client_key_map
        .into_iter()
        .map(|(client_key_id, a)| ClientKeyUsageStat {
            client_key_id,
            request_count: a.request_count,
            error_count: a.error_count,
            input_tokens: a.input_tokens,
            output_tokens: a.output_tokens,
            cache_read_tokens: a.cache_read_tokens,
            cache_write_tokens: a.cache_write_tokens,
            reasoning_tokens: a.reasoning_tokens,
            cost_usd: a.cost_usd,
            avg_latency_ms: a.avg_latency_ms(),
        })
        .collect();
    by_client_key.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.request_count.cmp(&a.request_count))
            .then_with(|| a.client_key_id.cmp(&b.client_key_id))
    });

    let mut by_agent: Vec<AgentUsageStat> = by_agent_map
        .into_iter()
        .map(|(agent_id, a)| AgentUsageStat {
            agent_id,
            request_count: a.request_count,
            error_count: a.error_count,
            input_tokens: a.input_tokens,
            output_tokens: a.output_tokens,
            cache_read_tokens: a.cache_read_tokens,
            cache_write_tokens: a.cache_write_tokens,
            reasoning_tokens: a.reasoning_tokens,
            cost_usd: a.cost_usd,
            avg_latency_ms: a.avg_latency_ms(),
        })
        .collect();
    by_agent.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.request_count.cmp(&a.request_count))
            .then_with(|| a.agent_id.cmp(&b.agent_id))
    });

    UsageSummary {
        since,
        total_requests,
        error_requests,
        total_input_tokens,
        total_output_tokens,
        total_cache_read_tokens,
        total_cache_write_tokens,
        total_reasoning_tokens,
        total_cost_usd,
        total_redactions,
        avg_ttft_ms,
        median_ttft_ms,
        median_tps,
        by_provider,
        by_model,
        by_group,
        by_client_key,
        by_agent,
        source_breakdown: Some(source_breakdown),
    }
}

fn build_filter_where(since_str: &str, filter: &UsageFilter) -> (String, Vec<SqlValue>) {
    let mut clauses = vec!["ts >= ?1".to_string()];
    let mut values = vec![SqlValue::Text(since_str.to_string())];

    let mut push_eq = |column: &str, value: &Option<String>| {
        if let Some(v) = value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let idx = values.len() + 1;
            clauses.push(format!("{column} = ?{idx}"));
            values.push(SqlValue::Text(v.to_string()));
        }
    };

    push_eq("provider_id", &filter.provider_id);
    push_eq("model_id", &filter.model_id);
    push_eq("group_id", &filter.group_id);
    push_eq("client_key_id", &filter.client_key_id);
    push_eq("agent_id", &filter.agent_id);

    (clauses.join(" AND "), values)
}

fn compute_median(samples: &mut [f64]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(f64::total_cmp);
    let mid = samples.len() / 2;
    if samples.len() % 2 == 1 {
        samples[mid]
    } else {
        (samples[mid - 1] + samples[mid]) / 2.0
    }
}

fn format_ts(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Micros, true)
}

struct RawUsageRow {
    id: String,
    ts_str: String,
    client_key_id: Option<String>,
    provider_id: String,
    model_id: String,
    group_id: Option<String>,
    protocol: String,
    status_code: i64,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    reasoning_tokens: i64,
    cost_usd: f64,
    latency_ms: i64,
    ttft_ms: Option<i64>,
    redacted_count: i64,
    streamed: i64,
    error_kind: Option<String>,
    agent_id: Option<String>,
}

fn row_to_usage_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawUsageRow> {
    Ok(RawUsageRow {
        id: row.get(0)?,
        ts_str: row.get(1)?,
        client_key_id: row.get(2)?,
        provider_id: row.get(3)?,
        model_id: row.get(4)?,
        group_id: row.get(5)?,
        protocol: row.get(6)?,
        status_code: row.get(7)?,
        input_tokens: row.get(8)?,
        output_tokens: row.get(9)?,
        cache_read_tokens: row.get(10)?,
        cache_write_tokens: row.get(11)?,
        reasoning_tokens: row.get(12)?,
        cost_usd: row.get(13)?,
        latency_ms: row.get(14)?,
        ttft_ms: row.get(15)?,
        redacted_count: row.get(16)?,
        streamed: row.get(17)?,
        error_kind: row.get(18)?,
        agent_id: row.get(19)?,
    })
}

fn collect_usage_records<I>(rows: I) -> Result<Vec<UsageRecord>>
where
    I: Iterator<Item = rusqlite::Result<RawUsageRow>>,
{
    let mut out = Vec::new();
    for item in rows {
        let raw = item.map_err(db_err)?;
        out.push(UsageRecord {
            id: raw.id,
            ts: parse_ts(&raw.ts_str)?,
            client_key_id: raw.client_key_id,
            provider_id: raw.provider_id,
            model_id: raw.model_id,
            group_id: raw.group_id,
            protocol: raw.protocol,
            status_code: raw.status_code.clamp(0, u16::MAX as i64) as u16,
            input_tokens: raw.input_tokens.max(0) as u64,
            output_tokens: raw.output_tokens.max(0) as u64,
            cache_read_tokens: raw.cache_read_tokens.max(0) as u64,
            cache_write_tokens: raw.cache_write_tokens.max(0) as u64,
            reasoning_tokens: raw.reasoning_tokens.max(0) as u64,
            cost_usd: raw.cost_usd,
            latency_ms: raw.latency_ms.max(0) as u64,
            ttft_ms: raw.ttft_ms.map(|v| v.max(0) as u64),
            redacted_count: raw.redacted_count.max(0) as u32,
            streamed: raw.streamed != 0,
            error_kind: raw.error_kind,
            agent_id: raw.agent_id,
            source: None,
        });
    }
    Ok(out)
}

type RedactionEventRow = (i64, String, String, String, String, i64, String);

fn collect_redaction_events<I>(rows: I) -> Result<Vec<RedactionEventRecord>>
where
    I: Iterator<Item = rusqlite::Result<RedactionEventRow>>,
{
    let mut out = Vec::new();
    for item in rows {
        let (id, ts_str, request_id, kind, action, value_len, prefix_hint) = item.map_err(db_err)?;
        out.push(RedactionEventRecord {
            id: Some(id),
            ts: parse_ts(&ts_str)?,
            request_id,
            kind,
            action,
            value_len: value_len.max(0) as u32,
            prefix_hint,
        });
    }
    Ok(out)
}

fn parse_ts(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| CoreError::Config(format!("invalid RFC3339 timestamp '{raw}': {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use tempfile::TempDir;

    #[test]
    fn usage_db_file_permissions_wal_and_roundtrip() {
        let tmp = TempDir::new().expect("tempdir");
        let db_path = tmp.path().join("usage.db");
        let db = UsageDb::open(&db_path).expect("open db");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&db_path)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let now = Utc::now();
        db.record_request(&UsageRecord {
            id: "req-1".into(),
            ts: now,
            client_key_id: Some("ck_1".into()),
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: Some("coding".into()),
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 1000,
            output_tokens: 500,
            cache_read_tokens: 200,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.0075,
            latency_ms: 420,
            ttft_ms: Some(120),
            redacted_count: 1,
            streamed: true,
            error_kind: None,
            agent_id: Some("claude-code".into()),
            source: None,
        })
        .expect("record 1");

        let recent = db.recent_requests(10).expect("recent");
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].id, "req-1");
        assert!(recent[0].streamed);
        assert_eq!(recent[0].ttft_ms, Some(120));
        assert_eq!(recent[0].agent_id.as_deref(), Some("claude-code"));
    }

    #[test]
    fn usage_aggregation_client_budgets_quotas_and_redaction_metadata() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();
        let old = now - Duration::days(2);

        // Older request outside the 24h window.
        db.record_request(&UsageRecord {
            id: "req-old".into(),
            ts: old,
            client_key_id: Some("ck_a".into()),
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 5000,
            output_tokens: 1000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.50,
            latency_ms: 300,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("old");

        // Recent requests inside window.
        db.record_request(&UsageRecord {
            id: "req-2".into(),
            ts: now - Duration::minutes(10),
            client_key_id: Some("ck_a".into()),
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: Some("default".into()),
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 2000,
            output_tokens: 500,
            cache_read_tokens: 100,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.02,
            latency_ms: 200,
            ttft_ms: Some(50),
            redacted_count: 1,
            streamed: true,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("req-2");

        db.record_request(&UsageRecord {
            id: "req-3".into(),
            ts: now - Duration::minutes(5),
            client_key_id: Some("ck_b".into()),
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4-20250514".into(),
            group_id: Some("default".into()),
            protocol: "anthropic".into(),
            status_code: 429,
            input_tokens: 100,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.0,
            latency_ms: 80,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: Some("rate_limited".into()),
            agent_id: None,
            source: None,
        })
        .expect("req-3");

        let ev_id = db
            .record_redaction_event(&RedactionEventRecord {
                id: None,
                ts: now - Duration::minutes(10),
                request_id: "req-2".into(),
                kind: "aws_access_key".into(),
                action: "redact".into(),
                value_len: 20,
                prefix_hint: "AKIA...".into(),
            })
            .expect("redaction");
        assert!(ev_id > 0);

        // Overlong prefix hints are truncated defensively.
        db.record_redaction_event(&RedactionEventRecord {
            id: None,
            ts: now - Duration::minutes(1),
            request_id: "req-2".into(),
            kind: "openai_key".into(),
            action: "block".into(),
            value_len: 51,
            prefix_hint: "sk-proj-0123456789abcdefghijklmnopqrstuvwxyz".into(),
        })
        .expect("redaction 2");

        let redactions = db.recent_redactions(10).expect("recent redactions");
        assert_eq!(redactions.len(), 2);
        assert!(redactions[0].prefix_hint.chars().count() <= MAX_PREFIX_HINT_CHARS);
        assert_eq!(redactions[1].kind, "aws_access_key");

        let since = now - Duration::hours(1);
        let summary = db.usage_summary(since).expect("summary");
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.error_requests, 1);
        assert_eq!(summary.total_input_tokens, 2100);
        assert_eq!(summary.total_output_tokens, 500);
        assert_eq!(summary.total_cache_read_tokens, 100);
        assert!((summary.total_cost_usd - 0.02).abs() < 1e-9);
        assert_eq!(summary.total_redactions, 2);
        assert_eq!(summary.by_provider.len(), 2);
        assert_eq!(summary.by_provider[0].provider_id, "anthropic");
        assert_eq!(summary.by_provider[0].error_count, 1);
        assert_eq!(summary.by_provider[1].provider_id, "openai");
        assert_eq!(summary.by_provider[1].request_count, 1);

        let (spend, tokens) = db
            .client_spend_and_tokens_since("ck_a", since)
            .expect("client spend");
        assert!((spend - 0.02).abs() < 1e-9);
        assert_eq!(tokens, 2600);

        // Quota upsert and overwrite.
        let reset = now + Duration::hours(4);
        db.upsert_quota(&QuotaSignal {
            member_key: "openai:gpt-4o".into(),
            window_name: "5h".into(),
            remaining_pct: 80.0,
            resets_at: Some(reset),
            remaining_usd: Some(12.5),
            updated_at: now,
        })
        .expect("upsert 1");
        db.upsert_quota(&QuotaSignal {
            member_key: "openai:gpt-4o".into(),
            window_name: "5h".into(),
            remaining_pct: 42.5,
            resets_at: Some(reset),
            remaining_usd: Some(6.25),
            updated_at: now + Duration::seconds(10),
        })
        .expect("upsert 2");

        let quotas = db.list_quotas().expect("list quotas");
        assert_eq!(quotas.len(), 1);
        assert!((quotas[0].remaining_pct - 42.5).abs() < 1e-9);
        assert_eq!(quotas[0].remaining_usd, Some(6.25));
    }

    #[test]
    fn usage_series_recent_requests_since_and_redaction_summary() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();

        // Record one request 2 days ago and two requests recently (one with reasoning tokens).
        db.record_request(&UsageRecord {
            id: "old".into(),
            ts: now - Duration::days(2),
            client_key_id: None,
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 1000,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 300,
            cost_usd: 0.1,
            latency_ms: 100,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("old");

        db.record_request(&UsageRecord {
            id: "recent-1".into(),
            ts: now - Duration::minutes(30),
            client_key_id: None,
            provider_id: "openai".into(),
            model_id: "o3-mini".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 500,
            output_tokens: 200,
            cache_read_tokens: 10,
            cache_write_tokens: 0,
            reasoning_tokens: 150,
            cost_usd: 0.05,
            latency_ms: 120,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("recent 1");

        db.record_request(&UsageRecord {
            id: "recent-2".into(),
            ts: now - Duration::minutes(5),
            client_key_id: None,
            provider_id: "openai".into(),
            model_id: "o3-mini".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 200,
            output_tokens: 100,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 50,
            cost_usd: 0.02,
            latency_ms: 80,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("recent 2");

        // Summary includes total_reasoning_tokens for the window.
        let since_24h = now - Duration::hours(24);
        let combined_24h = db
            .usage_combined(since_24h, 1, 10, UsageScope::Gateway, &UsageFilter::default())
            .expect("combined 24h");
        assert_eq!(combined_24h.summary.total_reasoning_tokens, 200);

        // recent_requests excludes older records outside the window.
        let recent_24h = combined_24h.recent_requests;
        assert_eq!(recent_24h.len(), 2);
        assert!(recent_24h.iter().all(|r| r.id != "old"));

        let recent_all = db
            .usage_combined(
                now - Duration::days(5),
                24,
                10,
                UsageScope::Gateway,
                &UsageFilter::default(),
            )
            .expect("recent all")
            .recent_requests;
        assert_eq!(recent_all.len(), 3);

        // Hourly series produces continuous zero-filled buckets covering [since, now].
        let since_6h = now - Duration::hours(6);
        let hourly = db
            .usage_combined(since_6h, 1, 0, UsageScope::Gateway, &UsageFilter::default())
            .expect("hourly series")
            .series;
        assert!(hourly.len() >= 6 && hourly.len() <= 8, "len={}", hourly.len());
        for w in hourly.windows(2) {
            assert_eq!(w[1].start_ts - w[0].start_ts, Duration::hours(1));
        }
        for b in &hourly {
            assert!(b.label.ends_with(":00"), "label: {}", b.label);
        }
        assert!(hourly.iter().any(|b| b.requests >= 1), "must contain recent requests");
        assert!(hourly.iter().any(|b| b.requests == 0), "must zero-fill empty buckets");
        assert_eq!(hourly.iter().map(|b| b.requests).sum::<u64>(), 2);

        // Daily series (bucket_hours = 24) labels as MM-DD.
        let since_7d = now - Duration::days(7);
        let daily = db
            .usage_combined(since_7d, 24, 0, UsageScope::Gateway, &UsageFilter::default())
            .expect("daily series")
            .series;
        assert!(daily.len() >= 7 && daily.len() <= 9, "len={}", daily.len());
        for w in daily.windows(2) {
            assert_eq!(w[1].start_ts - w[0].start_ts, Duration::hours(24));
        }
        for b in &daily {
            assert_eq!(b.label.len(), 5, "MM-DD expected: {}", b.label);
        }
        assert_eq!(daily.iter().map(|b| b.requests).sum::<u64>(), 3);
        assert_eq!(daily.iter().map(|b| b.reasoning_tokens).sum::<u64>(), 500);

        // Redaction summary with continuous daily zero-filled buckets.
        db.record_redaction_event(&RedactionEventRecord {
            id: None,
            ts: now - Duration::minutes(10),
            request_id: "req-a".into(),
            kind: "OPENAI_KEY".into(),
            action: "redact".into(),
            value_len: 30,
            prefix_hint: "sk-t...".into(),
        })
        .expect("ev1");
        db.record_redaction_event(&RedactionEventRecord {
            id: None,
            ts: now - Duration::minutes(5),
            request_id: "req-a".into(),
            kind: "EMAIL".into(),
            action: "redact".into(),
            value_len: 16,
            prefix_hint: "user...".into(),
        })
        .expect("ev2");
        db.record_redaction_event(&RedactionEventRecord {
            id: None,
            ts: now - Duration::days(1),
            request_id: "req-b".into(),
            kind: "OPENAI_KEY".into(),
            action: "block".into(),
            value_len: 30,
            prefix_hint: "sk-t...".into(),
        })
        .expect("ev3");

        let red_sum = db
            .redaction_summary(now - Duration::days(7), 7)
            .expect("redaction summary");
        assert_eq!(red_sum.total_events, 3);
        assert_eq!(red_sum.unique_requests, 2);
        assert_eq!(red_sum.by_kind.get("OPENAI_KEY"), Some(&2));
        assert_eq!(red_sum.by_kind.get("EMAIL"), Some(&1));
        assert_eq!(red_sum.daily_counts.len(), 7);
        for dc in &red_sum.daily_counts {
            assert_eq!(dc.label.len(), 5, "MM-DD label: {}", dc.label);
        }
        assert_eq!(
            red_sum.daily_counts.iter().map(|d| d.count).sum::<u64>(),
            3
        );
        assert!(
            red_sum.daily_counts.iter().any(|d| d.count == 0),
            "must zero-fill empty days"
        );
    }

    #[test]
    fn client_spend_and_tokens_since_counts_cache_tokens() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();

        db.record_request(&UsageRecord {
            id: "req-cache-1".into(),
            ts: now - Duration::minutes(10),
            client_key_id: Some("ck_cache".into()),
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4-20250514".into(),
            group_id: None,
            protocol: "anthropic".into(),
            status_code: 200,
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 4_000,
            cache_write_tokens: 2_500,
            reasoning_tokens: 0,
            cost_usd: 0.025,
            latency_ms: 150,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("record 1");

        db.record_request(&UsageRecord {
            id: "req-cache-2".into(),
            ts: now - Duration::minutes(2),
            client_key_id: Some("ck_cache".into()),
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4-20250514".into(),
            group_id: None,
            protocol: "anthropic".into(),
            status_code: 200,
            input_tokens: 0,
            output_tokens: 100,
            cache_read_tokens: 900,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.005,
            latency_ms: 90,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("record 2");

        let (spend, tokens) = db
            .client_spend_and_tokens_since("ck_cache", now - Duration::hours(1))
            .expect("client spend");
        assert!((spend - 0.030).abs() < 1e-9);
        // (1000 + 500 + 4000 + 2500) + (0 + 100 + 900 + 0) = 9000
        assert_eq!(tokens, 9_000);
    }

    #[test]
    fn legacy_schema_migration_adds_agent_id_column_and_indexes() {
        let tmp = TempDir::new().expect("tempdir");
        let db_path = tmp.path().join("legacy.db");

        // Create a pre-Wave-1 SQLite database WITHOUT `agent_id`.
        {
            let raw_conn = Connection::open(&db_path).expect("raw open");
            raw_conn
                .execute_batch(
                    "CREATE TABLE requests (
                        id TEXT PRIMARY KEY,
                        ts TEXT NOT NULL,
                        client_key_id TEXT,
                        provider_id TEXT NOT NULL,
                        model_id TEXT NOT NULL,
                        group_id TEXT,
                        protocol TEXT NOT NULL,
                        status_code INTEGER NOT NULL,
                        input_tokens INTEGER NOT NULL DEFAULT 0,
                        output_tokens INTEGER NOT NULL DEFAULT 0,
                        cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                        cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                        reasoning_tokens INTEGER NOT NULL DEFAULT 0,
                        cost_usd REAL NOT NULL DEFAULT 0.0,
                        latency_ms INTEGER NOT NULL DEFAULT 0,
                        ttft_ms INTEGER,
                        redacted_count INTEGER NOT NULL DEFAULT 0,
                        streamed INTEGER NOT NULL DEFAULT 0,
                        error_kind TEXT
                    );",
                )
                .expect("legacy table");
            raw_conn
                .execute(
                    "INSERT INTO requests (
                        id, ts, provider_id, model_id, protocol, status_code
                     ) VALUES (?1, ?2, 'openai', 'gpt-4o', 'openai_chat', 200)",
                    params!["legacy-1", format_ts(Utc::now() - Duration::minutes(5))],
                )
                .expect("legacy insert");
        }

        // Opening via UsageDb migrates safely and preserves legacy rows.
        let db = UsageDb::open(&db_path).expect("migrate open");
        db.record_request(&UsageRecord {
            id: "new-1".into(),
            ts: Utc::now(),
            client_key_id: None,
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4".into(),
            group_id: None,
            protocol: "anthropic".into(),
            status_code: 200,
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 0,
            cache_write_tokens: 25,
            reasoning_tokens: 0,
            cost_usd: 0.01,
            latency_ms: 400,
            ttft_ms: Some(100),
            redacted_count: 0,
            streamed: true,
            error_kind: None,
            agent_id: Some("claude-code".into()),
            source: None,
        })
        .expect("new insert");

        let rows = db.recent_requests(10).expect("recent");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "new-1");
        assert_eq!(rows[0].agent_id.as_deref(), Some("claude-code"));
        assert_eq!(rows[1].id, "legacy-1");
        assert_eq!(rows[1].agent_id, None);
    }

    #[test]
    fn workbuddy_cache_double_count_migration_repairs_only_legacy_rows_once() {
        let tmp = TempDir::new().expect("tempdir");
        let db_path = tmp.path().join("usage.db");

        // Seed pre-fix WorkBuddy rows (input_tokens included cache tokens), a
        // correctly counted TokenCake row, and a WorkBuddy row with no cache.
        {
            let raw_conn = Connection::open(&db_path).expect("raw open");
            raw_conn.execute_batch(SCHEMA_SQL).expect("schema");
            let ts = format_ts(Utc::now());
            raw_conn
                .execute(
                    "INSERT INTO requests (
                        id, ts, provider_id, model_id, protocol, status_code,
                        input_tokens, output_tokens, cache_read_tokens,
                        cache_write_tokens, reasoning_tokens, cost_usd, latency_ms,
                        redacted_count, streamed
                     ) VALUES
                        ('wb-legacy', ?1, 'workbuddy', 'deepseek-v4.1-flash', 'openai_chat', 200,
                         1000, 50, 800, 0, 0, 0.0, 100, 0, 1),
                        ('wb-ai-legacy', ?1, 'workbuddy-ai', 'deepseek-v4.1-flash', 'openai_chat', 200,
                         2000, 60, 1500, 0, 0, 0.0, 100, 0, 1),
                        ('wb-claude-native', ?1, 'workbuddy', 'claude-sonnet-4-6', 'anthropic', 200,
                         2000, 50, 500, 500, 0, 0.0, 100, 0, 1),
                        ('wb-nocache', ?1, 'workbuddy', 'deepseek-v4.1-flash', 'openai_chat', 200,
                         100, 10, 0, 0, 0, 0.0, 100, 0, 1),
                        ('tc-exclusive', ?1, 'TokenCake', 'deepseek/deepseek-v4.1-flash', 'openai_chat', 200,
                         200, 50, 800, 0, 0, 0.1, 100, 0, 1)",
                    params![ts],
                )
                .expect("seed rows");
        }

        // First open applies the one-time repair.
        {
            let db = UsageDb::open(&db_path).expect("open migrate");
            let rows = db.recent_requests(10).expect("rows");
            let by_id = |id: &str| rows.iter().find(|r| r.id == id).expect("row");
            assert_eq!(by_id("wb-legacy").input_tokens, 200);
            assert_eq!(by_id("wb-legacy").cache_read_tokens, 800);
            assert_eq!(by_id("wb-ai-legacy").input_tokens, 500);
            assert_eq!(by_id("wb-ai-legacy").cache_read_tokens, 1500);
            // WorkBuddy Claude models use Anthropic native usage (already exclusive) and must not be subtracted.
            assert_eq!(by_id("wb-claude-native").input_tokens, 2000);
            assert_eq!(by_id("wb-claude-native").cache_read_tokens, 500);
            assert_eq!(by_id("wb-claude-native").cache_write_tokens, 500);
            assert_eq!(by_id("wb-nocache").input_tokens, 100);
            // Non-WorkBuddy providers must never be adjusted.
            assert_eq!(by_id("tc-exclusive").input_tokens, 200);
            assert_eq!(by_id("tc-exclusive").cache_read_tokens, 800);
        }

        // Re-opening must be idempotent and must not subtract cache a second time.
        {
            let db = UsageDb::open(&db_path).expect("reopen");
            let rows = db.recent_requests(10).expect("rows again");
            let wb = rows.iter().find(|r| r.id == "wb-legacy").expect("wb");
            assert_eq!(wb.input_tokens, 200);
            assert_eq!(wb.cache_read_tokens, 800);

            // New correctly-counted WorkBuddy rows also survive reopen untouched.
            db.record_request(&UsageRecord {
                id: "wb-new".into(),
                ts: Utc::now(),
                client_key_id: None,
                provider_id: "workbuddy".into(),
                model_id: "deepseek-v4.1-flash".into(),
                group_id: None,
                protocol: "openai_chat".into(),
                status_code: 200,
                input_tokens: 150,
                output_tokens: 20,
                cache_read_tokens: 900,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.0,
                latency_ms: 100,
                ttft_ms: None,
                redacted_count: 0,
                streamed: true,
                error_kind: None,
                agent_id: None,
                source: None,
            })
            .expect("new row");
        }
        {
            let db = UsageDb::open(&db_path).expect("reopen after new row");
            let rows = db.recent_requests(10).expect("rows final");
            let wb_new = rows.iter().find(|r| r.id == "wb-new").expect("wb new");
            assert_eq!(wb_new.input_tokens, 150);
            assert_eq!(wb_new.cache_read_tokens, 900);
        }
    }

    #[test]
    fn client_disconnected_excluded_medians_filters_snapshots_and_pruning() {
        let tmp = TempDir::new().expect("tempdir");
        let db = UsageDb::open(&tmp.path().join("usage.db")).expect("open");
        let now = Utc::now();

        // 1. Streaming request: ttft=100ms, latency=1100ms (decode=1000ms), output=100 -> 100 tok/s
        db.record_request(&UsageRecord {
            id: "s1".into(),
            ts: now - Duration::minutes(20),
            client_key_id: Some("ck_1".into()),
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: Some("daily".into()),
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 1000,
            output_tokens: 100,
            cache_read_tokens: 50,
            cache_write_tokens: 200,
            reasoning_tokens: 0,
            cost_usd: 0.05,
            latency_ms: 1100,
            ttft_ms: Some(100),
            redacted_count: 1,
            streamed: true,
            error_kind: None,
            agent_id: Some("codex".into()),
            source: None,
        })
        .expect("s1");

        // 2. Streaming request with client_disconnected (MUST NOT count as error!):
        //    ttft=300ms, latency=1300ms (decode=1000ms), output=50 -> 50 tok/s
        db.record_request(&UsageRecord {
            id: "s2-disconnect".into(),
            ts: now - Duration::minutes(15),
            client_key_id: Some("ck_1".into()),
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: Some("daily".into()),
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 500,
            output_tokens: 50,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.02,
            latency_ms: 1300,
            ttft_ms: Some(300),
            redacted_count: 0,
            streamed: true,
            error_kind: Some("client_disconnected".into()),
            agent_id: Some("codex".into()),
            source: None,
        })
        .expect("s2");

        // 3. Streaming request: ttft=500ms, latency=750ms (decode=250ms), output=50 -> 200 tok/s
        db.record_request(&UsageRecord {
            id: "s3".into(),
            ts: now - Duration::minutes(10),
            client_key_id: Some("ck_2".into()),
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4".into(),
            group_id: Some("pro".into()),
            protocol: "anthropic".into(),
            status_code: 200,
            input_tokens: 800,
            output_tokens: 50,
            cache_read_tokens: 100,
            cache_write_tokens: 300,
            reasoning_tokens: 40,
            cost_usd: 0.10,
            latency_ms: 750,
            ttft_ms: Some(500),
            redacted_count: 0,
            streamed: true,
            error_kind: None,
            agent_id: Some("claude-code".into()),
            source: None,
        })
        .expect("s3");

        // 4. Tiny streaming output (< 16 tokens) — excluded from median_tps, still in median_ttft!
        //    Real upstream 502 error — MUST count as error!
        db.record_request(&UsageRecord {
            id: "s4-err".into(),
            ts: now - Duration::minutes(5),
            client_key_id: Some("ck_2".into()),
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4".into(),
            group_id: Some("pro".into()),
            protocol: "anthropic".into(),
            status_code: 502,
            input_tokens: 100,
            output_tokens: 5,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.0,
            latency_ms: 900,
            ttft_ms: Some(700),
            redacted_count: 0,
            streamed: true,
            error_kind: Some("upstream_error".into()),
            agent_id: Some("claude-code".into()),
            source: None,
        })
        .expect("s4");

        // 5. Old request (40 days ago) for ck_1 — for snapshot month vs old & prune_older_than.
        db.record_request(&UsageRecord {
            id: "old-40d".into(),
            ts: now - Duration::days(40),
            client_key_id: Some("ck_1".into()),
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 9_000,
            output_tokens: 1_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 1.50,
            latency_ms: 500,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("old-40d");

        // Redaction events for s1 + old-40d.
        db.record_redaction_event(&RedactionEventRecord {
            id: None,
            ts: now - Duration::minutes(20),
            request_id: "s1".into(),
            kind: "OPENAI_KEY".into(),
            action: "redact".into(),
            value_len: 40,
            prefix_hint: "sk-proj...".into(),
        })
        .expect("red s1");
        db.record_redaction_event(&RedactionEventRecord {
            id: None,
            ts: now - Duration::days(40),
            request_id: "old-40d".into(),
            kind: "EMAIL".into(),
            action: "redact".into(),
            value_len: 15,
            prefix_hint: "a@b...".into(),
        })
        .expect("red old");

        let since = now - Duration::hours(1);
        let summary = db.usage_summary(since).expect("summary");
        assert_eq!(summary.total_requests, 4);
        // Only s4-err counts as error; s2-disconnect is excluded!
        assert_eq!(summary.error_requests, 1);
        assert_eq!(summary.total_cache_write_tokens, 500);
        // TTFT samples: [100, 300, 500, 700] -> avg = 400.0, median = (300+500)/2 = 400.0
        assert!((summary.avg_ttft_ms - 400.0).abs() < 1e-6);
        assert!((summary.median_ttft_ms - 400.0).abs() < 1e-6);
        // TPS samples (streamed=1, out>=16, latency>ttft): [50.0, 100.0, 200.0] -> median = 100.0
        assert!((summary.median_tps - 100.0).abs() < 1e-6);

        // Dimension breakdowns & client_disconnected error_count exclusion.
        assert_eq!(summary.by_provider.len(), 2);
        let openai_prov = summary
            .by_provider
            .iter()
            .find(|p| p.provider_id == "openai")
            .expect("openai");
        assert_eq!(openai_prov.request_count, 2);
        assert_eq!(openai_prov.error_count, 0, "client_disconnected must not count as provider error");

        assert_eq!(summary.by_model.len(), 2);
        assert_eq!(summary.by_model[0].model_id, "claude-sonnet-4"); // higher cost first
        assert_eq!(summary.by_model[0].error_count, 1);
        assert_eq!(summary.by_model[1].model_id, "gpt-4o");
        assert_eq!(summary.by_model[1].error_count, 0);

        assert_eq!(summary.by_group.len(), 2);
        assert_eq!(summary.by_client_key.len(), 2);
        assert_eq!(summary.by_agent.len(), 2);
        let codex_agent = summary
            .by_agent
            .iter()
            .find(|a| a.agent_id == "codex")
            .expect("codex");
        assert_eq!(codex_agent.request_count, 2);
        assert_eq!(codex_agent.error_count, 0);

        // UsageFilter tests across summary, series, and recent_requests via usage_combined.
        let filter_codex = UsageFilter {
            agent_id: Some("codex".into()),
            ..UsageFilter::default()
        };
        let filtered_sum = db
            .usage_combined(since, 1, 0, UsageScope::Gateway, &filter_codex)
            .expect("filtered summary")
            .summary;
        assert_eq!(filtered_sum.total_requests, 2);
        assert_eq!(filtered_sum.error_requests, 0);
        assert_eq!(filtered_sum.total_redactions, 1);
        // TTFT samples for codex: [100, 300] -> median 200
        assert!((filtered_sum.median_ttft_ms - 200.0).abs() < 1e-6);
        // TPS samples for codex: [50, 100] -> median 75
        assert!((filtered_sum.median_tps - 75.0).abs() < 1e-6);

        let filtered_series = db
            .usage_combined(
                now - Duration::hours(3),
                1,
                0,
                UsageScope::Gateway,
                &filter_codex,
            )
            .expect("filtered series")
            .series;
        assert_eq!(filtered_series.iter().map(|b| b.requests).sum::<u64>(), 2);

        let filtered_recent = db
            .usage_combined(
                since,
                1,
                10,
                UsageScope::Gateway,
                &UsageFilter {
                    provider_id: Some("anthropic".into()),
                    group_id: Some("pro".into()),
                    ..UsageFilter::default()
                },
            )
            .expect("filtered recent")
            .recent_requests;
        assert_eq!(filtered_recent.len(), 2);
        assert!(filtered_recent.iter().all(|r| r.provider_id == "anthropic"));

        // redaction_events_for_request
        let req_events = db.redaction_events_for_request("s1").expect("req events");
        assert_eq!(req_events.len(), 1);
        assert_eq!(req_events[0].kind, "OPENAI_KEY");
        assert!(db
            .redaction_events_for_request("nonexistent")
            .expect("none")
            .is_empty());

        // client_key_usage_snapshot
        let snap = db
            .client_key_usage_snapshot("ck_1", now - Duration::hours(24), now - Duration::days(30))
            .expect("snapshot");
        assert_eq!(snap.today_requests, 2);
        assert!((snap.today_cost_usd - 0.07).abs() < 1e-9);
        // s1: 1000+100+50+200=1350, s2: 500+50=550 -> 1900
        assert_eq!(snap.today_tokens, 1_900);
        assert!((snap.month_cost_usd - 0.07).abs() < 1e-9);
        assert_eq!(snap.month_tokens, 1_900);
        assert!(snap.last_used_at.is_some());

        // prune_older_than(30) deletes old-40d request + old-40d redaction event (total 2 rows).
        let pruned = db.prune_older_than(30).expect("prune");
        assert_eq!(pruned, 2);
        let remaining_reqs = db.recent_requests(20).expect("remaining reqs");
        assert_eq!(remaining_reqs.len(), 4);
        assert!(remaining_reqs.iter().all(|r| r.id != "old-40d"));
        let remaining_reds = db.recent_redactions(20).expect("remaining reds");
        assert_eq!(remaining_reds.len(), 1);
        assert_eq!(remaining_reds[0].request_id, "s1");
    }

    #[test]
    fn usage_scope_parse_and_as_str() {
        assert_eq!(UsageScope::parse("all"), Some(UsageScope::All));
        assert_eq!(UsageScope::parse(" GATEWAY "), Some(UsageScope::Gateway));
        assert_eq!(UsageScope::parse("through"), Some(UsageScope::Gateway));
        assert_eq!(UsageScope::parse("local"), Some(UsageScope::Local));
        assert_eq!(UsageScope::parse("Direct"), Some(UsageScope::Local));
        assert_eq!(UsageScope::parse("bogus"), None);
        assert_eq!(UsageScope::All.as_str(), "all");
        assert_eq!(UsageScope::Gateway.as_str(), "gateway");
        assert_eq!(UsageScope::Local.as_str(), "local");
    }

    #[test]
    fn local_session_files_batch_insert_update_and_delete() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();

        let file_a = LocalSessionFileRow {
            path: "/tmp/a.jsonl".into(),
            agent_id: "claude-code".into(),
            mtime_ns: 100,
            size_bytes: 512,
        };
        let file_b = LocalSessionFileRow {
            path: "/tmp/b.jsonl".into(),
            agent_id: "codex".into(),
            mtime_ns: 200,
            size_bytes: 1024,
        };

        let call_a1 = LocalSessionCallRow {
            id: "la-1".into(),
            source_file: file_a.path.clone(),
            ts: now - Duration::minutes(10),
            agent_id: "claude-code".into(),
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4".into(),
            input_tokens: 100,
            output_tokens: 40,
            cache_read_tokens: 10,
            cache_write_tokens: 5,
            reasoning_tokens: 0,
            cost_usd: 0.01,
            latency_ms: 500,
            ttft_ms: Some(150),
            session_id: Some("sess-a".into()),
            via_pica: false,
        };
        let call_b1 = LocalSessionCallRow {
            id: "lb-1".into(),
            source_file: file_b.path.clone(),
            ts: now - Duration::minutes(5),
            agent_id: "codex".into(),
            provider_id: "openai".into(),
            model_id: "gpt-5".into(),
            input_tokens: 200,
            output_tokens: 80,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 20,
            cost_usd: 0.02,
            latency_ms: 700,
            ttft_ms: None,
            session_id: Some("sess-b".into()),
            via_pica: false,
        };

        let (written, deleted) = db
            .replace_local_files_batch(&[(file_a.clone(), vec![call_a1]), (file_b.clone(), vec![call_b1])], &[])
            .expect("initial batch");
        assert_eq!(written, 2);
        assert_eq!(deleted, 0);

        let files = db.list_local_session_files().expect("list files");
        assert_eq!(files.len(), 2);
        assert_eq!(files.get("/tmp/a.jsonl"), Some(&(100, 512)));
        assert_eq!(files.get("/tmp/b.jsonl"), Some(&(200, 1024)));

        let (count, last_scan_at, agents) = db.local_session_scan_meta().expect("scan meta");
        assert_eq!(count, 2);
        assert!(last_scan_at.is_some());
        assert_eq!(agents, vec!["claude-code".to_string(), "codex".to_string()]);

        // Update file_a with a new call (replacing la-1) and delete file_b.
        let file_a_v2 = LocalSessionFileRow {
            mtime_ns: 300,
            size_bytes: 999,
            ..file_a
        };
        let call_a2 = LocalSessionCallRow {
            id: "la-2".into(),
            source_file: file_a_v2.path.clone(),
            ts: now - Duration::minutes(2),
            agent_id: "claude-code".into(),
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4".into(),
            input_tokens: 300,
            output_tokens: 90,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.03,
            latency_ms: 600,
            ttft_ms: None,
            session_id: Some("sess-a".into()),
            via_pica: false,
        };
        let (written, deleted) = db
            .replace_local_files_batch(&[(file_a_v2, vec![call_a2])], &[file_b.path])
            .expect("update + delete batch");
        assert_eq!(written, 1);
        assert_eq!(deleted, 1);

        let files = db.list_local_session_files().expect("list after delete");
        assert_eq!(files.len(), 1);
        assert_eq!(files.get("/tmp/a.jsonl"), Some(&(300, 999)));

        let (count, _, agents) = db.local_session_scan_meta().expect("meta after delete");
        assert_eq!(count, 1);
        assert_eq!(agents, vec!["claude-code".to_string()]);

        let combined = db
            .usage_combined(now - Duration::hours(1), 1, 10, UsageScope::Local, &UsageFilter::default())
            .expect("combined local");
        assert_eq!(combined.summary.total_requests, 1);
        assert_eq!(combined.summary.total_input_tokens, 300);
        assert_eq!(combined.recent_requests.len(), 1);
        assert_eq!(combined.recent_requests[0].id, "la-2");
        assert_eq!(combined.recent_requests[0].source.as_deref(), Some("local"));
    }

    #[test]
    fn usage_combined_dedup_scopes_filters_and_source_breakdown() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();
        let since = now - Duration::hours(2);

        // Gateway call 1: claude-code through pica (matches local dup-1 within ±30s by bare model + output_tokens).
        db.record_request(&UsageRecord {
            id: "gw-1".into(),
            ts: now - Duration::minutes(30),
            client_key_id: Some("ck_dev".into()),
            provider_id: "anthropic".into(),
            model_id: "anthropic/claude-sonnet-4".into(),
            group_id: Some("coding".into()),
            protocol: "anthropic".into(),
            status_code: 200,
            input_tokens: 1000,
            output_tokens: 250,
            cache_read_tokens: 100,
            cache_write_tokens: 50,
            reasoning_tokens: 0,
            cost_usd: 0.05,
            latency_ms: 900,
            ttft_ms: Some(120),
            redacted_count: 1,
            streamed: true,
            error_kind: None,
            agent_id: Some("claude-code".into()),
            source: None,
        })
        .expect("gw-1");

        // Gateway call 2: client_disconnected (excluded from error_requests).
        db.record_request(&UsageRecord {
            id: "gw-2".into(),
            ts: now - Duration::minutes(20),
            client_key_id: Some("ck_dev".into()),
            provider_id: "openai".into(),
            model_id: "gpt-5".into(),
            group_id: Some("coding".into()),
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 500,
            output_tokens: 120,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 40,
            cost_usd: 0.03,
            latency_ms: 1120,
            ttft_ms: Some(120),
            redacted_count: 0,
            streamed: true,
            error_kind: Some("client_disconnected".into()),
            agent_id: Some("agy-cli".into()),
            source: None,
        })
        .expect("gw-2");

        // Redaction event for gw-1.
        db.record_redaction_event(&RedactionEventRecord {
            id: None,
            ts: now - Duration::minutes(30),
            request_id: "gw-1".into(),
            kind: "OPENAI_KEY".into(),
            action: "redact".into(),
            value_len: 32,
            prefix_hint: "sk-...".into(),
        })
        .expect("redaction");

        let file = LocalSessionFileRow {
            path: "/tmp/claude.jsonl".into(),
            agent_id: "claude-code".into(),
            mtime_ns: 1,
            size_bytes: 100,
        };
        let calls = vec![
            // Duplicate via_pica flag -> always excluded.
            LocalSessionCallRow {
                id: "loc-via-pica".into(),
                source_file: file.path.clone(),
                ts: now - Duration::minutes(40),
                agent_id: "claude-code".into(),
                provider_id: "pica".into(),
                model_id: "claude-sonnet-4".into(),
                input_tokens: 999,
                output_tokens: 333,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.99,
                latency_ms: 100,
                ttft_ms: None,
                session_id: None,
                via_pica: true,
            },
            // Fuzzy duplicate of gw-1: +15s, same bare model & output_tokens (different input_tokens count).
            LocalSessionCallRow {
                id: "loc-dup-gw1".into(),
                source_file: file.path.clone(),
                ts: now - Duration::minutes(30) + Duration::seconds(15),
                agent_id: "claude-code".into(),
                provider_id: "anthropic".into(),
                model_id: "claude-sonnet-4".into(),
                input_tokens: 1005,
                output_tokens: 250,
                cache_read_tokens: 100,
                cache_write_tokens: 50,
                reasoning_tokens: 0,
                cost_usd: 0.05,
                latency_ms: 910,
                ttft_ms: None,
                session_id: None,
                via_pica: false,
            },
            // Second call with SAME output_tokens & model near gw-1: gw-1 is ALREADY consumed (1-to-1!), so KEPT!
            LocalSessionCallRow {
                id: "loc-distinct-same-tokens".into(),
                source_file: file.path.clone(),
                ts: now - Duration::minutes(30) + Duration::seconds(20),
                agent_id: "claude-code".into(),
                provider_id: "anthropic".into(),
                model_id: "claude-sonnet-4".into(),
                input_tokens: 1000,
                output_tokens: 250,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.04,
                latency_ms: 800,
                ttft_ms: Some(200),
                session_id: None,
                via_pica: false,
            },
            // Direct agy-cli call outside ±30s window -> KEPT!
            LocalSessionCallRow {
                id: "loc-agy-direct".into(),
                source_file: file.path.clone(),
                ts: now - Duration::minutes(10),
                agent_id: "agy-cli".into(),
                provider_id: "google".into(),
                model_id: "gemini-2.5-pro".into(),
                input_tokens: 2000,
                output_tokens: 400,
                cache_read_tokens: 300,
                cache_write_tokens: 0,
                reasoning_tokens: 100,
                cost_usd: 0.06,
                latency_ms: 1500,
                ttft_ms: None,
                session_id: None,
                via_pica: false,
            },
        ];
        db.replace_local_files_batch(&[(file, calls)], &[])
            .expect("insert local calls");

        // 1. Scope::All
        let all = db
            .usage_combined(since, 1, 10, UsageScope::All, &UsageFilter::default())
            .expect("scope all");
        assert_eq!(all.summary.total_requests, 4); // gw-1, gw-2, loc-distinct-same-tokens, loc-agy-direct
        assert_eq!(all.summary.error_requests, 0);
        assert_eq!(all.summary.total_input_tokens, 4500);
        assert_eq!(all.summary.total_output_tokens, 1020);
        assert_eq!(all.summary.total_cache_read_tokens, 400);
        assert_eq!(all.summary.total_cache_write_tokens, 50);
        assert_eq!(all.summary.total_reasoning_tokens, 140);
        assert!((all.summary.total_cost_usd - 0.18).abs() < 1e-9);
        assert_eq!(all.summary.total_redactions, 1);
        assert_eq!(all.series.iter().map(|b| b.requests).sum::<u64>(), 4);
        assert_eq!(all.recent_requests.len(), 4);
        assert_eq!(all.recent_requests[0].id, "loc-agy-direct");
        assert_eq!(all.recent_requests[0].source.as_deref(), Some("local"));
        assert_eq!(all.recent_requests[1].id, "gw-2");
        assert_eq!(all.recent_requests[1].source.as_deref(), Some("gateway"));

        let bd = all.summary.source_breakdown.as_ref().expect("source breakdown");
        assert_eq!(bd.gateway.requests, 2);
        assert_eq!(bd.gateway.input_tokens, 1500);
        assert!((bd.gateway.cost_usd - 0.08).abs() < 1e-9);
        assert_eq!(bd.local.requests, 2);
        assert_eq!(bd.local.input_tokens, 3000);
        assert!((bd.local.cost_usd - 0.10).abs() < 1e-9);
        assert_eq!(bd.scanned_files, 1);
        assert!(bd.last_scan_at.is_some());
        assert_eq!(bd.agents_detected, vec!["claude-code".to_string()]);

        // 2. Scope::Gateway still exposes full side-by-side breakdown!
        let gw_only = db
            .usage_combined(since, 1, 10, UsageScope::Gateway, &UsageFilter::default())
            .expect("scope gateway");
        assert_eq!(gw_only.summary.total_requests, 2);
        assert_eq!(gw_only.summary.total_redactions, 1);
        assert!(gw_only
            .recent_requests
            .iter()
            .all(|r| r.source.as_deref() == Some("gateway")));
        assert_eq!(
            gw_only.summary.source_breakdown.as_ref().expect("bd").local.requests,
            2
        );

        // 3. Scope::Local excludes redactions and gateway rows while keeping breakdown.
        let loc_only = db
            .usage_combined(since, 1, 10, UsageScope::Local, &UsageFilter::default())
            .expect("scope local");
        assert_eq!(loc_only.summary.total_requests, 2);
        assert_eq!(loc_only.summary.total_redactions, 0);
        assert!(loc_only
            .recent_requests
            .iter()
            .all(|r| r.source.as_deref() == Some("local")));
        assert_eq!(
            loc_only.summary.source_breakdown.as_ref().expect("bd").gateway.requests,
            2
        );

        // 4. Filter by agent_id
        let by_agy = db
            .usage_combined(
                since,
                1,
                10,
                UsageScope::All,
                &UsageFilter {
                    agent_id: Some("agy-cli".into()),
                    ..UsageFilter::default()
                },
            )
            .expect("filter agy-cli");
        assert_eq!(by_agy.summary.total_requests, 2); // gw-2 + loc-agy-direct
        let agy_bd = by_agy.summary.source_breakdown.as_ref().expect("bd");
        assert_eq!(agy_bd.gateway.requests, 1);
        assert_eq!(agy_bd.local.requests, 1);

        // 5. Filter by model_id
        let by_model = db
            .usage_combined(
                since,
                1,
                10,
                UsageScope::All,
                &UsageFilter {
                    model_id: Some("gemini-2.5-pro".into()),
                    ..UsageFilter::default()
                },
            )
            .expect("filter model");
        assert_eq!(by_model.summary.total_requests, 1);
        assert_eq!(by_model.recent_requests[0].id, "loc-agy-direct");

        // 6. Filter by provider_id
        let by_prov = db
            .usage_combined(
                since,
                1,
                10,
                UsageScope::All,
                &UsageFilter {
                    provider_id: Some("anthropic".into()),
                    ..UsageFilter::default()
                },
            )
            .expect("filter provider");
        assert_eq!(by_prov.summary.total_requests, 2); // gw-1 + loc-distinct-same-tokens

        // 7. Filter by client_key_id excludes ALL local calls!
        let by_ck = db
            .usage_combined(
                since,
                1,
                10,
                UsageScope::All,
                &UsageFilter {
                    client_key_id: Some("ck_dev".into()),
                    ..UsageFilter::default()
                },
            )
            .expect("filter client_key_id");
        assert_eq!(by_ck.summary.total_requests, 2); // gw-1 + gw-2 only
        let ck_bd = by_ck.summary.source_breakdown.as_ref().expect("bd");
        assert_eq!(ck_bd.gateway.requests, 2);
        assert_eq!(ck_bd.local.requests, 0);
    }

    #[test]
    fn dedup_long_streaming_call_cross_agent_and_zero_input_non_collision() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();
        let since = now - Duration::hours(1);

        // 1. Long 95s streaming gateway call by claude-code: started at T-10m, ended at T-10m+95s.
        let gw_long_ts = now - Duration::minutes(10);
        db.record_request(&UsageRecord {
            id: "gw-long".into(),
            ts: gw_long_ts,
            client_key_id: None,
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4".into(),
            group_id: None,
            protocol: "anthropic".into(),
            status_code: 200,
            input_tokens: 1000,
            output_tokens: 777,
            cache_read_tokens: 200,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.05,
            latency_ms: 95_000,
            ttft_ms: Some(300),
            redacted_count: 0,
            streamed: true,
            error_kind: None,
            agent_id: Some("claude-code".into()),
            source: None,
        })
        .expect("gw-long");

        // 2. LAN teammate call by codex at T-5m (same tokens & model as local claude-code call!).
        let gw_lan_ts = now - Duration::minutes(5);
        db.record_request(&UsageRecord {
            id: "gw-lan-codex".into(),
            ts: gw_lan_ts,
            client_key_id: Some("ck_teammate".into()),
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 400,
            output_tokens: 150,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.01,
            latency_ms: 500,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: Some("codex".into()),
            source: None,
        })
        .expect("gw-lan-codex");

        // 3. Gateway call with zero input tokens (model A).
        let gw_zero_ts = now - Duration::minutes(3);
        db.record_request(&UsageRecord {
            id: "gw-zero-in".into(),
            ts: gw_zero_ts,
            client_key_id: None,
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 0,
            output_tokens: 321,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.0,
            latency_ms: 200,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("gw-zero-in");

        let file = LocalSessionFileRow {
            path: "/tmp/dedup-edge.jsonl".into(),
            agent_id: "claude-code".into(),
            mtime_ns: 1,
            size_bytes: 100,
        };
        let calls = vec![
            // Logged at completion (+95s + 5s = +100s after gw_long_ts) -> MUST deduplicate!
            // Also tests alias model name matching via in_total = input + cache_read (600 + 600 == 1000 + 200).
            LocalSessionCallRow {
                id: "loc-long-completion".into(),
                source_file: file.path.clone(),
                ts: gw_long_ts + Duration::seconds(100),
                agent_id: "claude-code".into(),
                provider_id: "anthropic".into(),
                model_id: "custom-alias".into(),
                input_tokens: 600,
                output_tokens: 777,
                cache_read_tokens: 600,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.05,
                latency_ms: 95_000,
                ttft_ms: None,
                session_id: None,
                via_pica: false,
            },
            // Same timestamp/model/tokens as gw-lan-codex, but different agent_id (claude-code vs codex) -> MUST BE KEPT!
            LocalSessionCallRow {
                id: "loc-dev-different-agent".into(),
                source_file: file.path.clone(),
                ts: gw_lan_ts,
                agent_id: "claude-code".into(),
                provider_id: "openai".into(),
                model_id: "gpt-4o".into(),
                input_tokens: 400,
                output_tokens: 150,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.01,
                latency_ms: 500,
                ttft_ms: None,
                session_id: None,
                via_pica: false,
            },
            // Unrelated model with input_tokens == 0 and same output_tokens == 321 -> MUST NOT collide!
            LocalSessionCallRow {
                id: "loc-zero-in-different-model".into(),
                source_file: file.path.clone(),
                ts: gw_zero_ts,
                agent_id: "claude-code".into(),
                provider_id: "anthropic".into(),
                model_id: "claude-sonnet-4".into(),
                input_tokens: 0,
                output_tokens: 321,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.0,
                latency_ms: 200,
                ttft_ms: None,
                session_id: None,
                via_pica: false,
            },
        ];
        db.replace_local_files_batch(&[(file, calls)], &[])
            .expect("insert local");

        let res = db
            .usage_combined(since, 1, 20, UsageScope::Local, &UsageFilter::default())
            .expect("combined local");
        let kept_ids: Vec<&str> = res.recent_requests.iter().map(|r| r.id.as_str()).collect();
        assert!(
            !kept_ids.contains(&"loc-long-completion"),
            ">30s streaming call logged at completion must be deduplicated"
        );
        assert!(
            kept_ids.contains(&"loc-dev-different-agent"),
            "different agent_id must not collide across LAN traffic"
        );
        assert!(
            kept_ids.contains(&"loc-zero-in-different-model"),
            "zero-input calls of different models must never collide"
        );
        assert_eq!(kept_ids.len(), 2);
    }

    #[test]
    fn usage_combined_all_time_earliest_ts_series_top_k_and_out_of_range_skip() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();

        // Historical record 500 days ago (> 365 days, within 3650-day floor).
        db.record_request(&UsageRecord {
            id: "old-500d".into(),
            ts: now - Duration::days(500),
            client_key_id: None,
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.01,
            latency_ms: 100,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("old-500d");

        // Future record (+2 days) -> must be skipped from chart buckets rather than clamped!
        db.record_request(&UsageRecord {
            id: "future-2d".into(),
            ts: now + Duration::days(2),
            client_key_id: None,
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 10,
            output_tokens: 5,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.01,
            latency_ms: 100,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("future-2d");

        // Insert 120 recent records (> recent_limit of 10) to prove earliest ts is computed from
        // ALL matching records, not truncated recent_requests, and top-K min-heap returns newest.
        for i in 0..120 {
            db.record_request(&UsageRecord {
                id: format!("recent-{i:03}"),
                ts: now - Duration::minutes(120 - i),
                client_key_id: None,
                provider_id: "openai".into(),
                model_id: "gpt-4o".into(),
                group_id: None,
                protocol: "openai_chat".into(),
                status_code: 200,
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.001,
                latency_ms: 100,
                ttft_ms: None,
                redacted_count: 0,
                streamed: false,
                error_kind: None,
                agent_id: None,
                source: None,
            })
            .expect("recent");
        }

        let res = db
            .usage_combined(
                DateTime::<Utc>::UNIX_EPOCH,
                24,
                5,
                UsageScope::Gateway,
                &UsageFilter::default(),
            )
            .expect("all-time single pass");

        assert_eq!(res.summary.total_requests, 122);
        // Series starts around 500 days ago (NOT 1970, NOT truncated at 365 days!).
        assert!(
            res.series.len() >= 500 && res.series.len() <= 505,
            "expected ~501 daily buckets, got {}",
            res.series.len()
        );
        // Future record (+2d) must be skipped from buckets -> bucket sum is 121, NOT 122.
        assert_eq!(
            res.series.iter().map(|b| b.requests).sum::<u64>(),
            121,
            "out-of-range future record must be skipped instead of clamped"
        );
        // Top-5 bounded selection returns the 5 newest records in descending order.
        assert_eq!(res.recent_requests.len(), 5);
        assert_eq!(res.recent_requests[0].id, "future-2d");
        assert_eq!(res.recent_requests[1].id, "recent-119");
        assert_eq!(res.recent_requests[4].id, "recent-116");
    }

    #[test]
    fn prune_older_than_prunes_local_session_calls_and_preserves_files() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();

        let file = LocalSessionFileRow {
            path: "/tmp/history.jsonl".into(),
            agent_id: "omp".into(),
            mtime_ns: 12345,
            size_bytes: 678,
        };
        let calls = vec![
            LocalSessionCallRow {
                id: "loc-old".into(),
                source_file: file.path.clone(),
                ts: now - Duration::days(60),
                agent_id: "omp".into(),
                provider_id: "openai".into(),
                model_id: "gpt-4o".into(),
                input_tokens: 100,
                output_tokens: 50,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.01,
                latency_ms: 100,
                ttft_ms: None,
                session_id: None,
                via_pica: false,
            },
            LocalSessionCallRow {
                id: "loc-fresh".into(),
                source_file: file.path.clone(),
                ts: now - Duration::days(2),
                agent_id: "omp".into(),
                provider_id: "openai".into(),
                model_id: "gpt-4o".into(),
                input_tokens: 200,
                output_tokens: 80,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.02,
                latency_ms: 100,
                ttft_ms: None,
                session_id: None,
                via_pica: false,
            },
        ];
        db.replace_local_files_batch(&[(file.clone(), calls)], &[])
            .expect("insert local");

        let pruned = db.prune_older_than(30).expect("prune");
        assert_eq!(pruned, 1);

        // local_session_files row MUST remain intact so unchanged file isn't re-imported.
        let files = db.list_local_session_files().expect("list files");
        assert_eq!(files.get(&file.path), Some(&(12345, 678)));

        let remaining = db
            .usage_combined(
                DateTime::<Utc>::UNIX_EPOCH,
                24,
                10,
                UsageScope::Local,
                &UsageFilter::default(),
            )
            .expect("combined");
        assert_eq!(remaining.summary.total_requests, 1);
        assert_eq!(remaining.recent_requests[0].id, "loc-fresh");
    }

    #[test]
    fn record_redaction_events_batch_and_sql_redaction_summary_skips_out_of_range_days() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();

        // Empty batch is a no-op.
        db.record_redaction_events(&[]).expect("empty batch");

        let batch = vec![
            RedactionEventRecord {
                id: None,
                ts: now - Duration::days(15),
                request_id: "req-old".into(),
                kind: "AWS_KEY".into(),
                action: "redact".into(),
                value_len: 20,
                prefix_hint: "AKIA0123456789ABCDEFGH".into(),
            },
            RedactionEventRecord {
                id: None,
                ts: now - Duration::hours(2),
                request_id: "req-new".into(),
                kind: "AWS_KEY".into(),
                action: "redact".into(),
                value_len: 20,
                prefix_hint: "AKIA...".into(),
            },
            RedactionEventRecord {
                id: None,
                ts: now - Duration::hours(1),
                request_id: "req-new".into(),
                kind: "OPENAI_KEY".into(),
                action: "block".into(),
                value_len: 48,
                prefix_hint: "sk-...".into(),
            },
        ];
        db.record_redaction_events(&batch).expect("batch insert");

        let all_events = db.recent_redactions(10).expect("recent");
        assert_eq!(all_events.len(), 3);
        assert!(all_events
            .iter()
            .all(|e| e.prefix_hint.chars().count() <= MAX_PREFIX_HINT_CHARS));

        // Window since=20d ago, chart days=7: 15d-old event counts in totals/by_kind,
        // but is SKIPPED from the 7-day daily_counts rather than clamped to day 0!
        let sum = db
            .redaction_summary(now - Duration::days(20), 7)
            .expect("summary");
        assert_eq!(sum.total_events, 3);
        assert_eq!(sum.unique_requests, 2);
        assert_eq!(sum.by_kind.get("AWS_KEY"), Some(&2));
        assert_eq!(sum.by_kind.get("OPENAI_KEY"), Some(&1));
        assert_eq!(sum.daily_counts.len(), 7);
        assert_eq!(
            sum.daily_counts.iter().map(|d| d.count).sum::<u64>(),
            2,
            "15-day-old event must be skipped from 7-day chart instead of clamped"
        );
    }

    #[test]
    fn render_usage_csv_header_and_rfc4180_escaping() {
        let ts = DateTime::parse_from_rfc3339("2026-03-15T12:00:00Z")
            .expect("ts")
            .with_timezone(&Utc);
        let rec = UsageRecord {
            id: "req,1".into(),
            ts,
            client_key_id: Some("ck_\"1\"".into()),
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: Some("coding".into()),
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 10,
            cache_write_tokens: 5,
            reasoning_tokens: 20,
            cost_usd: 0.012345,
            latency_ms: 1200,
            ttft_ms: Some(180),
            redacted_count: 2,
            streamed: true,
            error_kind: Some("line1\nline2".into()),
            agent_id: Some("codex".into()),
            source: None,
        };
        let csv = render_usage_csv(&[rec]);
        let mut lines = csv.lines();
        assert_eq!(
            lines.next(),
            Some("id,ts,client_key_id,provider_id,model_id,group_id,agent_id,protocol,status_code,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,reasoning_tokens,cost_usd,latency_ms,ttft_ms,redacted_count,streamed,error_kind,source")
        );
        assert!(csv.contains("\"req,1\",2026-03-15T12:00:00+00:00,\"ck_\"\"1\"\"\",openai,gpt-4o,coding,codex,openai_chat,200,100,50,10,5,20,0.012345,1200,180,2,true,\"line1\nline2\",gateway\n"));
    }

    #[test]
    fn client_key_usage_snapshot_single_query_distinguishes_today_month_and_empty() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();

        // Empty client key returns zeros and last_used_at = None.
        let empty = db
            .client_key_usage_snapshot("ck_none", now - Duration::hours(24), now - Duration::days(30))
            .expect("empty snap");
        assert_eq!(empty.today_requests, 0);
        assert_eq!(empty.today_tokens, 0);
        assert_eq!(empty.month_tokens, 0);
        assert!(empty.last_used_at.is_none());

        let make_rec = |id: &str, ts: DateTime<Utc>, input: u64, cost: f64| UsageRecord {
            id: id.into(),
            ts,
            client_key_id: Some("ck_split".into()),
            provider_id: "openai".into(),
            model_id: "gpt-4o".into(),
            group_id: None,
            protocol: "openai_chat".into(),
            status_code: 200,
            input_tokens: input,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: cost,
            latency_ms: 100,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        };

        // 45d ago (older than month), 10d ago (within month, not today), 1h ago (today).
        let ts_45d = now - Duration::days(45);
        let ts_10d = now - Duration::days(10);
        let ts_1h = now - Duration::hours(1);
        db.record_request(&make_rec("r-45d", ts_45d, 5000, 5.0)).expect("45d");
        db.record_request(&make_rec("r-10d", ts_10d, 2000, 2.0)).expect("10d");
        db.record_request(&make_rec("r-1h", ts_1h, 300, 0.3)).expect("1h");

        let snap = db
            .client_key_usage_snapshot("ck_split", now - Duration::hours(24), now - Duration::days(30))
            .expect("split snap");
        assert_eq!(snap.today_requests, 1);
        assert_eq!(snap.today_tokens, 300);
        assert!((snap.today_cost_usd - 0.3).abs() < 1e-9);
        assert_eq!(snap.month_tokens, 2300);
        assert!((snap.month_cost_usd - 2.3).abs() < 1e-9);
        assert!(snap.last_used_at.is_some());

        // Key with ONLY >30d history still populates last_used_at while today/month are 0.
        let mut old_only = make_rec("r-old-only", ts_45d, 100, 0.1);
        old_only.client_key_id = Some("ck_ancient".into());
        db.record_request(&old_only).expect("old only");
        let ancient_snap = db
            .client_key_usage_snapshot(
                "ck_ancient",
                now - Duration::hours(24),
                now - Duration::days(30),
            )
            .expect("ancient snap");
        assert_eq!(ancient_snap.today_requests, 0);
        assert_eq!(ancient_snap.month_tokens, 0);
        assert!(ancient_snap.last_used_at.is_some());
    }

    #[test]
    fn bounded_newest_samples_caps_memory_and_keeps_newest() {
        let base = Utc::now();
        let mut samples = BoundedNewestSamples::new(3);
        // Push 5 samples out of order: newest 3 are timestamps +10, +20, +30 with values 100, 200, 300.
        samples.push(base + Duration::seconds(1), 1.0);
        samples.push(base + Duration::seconds(30), 300.0);
        samples.push(base + Duration::seconds(2), 2.0);
        samples.push(base + Duration::seconds(10), 100.0);
        samples.push(base + Duration::seconds(20), 200.0);
        assert_eq!(samples.heap.len(), 3);
        assert!((samples.into_median() - 200.0).abs() < 1e-9);
    }

    #[test]
    fn dedup_binary_search_handles_overlapping_long_and_short_calls() {
        let base = Utc::now() - Duration::minutes(10);
        let make_gw = |id: &str, offset_s: i64, latency_ms: u64| UsageRecord {
            id: id.into(),
            ts: base + Duration::seconds(offset_s),
            client_key_id: None,
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4".into(),
            group_id: None,
            protocol: "anthropic".into(),
            status_code: 200,
            input_tokens: 1000,
            output_tokens: 200,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.01,
            latency_ms,
            ttft_ms: None,
            redacted_count: 0,
            streamed: true,
            error_kind: None,
            agent_id: Some("claude-code".into()),
            source: Some("gateway".into()),
        };

        // Earlier long call (t=0, latency=300s -> ends at t=300) followed by short call (t=150, latency=1s -> ends at t=151).
        let gw_rows = vec![make_gw("gw-long", 0, 300_000), make_gw("gw-short", 150, 1_000)];
        let local = UsageRecord {
            id: "loc-at-290".into(),
            ts: base + Duration::seconds(290),
            source: Some("local".into()),
            ..make_gw("loc-at-290", 290, 300_000)
        };

        // Prefix max of end_ts_secs must keep `gw-long` inside the binary-search window at t=290!
        let kept = dedup_local_against_gateway(&gw_rows, vec![local]);
        assert!(
            kept.is_empty(),
            "earlier long call overlapping later short call must still be matched via prefix_max_end"
        );
    }

    #[test]
    fn wal_read_pool_batch_write_and_streaming_fast_path_consistency() {
        let tmp = TempDir::new().expect("tempdir");
        let db = UsageDb::open(&tmp.path().join("usage.db")).expect("open wal db");
        assert_eq!(db.read_conns.len(), READ_POOL_SIZE);

        let now = Utc::now();
        let batch: Vec<UsageRecord> = (0..50)
            .map(|i| UsageRecord {
                id: format!("batch-{i:03}"),
                ts: now - Duration::seconds((50 - i) as i64 * 10),
                client_key_id: Some("ck-1".to_string()),
                provider_id: if i % 2 == 0 { "openai" } else { "anthropic" }.to_string(),
                model_id: if i % 2 == 0 { "gpt-4o" } else { "claude-sonnet-4" }.to_string(),
                group_id: Some("g1".to_string()),
                protocol: "openai_chat".to_string(),
                status_code: if i % 10 == 0 { 502 } else { 200 },
                input_tokens: 100,
                output_tokens: 40,
                cache_read_tokens: 10,
                cache_write_tokens: 0,
                reasoning_tokens: 5,
                cost_usd: 0.01,
                latency_ms: 200,
                ttft_ms: Some(40),
                redacted_count: if i % 5 == 0 { 1 } else { 0 },
                streamed: true,
                error_kind: if i % 10 == 0 {
                    Some("upstream_error".to_string())
                } else {
                    None
                },
                agent_id: Some("omp".to_string()),
                source: Some("gateway".to_string()),
            })
            .collect();

        let gen_before = db.budget_dirty_generation();
        db.record_requests_batch_with_dirty(&batch, false)
            .expect("batch insert");
        assert_eq!(db.budget_dirty_generation(), gen_before);

        let snap = db
            .client_key_usage_snapshot("ck-1", now - Duration::days(1), now - Duration::days(30))
            .expect("snapshot");
        assert_eq!(snap.today_requests, 50);
        assert_eq!(snap.today_tokens, 50 * 150);
        assert!((snap.today_cost_usd - 0.50).abs() < 1e-9);

        let combined = db
            .usage_combined(
                now - Duration::hours(24),
                1,
                10,
                UsageScope::Gateway,
                &UsageFilter::default(),
            )
            .expect("combined fast path");
        assert_eq!(combined.summary.total_requests, 50);
        assert_eq!(combined.summary.error_requests, 5);
        assert_eq!(combined.summary.total_redactions, 10);
        assert_eq!(combined.summary.by_provider.len(), 2);
        assert_eq!(combined.summary.by_model.len(), 2);
        assert_eq!(combined.recent_requests.len(), 10);
        assert_eq!(combined.recent_requests[0].id, "batch-049");
        assert!((combined.summary.median_ttft_ms - 40.0).abs() < 1e-9);
    }

    #[test]
    fn usage_db_drop_checkpoints_wal_cleanly() {
        let tmp = TempDir::new().expect("tempdir");
        let db_path = tmp.path().join("usage.db");
        let wal_path = tmp.path().join("usage.db-wal");
        let copied_path = tmp.path().join("copied.db");

        {
            let db = UsageDb::open(&db_path).expect("open wal db");
            let now = Utc::now();
            for i in 0..10 {
                db.record_request(&UsageRecord {
                    id: format!("wal-drop-{i}"),
                    ts: now - Duration::seconds((10 - i) as i64),
                    client_key_id: Some("ck-wal".into()),
                    provider_id: "openai".into(),
                    model_id: "gpt-4o".into(),
                    group_id: None,
                    protocol: "openai_chat".into(),
                    status_code: 200,
                    input_tokens: 100,
                    output_tokens: 50,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    reasoning_tokens: 0,
                    cost_usd: 0.01,
                    latency_ms: 120,
                    ttft_ms: Some(30),
                    redacted_count: 0,
                    streamed: true,
                    error_kind: None,
                    agent_id: None,
                    source: None,
                })
                .expect("record row");
            }
        }

        let wal_len = std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
        assert_eq!(
            wal_len, 0,
            "dropping UsageDb must close readers before writer so SQLite checkpoints WAL cleanly"
        );

        std::fs::copy(&db_path, &copied_path).expect("copy main db file only");
        let reopened = UsageDb::open(&copied_path).expect("open copied db");
        let rows = reopened.recent_requests(20).expect("read copied rows");
        assert_eq!(rows.len(), 10);
        for i in 0..10 {
            let expected_id = format!("wal-drop-{i}");
            assert!(
                rows.iter().any(|r| r.id == expected_id),
                "missing row {expected_id} in checkpointed main DB file"
            );
        }
    }

    #[test]
    fn wal_concurrent_reads_see_consistent_snapshots() {
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
        use std::sync::Arc;

        let tmp = TempDir::new().expect("tempdir");
        let db = Arc::new(UsageDb::open(&tmp.path().join("usage.db")).expect("open wal db"));
        let done = Arc::new(AtomicBool::new(false));
        let start = Utc::now() - Duration::minutes(5);

        let writer_db = Arc::clone(&db);
        let writer_done = Arc::clone(&done);
        let writer = std::thread::spawn(move || {
            for batch_idx in 0..40u32 {
                let ts = Utc::now();
                let mut reqs = Vec::with_capacity(5);
                let mut reds = Vec::with_capacity(5);
                for j in 0..5u32 {
                    let id = format!("snap-{batch_idx:03}-{j}");
                    reqs.push(UsageRecord {
                        id: id.clone(),
                        ts,
                        client_key_id: Some("ck-snap".into()),
                        provider_id: "openai".into(),
                        model_id: "gpt-4o".into(),
                        group_id: Some("g1".into()),
                        protocol: "openai_chat".into(),
                        status_code: 200,
                        input_tokens: 100,
                        output_tokens: 50,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        reasoning_tokens: 0,
                        cost_usd: 0.01,
                        latency_ms: 150,
                        ttft_ms: Some(25),
                        redacted_count: 1,
                        streamed: true,
                        error_kind: None,
                        agent_id: Some("codex".into()),
                        source: None,
                    });
                    reds.push(RedactionEventRecord {
                        id: None,
                        ts,
                        request_id: id,
                        kind: if j % 2 == 0 {
                            "OPENAI_KEY".into()
                        } else {
                            "EMAIL".into()
                        },
                        action: "redact".into(),
                        value_len: 24,
                        prefix_hint: "sk-...".into(),
                    });
                }
                writer_db
                    .record_requests_batch_with_dirty(&reqs, true)
                    .expect("write request batch");
                writer_db
                    .record_redaction_events(&reds)
                    .expect("write redaction batch");
            }
            writer_done.store(true, AtomicOrdering::Release);
        });

        let mut iterations = 0usize;
        while !done.load(AtomicOrdering::Acquire) || iterations < 20 {
            let combined = db
                .usage_combined(start, 1, 500, UsageScope::Gateway, &UsageFilter::default())
                .expect("usage_combined");
            assert!(
                combined.recent_requests.len() as u64 <= combined.summary.total_requests,
                "recent_requests ({}) must never exceed summary.total_requests ({})",
                combined.recent_requests.len(),
                combined.summary.total_requests
            );
            assert_eq!(
                combined.recent_requests.len() as u64,
                combined.summary.total_requests,
                "snapshot mismatch between agg_sql and recent_sql"
            );
            assert_eq!(
                combined.series.iter().map(|b| b.requests).sum::<u64>(),
                combined.summary.total_requests,
                "series buckets must match summary.total_requests in pinned snapshot"
            );

            let red = db
                .redaction_summary(start, 7)
                .expect("redaction_summary");
            let by_kind_sum: u64 = red.by_kind.values().sum();
            let daily_sum: u64 = red.daily_counts.iter().map(|d| d.count).sum();
            assert_eq!(by_kind_sum, red.total_events, "sum(by_kind) != total_events");
            assert_eq!(
                daily_sum, red.total_events,
                "sum(daily_counts) != total_events"
            );

            iterations += 1;
        }

        writer.join().expect("writer join");
        let final_combined = db
            .usage_combined(start, 1, 500, UsageScope::Gateway, &UsageFilter::default())
            .expect("final combined");
        assert_eq!(final_combined.summary.total_requests, 200);
        let final_red = db.redaction_summary(start, 7).expect("final redaction");
        assert_eq!(final_red.total_events, 200);
    }

    #[test]
    fn usage_combined_local_scope_fast_path_with_empty_local_sessions() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();
        let since = now - Duration::hours(6);

        // Seed gateway traffic while leaving `local_session_calls` completely empty.
        db.record_request(&UsageRecord {
            id: "gw-only-1".into(),
            ts: now - Duration::minutes(15),
            client_key_id: Some("ck-1".into()),
            provider_id: "anthropic".into(),
            model_id: "claude-sonnet-4".into(),
            group_id: Some("coding".into()),
            protocol: "anthropic".into(),
            status_code: 200,
            input_tokens: 1_000,
            output_tokens: 250,
            cache_read_tokens: 300,
            cache_write_tokens: 50,
            reasoning_tokens: 20,
            cost_usd: 0.04,
            latency_ms: 800,
            ttft_ms: Some(120),
            redacted_count: 2,
            streamed: true,
            error_kind: None,
            agent_id: Some("claude-code".into()),
            source: None,
        })
        .expect("seed gateway request");

        let res = db
            .usage_combined(since, 1, 10, UsageScope::Local, &UsageFilter::default())
            .expect("local scope fast path");
        assert_eq!(res.summary.total_requests, 0);
        assert_eq!(res.summary.error_requests, 0);
        assert_eq!(res.summary.total_input_tokens, 0);
        assert_eq!(res.summary.total_output_tokens, 0);
        assert_eq!(res.summary.total_cache_read_tokens, 0);
        assert_eq!(res.summary.total_cache_write_tokens, 0);
        assert_eq!(res.summary.total_reasoning_tokens, 0);
        assert!((res.summary.total_cost_usd - 0.0).abs() < 1e-12);
        assert_eq!(res.summary.total_redactions, 0);
        assert!(res.recent_requests.is_empty());
        assert!(!res.series.is_empty());
        assert!(res.series.iter().all(|b| b.requests == 0 && b.cost_usd == 0.0));

        let bd = res
            .summary
            .source_breakdown
            .as_ref()
            .expect("source breakdown present");
        assert_eq!(bd.local, SourceTotals::default());
        assert_eq!(bd.gateway.requests, 1);
        assert_eq!(bd.gateway.input_tokens, 1_000);
        assert_eq!(bd.gateway.output_tokens, 250);
        assert_eq!(bd.gateway.cache_read_tokens, 300);
        assert_eq!(bd.gateway.cache_write_tokens, 50);
        assert_eq!(bd.gateway.reasoning_tokens, 20);
        assert!((bd.gateway.cost_usd - 0.04).abs() < 1e-9);

        // Also exercise all-time (UNIX_EPOCH) branch on the empty-local fast path.
        let all_time = db
            .usage_combined(
                DateTime::<Utc>::UNIX_EPOCH,
                24,
                10,
                UsageScope::Local,
                &UsageFilter::default(),
            )
            .expect("local scope all-time fast path");
        assert_eq!(all_time.summary.total_requests, 0);
        assert!(all_time.recent_requests.is_empty());
        assert!(!all_time.series.is_empty());
        assert!(all_time.series.iter().all(|b| b.requests == 0));
    }

    #[test]
    fn provider_model_usage_since_filters_2xx_provider_and_window_and_groups_models() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let now = Utc::now();
        let since = now - Duration::hours(6);

        let make_rec = |id: &str,
                        ts: DateTime<Utc>,
                        provider_id: &str,
                        model_id: &str,
                        status_code: u16,
                        input_tokens: u64,
                        output_tokens: u64,
                        cache_read_tokens: u64,
                        cache_write_tokens: u64,
                        cost_usd: f64| UsageRecord {
            id: id.to_string(),
            ts,
            client_key_id: None,
            provider_id: provider_id.to_string(),
            model_id: model_id.to_string(),
            group_id: None,
            protocol: "openai_chat".to_string(),
            status_code,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens: 0,
            cost_usd,
            latency_ms: 100,
            ttft_ms: Some(20),
            redacted_count: 0,
            streamed: false,
            error_kind: if status_code >= 400 {
                Some("upstream".to_string())
            } else {
                None
            },
            agent_id: None,
            source: None,
        };

        let records = vec![
            // Included: 2xx on target provider within window (model-a x2, model-b x1).
            make_rec("r1", now - Duration::hours(2), "target", "model-a", 200, 1000, 200, 300, 50, 0.12),
            make_rec("r2", now - Duration::hours(1), "target", "model-a", 201, 500, 100, 50, 25, 0.08),
            make_rec("r3", now - Duration::minutes(30), "target", "model-b", 204, 4000, 800, 0, 100, 0.50),
            // Excluded: 429 and 500 on target provider within window.
            make_rec("r4", now - Duration::minutes(20), "target", "model-a", 429, 9999, 9999, 0, 0, 9.99),
            make_rec("r5", now - Duration::minutes(10), "target", "model-b", 500, 8888, 8888, 0, 0, 8.88),
            // Excluded: older than since_utc.
            make_rec("r6", since - Duration::seconds(1), "target", "model-a", 200, 7777, 7777, 0, 0, 7.77),
            // Excluded: different provider.
            make_rec("r7", now - Duration::minutes(5), "other", "model-a", 200, 6666, 6666, 0, 0, 6.66),
        ];
        db.record_requests_batch_with_dirty(&records, false)
            .expect("seed records");

        let mut totals = db
            .provider_model_usage_since("target", since)
            .expect("query provider_model_usage_since");
        totals.sort_by(|a, b| a.model_id.cmp(&b.model_id));

        assert_eq!(totals.len(), 2);
        assert_eq!(totals[0].model_id, "model-a");
        assert_eq!(totals[0].requests, 2);
        assert_eq!(totals[0].input_tokens, 1500);
        assert_eq!(totals[0].output_tokens, 300);
        assert_eq!(totals[0].cache_read_tokens, 350);
        assert_eq!(totals[0].cache_write_tokens, 75);
        assert!((totals[0].recorded_cost_usd - 0.20).abs() < 1e-9);

        assert_eq!(totals[1].model_id, "model-b");
        assert_eq!(totals[1].requests, 1);
        assert_eq!(totals[1].input_tokens, 4000);
        assert_eq!(totals[1].output_tokens, 800);
        assert_eq!(totals[1].cache_read_tokens, 0);
        assert_eq!(totals[1].cache_write_tokens, 100);
        assert!((totals[1].recorded_cost_usd - 0.50).abs() < 1e-9);
    }

    #[test]
    fn upsert_quotas_batch_inserts_and_updates_atomically() {
        let db = UsageDb::open_in_memory().expect("mem db");
        let t1 = Utc::now();
        let t2 = t1 + Duration::seconds(30);
        let reset = t1 + Duration::hours(5);

        // Empty batch is a clean no-op.
        db.upsert_quotas_batch(&[]).expect("empty batch");
        assert!(db.list_quotas().expect("list").is_empty());

        let batch1 = vec![
            QuotaSignal {
                member_key: "prov:m1:k1".into(),
                window_name: "5h".into(),
                remaining_pct: 80.0,
                resets_at: Some(reset),
                remaining_usd: Some(12.5),
                updated_at: t1,
            },
            QuotaSignal {
                member_key: "prov:m1:k1".into(),
                window_name: "7d".into(),
                remaining_pct: 95.0,
                resets_at: None,
                remaining_usd: None,
                updated_at: t1,
            },
        ];
        db.upsert_quotas_batch(&batch1).expect("batch1");
        assert_eq!(db.list_quotas().expect("list1").len(), 2);

        // Second batch updates one existing key+window and inserts one new key+window.
        let batch2 = vec![
            QuotaSignal {
                member_key: "prov:m1:k1".into(),
                window_name: "5h".into(),
                remaining_pct: 42.5,
                resets_at: Some(reset),
                remaining_usd: Some(6.25),
                updated_at: t2,
            },
            QuotaSignal {
                member_key: "prov:m2:k1".into(),
                window_name: "5h".into(),
                remaining_pct: 100.0,
                resets_at: Some(reset),
                remaining_usd: None,
                updated_at: t2,
            },
        ];
        db.upsert_quotas_batch(&batch2).expect("batch2");

        let rows = db.list_quotas().expect("list2");
        assert_eq!(rows.len(), 3);
        let updated = rows
            .iter()
            .find(|r| r.member_key == "prov:m1:k1" && r.window_name == "5h")
            .expect("updated 5h");
        assert!((updated.remaining_pct - 42.5).abs() < 1e-9);
        assert_eq!(updated.remaining_usd, Some(6.25));
        let untouched = rows
            .iter()
            .find(|r| r.member_key == "prov:m1:k1" && r.window_name == "7d")
            .expect("untouched 7d");
        assert!((untouched.remaining_pct - 95.0).abs() < 1e-9);
        let inserted = rows
            .iter()
            .find(|r| r.member_key == "prov:m2:k1" && r.window_name == "5h")
            .expect("inserted m2");
        assert!((inserted.remaining_pct - 100.0).abs() < 1e-9);
    }
}
