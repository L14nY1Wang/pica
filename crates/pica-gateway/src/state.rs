use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use pica_agents::{CatalogEntry, GatewayEndpoint};
use pica_core::{
    open_secret_store, write_atomic_secure, AppConfig, AppPaths, ClientKeyConfig, ClientKeyIndex,
    ClientKeySpec, CoreError, LocalAuthManager, LocalSessionSyncReport, ModelInfo, QuotaSignal,
    RedactConfig, RedactMode, RedactionEventRecord, ResolvedProxy, Result, RoutingGroup,
    SecretStore, TokenVerifyResult, UsageDb, UsageRecord,
};
use pica_plugin::PluginHost;
use pica_proto::CatalogModel;
use pica_redact::RedactionEngine;
use pica_router::{RouterEngine, StickySnapshotEntry};
use serde::{Deserialize, Serialize};
use tracing::warn;
use zeroize::Zeroizing;

use crate::error::GatewayError;
use crate::quota_cards::QuotaCardCache;
use crate::transport::build_no_redirect_http_client;

const HTTP_CLIENT_CACHE_CAP: usize = 64;
const ICON_LOCK_MAP_SOFT_CAP: usize = 256;
const CLIENT_BUDGET_CACHE_TTL: Duration = Duration::from_secs(30);
const CLIENT_BUDGET_CACHE_CAP: usize = 4096;
const DB_WRITE_QUEUE_CAP: usize = 4096;
const DB_WRITE_MAX_BATCH: usize = 128;

#[derive(Debug, Clone, Copy)]
struct CachedClientBudget {
    today_cost_usd: f64,
    today_tokens: u64,
    month_cost_usd: f64,
    month_tokens: u64,
    db_dirty_gen: u64,
    loaded_at: Instant,
}

#[derive(Debug, Default)]
struct ClientBudgetCacheInner {
    entries: HashMap<String, CachedClientBudget>,
    commit_seq: u64,
}

/// In-memory client-key budget cache (trailing 1-day and 30-day windows) bounded by a 30s TTL.
///
/// Maintained incrementally by [`UsageWriteBatcher`] and invalidated immediately on in-process
/// direct DB mutations via `UsageDb::budget_dirty_generation`; out-of-process CLI changes refresh
/// within the 30s TTL.
///
/// Uses even/odd seqlock parity on `commit_seq` so a cold SQLite read that overlaps an in-flight
/// client-key write batch never populates the cache and cannot double-count or resurrect pruned
/// spend.
#[derive(Debug, Default)]
struct ClientBudgetCache {
    inner: RwLock<ClientBudgetCacheInner>,
}

impl ClientBudgetCache {
    fn get_fresh(&self, client_key_id: &str, db_dirty_gen: u64) -> Option<(f64, u64, f64, u64)> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        let entry = guard.entries.get(client_key_id)?;
        if entry.db_dirty_gen == db_dirty_gen && entry.loaded_at.elapsed() < CLIENT_BUDGET_CACHE_TTL
        {
            Some((
                entry.today_cost_usd,
                entry.today_tokens,
                entry.month_cost_usd,
                entry.month_tokens,
            ))
        } else {
            None
        }
    }

    fn current_commit_seq(&self) -> u64 {
        self.inner
            .read()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
            .commit_seq
    }

    /// Marks the start of a client-key write batch by transitioning `commit_seq` from even to odd.
    /// Must be paired with either [`Self::apply_committed_batch`] or [`Self::abort_batch`].
    fn begin_batch(&self) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        debug_assert_eq!(
            guard.commit_seq & 1,
            0,
            "ClientBudgetCache::commit_seq must be even before begin_batch"
        );
        guard.commit_seq = guard.commit_seq.wrapping_add(1);
    }

    /// Closes a failed client-key write batch by transitioning `commit_seq` back from odd to even.
    fn abort_batch(&self) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        debug_assert_eq!(
            guard.commit_seq & 1,
            1,
            "ClientBudgetCache::commit_seq must be odd before abort_batch"
        );
        guard.commit_seq = guard.commit_seq.wrapping_add(1);
    }

    fn store_if_unchanged(
        &self,
        client_key_id: String,
        pre_commit_seq: u64,
        entry: CachedClientBudget,
    ) {
        if (pre_commit_seq & 1) != 0 {
            return;
        }
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        if guard.commit_seq != pre_commit_seq {
            return;
        }
        if guard.entries.len() >= CLIENT_BUDGET_CACHE_CAP
            && !guard.entries.contains_key(&client_key_id)
        {
            guard
                .entries
                .retain(|_, v| v.loaded_at.elapsed() < CLIENT_BUDGET_CACHE_TTL);
            if guard.entries.len() >= CLIENT_BUDGET_CACHE_CAP {
                guard.entries.clear();
            }
        }
        guard.entries.insert(client_key_id, entry);
    }

    fn apply_committed_batch(&self, records: &[UsageRecord], current_dirty_gen: u64) {
        let now = Utc::now();
        let day_ago = now - chrono::Duration::days(1);
        let month_ago = now - chrono::Duration::days(30);
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        debug_assert_eq!(
            guard.commit_seq & 1,
            1,
            "ClientBudgetCache::commit_seq must be odd before apply_committed_batch"
        );
        guard.commit_seq = guard.commit_seq.wrapping_add(1);
        for rec in records {
            let Some(ref ck_id) = rec.client_key_id else {
                continue;
            };
            let Some(entry) = guard.entries.get_mut(ck_id) else {
                continue;
            };
            if entry.db_dirty_gen != current_dirty_gen
                || entry.loaded_at.elapsed() >= CLIENT_BUDGET_CACHE_TTL
            {
                continue;
            }
            let tokens = rec
                .input_tokens
                .saturating_add(rec.output_tokens)
                .saturating_add(rec.cache_read_tokens)
                .saturating_add(rec.cache_write_tokens);
            if rec.ts >= day_ago {
                entry.today_cost_usd += rec.cost_usd;
                entry.today_tokens = entry.today_tokens.saturating_add(tokens);
            }
            if rec.ts >= month_ago {
                entry.month_cost_usd += rec.cost_usd;
                entry.month_tokens = entry.month_tokens.saturating_add(tokens);
            }
        }
    }
}

enum BatchSendOutcome<T> {
    Done(Result<()>),
    Unavailable(T),
}

enum DbWriteOp {
    Request {
        record: Box<UsageRecord>,
        reply: tokio::sync::oneshot::Sender<Result<()>>,
    },
    RedactionEvents {
        records: Vec<RedactionEventRecord>,
        reply: tokio::sync::oneshot::Sender<Result<()>>,
    },
    Quota {
        signal: QuotaSignal,
        reply: tokio::sync::oneshot::Sender<Result<()>>,
    },
}

/// Dedicated single-thread SQLite group-commit writer for gateway telemetry.
///
/// Batches concurrently arriving `UsageRecord` and `RedactionEventRecord` writes into
/// a single SQLite transaction while preserving strict commit-before-return durability
/// (zero extra latency at concurrency 1; dramatic WAL commit amortization under load).
struct UsageWriteBatcher {
    tx: Option<tokio::sync::mpsc::Sender<DbWriteOp>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl UsageWriteBatcher {
    fn spawn(db: Arc<UsageDb>, budgets: Arc<ClientBudgetCache>) -> Self {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<DbWriteOp>(DB_WRITE_QUEUE_CAP);
        let worker = std::thread::Builder::new()
            .name("pica-usage-writer".to_string())
            .spawn(move || {
                let mut deferred: Option<DbWriteOp> = None;
                let mut req_records: Vec<UsageRecord> = Vec::with_capacity(DB_WRITE_MAX_BATCH);
                let mut req_replies: Vec<tokio::sync::oneshot::Sender<Result<()>>> =
                    Vec::with_capacity(DB_WRITE_MAX_BATCH);
                let mut red_records: Vec<RedactionEventRecord> = Vec::new();
                let mut red_replies: Vec<tokio::sync::oneshot::Sender<Result<()>>> = Vec::new();

                loop {
                    let first = match deferred.take() {
                        Some(op) => op,
                        None => match rx.blocking_recv() {
                            Some(op) => op,
                            None => break,
                        },
                    };

                    match first {
                        DbWriteOp::Request { record, reply } => {
                            req_records.clear();
                            req_replies.clear();
                            req_records.push(*record);
                            req_replies.push(reply);

                            while req_records.len() < DB_WRITE_MAX_BATCH {
                                match rx.try_recv() {
                                    Ok(DbWriteOp::Request { record, reply }) => {
                                        req_records.push(*record);
                                        req_replies.push(reply);
                                    }
                                    Ok(other) => {
                                        deferred = Some(other);
                                        break;
                                    }
                                    Err(_) => break,
                                }
                            }

                            let has_client_keys =
                                req_records.iter().any(|r| r.client_key_id.is_some());
                            if has_client_keys {
                                budgets.begin_batch();
                            }
                            let res = db.record_requests_batch_with_dirty(&req_records, false);
                            match res {
                                Ok(()) => {
                                    if has_client_keys {
                                        budgets.apply_committed_batch(
                                            &req_records,
                                            db.budget_dirty_generation(),
                                        );
                                    }
                                    for reply in req_replies.drain(..) {
                                        let _ = reply.send(Ok(()));
                                    }
                                }
                                Err(err) => {
                                    if has_client_keys {
                                        budgets.abort_batch();
                                    }
                                    let msg = err.to_string();
                                    for reply in req_replies.drain(..) {
                                        let _ = reply.send(Err(CoreError::Database(msg.clone())));
                                    }
                                }
                            }
                        }
                        DbWriteOp::RedactionEvents { records, reply } => {
                            red_records.clear();
                            red_replies.clear();
                            red_records.extend(records);
                            red_replies.push(reply);

                            while red_replies.len() < DB_WRITE_MAX_BATCH {
                                match rx.try_recv() {
                                    Ok(DbWriteOp::RedactionEvents { records, reply }) => {
                                        red_records.extend(records);
                                        red_replies.push(reply);
                                    }
                                    Ok(other) => {
                                        deferred = Some(other);
                                        break;
                                    }
                                    Err(_) => break,
                                }
                            }

                            let res = db.record_redaction_events(&red_records);
                            match res {
                                Ok(()) => {
                                    for reply in red_replies.drain(..) {
                                        let _ = reply.send(Ok(()));
                                    }
                                }
                                Err(err) => {
                                    let msg = err.to_string();
                                    for reply in red_replies.drain(..) {
                                        let _ = reply.send(Err(CoreError::Database(msg.clone())));
                                    }
                                }
                            }
                        }
                        DbWriteOp::Quota { signal, reply } => {
                            let res = db.upsert_quota(&signal);
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .ok();

        let tx_opt = worker.as_ref().map(|_| tx);
        Self { tx: tx_opt, worker }
    }

    async fn send_request(&self, rec: UsageRecord) -> BatchSendOutcome<UsageRecord> {
        let Some(tx) = self.tx.as_ref() else {
            return BatchSendOutcome::Unavailable(rec);
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if let Err(tokio::sync::mpsc::error::SendError(op)) = tx
            .send(DbWriteOp::Request {
                record: Box::new(rec),
                reply: reply_tx,
            })
            .await
        {
            let DbWriteOp::Request { record, .. } = op else {
                unreachable!();
            };
            return BatchSendOutcome::Unavailable(*record);
        }
        BatchSendOutcome::Done(match reply_rx.await {
            Ok(res) => res,
            Err(_) => Err(CoreError::Database(
                "usage write worker exited before acknowledging request".to_string(),
            )),
        })
    }

    async fn send_redaction_events(
        &self,
        records: Vec<RedactionEventRecord>,
    ) -> BatchSendOutcome<Vec<RedactionEventRecord>> {
        let Some(tx) = self.tx.as_ref() else {
            return BatchSendOutcome::Unavailable(records);
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if let Err(tokio::sync::mpsc::error::SendError(op)) = tx
            .send(DbWriteOp::RedactionEvents {
                records,
                reply: reply_tx,
            })
            .await
        {
            let DbWriteOp::RedactionEvents { records, .. } = op else {
                unreachable!();
            };
            return BatchSendOutcome::Unavailable(records);
        }
        BatchSendOutcome::Done(match reply_rx.await {
            Ok(res) => res,
            Err(_) => Err(CoreError::Database(
                "usage write worker exited before acknowledging redaction events".to_string(),
            )),
        })
    }

    async fn send_quota(&self, signal: QuotaSignal) -> BatchSendOutcome<QuotaSignal> {
        let Some(tx) = self.tx.as_ref() else {
            return BatchSendOutcome::Unavailable(signal);
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if let Err(tokio::sync::mpsc::error::SendError(op)) = tx
            .send(DbWriteOp::Quota {
                signal,
                reply: reply_tx,
            })
            .await
        {
            let DbWriteOp::Quota { signal, .. } = op else {
                unreachable!();
            };
            return BatchSendOutcome::Unavailable(signal);
        }
        BatchSendOutcome::Done(match reply_rx.await {
            Ok(res) => res,
            Err(_) => Err(CoreError::Database(
                "usage write worker exited before acknowledging quota update".to_string(),
            )),
        })
    }
}

impl Drop for UsageWriteBatcher {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) type FileSignature = (Option<SystemTime>, u64);

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiskFileSignatures {
    config: FileSignature,
    local_key: FileSignature,
}

pub(crate) fn read_file_signature(path: &Path) -> FileSignature {
    match std::fs::metadata(path) {
        Ok(meta) => (meta.modified().ok(), meta.len()),
        Err(_) => (None, 0),
    }
}

/// RAII reservation guard preventing concurrent `add_api_key` requests from allocating the same
/// logical `key_ref` before `config.json` is committed.
pub(crate) struct KeyRefReservation {
    key_ref: String,
    set: Arc<Mutex<HashSet<String>>>,
}

impl KeyRefReservation {
    pub(crate) fn key_ref(&self) -> &str {
        &self.key_ref
    }
}

impl Drop for KeyRefReservation {
    fn drop(&mut self) {
        let mut guard = self
            .set
            .lock()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        guard.remove(&self.key_ref);
    }
}

/// Holds either a working privacy redaction engine or an immutable error state
/// when configuration contained invalid enabled custom regexes.
///
/// Outbound requests fail closed (`503`) when redaction is active and the slot is in
/// [`RedactorSlot::Failed`].
#[derive(Debug, Clone)]
pub enum RedactorSlot {
    Ready {
        engine: Arc<RedactionEngine>,
        config: RedactConfig,
    },
    Failed {
        config: RedactConfig,
        error: String,
    },
}

impl RedactorSlot {
    pub fn config(&self) -> &RedactConfig {
        match self {
            Self::Ready { config, .. } | Self::Failed { config, .. } => config,
        }
    }

    /// Returns `true` if redaction is configured to run on outbound prompts.
    pub fn is_active(&self) -> bool {
        let cfg = self.config();
        cfg.enabled && cfg.mode != RedactMode::Off
    }
}

/// Immutable snapshot pair swapped atomically behind `GatewayState::config`.
struct ConfigState {
    config: Arc<AppConfig>,
    client_key_index: Arc<ClientKeyIndex>,
}

impl ConfigState {
    fn new(config: Arc<AppConfig>) -> Self {
        let client_key_index = Arc::new(ClientKeyIndex::from_config(&config));
        Self {
            config,
            client_key_index,
        }
    }
}

/// Shared application state for the local `pica` HTTP gateway and management API.
pub struct GatewayState {
    pub paths: AppPaths,
    pub home_dir: PathBuf,
    pub local_home_dir: Option<PathBuf>,
    local_sync_lock: Arc<tokio::sync::Mutex<Option<Instant>>>,
    affinity_flush_lock: tokio::sync::Mutex<()>,
    config: RwLock<ConfigState>,
    config_write_lock: tokio::sync::Mutex<()>,
    config_io_lock: Arc<Mutex<()>>,
    in_flight_key_refs: Arc<Mutex<HashSet<String>>>,
    icon_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub runtime_host: RwLock<String>,
    pub runtime_port: RwLock<u16>,
    restart_requested: AtomicBool,
    restart_signaled: AtomicBool,
    restart_notify: Arc<tokio::sync::Notify>,
    pub secrets: Arc<dyn SecretStore>,
    pub auth: RwLock<LocalAuthManager>,
    client_budgets: Arc<ClientBudgetCache>,
    pub db: Arc<UsageDb>,
    usage_writer: UsageWriteBatcher,
    pub router: Arc<RouterEngine>,
    pub redactor: RwLock<RedactorSlot>,
    pub plugins: Arc<PluginHost>,
    pub quota_cards: QuotaCardCache,
    http_clients: RwLock<HashMap<(String, u64), reqwest::Client>>,
    file_sigs: Mutex<DiskFileSignatures>,
    pub instance_id: String,
    pub started_at: DateTime<Utc>,
    pub version: String,
    #[cfg(test)]
    allow_local_icon_fetch_for_test: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for GatewayState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayState")
            .field("paths", &self.paths)
            .field("home_dir", &self.home_dir)
            .field("secrets_backend", &self.secrets.backend_name())
            .field("version", &self.version)
            .field("started_at", &self.started_at)
            .finish_non_exhaustive()
    }
}

impl GatewayState {
    /// Builds production `GatewayState` from on-disk `AppPaths` and user `home_dir`.
    pub fn from_paths(paths: AppPaths, home_dir: PathBuf) -> Result<Arc<Self>> {
        paths.ensure_dirs()?;
        let config = AppConfig::load(&paths)?;
        let secrets = open_secret_store(&paths)?;
        let auth = LocalAuthManager::load_or_create(&paths)?;
        let db = Arc::new(UsageDb::open(&paths.usage_db())?);
        Ok(Self::assemble(
            paths,
            home_dir,
            pica_core::user_home_dir(),
            config,
            secrets,
            auth,
            db,
        ))
    }

    /// Builds isolated `GatewayState` for deterministic tests with custom config,
    /// secret store (e.g. `MemorySecretStore`), auth manager, and in-memory `UsageDb`.
    pub fn new_custom(
        paths: AppPaths,
        home_dir: PathBuf,
        config: AppConfig,
        secrets: Arc<dyn SecretStore>,
        auth: Arc<LocalAuthManager>,
        db: Arc<UsageDb>,
    ) -> Result<Arc<Self>> {
        let owned_auth = match Arc::try_unwrap(auth) {
            Ok(mgr) => mgr,
            Err(shared) => LocalAuthManager::from_key(shared.local_key().to_string())?,
        };
        let local_home_dir = Some(home_dir.clone());
        Ok(Self::assemble(
            paths,
            home_dir,
            local_home_dir,
            config,
            secrets,
            owned_auth,
            db,
        ))
    }

    /// Overrides `local_home_dir` (for isolated tests without modifying global `HOME`).
    pub fn with_local_home_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.local_home_dir = dir;
        self
    }

    fn assemble(
        paths: AppPaths,
        home_dir: PathBuf,
        local_home_dir: Option<PathBuf>,
        config: AppConfig,
        secrets: Arc<dyn SecretStore>,
        auth: LocalAuthManager,
        db: Arc<UsageDb>,
    ) -> Arc<Self> {
        let router = Arc::new(RouterEngine::new());

        // Load saved quota snapshots from SQLite into the in-memory router quota tracker.
        match db.list_quotas() {
            Ok(quotas) if !quotas.is_empty() => router.ingest_quotas(quotas),
            Ok(_) => {}
            Err(err) => warn!(error = %err, "failed to load saved quota snapshots from usage db"),
        }

        // Load saved sticky session affinity snapshot if present.
        let affinity_path = paths.affinity_file();
        if affinity_path.is_file() {
            match load_sticky_snapshot_file(&affinity_path) {
                Ok(entries) if !entries.is_empty() => {
                    router.import_sticky_snapshot(entries, Utc::now());
                }
                Ok(_) => {}
                Err(err) => warn!(
                    error = %err,
                    path = %affinity_path.display(),
                    "failed to load sticky affinity snapshot; starting with empty sticky cache"
                ),
            }
        }

        let redactor = build_redactor_slot(&config.redaction);
        let runtime_host = RwLock::new(config.gateway.host.clone());
        let runtime_port = RwLock::new(config.gateway.port);
        let config_state = ConfigState::new(Arc::new(config));
        let client_budgets = Arc::new(ClientBudgetCache::default());
        let usage_writer = UsageWriteBatcher::spawn(Arc::clone(&db), Arc::clone(&client_budgets));
        let initial_sigs = DiskFileSignatures {
            config: read_file_signature(&paths.config_file()),
            local_key: read_file_signature(&paths.local_key_file()),
        };

        #[cfg(test)]
        let allow_local_icon_fetch_for_test = std::sync::atomic::AtomicBool::new(false);

        Arc::new(Self {
            paths,
            home_dir,
            local_home_dir,
            local_sync_lock: Arc::new(tokio::sync::Mutex::new(None)),
            affinity_flush_lock: tokio::sync::Mutex::new(()),
            config: RwLock::new(config_state),
            config_write_lock: tokio::sync::Mutex::new(()),
            config_io_lock: Arc::new(Mutex::new(())),
            in_flight_key_refs: Arc::new(Mutex::new(HashSet::new())),
            icon_locks: Mutex::new(HashMap::new()),
            runtime_host,
            runtime_port,
            restart_requested: AtomicBool::new(false),
            restart_signaled: AtomicBool::new(false),
            restart_notify: Arc::new(tokio::sync::Notify::new()),
            secrets,
            auth: RwLock::new(auth),
            client_budgets,
            db,
            usage_writer,
            router,
            redactor: RwLock::new(redactor),
            plugins: Arc::new(PluginHost::default()),
            quota_cards: QuotaCardCache::new(),
            http_clients: RwLock::new(HashMap::new()),
            file_sigs: Mutex::new(initial_sigs),
            instance_id: uuid::Uuid::new_v4().to_string(),
            started_at: Utc::now(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            #[cfg(test)]
            allow_local_icon_fetch_for_test,
        })
    }

    /// Returns whether local/loopback icon fetches are permitted.
    ///
    /// Always `false` in production builds; unit tests inside `pica-gateway` may toggle it
    /// with [`Self::set_allow_local_icon_fetch_for_test`] for mock-server verification.
    #[cfg(test)]
    pub fn allow_local_icon_fetch_for_test(&self) -> bool {
        self.allow_local_icon_fetch_for_test
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn set_allow_local_icon_fetch_for_test(&self, allow: bool) {
        self.allow_local_icon_fetch_for_test
            .store(allow, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(not(test))]
    pub fn allow_local_icon_fetch_for_test(&self) -> bool {
        false
    }

    /// Returns an O(1) cloned `Arc<AppConfig>` snapshot without deep-copying config data.
    pub fn config_snapshot(&self) -> Arc<AppConfig> {
        Arc::clone(
            &self
                .config
                .read()
                .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
                .config,
        )
    }

    /// Alias for [`Self::config_snapshot`] returning an O(1) `Arc<AppConfig>`.
    pub fn config_read(&self) -> Arc<AppConfig> {
        self.config_snapshot()
    }

    fn config_write(&self) -> RwLockWriteGuard<'_, ConfigState> {
        self.config
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
    }

    pub fn redactor_read(&self) -> RwLockReadGuard<'_, RedactorSlot> {
        self.redactor
            .read()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
    }

    pub fn redactor_write(&self) -> RwLockWriteGuard<'_, RedactorSlot> {
        self.redactor
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
    }

    pub fn auth_read(&self) -> RwLockReadGuard<'_, LocalAuthManager> {
        self.auth
            .read()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
    }

    pub fn auth_write(&self) -> RwLockWriteGuard<'_, LocalAuthManager> {
        self.auth
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
    }

    /// Reserves a unique logical `key_ref` under `prefix` across `existing_refs`, `stored_keys`,
    /// and any concurrently in-flight reservations, releasing the reservation on drop.
    pub(crate) fn reserve_provider_key_ref(
        &self,
        prefix: &str,
        existing_refs: &[String],
        stored_keys: &HashSet<String>,
    ) -> KeyRefReservation {
        let mut in_flight = self
            .in_flight_key_refs
            .lock()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());

        let is_taken = |cand: &str, set: &HashSet<String>| {
            existing_refs.iter().any(|r| r == cand)
                || stored_keys.contains(cand)
                || set.contains(cand)
        };

        let chosen = if existing_refs.is_empty() {
            let default_ref = format!("{prefix}default");
            if !is_taken(&default_ref, &in_flight) {
                default_ref
            } else {
                next_free_k_ref(prefix, existing_refs, stored_keys, &in_flight)
            }
        } else {
            next_free_k_ref(prefix, existing_refs, stored_keys, &in_flight)
        };

        in_flight.insert(chosen.clone());
        KeyRefReservation {
            key_ref: chosen,
            set: Arc::clone(&self.in_flight_key_refs),
        }
    }

    /// Returns a per-`provider_id` async singleflight mutex for icon cache misses.
    pub(crate) fn icon_fetch_lock(&self, provider_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self
            .icon_locks
            .lock()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        if map.len() >= ICON_LOCK_MAP_SOFT_CAP && !map.contains_key(provider_id) {
            map.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(
            map.entry(provider_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// O(1) indexed token verification distinguishing valid, expired, and invalid keys in one pass.
    pub fn verify_token_fast(&self, token: &str) -> TokenVerifyResult {
        let index = Arc::clone(
            &self
                .config
                .read()
                .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
                .client_key_index,
        );
        self.auth_read().verify_token_indexed(token, &index)
    }

    /// Returns a zeroizing copy of the active local admin bearer key.
    /// Callers must NEVER log this value.
    pub fn local_key_copy(&self) -> Zeroizing<String> {
        Zeroizing::new(self.auth_read().local_key().to_string())
    }

    /// Ergonomic alias for [`Self::local_key_copy`].
    pub fn local_key(&self) -> Zeroizing<String> {
        self.local_key_copy()
    }

    /// Hot-swaps the active [`LocalAuthManager`] in memory and refreshes the tracked
    /// `local-key` file signature.
    pub fn replace_auth(&self, new_auth: LocalAuthManager) {
        let sig = read_file_signature(&self.paths.local_key_file());
        self.replace_auth_with_sig(new_auth, sig);
    }

    /// Hot-swaps the active [`LocalAuthManager`] using a pre-computed `local-key` file signature
    /// (avoiding blocking `stat()` on async worker threads).
    pub(crate) fn replace_auth_with_sig(&self, new_auth: LocalAuthManager, sig: FileSignature) {
        *self.auth_write() = new_auth;
        let mut sigs = self
            .file_sigs
            .lock()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        sigs.local_key = sig;
    }

    /// Issues a new scoped client key using the active [`LocalAuthManager`].
    pub fn issue_scoped_client_key(
        &self,
        spec: ClientKeySpec,
    ) -> (Zeroizing<String>, ClientKeyConfig) {
        self.auth_read().issue_scoped_client_key(spec)
    }

    /// Clears the cached outbound HTTP client pool (e.g. when `default_proxy` changes).
    pub fn invalidate_http_clients(&self) {
        self.http_clients
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
            .clear();
    }

    /// Checks via cheap `stat()` metadata whether `config.json` or `local-key` changed on disk
    /// since the last load/save/reload.
    pub fn has_disk_changes(&self) -> bool {
        let cfg_sig = read_file_signature(&self.paths.config_file());
        let key_sig = read_file_signature(&self.paths.local_key_file());
        self.sigs_differ(cfg_sig, key_sig)
    }

    /// Non-blocking version of [`Self::has_disk_changes`] offloaded to `spawn_blocking`.
    pub async fn has_disk_changes_async(&self) -> bool {
        let cfg_path = self.paths.config_file();
        let key_path = self.paths.local_key_file();
        let Ok((cfg_sig, key_sig)) = tokio::task::spawn_blocking(move || {
            (read_file_signature(&cfg_path), read_file_signature(&key_path))
        })
        .await
        else {
            return false;
        };
        self.sigs_differ(cfg_sig, key_sig)
    }

    fn sigs_differ(&self, cfg_sig: FileSignature, key_sig: FileSignature) -> bool {
        let sigs = self
            .file_sigs
            .lock()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        sigs.config != cfg_sig || sigs.local_key != key_sig
    }

    fn set_config_signature(&self, cfg_sig: FileSignature) {
        let mut sigs = self
            .file_sigs
            .lock()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        sigs.config = cfg_sig;
    }

    /// Reloads `config.json` and `local-key` from disk when present and changed, updating
    /// in-memory `AppConfig`, rebuilding [`RedactorSlot`], updating [`LocalAuthManager`],
    /// pruning stale router state, invalidating cached HTTP clients when `default_proxy`
    /// changed, and clearing plugin caches.
    ///
    /// Returns `Ok(true)` if any in-memory config or auth state changed, or `Ok(false)` if
    /// on-disk files matched the current in-memory state.
    pub fn reload_from_disk(&self) -> std::result::Result<bool, GatewayError> {
        let (changed, cfg_changed) = self.reload_from_disk_blocking()?;
        if cfg_changed {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let plugins = Arc::clone(&self.plugins);
                handle.spawn(async move {
                    plugins.clear_caches().await;
                });
            }
        }
        Ok(changed)
    }

    /// Non-blocking variant of [`Self::reload_from_disk`] that offloads disk I/O and regex
    /// recompilation to `spawn_blocking`, then clears plugin caches when configuration changed.
    pub async fn reload_from_disk_async(&self) -> std::result::Result<bool, GatewayError> {
        let paths = self.paths.clone();
        let current_cfg = self.config_snapshot();
        let current_key_digest = self.auth_read().local_key_digest_hex();

        let loaded = tokio::task::spawn_blocking(move || {
            let config_path = paths.config_file();
            let next_cfg_opt = if config_path.is_file() {
                let disk_cfg = AppConfig::load(&paths)?;
                if *current_cfg != disk_cfg {
                    let redaction_slot = if current_cfg.redaction != disk_cfg.redaction {
                        Some(build_redactor_slot(&disk_cfg.redaction))
                    } else {
                        None
                    };
                    let next_state = ConfigState::new(Arc::new(disk_cfg));
                    Some((next_state, redaction_slot))
                } else {
                    None
                }
            } else {
                None
            };

            let key_path = paths.local_key_file();
            let next_auth_opt = if key_path.is_file() {
                let disk_auth = LocalAuthManager::load_or_create(&paths)?;
                if disk_auth.local_key_digest_hex() != current_key_digest {
                    Some(disk_auth)
                } else {
                    None
                }
            } else {
                None
            };

            let next_cfg_sig = read_file_signature(&config_path);
            let next_key_sig = read_file_signature(&key_path);

            Ok::<_, CoreError>((next_cfg_opt, next_auth_opt, next_cfg_sig, next_key_sig))
        })
        .await
        .map_err(|e| GatewayError::ServiceUnavailable(format!("reload task failed: {e}")))??;

        let (next_cfg_opt, next_auth_opt, next_cfg_sig, next_key_sig) = loaded;
        let mut changed = false;
        let mut cfg_changed = false;

        if let Some((next_state, prebuilt_redactor)) = next_cfg_opt {
            let disk_cfg = Arc::clone(&next_state.config);
            let (actually_changed, redaction_changed, proxy_changed) = {
                let mut guard = self.config_write();
                if *guard.config != *disk_cfg {
                    let redaction_changed = guard.config.redaction != disk_cfg.redaction;
                    let proxy_changed =
                        guard.config.gateway.default_proxy != disk_cfg.gateway.default_proxy;
                    *guard = next_state;
                    (true, redaction_changed, proxy_changed)
                } else {
                    (false, false, false)
                }
            };
            if actually_changed {
                if redaction_changed {
                    let slot = match prebuilt_redactor {
                        Some(s) if *s.config() == disk_cfg.redaction => s,
                        _ => {
                            let rcfg = disk_cfg.redaction.clone();
                            tokio::task::spawn_blocking(move || build_redactor_slot(&rcfg))
                                .await
                                .map_err(|e| {
                                    GatewayError::ServiceUnavailable(format!(
                                        "redactor rebuild task failed: {e}"
                                    ))
                                })?
                        }
                    };
                    *self.redactor_write() = slot;
                }
                self.router.prune_stale_state(&disk_cfg);
                if proxy_changed {
                    self.invalidate_http_clients();
                }
                changed = true;
                cfg_changed = true;
            }
        }

        if let Some(disk_auth) = next_auth_opt {
            *self.auth_write() = disk_auth;
            changed = true;
        }

        {
            let mut sigs = self
                .file_sigs
                .lock()
                .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
            sigs.config = next_cfg_sig;
            sigs.local_key = next_key_sig;
        }

        if cfg_changed {
            self.plugins.clear_caches().await;
        }

        Ok(changed)
    }

    fn reload_from_disk_blocking(&self) -> std::result::Result<(bool, bool), GatewayError> {
        let mut changed = false;
        let mut cfg_changed_out = false;

        let config_path = self.paths.config_file();
        if config_path.is_file() {
            let disk_cfg = Arc::new(AppConfig::load(&self.paths)?);
            if *self.config_snapshot() != *disk_cfg {
                let next_state = ConfigState::new(Arc::clone(&disk_cfg));
                let (cfg_changed, redaction_changed, proxy_changed) = {
                    let mut guard = self.config_write();
                    if *guard.config != *disk_cfg {
                        let redaction_changed = guard.config.redaction != disk_cfg.redaction;
                        let proxy_changed =
                            guard.config.gateway.default_proxy != disk_cfg.gateway.default_proxy;
                        *guard = next_state;
                        (true, redaction_changed, proxy_changed)
                    } else {
                        (false, false, false)
                    }
                };
                if cfg_changed {
                    if redaction_changed {
                        *self.redactor_write() = build_redactor_slot(&disk_cfg.redaction);
                    }
                    self.router.prune_stale_state(&disk_cfg);
                    if proxy_changed {
                        self.invalidate_http_clients();
                    }
                    changed = true;
                    cfg_changed_out = true;
                }
            }
        }

        let key_path = self.paths.local_key_file();
        if key_path.is_file() {
            let disk_auth = LocalAuthManager::load_or_create(&self.paths)?;
            let current_digest = self.auth_read().local_key_digest_hex();
            if disk_auth.local_key_digest_hex() != current_digest {
                *self.auth_write() = disk_auth;
                changed = true;
            }
        }

        let next_cfg_sig = read_file_signature(&config_path);
        let next_key_sig = read_file_signature(&key_path);
        {
            let mut sigs = self
                .file_sigs
                .lock()
                .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
            sigs.config = next_cfg_sig;
            sigs.local_key = next_key_sig;
        }

        Ok((changed, cfg_changed_out))
    }

    /// Returns a cached no-redirect `reqwest::Client` keyed by resolved proxy and clamped
    /// connect timeout (`1..=15`s), reusing connection pools across requests.
    pub fn http_client(
        &self,
        resolved: &ResolvedProxy,
        timeout_secs: u64,
    ) -> std::result::Result<reqwest::Client, GatewayError> {
        let connect_secs = timeout_secs.clamp(1, 15);
        let proxy_key = match resolved {
            ResolvedProxy::Direct => "direct".to_string(),
            ResolvedProxy::System => "system".to_string(),
            ResolvedProxy::Custom(url) => format!("custom:{}", url.trim()),
        };
        let cache_key = (proxy_key, connect_secs);

        if let Some(client) = self
            .http_clients
            .read()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
            .get(&cache_key)
            .cloned()
        {
            return Ok(client);
        }

        let client = build_no_redirect_http_client(resolved, connect_secs)?;
        let mut cache = self
            .http_clients
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
        if cache.len() >= HTTP_CLIENT_CACHE_CAP && !cache.contains_key(&cache_key) {
            cache.clear();
        }
        cache.insert(cache_key, client.clone());
        Ok(client)
    }

    /// Looks up a secret, serving up-to-date in-memory cache hits without thread-pool
    /// hopping and offloading cache misses / OS IPC onto Tokio's blocking thread pool.
    pub async fn secret_get_async(&self, key: String) -> Result<Option<Zeroizing<String>>> {
        if let Some(res) = self.secrets.get_fast(&key) {
            return res;
        }
        let secrets = Arc::clone(&self.secrets);
        tokio::task::spawn_blocking(move || secrets.get(&key))
            .await
            .map_err(|e| CoreError::SecretStore(format!("secret lookup task failed: {e}")))?
    }

    /// Alias for [`Self::secret_get_async`].
    pub async fn get_secret_async(&self, key: String) -> Result<Option<Zeroizing<String>>> {
        self.secret_get_async(key).await
    }

    /// Offloads a blocking secret write onto Tokio's blocking thread pool.
    pub async fn set_secret_async(&self, key: String, value: Zeroizing<String>) -> Result<()> {
        let secrets = Arc::clone(&self.secrets);
        tokio::task::spawn_blocking(move || secrets.set(&key, value.as_str()))
            .await
            .map_err(|e| CoreError::SecretStore(format!("secret write task failed: {e}")))?
    }

    /// Offloads a blocking secret deletion onto Tokio's blocking thread pool.
    pub async fn delete_secret_async(&self, key: String) -> Result<()> {
        let secrets = Arc::clone(&self.secrets);
        tokio::task::spawn_blocking(move || secrets.delete(&key))
            .await
            .map_err(|e| CoreError::SecretStore(format!("secret delete task failed: {e}")))?
    }

    /// Offloads a blocking secret key listing onto Tokio's blocking thread pool.
    pub async fn list_secret_keys_async(&self) -> Result<HashSet<String>> {
        let secrets = Arc::clone(&self.secrets);
        tokio::task::spawn_blocking(move || {
            secrets
                .list_keys()
                .map(|keys| keys.into_iter().collect::<HashSet<String>>())
        })
        .await
        .map_err(|e| CoreError::SecretStore(format!("secret list task failed: {e}")))?
    }

    /// Persists a usage record via the group-commit writer (falling back to `spawn_blocking`
    /// if the writer thread is unavailable) and updates the in-memory client budget cache.
    pub async fn record_request_async(&self, rec: UsageRecord) -> Result<()> {
        let rec = match self.usage_writer.send_request(rec).await {
            BatchSendOutcome::Done(res) => return res,
            BatchSendOutcome::Unavailable(rec) => rec,
        };
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || db.record_request(&rec))
            .await
            .map_err(|e| {
                CoreError::Io(std::io::Error::other(format!(
                    "usage db task failed: {e}"
                )))
            })?
    }

    /// Returns `(today_spend_usd, today_tokens, month_spend_usd, month_tokens)` over the
    /// trailing 1-day and 30-day windows ending at `now` for `client_key_id`.
    ///
    /// Backed by a 30s TTL-bounded incremental in-memory cache that invalidates immediately on
    /// in-process direct DB mutations (`budget_dirty_generation`); out-of-process CLI changes
    /// refresh within the 30s TTL.
    pub async fn client_budget_snapshot_async(
        &self,
        client_key_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(f64, u64, f64, u64)> {
        let dirty_gen = self.db.budget_dirty_generation();
        if let Some(cached) = self.client_budgets.get_fresh(client_key_id, dirty_gen) {
            return Ok(cached);
        }

        let day_since = now - chrono::Duration::days(1);
        let month_since = now - chrono::Duration::days(30);
        let pre_seq = self.client_budgets.current_commit_seq();
        let db = Arc::clone(&self.db);
        let ck_id = client_key_id.to_string();
        let snap = tokio::task::spawn_blocking(move || {
            db.client_key_usage_snapshot(&ck_id, day_since, month_since)
        })
        .await
        .map_err(|e| {
            CoreError::Io(std::io::Error::other(format!(
                "budget snapshot task failed: {e}"
            )))
        })??;

        let after_gen = self.db.budget_dirty_generation();
        if after_gen == dirty_gen {
            self.client_budgets.store_if_unchanged(
                client_key_id.to_string(),
                pre_seq,
                CachedClientBudget {
                    today_cost_usd: snap.today_cost_usd,
                    today_tokens: snap.today_tokens,
                    month_cost_usd: snap.month_cost_usd,
                    month_tokens: snap.month_tokens,
                    db_dirty_gen: dirty_gen,
                    loaded_at: Instant::now(),
                },
            );
        }

        Ok((
            snap.today_cost_usd,
            snap.today_tokens,
            snap.month_cost_usd,
            snap.month_tokens,
        ))
    }

    /// Persists a quota signal via the dedicated writer thread.
    pub async fn upsert_quota_async(&self, signal: QuotaSignal) -> Result<()> {
        let signal = match self.usage_writer.send_quota(signal).await {
            BatchSendOutcome::Done(res) => return res,
            BatchSendOutcome::Unavailable(signal) => signal,
        };
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || db.upsert_quota(&signal))
            .await
            .map_err(|e| {
                CoreError::Io(std::io::Error::other(format!(
                    "quota upsert task failed: {e}"
                )))
            })?
    }

    /// Offloads a blocking single redaction audit write onto Tokio's blocking thread pool.
    pub async fn record_redaction_event_async(&self, record: RedactionEventRecord) -> Result<i64> {
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || db.record_redaction_event(&record))
            .await
            .map_err(|e| {
                CoreError::Io(std::io::Error::other(format!(
                    "redaction event task failed: {e}"
                )))
            })?
    }

    /// Persists a batch of redaction audit events via the group-commit writer.
    pub async fn record_redaction_events_async(
        &self,
        records: Vec<RedactionEventRecord>,
    ) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let records = match self.usage_writer.send_redaction_events(records).await {
            BatchSendOutcome::Done(res) => return res,
            BatchSendOutcome::Unavailable(records) => records,
        };
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || db.record_redaction_events(&records))
            .await
            .map_err(|e| {
                CoreError::Io(std::io::Error::other(format!(
                    "redaction events batch task failed: {e}"
                )))
            })?
    }

    /// Runs an immediate incremental scan of local coding-agent session files under
    /// `local_home_dir`, serialized by `local_sync_lock` and offloaded via `spawn_blocking`.
    pub async fn sync_local_sessions_now(&self) -> Result<LocalSessionSyncReport> {
        let mut guard = self.local_sync_lock.lock().await;
        let report = self.run_local_session_sync_locked().await?;
        *guard = Some(Instant::now());
        Ok(report)
    }

    /// Triggers a background incremental local-session scan if at least `min_interval` has
    /// elapsed since the previous scan and no scan is currently running.
    ///
    /// Returns immediately without blocking the caller so `GET /api/usage` and
    /// `GET /api/usage/export` serve current DB rows with zero filesystem stall.
    pub fn trigger_local_session_sync_if_stale(self: &Arc<Self>, min_interval: Duration) -> bool {
        let Ok(mut guard) = Arc::clone(&self.local_sync_lock).try_lock_owned() else {
            return false;
        };
        if guard.is_some_and(|last| last.elapsed() < min_interval) {
            return false;
        }
        let state = Arc::clone(self);
        tokio::spawn(async move {
            match state.run_local_session_sync_locked().await {
                Ok(_) => {
                    *guard = Some(Instant::now());
                }
                Err(err) => {
                    tracing::warn!(error = %err, "background local session sync failed");
                }
            }
        });
        true
    }

    async fn run_local_session_sync_locked(&self) -> Result<LocalSessionSyncReport> {
        let Some(home_dir) = self.local_home_dir.clone() else {
            return Ok(LocalSessionSyncReport::default());
        };
        let db = Arc::clone(&self.db);
        let config = self.config_snapshot();
        tokio::task::spawn_blocking(move || {
            pica_core::sync_local_sessions_into_db(&db, &home_dir, &config)
        })
        .await
        .map_err(|e| {
            CoreError::Io(std::io::Error::other(format!(
                "local session sync task failed: {e}"
            )))
        })?
    }

    /// Async non-blocking config mutation: serializes writers via `config_write_lock` (never
    /// holding the `RwLockWriteGuard` across disk `flock`/`fsync`), runs `AppConfig::update` in
    /// `spawn_blocking`, swaps the `Arc<AppConfig>` briefly under write lock, and reconciles
    /// dependent caches (`RedactorSlot`, router state, HTTP client pool, plugin caches).
    pub async fn mutate_config_async<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut AppConfig) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.mutate_config_with_redactor_async(f, None).await
    }

    /// Like [`Self::mutate_config_async`], optionally installing a prebuilt [`RedactorSlot`]
    /// when `updated.redaction` matches `prebuilt.config()`, avoiding double regex compilation.
    pub(crate) async fn mutate_config_with_redactor_async<F, R>(
        &self,
        f: F,
        prebuilt_redactor: Option<RedactorSlot>,
    ) -> Result<R>
    where
        F: FnOnce(&mut AppConfig) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let _write_guard = self.config_write_lock.lock().await;
        let paths = self.paths.clone();
        let fallback_cfg = self.config_snapshot();
        let io_lock = Arc::clone(&self.config_io_lock);

        let (result, next_state, next_sig) = tokio::task::spawn_blocking(move || {
            let _io = io_lock
                .lock()
                .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
            let (res, updated) = AppConfig::update(&paths, |disk_cfg| {
                if !paths.config_file().exists() {
                    *disk_cfg = (*fallback_cfg).clone();
                }
                let r = f(disk_cfg)?;
                Ok((r, disk_cfg.clone()))
            })?;
            let sig = read_file_signature(&paths.config_file());
            let next_state = ConfigState::new(Arc::new(updated));
            Ok::<_, CoreError>((res, next_state, sig))
        })
        .await
        .map_err(|e| {
            CoreError::Io(std::io::Error::other(format!(
                "config mutation task failed: {e}"
            )))
        })??;

        let updated = Arc::clone(&next_state.config);
        let (redaction_changed, proxy_changed, plugins_changed) = {
            let mut guard = self.config_write();
            let redaction_changed = guard.config.redaction != updated.redaction;
            let proxy_changed = guard.config.gateway.default_proxy != updated.gateway.default_proxy;
            let plugins_changed = guard.config.plugins != updated.plugins;
            *guard = next_state;
            (redaction_changed, proxy_changed, plugins_changed)
        };

        self.set_config_signature(next_sig);
        if redaction_changed {
            let slot = match prebuilt_redactor {
                Some(pre) if *pre.config() == updated.redaction => pre,
                _ => {
                    let rcfg = updated.redaction.clone();
                    tokio::task::spawn_blocking(move || build_redactor_slot(&rcfg))
                        .await
                        .map_err(|e| {
                            CoreError::Io(std::io::Error::other(format!(
                                "redactor rebuild task failed: {e}"
                            )))
                        })?
                }
            };
            *self.redactor_write() = slot;
        }
        self.router.prune_stale_state(&updated);
        if proxy_changed {
            self.invalidate_http_clients();
        }
        if plugins_changed {
            self.plugins.clear_caches().await;
        }

        Ok(result)
    }

    /// Synchronous variant of config mutation (kept for tests/CLI setup). Never holds
    /// `self.config` write lock across disk `flock`/`fsync`.
    pub fn mutate_config<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut AppConfig) -> Result<R>,
    {
        let fallback_cfg = self.config_snapshot();
        let (result, updated, next_sig) = {
            let _io = self
                .config_io_lock
                .lock()
                .unwrap_or_else(|e: PoisonError<_>| e.into_inner());
            let (res, updated) = AppConfig::update(&self.paths, |disk_cfg| {
                if !self.paths.config_file().exists() {
                    *disk_cfg = (*fallback_cfg).clone();
                }
                let r = f(disk_cfg)?;
                Ok((r, disk_cfg.clone()))
            })?;
            let sig = read_file_signature(&self.paths.config_file());
            (res, updated, sig)
        };

        let next_state = ConfigState::new(Arc::new(updated));
        let updated = Arc::clone(&next_state.config);
        let (redaction_changed, proxy_changed, plugins_changed) = {
            let mut guard = self.config_write();
            let redaction_changed = guard.config.redaction != updated.redaction;
            let proxy_changed = guard.config.gateway.default_proxy != updated.gateway.default_proxy;
            let plugins_changed = guard.config.plugins != updated.plugins;
            *guard = next_state;
            (redaction_changed, proxy_changed, plugins_changed)
        };

        self.set_config_signature(next_sig);
        if redaction_changed {
            *self.redactor_write() = build_redactor_slot(&updated.redaction);
        }
        self.router.prune_stale_state(&updated);
        if proxy_changed {
            self.invalidate_http_clients();
        }
        if plugins_changed {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let plugins = Arc::clone(&self.plugins);
                handle.spawn(async move {
                    plugins.clear_caches().await;
                });
            }
        }
        Ok(result)
    }

    /// Returns the active runtime listener host (may differ from persisted config when
    /// `--host`/`--port` CLI overrides were supplied).
    pub fn runtime_host(&self) -> String {
        self.runtime_host
            .read()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
            .clone()
    }

    /// Returns the active runtime listener port.
    pub fn runtime_port(&self) -> u16 {
        *self
            .runtime_port
            .read()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner())
    }

    /// Returns `(runtime_host, runtime_port)`.
    pub fn runtime_listener(&self) -> (String, u16) {
        (self.runtime_host(), self.runtime_port())
    }

    /// Updates ONLY the in-memory runtime listener (used for CORS same-origin checks,
    /// `gateway_base_url()`, `build_gateway_endpoint()`, and `/api/overview`).
    ///
    /// Does NOT modify `config.json` on disk.
    pub fn set_runtime_listener(&self, host: &str, port: u16) {
        *self
            .runtime_host
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner()) = host.to_string();
        *self
            .runtime_port
            .write()
            .unwrap_or_else(|e: PoisonError<_>| e.into_inner()) = port;
    }

    /// Builds the `GatewayEndpoint` used for wiring coding agents to this gateway,
    /// honoring the active runtime listener host/port over persisted config.
    pub fn build_gateway_endpoint(&self) -> GatewayEndpoint {
        let cfg = self.config_snapshot();
        let (runtime_host, runtime_port) = self.runtime_listener();
        let local_key = self.local_key_copy();
        build_gateway_endpoint_with_listener(
            &cfg,
            local_key.as_str(),
            Some(&runtime_host),
            Some(runtime_port),
        )
    }

    /// Returns the active gateway base URL (`http://<runtime-host>:<runtime-port>`).
    pub fn gateway_base_url(&self) -> String {
        let (host, port) = self.runtime_listener();
        gateway_base_url(&host, port)
    }

    /// Marks that an authenticated admin requested a daemon restart.
    /// Returns `true` only on the first call so duplicate timers are never spawned.
    pub fn request_restart(&self) -> bool {
        !self.restart_requested.swap(true, Ordering::SeqCst)
    }

    /// Signals the active HTTP server loop to begin graceful shutdown for restart.
    pub fn trigger_restart_now(&self) {
        self.restart_signaled.store(true, Ordering::SeqCst);
        self.restart_notify.notify_waiters();
    }

    /// Returns `true` if a restart has been requested on this instance.
    pub fn is_restart_requested(&self) -> bool {
        self.restart_requested.load(Ordering::SeqCst)
    }

    /// Awaits until [`Self::trigger_restart_now`] has been invoked.
    pub async fn wait_restart(&self) {
        let notified = self.restart_notify.notified();
        if self.restart_signaled.load(Ordering::SeqCst) {
            return;
        }
        notified.await;
    }

    /// Computes the effective `(host, port)` the restarted instance will listen on:
    /// applies the latest saved `config.json` listener so UI-triggered restarts clear
    /// `restart_required`, falling back to the current runtime listener when config values are unset.
    pub fn next_restart_listener(&self) -> (String, u16) {
        let cfg = self.config_snapshot();
        let (rt_host, rt_port) = self.runtime_listener();
        let host = if !cfg.gateway.host.trim().is_empty() {
            cfg.gateway.host.clone()
        } else {
            rt_host
        };
        let port = if cfg.gateway.port > 0 {
            cfg.gateway.port
        } else {
            rt_port
        };
        (host, port)
    }

    /// Atomically flushes sticky session affinity entries to `affinity.json` (`0600`) when dirty.
    pub async fn flush_sticky_affinity_async(&self) -> Result<()> {
        if !self.router.is_sticky_dirty() {
            return Ok(());
        }
        let _guard = self.affinity_flush_lock.lock().await;
        if !self.router.is_sticky_dirty() {
            return Ok(());
        }

        self.router.mark_sticky_clean();
        let entries = self.router.export_sticky_snapshot(Utc::now());
        let path = self.paths.affinity_file();
        let write_res: Result<()> = match tokio::task::spawn_blocking(move || {
            let payload = StickySnapshotFile {
                version: STICKY_SNAPSHOT_VERSION,
                entries,
            };
            let bytes = serde_json::to_vec(&payload)?;
            write_atomic_secure(&path, &bytes)
        })
        .await
        {
            Ok(inner) => inner,
            Err(e) => Err(CoreError::Io(std::io::Error::other(format!(
                "sticky affinity flush task failed: {e}"
            )))),
        };
        if let Err(err) = write_res {
            self.router.mark_sticky_dirty();
            return Err(err);
        }
        Ok(())
    }
}

const STICKY_SNAPSHOT_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct StickySnapshotFile {
    version: u32,
    entries: Vec<StickySnapshotEntry>,
}

fn load_sticky_snapshot_file(path: &Path) -> Result<Vec<StickySnapshotEntry>> {
    let raw = std::fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let file: StickySnapshotFile = serde_json::from_str(&raw)?;
    if file.version != STICKY_SNAPSHOT_VERSION {
        return Err(CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "unsupported sticky affinity snapshot version {} (expected {})",
                file.version, STICKY_SNAPSHOT_VERSION
            ),
        )));
    }
    Ok(file.entries)
}

fn next_free_k_ref(
    prefix: &str,
    existing_refs: &[String],
    stored_keys: &HashSet<String>,
    in_flight: &HashSet<String>,
) -> String {
    let mut n = 1usize;
    loop {
        let candidate = format!("{prefix}k{n}");
        if !existing_refs.iter().any(|r| r == &candidate)
            && !stored_keys.contains(&candidate)
            && !in_flight.contains(&candidate)
        {
            return candidate;
        }
        n += 1;
    }
}

/// Compiles `RedactConfig` into a [`RedactorSlot`], capturing init errors instead of panicking.
pub fn build_redactor_slot(redact_cfg: &RedactConfig) -> RedactorSlot {
    match RedactionEngine::new(redact_cfg.clone()) {
        Ok(engine) => RedactorSlot::Ready {
            engine: Arc::new(engine),
            config: redact_cfg.clone(),
        },
        Err(err) => {
            warn!(
                error = %err,
                "redaction engine failed to initialize; outbound requests will fail closed while redaction is active"
            );
            RedactorSlot::Failed {
                config: redact_cfg.clone(),
                error: err.to_string(),
            }
        }
    }
}

/// Normalizes a listener host to a browser/agent-usable address, bracketing bare IPv6 hosts.
pub fn normalize_local_host(host: &str) -> String {
    match host.trim() {
        "" | "0.0.0.0" | "127.0.0.1" => "127.0.0.1".to_string(),
        "::" | "::1" | "[::1]" => "[::1]".to_string(),
        "localhost" => "localhost".to_string(),
        other if other.contains(':') && !other.starts_with('[') => format!("[{other}]"),
        other => other.to_string(),
    }
}

/// Formats the local gateway base URL for a configured host and port.
pub fn gateway_base_url(host: &str, port: u16) -> String {
    let normalized = normalize_local_host(host);
    format!("http://{normalized}:{port}")
}

/// Resolves the first available model metadata capabilities for a group (including nested groups).
fn group_model_capabilities(
    config: &AppConfig,
    group: &RoutingGroup,
    visited: &mut HashSet<String>,
) -> Option<ModelInfo> {
    for member in &group.members {
        if !member.enabled {
            continue;
        }
        if let Some(child_id) = member.nested_group_id() {
            if visited.contains(child_id) {
                continue;
            }
            if let Some(child) = config.find_group(child_id).filter(|g| g.enabled) {
                visited.insert(child_id.to_string());
                let res = group_model_capabilities(config, child, visited);
                visited.remove(child_id);
                if res.is_some() {
                    return res;
                }
            }
            continue;
        }
        if let Some(provider) = config
            .find_provider(&member.provider_id)
            .filter(|p| p.enabled)
        {
            if let Some(m) = provider.models.iter().find(|m| m.id == member.model_id) {
                if m.enabled {
                    return Some(m.clone());
                }
                continue;
            }
        }
        if let Some(info) =
            pica_core::lookup_model_info(config, &member.provider_id, &member.model_id)
        {
            return Some(info);
        }
    }
    None
}

struct ResolvedCatalogItem {
    owned_by: String,
    id: String,
    display_name: String,
    context_window: u64,
    max_output_tokens: u64,
    input_price_per_m: f64,
    output_price_per_m: f64,
    cached_input_price_per_m: f64,
    cache_write_price_per_m: f64,
    supports_vision: bool,
    supports_reasoning: bool,
    supports_tools: bool,
    reasoning_levels: Vec<String>,
}

fn resolved_catalog_from_config(config: &AppConfig) -> Vec<ResolvedCatalogItem> {
    let mut out = Vec::new();

    for group in &config.groups {
        if !group.enabled {
            continue;
        }
        let mut visited = HashSet::new();
        visited.insert(group.id.clone());
        let info = group_model_capabilities(config, group, &mut visited);

        let display_name = if group.name.is_empty() {
            group.id.clone()
        } else {
            group.name.clone()
        };
        let (
            context_window,
            max_output_tokens,
            input_price_per_m,
            output_price_per_m,
            cached_input_price_per_m,
            cache_write_price_per_m,
            supports_vision,
            supports_reasoning,
            supports_tools,
            reasoning_levels,
        ) = match info {
            Some(m) => (
                m.context_window.max(1),
                m.max_output_tokens.max(1),
                m.input_price_per_m,
                m.output_price_per_m,
                m.cached_input_price_per_m,
                m.cache_write_price_per_m,
                m.supports_vision,
                m.supports_reasoning,
                m.supports_tools,
                m.reasoning_levels,
            ),
            None => (
                128_000,
                16_384,
                0.0,
                0.0,
                0.0,
                0.0,
                false,
                true,
                true,
                Vec::new(),
            ),
        };

        out.push(ResolvedCatalogItem {
            owned_by: "pica-group".to_string(),
            id: format!("group/{}", group.id),
            display_name,
            context_window,
            max_output_tokens,
            input_price_per_m,
            output_price_per_m,
            cached_input_price_per_m,
            cache_write_price_per_m,
            supports_vision,
            supports_reasoning,
            supports_tools,
            reasoning_levels,
        });
    }

    for provider in &config.providers {
        if !provider.enabled {
            continue;
        }
        for model in &provider.models {
            if !model.enabled {
                continue;
            }
            let full_id = format!("{}/{}", provider.id, model.id);
            let display_name = if model.display_name.is_empty() {
                full_id.clone()
            } else {
                model.display_name.clone()
            };
            out.push(ResolvedCatalogItem {
                owned_by: provider.id.clone(),
                id: full_id,
                display_name,
                context_window: model.context_window,
                max_output_tokens: model.max_output_tokens,
                input_price_per_m: model.input_price_per_m,
                output_price_per_m: model.output_price_per_m,
                cached_input_price_per_m: model.cached_input_price_per_m,
                cache_write_price_per_m: model.cache_write_price_per_m,
                supports_vision: model.supports_vision,
                supports_reasoning: model.supports_reasoning,
                supports_tools: model.supports_tools,
                reasoning_levels: model.reasoning_levels.clone(),
            });
        }
    }

    out
}

/// Aggregates all enabled `group/<id>` and `<provider>/<model>` catalog entries.
pub fn catalog_models_from_config(config: &AppConfig) -> Vec<CatalogModel> {
    let created = Utc::now().timestamp();
    resolved_catalog_from_config(config)
        .into_iter()
        .map(|item| CatalogModel {
            id: item.id,
            display_name: item.display_name,
            owned_by: item.owned_by,
            created,
            context_window: item.context_window,
            max_output_tokens: item.max_output_tokens,
            supports_vision: item.supports_vision,
            supports_reasoning: item.supports_reasoning,
            supports_tools: item.supports_tools,
        })
        .collect()
}

/// Builds enriched agent [`CatalogEntry`] items directly from `AppConfig`, populating full
/// pricing, capability flags, and reasoning levels from [`ModelInfo`].
fn catalog_entries_from_config(config: &AppConfig) -> Vec<CatalogEntry> {
    resolved_catalog_from_config(config)
        .into_iter()
        .map(|item| CatalogEntry {
            provider_id: item.owned_by,
            model_id: item.id,
            display_name: item.display_name,
            context_window: item.context_window,
            max_output_tokens: item.max_output_tokens,
            input_price_per_1m: item.input_price_per_m,
            output_price_per_1m: item.output_price_per_m,
            cache_read_price_per_1m: item.cached_input_price_per_m,
            cache_write_price_per_1m: item.cache_write_price_per_m,
            supports_vision: item.supports_vision,
            supports_reasoning: item.supports_reasoning,
            supports_tools: item.supports_tools,
            reasoning_levels: item.reasoning_levels,
        })
        .collect()
}

/// Builds a `GatewayEndpoint` with optional explicit host/port overrides (for CLI flags).
pub fn build_gateway_endpoint_with_listener(
    config: &AppConfig,
    api_key: &str,
    host_override: Option<&str>,
    port_override: Option<u16>,
) -> GatewayEndpoint {
    let host = host_override.unwrap_or(&config.gateway.host);
    let port = port_override.unwrap_or(config.gateway.port);
    let base_url = gateway_base_url(host, port);
    let catalog_models = catalog_entries_from_config(config);

    GatewayEndpoint {
        base_url,
        api_key: api_key.to_string(),
        catalog_models,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_core::{rotate_client_key, AuthPrincipal};

    fn make_test_usage_record(
        id: &str,
        client_key_id: Option<&str>,
        cost: f64,
        tokens: u64,
        ts: DateTime<Utc>,
    ) -> UsageRecord {
        UsageRecord {
            id: id.to_string(),
            ts,
            client_key_id: client_key_id.map(str::to_string),
            provider_id: "openai".to_string(),
            model_id: "gpt-4o".to_string(),
            group_id: None,
            protocol: "openai_chat".to_string(),
            status_code: 200,
            input_tokens: tokens,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: cost,
            latency_ms: 10,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: Some("gateway".to_string()),
        }
    }

    fn make_test_state() -> (tempfile::TempDir, Arc<UsageDb>, Arc<GatewayState>) {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("home");

        let db = Arc::new(UsageDb::open(&paths.usage_db()).expect("wal db"));
        let state = GatewayState::new_custom(
            paths,
            home,
            AppConfig::default(),
            Arc::new(pica_core::MemorySecretStore::new()),
            Arc::new(
                LocalAuthManager::from_key("pica-local-cachetest0123456789abcdef").expect("auth"),
            ),
            Arc::clone(&db),
        )
        .expect("state");
        (tmp, db, state)
    }

    #[test]
    fn normalize_local_host_brackets_bare_ipv6_addresses() {
        assert_eq!(normalize_local_host("0.0.0.0"), "127.0.0.1");
        assert_eq!(normalize_local_host("::"), "[::1]");
        assert_eq!(normalize_local_host("::1"), "[::1]");
        assert_eq!(normalize_local_host("[::1]"), "[::1]");
        assert_eq!(normalize_local_host("fd00::10"), "[fd00::10]");
        assert_eq!(normalize_local_host("[fd00::10]"), "[fd00::10]");
        assert_eq!(
            gateway_base_url("fd00::10", 3426),
            "http://[fd00::10]:3426"
        );
    }

    #[tokio::test]
    async fn client_budget_cache_tracks_batched_writes_and_invalidates_on_direct_db_writes() {
        let (_tmp, db, state) = make_test_state();

        // Prime cache at zero.
        let s0 = state
            .client_budget_snapshot_async("ck-cache", Utc::now())
            .await
            .expect("s0");
        assert_eq!(s0, (0.0, 0, 0.0, 0));

        // Write via gateway batcher -> cache increments immediately without dirty invalidation.
        state
            .record_request_async(make_test_usage_record(
                "gw-1",
                Some("ck-cache"),
                0.25,
                100,
                Utc::now(),
            ))
            .await
            .expect("gw write");
        let s1 = state
            .client_budget_snapshot_async("ck-cache", Utc::now())
            .await
            .expect("s1");
        assert!((s1.0 - 0.25).abs() < 1e-9);
        assert_eq!(s1.1, 100);

        // Direct DB write bypassing GatewayState must invalidate cache immediately.
        db.record_request(&make_test_usage_record(
            "direct-2",
            Some("ck-cache"),
            0.50,
            200,
            Utc::now(),
        ))
        .expect("direct write");
        let s2 = state
            .client_budget_snapshot_async("ck-cache", Utc::now())
            .await
            .expect("s2");
        assert!((s2.0 - 0.75).abs() < 1e-9);
        assert_eq!(s2.1, 300);
    }

    #[tokio::test]
    async fn usage_write_batcher_interleaved_ops_and_drop_flush() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let db = Arc::new(UsageDb::open(&tmp.path().join("batcher.db")).expect("db"));
        let budgets = Arc::new(ClientBudgetCache::default());
        let batcher = Arc::new(UsageWriteBatcher::spawn(
            Arc::clone(&db),
            Arc::clone(&budgets),
        ));

        let now = Utc::now();
        let mut handles = Vec::new();
        for i in 0..10usize {
            let b = Arc::clone(&batcher);
            handles.push(tokio::spawn(async move {
                match b
                    .send_request(make_test_usage_record(
                        &format!("conc-req-{i}"),
                        Some("ck-batch"),
                        0.10,
                        50,
                        now,
                    ))
                    .await
                {
                    BatchSendOutcome::Done(res) => res.expect("req ok"),
                    BatchSendOutcome::Unavailable(_) => panic!("batcher unavailable"),
                }
            }));

            let b = Arc::clone(&batcher);
            handles.push(tokio::spawn(async move {
                let ev = RedactionEventRecord {
                    id: None,
                    ts: now,
                    request_id: format!("conc-req-{i}"),
                    kind: "OPENAI_KEY".to_string(),
                    action: "redact".to_string(),
                    value_len: 40,
                    prefix_hint: "sk-...".to_string(),
                };
                match b.send_redaction_events(vec![ev]).await {
                    BatchSendOutcome::Done(res) => res.expect("redaction ok"),
                    BatchSendOutcome::Unavailable(_) => panic!("batcher unavailable"),
                }
            }));

            let b = Arc::clone(&batcher);
            handles.push(tokio::spawn(async move {
                let sig = QuotaSignal {
                    member_key: format!("openai:gpt-4o:k{i}"),
                    window_name: "5h".to_string(),
                    remaining_pct: 50.0 + i as f64,
                    resets_at: None,
                    remaining_usd: None,
                    updated_at: now,
                };
                match b.send_quota(sig).await {
                    BatchSendOutcome::Done(res) => res.expect("quota ok"),
                    BatchSendOutcome::Unavailable(_) => panic!("batcher unavailable"),
                }
            }));
        }

        for h in handles {
            h.await.expect("join");
        }

        assert_eq!(db.recent_requests(50).expect("reqs").len(), 10);
        assert_eq!(db.recent_redactions(50).expect("reds").len(), 10);
        assert_eq!(db.list_quotas().expect("quotas").len(), 10);

        // Now test drop flush with a burst of interleaved ops queued directly on a fresh batcher
        // so the worker exercises both the `deferred` FIFO path and drain-on-drop semantics.
        drop(batcher);
        let drop_db = Arc::new(UsageDb::open(&tmp.path().join("drop_flush.db")).expect("drop db"));
        let drop_batcher = UsageWriteBatcher::spawn(
            Arc::clone(&drop_db),
            Arc::new(ClientBudgetCache::default()),
        );
        {
            let tx = drop_batcher.tx.as_ref().expect("tx");
            for i in 0..4usize {
                let (r1, _rx1) = tokio::sync::oneshot::channel();
                tx.try_send(DbWriteOp::Request {
                    record: Box::new(make_test_usage_record(
                        &format!("drop-req-{i}"),
                        None,
                        0.05,
                        10,
                        now,
                    )),
                    reply: r1,
                })
                .expect("queue req");

                let (r2, _rx2) = tokio::sync::oneshot::channel();
                tx.try_send(DbWriteOp::RedactionEvents {
                    records: vec![RedactionEventRecord {
                        id: None,
                        ts: now,
                        request_id: format!("drop-req-{i}"),
                        kind: "EMAIL".to_string(),
                        action: "warn".to_string(),
                        value_len: 16,
                        prefix_hint: "a@...".to_string(),
                    }],
                    reply: r2,
                })
                .expect("queue redaction");

                let (r3, _rx3) = tokio::sync::oneshot::channel();
                tx.try_send(DbWriteOp::Quota {
                    signal: QuotaSignal {
                        member_key: format!("drop-quota-{i}"),
                        window_name: "1h".to_string(),
                        remaining_pct: 80.0,
                        resets_at: None,
                        remaining_usd: None,
                        updated_at: now,
                    },
                    reply: r3,
                })
                .expect("queue quota");
            }
        }
        // Drop must close channel and join worker until all queued ops are committed.
        drop(drop_batcher);

        assert_eq!(drop_db.recent_requests(20).expect("drop reqs").len(), 4);
        assert_eq!(drop_db.recent_redactions(20).expect("drop reds").len(), 4);
        assert_eq!(drop_db.list_quotas().expect("drop quotas").len(), 4);
    }

    #[tokio::test]
    async fn client_budget_cache_seqlock_blocks_stale_store_and_prune_invalidates() {
        let cache = ClientBudgetCache::default();
        let entry = CachedClientBudget {
            today_cost_usd: 1.0,
            today_tokens: 100,
            month_cost_usd: 1.0,
            month_tokens: 100,
            db_dirty_gen: 0,
            loaded_at: Instant::now(),
        };

        // 1. Odd pre_commit_seq (in-flight batch) must refuse to populate cache.
        cache.begin_batch();
        let odd_seq = cache.current_commit_seq();
        assert_eq!(odd_seq & 1, 1);
        cache.store_if_unchanged("ck-seq".to_string(), odd_seq, entry);
        assert!(cache.get_fresh("ck-seq", 0).is_none());

        let rec = make_test_usage_record("seq-1", Some("ck-seq"), 0.5, 50, Utc::now());
        cache.apply_committed_batch(&[rec], 0);
        assert_eq!(cache.current_commit_seq() & 1, 0);
        // Late store with the earlier odd_seq is still rejected (no double count).
        cache.store_if_unchanged("ck-seq".to_string(), odd_seq, entry);
        assert!(cache.get_fresh("ck-seq", 0).is_none());

        // 2. Even pre_commit_seq invalidated by a batch that aborts must refuse stale store,
        //    while commit_seq returns to even so subsequent reads can populate cache.
        let pre_abort = cache.current_commit_seq();
        assert_eq!(pre_abort & 1, 0);
        cache.begin_batch();
        cache.abort_batch();
        let post_abort = cache.current_commit_seq();
        assert_eq!(post_abort & 1, 0);
        assert_ne!(post_abort, pre_abort);

        cache.store_if_unchanged("ck-seq".to_string(), pre_abort, entry);
        assert!(cache.get_fresh("ck-seq", 0).is_none());

        cache.store_if_unchanged("ck-seq".to_string(), post_abort, entry);
        assert_eq!(cache.get_fresh("ck-seq", 0), Some((1.0, 100, 1.0, 100)));

        // 3. `db.prune_older_than(0)` must immediately invalidate cached budget totals.
        let (_tmp, db, state) = make_test_state();
        let past_ts = Utc::now() - chrono::Duration::seconds(5);
        state
            .record_request_async(make_test_usage_record(
                "prune-1",
                Some("ck-prune"),
                0.75,
                250,
                past_ts,
            ))
            .await
            .expect("record");

        let before_prune = state
            .client_budget_snapshot_async("ck-prune", Utc::now())
            .await
            .expect("before prune");
        assert!((before_prune.0 - 0.75).abs() < 1e-9);
        assert_eq!(before_prune.1, 250);

        let pruned = db.prune_older_than(0).expect("prune");
        assert!(pruned >= 1);

        let after_prune = state
            .client_budget_snapshot_async("ck-prune", Utc::now())
            .await
            .expect("after prune");
        assert_eq!(after_prune, (0.0, 0, 0.0, 0));
    }

    #[tokio::test]
    async fn config_and_client_key_index_stay_atomic_across_mutations() {
        let (_tmp, _db, state) = make_test_state();

        // 1. Create a client key via async mutation -> immediately visible in config_read and verify_token_fast.
        let (raw_v1, ck) = state.issue_scoped_client_key(ClientKeySpec {
            name: "atomic-test".to_string(),
            ..ClientKeySpec::default()
        });
        let ck_id = ck.id.clone();
        state
            .mutate_config_async(move |cfg| {
                cfg.upsert_client_key(ck);
                Ok(())
            })
            .await
            .expect("create key");

        assert!(state.config_read().find_client_key(&ck_id).is_some());
        assert_eq!(
            state.verify_token_fast(raw_v1.as_str()),
            TokenVerifyResult::Valid(AuthPrincipal::ClientKey { id: ck_id.clone() })
        );

        // 2. Rotate client key -> old token immediately rejected, new token immediately accepted.
        let id_for_rotate = ck_id.clone();
        let raw_v2 = state
            .mutate_config_async(move |cfg| {
                let key = cfg
                    .client_keys
                    .iter_mut()
                    .find(|k| k.id == id_for_rotate)
                    .expect("key exists");
                Ok(rotate_client_key(key))
            })
            .await
            .expect("rotate key");

        assert_ne!(raw_v1.as_str(), raw_v2.as_str());
        assert_eq!(
            state.verify_token_fast(raw_v1.as_str()),
            TokenVerifyResult::Invalid
        );
        assert_eq!(
            state.verify_token_fast(raw_v2.as_str()),
            TokenVerifyResult::Valid(AuthPrincipal::ClientKey { id: ck_id.clone() })
        );

        // 3. Disable client key via sync mutate_config -> immediately rejected alongside config_read().
        let id_for_disable = ck_id.clone();
        state
            .mutate_config(move |cfg| {
                let key = cfg
                    .client_keys
                    .iter_mut()
                    .find(|k| k.id == id_for_disable)
                    .expect("key exists");
                key.enabled = false;
                Ok(())
            })
            .expect("disable key");

        assert!(
            !state
                .config_read()
                .find_client_key(&ck_id)
                .expect("key present")
                .enabled
        );
        assert_eq!(
            state.verify_token_fast(raw_v2.as_str()),
            TokenVerifyResult::Invalid
        );

        // 4. Re-enable directly on disk and reload -> config_read() and verify_token_fast stay in sync.
        let id_for_disk = ck_id.clone();
        AppConfig::update(&state.paths, move |cfg| {
            let key = cfg
                .client_keys
                .iter_mut()
                .find(|k| k.id == id_for_disk)
                .expect("key exists");
            key.enabled = true;
            Ok(())
        })
        .expect("disk update");
        let changed = state.reload_from_disk_async().await.expect("reload");
        assert!(changed);
        assert!(
            state
                .config_read()
                .find_client_key(&ck_id)
                .expect("key present")
                .enabled
        );
        assert_eq!(
            state.verify_token_fast(raw_v2.as_str()),
            TokenVerifyResult::Valid(AuthPrincipal::ClientKey { id: ck_id })
        );
    }

    #[test]
    fn sticky_snapshot_rejects_corrupt_or_bad_version_without_crashing_startup() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("home");

        for bad_json in [
            r#"{"corrupt":true}"#,
            r#"{"version":2,"entries":[]}"#,
            r#"{"version":0,"entries":[]}"#,
            r#"[]"#,
        ] {
            std::fs::write(paths.affinity_file(), bad_json).expect("write bad affinity");
            assert!(
                load_sticky_snapshot_file(&paths.affinity_file()).is_err(),
                "expected error for invalid affinity snapshot: {bad_json}"
            );

            let db = Arc::new(UsageDb::open_in_memory().expect("db"));
            let state = GatewayState::new_custom(
                paths.clone(),
                home.clone(),
                AppConfig::default(),
                Arc::new(pica_core::MemorySecretStore::new()),
                Arc::new(
                    LocalAuthManager::from_key("pica-local-afftest0123456789abcdef")
                        .expect("auth"),
                ),
                db,
            )
            .expect("startup must succeed with empty sticky cache on corrupt snapshot");
            assert!(state.router.export_sticky_snapshot(Utc::now()).is_empty());
            assert!(!state.router.is_sticky_dirty());
        }
    }

    #[tokio::test]
    async fn flush_sticky_affinity_restores_dirty_flag_on_write_failure() {
        let (_tmp, _db, state) = make_test_state();
        let now = Utc::now();
        state.router.import_sticky_snapshot(
            vec![StickySnapshotEntry {
                scope_id: "coding".to_string(),
                session_fingerprint: "fp-retry".to_string(),
                member_key: "openai:gpt-4o:k1".to_string(),
                expires_at: now + chrono::Duration::minutes(10),
                last_activity_at: now,
                provider_id: Some("openai".to_string()),
                model_id: Some("gpt-4o".to_string()),
                cache_worth_tokens: Some(2048),
            }],
            now,
        );
        state.router.mark_sticky_dirty();
        assert!(state.router.is_sticky_dirty());

        // Blocking directory at affinity.json forces atomic rename to fail deterministically.
        let affinity_path = state.paths.affinity_file();
        std::fs::create_dir_all(&affinity_path).expect("create blocking dir");
        let err = state.flush_sticky_affinity_async().await;
        assert!(err.is_err(), "expected write_atomic_secure to fail onto dir");
        assert!(
            state.router.is_sticky_dirty(),
            "dirty flag must be restored after failed flush so subsequent flushes retry"
        );

        // Removing the blocking directory lets the next flush succeed and clear dirty.
        std::fs::remove_dir_all(&affinity_path).expect("remove blocking dir");
        state
            .flush_sticky_affinity_async()
            .await
            .expect("retry flush succeeds");
        assert!(!state.router.is_sticky_dirty());

        let loaded = load_sticky_snapshot_file(&affinity_path).expect("reload flushed snapshot");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].session_fingerprint, "fp-retry");
    }
}
