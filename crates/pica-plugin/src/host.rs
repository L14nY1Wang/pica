use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use base64::Engine as _;
use pica_types::{PluginEntry, QuotaSignal};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, Mutex, Notify};
use tokio::time::timeout;

use crate::error::{PluginError, Result};
use crate::protocol::{
    JsonRpcIncoming, JsonRpcRequest, PluginAuthStatus, PluginChatRequest, PluginHttpFetchRequest,
    PluginHttpStreamEvent, PluginManifest, PluginModel, PluginStreamEvent, JSONRPC_VERSION,
    METHOD_AUTH_LOGIN, METHOD_AUTH_STATUS, METHOD_CHAT_SEND, METHOD_HTTP_CHUNK,
    METHOD_HTTP_FETCH, METHOD_MODELS_LIST, METHOD_PLUGIN_MANIFEST, METHOD_QUOTA_FETCH,
    METHOD_STREAM_CHUNK, PLUGIN_PROTOCOL_VERSION,
};
use crate::verify::verify_plugin_binary;

const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
const DEFAULT_STREAM_TIMEOUT_SECS: u64 = 120;
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 300;
const MAX_NDJSON_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_CAPTURE_BYTES: usize = 4096;
const STREAM_CHANNEL_CAPACITY: usize = 64;

/// Allowed minimal environment variables inherited by child plugin processes.
///
/// Explicitly excludes ALL secret/credential variables (`PICA_VAULT_PASSPHRASE`,
/// `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, etc.).
#[cfg(not(windows))]
const ALLOWED_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "PICA_HOME",
    "XDG_CONFIG_HOME",
    "ZDOTDIR",
    "SHELL",
];

#[cfg(windows)]
const ALLOWED_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "PICA_HOME",
    "USERPROFILE",
    "SYSTEMROOT",
    "WINDIR",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
    "PATHEXT",
    "COMSPEC",
];

/// Cache and worker pool key identifying a specific verified plugin configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WorkerKey {
    id: String,
    sha256: String,
    executable: String,
    args: Vec<String>,
}

impl WorkerKey {
    fn from_entry(entry: &PluginEntry) -> Self {
        Self {
            id: entry.id.clone(),
            sha256: entry.sha256.trim().to_ascii_lowercase(),
            executable: entry.executable.clone(),
            args: entry.args.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamKind {
    Chat,
    Http,
}

enum StreamEventFrame {
    ChatChunk(Result<PluginStreamEvent>),
    HttpChunk(Result<PluginHttpStreamEvent>),
    FinalResponse(Result<Option<Value>>),
}

#[derive(Debug, Deserialize)]
struct UnaryHttpFetchResult {
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body_base64: String,
}

enum PendingCall {
    Unary(oneshot::Sender<Result<Value>>),
    Stream {
        kind: StreamKind,
        tx: mpsc::Sender<StreamEventFrame>,
    },
}

struct WorkerState {
    pending: HashMap<u64, PendingCall>,
    /// Request ID of the single active stream (`chat.send` or `http.fetch`) on this worker, if any.
    /// JSON-RPC `stream.chunk` / `http.chunk` notifications do not carry a request `id`, so at most
    /// one stream runs per worker at a time; overlapping streams use an isolated worker.
    active_stream_id: Option<u64>,
    closed: bool,
    close_reason: Option<String>,
}

impl WorkerState {
    fn new() -> Self {
        Self {
            pending: HashMap::new(),
            active_stream_id: None,
            closed: false,
            close_reason: None,
        }
    }
}

struct PluginWorker {
    instance_id: u64,
    key: WorkerKey,
    plugin_id: String,
    started_at: Instant,
    next_id: AtomicU64,
    last_used_ms: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    stdin: Mutex<Option<ChildStdin>>,
    state: Mutex<WorkerState>,
    child: Mutex<Option<Child>>,
    stderr_ring: Arc<Mutex<VecDeque<u8>>>,
    stderr_done: Arc<Notify>,
    stderr_finished: Arc<AtomicBool>,
}

impl PluginWorker {
    fn now_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    fn touch(&self) {
        self.last_used_ms.store(self.now_ms(), Ordering::Release);
    }

    fn next_request_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    async fn is_process_running(&self) -> bool {
        if !self.is_alive() {
            return false;
        }
        {
            let state = self.state.lock().await;
            if state.closed {
                return false;
            }
        }
        let mut child_guard = self.child.lock().await;
        match child_guard.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    async fn stderr_snapshot(&self, wait_briefly: bool) -> String {
        if wait_briefly && !self.stderr_finished.load(Ordering::Acquire) {
            let _ = timeout(Duration::from_millis(100), self.stderr_done.notified()).await;
        }
        let ring = self.stderr_ring.lock().await;
        let bytes: Vec<u8> = ring.iter().copied().collect();
        String::from_utf8_lossy(&bytes).trim().to_string()
    }

    async fn close_reason(&self) -> Option<String> {
        self.state.lock().await.close_reason.clone()
    }

    async fn write_request(&self, payload: &[u8], write_timeout: Duration) -> Result<()> {
        let mut stdin_guard = self.stdin.lock().await;
        let Some(stdin) = stdin_guard.as_mut() else {
            return Err(PluginError::ProtocolError(
                "plugin stdin pipe closed".to_string(),
            ));
        };
        let res = timeout(write_timeout, async {
            stdin.write_all(payload).await?;
            stdin.flush().await?;
            Ok::<(), std::io::Error>(())
        })
        .await;

        match res {
            Ok(Ok(())) => {
                self.touch();
                Ok(())
            }
            Ok(Err(e)) => Err(PluginError::ProtocolError(format!(
                "failed writing request to plugin stdin: {e}"
            ))),
            Err(_) => Err(PluginError::Timeout {
                timeout_ms: write_timeout.as_millis() as u64,
            }),
        }
    }

    /// Marks the worker closed and fails any remaining in-flight callers cleanly.
    async fn fail_all_pending(&self, reason: String) {
        let drained: Vec<PendingCall> = {
            let mut state = self.state.lock().await;
            state.closed = true;
            if state.close_reason.is_none() {
                state.close_reason = Some(reason.clone());
            }
            state.active_stream_id = None;
            state.pending.drain().map(|(_, call)| call).collect()
        };

        for call in drained {
            match call {
                PendingCall::Unary(tx) => {
                    let _ = tx.send(Err(PluginError::ProtocolError(reason.clone())));
                }
                PendingCall::Stream { tx, .. } => {
                    drop(tx);
                }
            }
        }
    }

    /// Force-terminates the child process and its entire Unix process group asynchronously
    /// without blocking Tokio worker threads.
    async fn terminate(&self, reason: Option<String>) {
        let was_alive = self.alive.swap(false, Ordering::AcqRel);
        // Drop stdin so child sees EOF immediately even before SIGKILL lands.
        let _ = self.stdin.lock().await.take();

        if let Some(msg) = reason {
            self.fail_all_pending(msg).await;
        } else {
            let mut state = self.state.lock().await;
            state.closed = true;
            state.active_stream_id = None;
            state.pending.clear();
        }

        let maybe_child = self.child.lock().await.take();
        if let Some(mut child) = maybe_child {
            kill_child_async(&mut child).await;
        } else if was_alive {
            tracing::debug!(plugin_id = %self.plugin_id, "plugin worker already reaped during terminate");
        }
    }

    /// Closes stdin to allow graceful exit, waiting briefly before force-killing the process group.
    async fn shutdown_gracefully(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.stdin.lock().await.take();
        {
            let mut state = self.state.lock().await;
            state.closed = true;
            state.active_stream_id = None;
        }
        let maybe_child = self.child.lock().await.take();
        if let Some(mut child) = maybe_child {
            finish_child_async(&mut child).await;
        }
    }
}

struct PoolInner {
    started_at: Instant,
    next_instance_id: AtomicU64,
    idle_timeout_ms: AtomicU64,
    reaper_started: AtomicBool,
    shutdown_notify: Notify,
    workers: Mutex<HashMap<WorkerKey, Arc<PluginWorker>>>,
    manifest_cache: Mutex<HashMap<WorkerKey, PluginManifest>>,
    spawn_locks: Mutex<HashMap<WorkerKey, Arc<Mutex<()>>>>,
}

impl PoolInner {
    fn new(idle_timeout: Duration) -> Self {
        Self {
            started_at: Instant::now(),
            next_instance_id: AtomicU64::new(1),
            idle_timeout_ms: AtomicU64::new(idle_timeout.as_millis() as u64),
            reaper_started: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            workers: Mutex::new(HashMap::new()),
            manifest_cache: Mutex::new(HashMap::new()),
            spawn_locks: Mutex::new(HashMap::new()),
        }
    }

    fn set_idle_timeout(&self, idle_timeout: Duration) {
        self.idle_timeout_ms
            .store(idle_timeout.as_millis() as u64, Ordering::Relaxed);
    }

    fn idle_timeout(&self) -> Duration {
        Duration::from_millis(self.idle_timeout_ms.load(Ordering::Relaxed))
    }

    fn ensure_reaper_started(self: &Arc<Self>) {
        if self
            .reaper_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let weak_pool = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(pool) = weak_pool.upgrade() else {
                    break;
                };
                let idle_timeout = pool.idle_timeout();
                let check_interval = (idle_timeout / 2)
                    .clamp(Duration::from_millis(25), Duration::from_secs(30));

                let shutdown = pool.shutdown_notify.notified();
                tokio::pin!(shutdown);

                tokio::select! {
                    _ = &mut shutdown => break,
                    _ = tokio::time::sleep(check_interval) => {}
                }

                pool.reap_idle_workers().await;
            }
        });
    }

    async fn reap_idle_workers(&self) {
        let idle_timeout_ms = self.idle_timeout_ms.load(Ordering::Relaxed);
        let now_ms = self.started_at.elapsed().as_millis() as u64;

        let candidates: Vec<(WorkerKey, Arc<PluginWorker>)> = {
            let workers = self.workers.lock().await;
            workers
                .iter()
                .map(|(k, w)| (k.clone(), Arc::clone(w)))
                .collect()
        };

        let mut to_shutdown = Vec::new();
        for (key, worker) in candidates {
            let last_used = worker.last_used_ms.load(Ordering::Acquire);
            if now_ms.saturating_sub(last_used) < idle_timeout_ms {
                continue;
            }
            let is_busy = {
                let state = worker.state.lock().await;
                !state.pending.is_empty() || state.active_stream_id.is_some()
            };
            if is_busy {
                continue;
            }

            let removed = {
                let mut workers = self.workers.lock().await;
                if workers
                    .get(&key)
                    .is_some_and(|cur| cur.instance_id == worker.instance_id)
                {
                    workers.remove(&key);
                    true
                } else {
                    false
                }
            };

            if removed {
                self.manifest_cache.lock().await.remove(&key);
                to_shutdown.push(worker);
            }
        }

        for worker in to_shutdown {
            tracing::debug!(plugin_id = %worker.plugin_id, "shutting down idle plugin worker");
            worker.shutdown_gracefully().await;
        }
    }

    async fn spawn_lock_for(&self, key: &WorkerKey) -> Arc<Mutex<()>> {
        let mut locks = self.spawn_locks.lock().await;
        if let Some(lock) = locks.get(key) {
            return Arc::clone(lock);
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(key.clone(), Arc::clone(&lock));
        lock
    }

    /// Evicts any workers and cached manifests belonging to `key.id` whose `(sha256, executable, args)`
    /// no longer match `key`.
    async fn evict_stale_config_for_id(&self, key: &WorkerKey) {
        let stale_workers: Vec<Arc<PluginWorker>> = {
            let mut workers = self.workers.lock().await;
            let stale_keys: Vec<WorkerKey> = workers
                .keys()
                .filter(|k| k.id == key.id && *k != key)
                .cloned()
                .collect();
            let mut removed = Vec::with_capacity(stale_keys.len());
            for k in stale_keys {
                if let Some(w) = workers.remove(&k) {
                    removed.push(w);
                }
            }
            removed
        };

        {
            let mut cache = self.manifest_cache.lock().await;
            cache.retain(|k, _| !(k.id == key.id && k != key));
        }

        for worker in stale_workers {
            worker.shutdown_gracefully().await;
        }
    }

    async fn remove_worker_if_matching(
        &self,
        worker: &PluginWorker,
        invalidate_manifest: bool,
    ) {
        let removed = {
            let mut workers = self.workers.lock().await;
            if workers
                .get(&worker.key)
                .is_some_and(|cur| cur.instance_id == worker.instance_id)
            {
                workers.remove(&worker.key);
                true
            } else {
                false
            }
        };
        if removed && invalidate_manifest {
            self.manifest_cache.lock().await.remove(&worker.key);
        }
    }

    async fn terminate_and_evict(
        &self,
        worker: &PluginWorker,
        invalidate_manifest: bool,
        reason: Option<String>,
    ) {
        self.remove_worker_if_matching(worker, invalidate_manifest)
            .await;
        worker.terminate(reason).await;
    }

    /// Gets the live pooled worker for `entry`, or lazily spawns and pools a newly verified one.
    /// Returns `(worker, reused_from_pool)`.
    async fn get_or_spawn_worker(
        self: &Arc<Self>,
        entry: &PluginEntry,
    ) -> Result<(Arc<PluginWorker>, bool)> {
        if !entry.enabled {
            return Err(PluginError::Disabled(entry.id.clone()));
        }

        let key = WorkerKey::from_entry(entry);
        self.evict_stale_config_for_id(&key).await;

        // Fast path: check existing pooled worker.
        let existing = { self.workers.lock().await.get(&key).cloned() };
        if let Some(worker) = existing {
            if worker.is_process_running().await {
                worker.touch();
                return Ok((worker, true));
            }
            self.remove_worker_if_matching(&worker, false).await;
        }

        // Serialize cold-start spawns per plugin key to avoid thundering-herd double spawns.
        let spawn_lock = self.spawn_lock_for(&key).await;
        let _guard = spawn_lock.lock().await;

        let existing_after_lock = { self.workers.lock().await.get(&key).cloned() };
        if let Some(worker) = existing_after_lock {
            if worker.is_process_running().await {
                worker.touch();
                return Ok((worker, true));
            }
            self.remove_worker_if_matching(&worker, false).await;
        }

        // Spawning/restarting a worker auto-invalidates any stale cached manifest for this key.
        self.manifest_cache.lock().await.remove(&key);

        let worker = self.spawn_worker_process(entry, key.clone()).await?;
        self.ensure_reaper_started();
        self.workers
            .lock()
            .await
            .insert(key, Arc::clone(&worker));
        Ok((worker, false))
    }

    /// Spawns a freshly verified worker process without inserting it into the pool
    /// (used when a second concurrent `chat.send` stream overlaps an active stream).
    async fn spawn_isolated_worker(
        self: &Arc<Self>,
        entry: &PluginEntry,
    ) -> Result<Arc<PluginWorker>> {
        if !entry.enabled {
            return Err(PluginError::Disabled(entry.id.clone()));
        }
        let key = WorkerKey::from_entry(entry);
        self.spawn_worker_process(entry, key).await
    }

    async fn spawn_worker_process(
        self: &Arc<Self>,
        entry: &PluginEntry,
        key: WorkerKey,
    ) -> Result<Arc<PluginWorker>> {
        let (child, stdin, stdout, stderr_ring, stderr_done, stderr_finished) =
            spawn_verified_plugin(entry).await?;

        let instance_id = self.next_instance_id.fetch_add(1, Ordering::Relaxed);
        let now_ms = self.started_at.elapsed().as_millis() as u64;

        let worker = Arc::new(PluginWorker {
            instance_id,
            key,
            plugin_id: entry.id.clone(),
            started_at: self.started_at,
            next_id: AtomicU64::new(1),
            last_used_ms: Arc::new(AtomicU64::new(now_ms)),
            alive: Arc::new(AtomicBool::new(true)),
            stdin: Mutex::new(Some(stdin)),
            state: Mutex::new(WorkerState::new()),
            child: Mutex::new(Some(child)),
            stderr_ring,
            stderr_done,
            stderr_finished,
        });

        spawn_stdout_reader(Arc::downgrade(self), Arc::clone(&worker), stdout);
        Ok(worker)
    }
}

/// Out-of-process, SHA-256-verified, environment-sanitized JSON-RPC 2.0 plugin host.
///
/// Maintains one lazy-spawned persistent child process per enabled plugin configuration,
/// caches validated manifests, and automatically reaps idle workers and process groups.
pub struct PluginHost {
    request_timeout: Duration,
    stream_timeout: Duration,
    pool: Arc<PoolInner>,
}

impl std::fmt::Debug for PluginHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHost")
            .field("request_timeout", &self.request_timeout)
            .field("stream_timeout", &self.stream_timeout)
            .field("idle_timeout", &self.pool.idle_timeout())
            .finish()
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.pool.shutdown_notify.notify_waiters();
        let pool = Arc::clone(&self.pool);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let workers: Vec<Arc<PluginWorker>> = {
                    let mut map = pool.workers.lock().await;
                    map.drain().map(|(_, w)| w).collect()
                };
                for worker in workers {
                    worker.terminate(None).await;
                }
            });
        }
    }
}

impl Default for PluginHost {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(DEFAULT_REQUEST_TIMEOUT_SECS),
            stream_timeout: Duration::from_secs(DEFAULT_STREAM_TIMEOUT_SECS),
            pool: Arc::new(PoolInner::new(Duration::from_secs(
                DEFAULT_IDLE_TIMEOUT_SECS,
            ))),
        }
    }
}

impl PluginHost {
    /// Creates a `PluginHost` with the given unary request timeout (stream timeout defaults
    /// to `max(request_timeout, 120s)` unless overridden with `with_stream_timeout`).
    pub fn new(request_timeout: Duration) -> Self {
        Self {
            request_timeout,
            stream_timeout: request_timeout.max(Duration::from_secs(DEFAULT_STREAM_TIMEOUT_SECS)),
            pool: Arc::new(PoolInner::new(Duration::from_secs(
                DEFAULT_IDLE_TIMEOUT_SECS,
            ))),
        }
    }

    pub fn with_stream_timeout(mut self, stream_timeout: Duration) -> Self {
        self.stream_timeout = stream_timeout;
        self
    }

    /// Configures how long an idle persistent plugin worker stays alive before being reaped.
    pub fn with_idle_timeout(self, idle_timeout: Duration) -> Self {
        self.pool.set_idle_timeout(idle_timeout);
        self
    }

    pub fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    pub fn stream_timeout(&self) -> Duration {
        self.stream_timeout
    }

    pub fn idle_timeout(&self) -> Duration {
        self.pool.idle_timeout()
    }

    /// Clears cached plugin manifests so subsequent `manifest()` calls re-query plugins.
    pub async fn clear_caches(&self) {
        self.pool.manifest_cache.lock().await.clear();
    }

    /// Queries `plugin.manifest` from an enabled, checksum-verified plugin.
    ///
    /// Caches validated manifests keyed by `(entry.id, normalized_sha256, entry.executable, entry.args)`.
    /// Rejects manifests advertising a `protocol_version` incompatible with
    /// [`PLUGIN_PROTOCOL_VERSION`] (version `0` is accepted for legacy compatibility).
    pub async fn manifest(&self, entry: &PluginEntry) -> Result<PluginManifest> {
        if !entry.enabled {
            return Err(PluginError::Disabled(entry.id.clone()));
        }

        let key = WorkerKey::from_entry(entry);
        self.pool.evict_stale_config_for_id(&key).await;

        if let Some(cached) = self.pool.manifest_cache.lock().await.get(&key).cloned() {
            return Ok(cached);
        }

        let manifest: PluginManifest = self
            .call_unary(entry, METHOD_PLUGIN_MANIFEST, None, self.request_timeout)
            .await?;
        if manifest.protocol_version != 0 && manifest.protocol_version != PLUGIN_PROTOCOL_VERSION {
            return Err(PluginError::ProtocolError(format!(
                "incompatible plugin protocol_version {} for plugin '{}'; host supports protocol version {}",
                manifest.protocol_version, entry.id, PLUGIN_PROTOCOL_VERSION
            )));
        }

        self.pool
            .manifest_cache
            .lock()
            .await
            .insert(key, manifest.clone());
        Ok(manifest)
    }

    /// Queries `auth.status` from an enabled, checksum-verified plugin.
    pub async fn auth_status(&self, entry: &PluginEntry) -> Result<PluginAuthStatus> {
        self.call_unary(entry, METHOD_AUTH_STATUS, None, self.request_timeout)
            .await
    }

    /// Invokes `auth.login` on an enabled, checksum-verified plugin with no parameters.
    pub async fn auth_login(&self, entry: &PluginEntry) -> Result<PluginAuthStatus> {
        self.auth_login_with_params(entry, None).await
    }

    /// Invokes `auth.login` on an enabled, checksum-verified plugin with optional JSON parameters
    /// (for multi-account add/switch/remove or manual check-in actions).
    pub async fn auth_login_with_params(
        &self,
        entry: &PluginEntry,
        params: Option<Value>,
    ) -> Result<PluginAuthStatus> {
        self.call_unary(entry, METHOD_AUTH_LOGIN, params, self.stream_timeout)
            .await
    }

    /// Queries `models.list` from an enabled, checksum-verified plugin.
    pub async fn list_models(&self, entry: &PluginEntry) -> Result<Vec<PluginModel>> {
        self.list_models_with_params(entry, None).await
    }

    /// Queries `models.list` with optional JSON parameters (e.g. site/provider filtering).
    pub async fn list_models_with_params(
        &self,
        entry: &PluginEntry,
        params: Option<Value>,
    ) -> Result<Vec<PluginModel>> {
        self.call_unary(entry, METHOD_MODELS_LIST, params, self.request_timeout)
            .await
    }

    /// Queries `quota.fetch` from an enabled, checksum-verified plugin.
    pub async fn fetch_quotas(&self, entry: &PluginEntry) -> Result<Vec<QuotaSignal>> {
        self.call_unary(entry, METHOD_QUOTA_FETCH, None, self.request_timeout)
            .await
    }

    /// Invokes `chat.send` and streams `PluginStreamEvent` frames over an async `mpsc::Receiver`.
    ///
    /// Performs `enabled` check and SHA-256 verification before spawning. Dropping the returned
    /// receiver gracefully terminates the child process. Uses `self.stream_timeout` as the
    /// per-chunk idle timeout.
    pub async fn send_chat_stream(
        &self,
        entry: &PluginEntry,
        req: &PluginChatRequest,
    ) -> Result<mpsc::Receiver<Result<PluginStreamEvent>>> {
        self.send_chat_stream_with_timeout(entry, req, self.stream_timeout)
            .await
    }

    /// Invokes `chat.send` and streams `PluginStreamEvent` frames over an async `mpsc::Receiver`
    /// using a per-chunk `idle_timeout` that resets every time a line/chunk arrives from the
    /// plugin.
    ///
    /// Performs `enabled` check and SHA-256 verification before spawning. Dropping the returned
    /// receiver terminates the active child process and its process group.
    pub async fn send_chat_stream_with_timeout(
        &self,
        entry: &PluginEntry,
        request: &PluginChatRequest,
        idle_timeout: Duration,
    ) -> Result<mpsc::Receiver<Result<PluginStreamEvent>>> {
        if !entry.enabled {
            return Err(PluginError::Disabled(entry.id.clone()));
        }

        let params = serde_json::to_value(request).map_err(|e| {
            PluginError::ProtocolError(format!("failed to encode chat request: {e}"))
        })?;

        let (worker, is_pooled, reused, req_id, internal_rx) = self
            .start_stream_on_worker(
                entry,
                METHOD_CHAT_SEND,
                StreamKind::Chat,
                &params,
                idle_timeout,
                true,
            )
            .await?;

        let (out_tx, out_rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let weak_pool = Arc::downgrade(&self.pool);
        let entry_owned = entry.clone();
        let params_owned = params;

        tokio::spawn(async move {
            run_stream_relay(
                weak_pool,
                entry_owned,
                params_owned,
                idle_timeout,
                worker,
                is_pooled,
                reused,
                req_id,
                internal_rx,
                out_tx,
            )
            .await;
        });

        Ok(out_rx)
    }

    /// Invokes `http.fetch` and streams `PluginHttpStreamEvent` frames over an async `mpsc::Receiver`
    /// using `self.stream_timeout` as the per-chunk idle timeout.
    pub async fn http_fetch_stream(
        &self,
        entry: &PluginEntry,
        req: &PluginHttpFetchRequest,
    ) -> Result<mpsc::Receiver<Result<PluginHttpStreamEvent>>> {
        self.http_fetch_stream_with_timeout(entry, req, self.stream_timeout)
            .await
    }

    /// Invokes `http.fetch` and streams `PluginHttpStreamEvent` frames over an async `mpsc::Receiver`
    /// using a per-chunk `idle_timeout` that resets every time an `http.chunk` frame arrives.
    ///
    /// Enforces a fail-closed `Head`-first state machine, validates base64 payloads against
    /// `MAX_NDJSON_LINE_BYTES`, and normalizes unary `{ status, headers, body_base64 }` results
    /// into `Head -> BodyChunk (if non-empty) -> End`.
    pub async fn http_fetch_stream_with_timeout(
        &self,
        entry: &PluginEntry,
        req: &PluginHttpFetchRequest,
        idle_timeout: Duration,
    ) -> Result<mpsc::Receiver<Result<PluginHttpStreamEvent>>> {
        if !entry.enabled {
            return Err(PluginError::Disabled(entry.id.clone()));
        }

        validate_base64_payload(&req.body_base64, "http.fetch request body_base64")?;

        let params = serde_json::to_value(req).map_err(|e| {
            PluginError::ProtocolError(format!("failed to encode http.fetch request: {e}"))
        })?;

        let (worker, is_pooled, reused, req_id, internal_rx) = self
            .start_stream_on_worker(
                entry,
                METHOD_HTTP_FETCH,
                StreamKind::Http,
                &params,
                idle_timeout,
                true,
            )
            .await?;

        let (out_tx, out_rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let weak_pool = Arc::downgrade(&self.pool);
        let entry_owned = entry.clone();
        let params_owned = params;

        tokio::spawn(async move {
            run_http_stream_relay(
                weak_pool,
                entry_owned,
                params_owned,
                idle_timeout,
                worker,
                is_pooled,
                reused,
                req_id,
                internal_rx,
                out_tx,
            )
            .await;
        });

        Ok(out_rx)
    }

    /// Acquires a worker for a streaming call (`chat.send` or `http.fetch`), registers the
    /// stream channel, and writes the NDJSON request to stdin.
    async fn start_stream_on_worker(
        &self,
        entry: &PluginEntry,
        method: &'static str,
        kind: StreamKind,
        params: &Value,
        idle_timeout: Duration,
        allow_reuse_retry: bool,
    ) -> Result<(
        Arc<PluginWorker>,
        bool,
        bool,
        u64,
        mpsc::Receiver<StreamEventFrame>,
    )> {
        let mut attempt = 0u8;
        loop {
            let (worker, reused) = self.pool.get_or_spawn_worker(entry).await?;
            let (worker, is_pooled, reused, req_id, internal_rx) = {
                let mut state = worker.state.lock().await;
                if state.closed {
                    drop(state);
                    self.pool.remove_worker_if_matching(&worker, false).await;
                    if reused && allow_reuse_retry && attempt == 0 {
                        attempt += 1;
                        continue;
                    }
                    return Err(PluginError::ProtocolError(format!(
                        "plugin worker exited before accepting {method}"
                    )));
                }

                if state.active_stream_id.is_none() {
                    let req_id = worker.next_request_id();
                    let (internal_tx, internal_rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
                    state.active_stream_id = Some(req_id);
                    state.pending.insert(
                        req_id,
                        PendingCall::Stream {
                            kind,
                            tx: internal_tx,
                        },
                    );
                    drop(state);
                    (worker, true, reused, req_id, internal_rx)
                } else {
                    // Pooled worker already has an active stream; isolate concurrent streams so
                    // chunk notifications never interleave.
                    drop(state);
                    let isolated = self.pool.spawn_isolated_worker(entry).await?;
                    let req_id = isolated.next_request_id();
                    let (internal_tx, internal_rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
                    {
                        let mut iso_state = isolated.state.lock().await;
                        iso_state.active_stream_id = Some(req_id);
                        iso_state.pending.insert(
                            req_id,
                            PendingCall::Stream {
                                kind,
                                tx: internal_tx,
                            },
                        );
                    }
                    (isolated, false, false, req_id, internal_rx)
                }
            };

            let rpc_req = JsonRpcRequest::new(req_id, method, Some(params.clone()));
            let mut payload = serde_json::to_vec(&rpc_req).map_err(|e| {
                PluginError::ProtocolError(format!("failed to encode RPC request: {e}"))
            })?;
            payload.push(b'\n');

            match worker.write_request(&payload, idle_timeout).await {
                Ok(()) => return Ok((worker, is_pooled, reused, req_id, internal_rx)),
                Err(PluginError::Timeout { timeout_ms }) => {
                    if is_pooled {
                        self.pool
                            .terminate_and_evict(&worker, true, Some("stdin write timeout".into()))
                            .await;
                    } else {
                        worker.terminate(Some("stdin write timeout".into())).await;
                    }
                    return Err(PluginError::Timeout { timeout_ms });
                }
                Err(err) => {
                    if is_pooled {
                        self.pool
                            .terminate_and_evict(&worker, !reused, Some(err.to_string()))
                            .await;
                    } else {
                        worker.terminate(Some(err.to_string())).await;
                    }
                    if reused && allow_reuse_retry && attempt == 0 {
                        attempt += 1;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    /// Invokes `chat.send` and collects all streamed `PluginStreamEvent` frames into a `Vec`.
    pub async fn send_chat(
        &self,
        entry: &PluginEntry,
        req: &PluginChatRequest,
    ) -> Result<Vec<PluginStreamEvent>> {
        let mut rx = self.send_chat_stream(entry, req).await?;
        let mut events = Vec::new();
        while let Some(item) = rx.recv().await {
            events.push(item?);
        }
        Ok(events)
    }

    async fn call_unary<T: DeserializeOwned>(
        &self,
        entry: &PluginEntry,
        method: &str,
        params: Option<Value>,
        call_timeout: Duration,
    ) -> Result<T> {
        if !entry.enabled {
            return Err(PluginError::Disabled(entry.id.clone()));
        }

        let mut attempt = 0u8;
        loop {
            let (worker, reused) = self.pool.get_or_spawn_worker(entry).await?;
            let req_id = worker.next_request_id();
            let (tx, rx) = oneshot::channel();

            let registered = {
                let mut state = worker.state.lock().await;
                if state.closed {
                    false
                } else {
                    state.pending.insert(req_id, PendingCall::Unary(tx));
                    true
                }
            };

            if !registered {
                self.pool.remove_worker_if_matching(&worker, false).await;
                if reused && attempt == 0 {
                    attempt += 1;
                    continue;
                }
                return Err(PluginError::ProtocolError(format!(
                    "plugin exited without responding to '{method}'"
                )));
            }

            let rpc_req = JsonRpcRequest::new(req_id, method, params.clone());
            let mut payload = serde_json::to_vec(&rpc_req).map_err(|e| {
                PluginError::ProtocolError(format!("failed to encode RPC request: {e}"))
            })?;
            payload.push(b'\n');

            let start = Instant::now();
            if let Err(err) = worker.write_request(&payload, call_timeout).await {
                {
                    let mut state = worker.state.lock().await;
                    state.pending.remove(&req_id);
                }
                match err {
                    PluginError::Timeout { timeout_ms } => {
                        self.pool
                            .terminate_and_evict(
                                &worker,
                                true,
                                Some(format!("plugin request '{method}' timed out")),
                            )
                            .await;
                        return Err(PluginError::Timeout { timeout_ms });
                    }
                    other => {
                        self.pool
                            .terminate_and_evict(&worker, !reused, Some(other.to_string()))
                            .await;
                        if reused && attempt == 0 {
                            attempt += 1;
                            continue;
                        }
                        return Err(other);
                    }
                }
            }

            let remaining = call_timeout.saturating_sub(start.elapsed());
            match timeout(remaining, rx).await {
                Ok(Ok(Ok(result_val))) => {
                    worker.touch();
                    let parsed: T = serde_json::from_value(result_val).map_err(|e| {
                        PluginError::ProtocolError(format!(
                            "failed to decode '{method}' result payload: {e}"
                        ))
                    })?;
                    return Ok(parsed);
                }
                Ok(Ok(Err(err))) => {
                    worker.touch();
                    // If a reused single-shot worker exited right as we wrote to its stdin,
                    // retry once on a freshly spawned worker.
                    if reused
                        && attempt == 0
                        && matches!(&err, PluginError::ProtocolError(_))
                        && !worker.is_alive()
                    {
                        self.pool.remove_worker_if_matching(&worker, false).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(err);
                }
                Ok(Err(_canceled)) => {
                    if reused && attempt == 0 {
                        self.pool.remove_worker_if_matching(&worker, false).await;
                        attempt += 1;
                        continue;
                    }
                    let stderr_note = worker.stderr_snapshot(true).await;
                    let msg = if stderr_note.is_empty() {
                        format!("plugin exited without responding to '{method}'")
                    } else {
                        format!(
                            "plugin exited without responding to '{method}' (stderr: {stderr_note})"
                        )
                    };
                    return Err(PluginError::ProtocolError(msg));
                }
                Err(_elapsed) => {
                    {
                        let mut state = worker.state.lock().await;
                        state.pending.remove(&req_id);
                    }
                    self.pool
                        .terminate_and_evict(
                            &worker,
                            true,
                            Some(format!("plugin request '{method}' timed out")),
                        )
                        .await;
                    return Err(PluginError::Timeout {
                        timeout_ms: call_timeout.as_millis() as u64,
                    });
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_stream_relay(
    weak_pool: Weak<PoolInner>,
    entry: PluginEntry,
    params: Value,
    idle_timeout: Duration,
    mut worker: Arc<PluginWorker>,
    mut is_pooled: bool,
    mut reused: bool,
    mut req_id: u64,
    mut internal_rx: mpsc::Receiver<StreamEventFrame>,
    out_tx: mpsc::Sender<Result<PluginStreamEvent>>,
) {
    let mut saw_done = false;
    let mut received_any_frame = false;

    loop {
        let frame_res = if saw_done {
            timeout(idle_timeout, internal_rx.recv()).await
        } else {
            tokio::select! {
                _ = out_tx.closed() => {
                    if drain_has_clean_final(&mut internal_rx) {
                        if !is_pooled {
                            worker.shutdown_gracefully().await;
                        }
                        return;
                    }
                    tracing::debug!(plugin_id = %entry.id, "chat stream receiver dropped; terminating plugin worker");
                    terminate_stream_worker_if_active(&weak_pool, &worker, req_id, is_pooled, true).await;
                    return;
                }
                res = timeout(idle_timeout, internal_rx.recv()) => res,
            }
        };

        match frame_res {
            Ok(Some(StreamEventFrame::ChatChunk(ev_res))) => {
                received_any_frame = true;
                worker.touch();
                match ev_res {
                    Ok(ev) => {
                        if matches!(ev, PluginStreamEvent::Done { .. }) {
                            saw_done = true;
                        }
                        if out_tx.send(Ok(ev)).await.is_err() {
                            if drain_has_clean_final(&mut internal_rx) {
                                if !is_pooled {
                                    worker.shutdown_gracefully().await;
                                }
                                return;
                            }
                            terminate_stream_worker_if_active(
                                &weak_pool, &worker, req_id, is_pooled, true,
                            )
                            .await;
                            return;
                        }
                    }
                    Err(err) => {
                        terminate_stream_worker_if_active(
                            &weak_pool, &worker, req_id, is_pooled, true,
                        )
                        .await;
                        let _ = out_tx.send(Err(err)).await;
                        return;
                    }
                }
            }
            Ok(Some(StreamEventFrame::HttpChunk(_))) => {
                terminate_stream_worker_if_active(&weak_pool, &worker, req_id, is_pooled, true)
                    .await;
                let _ = out_tx
                    .send(Err(PluginError::ProtocolError(
                        "unexpected http.chunk notification during chat.send".to_string(),
                    )))
                    .await;
                return;
            }
            Ok(Some(StreamEventFrame::FinalResponse(resp_res))) => {
                worker.touch();
                match resp_res {
                    Err(err) => {
                        if !is_pooled {
                            worker.shutdown_gracefully().await;
                        }
                        let _ = out_tx.send(Err(err)).await;
                        return;
                    }
                    Ok(Some(result)) => {
                        if let Some(events_val) = result.get("events") {
                            match serde_json::from_value::<Vec<PluginStreamEvent>>(
                                events_val.clone(),
                            ) {
                                Ok(events) => {
                                    for ev in events {
                                        if matches!(ev, PluginStreamEvent::Done { .. }) {
                                            saw_done = true;
                                        }
                                        if out_tx.send(Ok(ev)).await.is_err() {
                                            if !is_pooled {
                                                worker.shutdown_gracefully().await;
                                            }
                                            return;
                                        }
                                    }
                                }
                                Err(e) => {
                                    let _ = out_tx
                                        .send(Err(PluginError::ProtocolError(format!(
                                            "invalid chat.send result.events: {e}"
                                        ))))
                                        .await;
                                    if !is_pooled {
                                        worker.shutdown_gracefully().await;
                                    }
                                    return;
                                }
                            }
                        }
                        if !saw_done {
                            let stop_reason = result
                                .get("stop_reason")
                                .and_then(Value::as_str)
                                .map(ToString::to_string);
                            let _ = out_tx
                                .send(Ok(PluginStreamEvent::Done { stop_reason }))
                                .await;
                        }
                        if !is_pooled {
                            worker.shutdown_gracefully().await;
                        }
                        return;
                    }
                    Ok(None) => {
                        if !saw_done {
                            let _ = out_tx
                                .send(Ok(PluginStreamEvent::Done { stop_reason: None }))
                                .await;
                        }
                        if !is_pooled {
                            worker.shutdown_gracefully().await;
                        }
                        return;
                    }
                }
            }
            Ok(None) => {
                // If a reused single-shot worker exited right as we wrote `chat.send` before
                // emitting any frame, transparently retry once on a freshly spawned worker.
                if reused && !received_any_frame {
                    if let Some(pool) = weak_pool.upgrade() {
                        pool.remove_worker_if_matching(&worker, false).await;
                        match spawn_and_start_fresh_stream(
                            &pool,
                            &entry,
                            METHOD_CHAT_SEND,
                            StreamKind::Chat,
                            &params,
                            idle_timeout,
                        )
                        .await
                        {
                            Ok((fresh_worker, fresh_pooled, fresh_req_id, fresh_rx)) => {
                                worker = fresh_worker;
                                is_pooled = fresh_pooled;
                                reused = false;
                                req_id = fresh_req_id;
                                internal_rx = fresh_rx;
                                continue;
                            }
                            Err(err) => {
                                let _ = out_tx.send(Err(err)).await;
                                return;
                            }
                        }
                    }
                }

                let stderr_note = worker.stderr_snapshot(true).await;
                let reason = worker.close_reason().await;
                let msg = match reason {
                    Some(r) if !stderr_note.is_empty() && !r.contains("stderr:") => {
                        format!("{r} (stderr: {stderr_note})")
                    }
                    Some(r) => r,
                    None if stderr_note.is_empty() => {
                        "plugin exited before sending final chat.send response".to_string()
                    }
                    None => format!(
                        "plugin exited before sending final chat.send response (stderr: {stderr_note})"
                    ),
                };
                let _ = out_tx.send(Err(PluginError::ProtocolError(msg))).await;
                return;
            }
            Err(_) => {
                terminate_stream_worker_if_active(&weak_pool, &worker, req_id, is_pooled, true)
                    .await;
                let _ = out_tx
                    .send(Err(PluginError::Timeout {
                        timeout_ms: idle_timeout.as_millis() as u64,
                    }))
                    .await;
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_http_stream_relay(
    weak_pool: Weak<PoolInner>,
    entry: PluginEntry,
    params: Value,
    idle_timeout: Duration,
    mut worker: Arc<PluginWorker>,
    mut is_pooled: bool,
    mut reused: bool,
    mut req_id: u64,
    mut internal_rx: mpsc::Receiver<StreamEventFrame>,
    out_tx: mpsc::Sender<Result<PluginHttpStreamEvent>>,
) {
    let mut saw_head = false;
    let mut saw_terminal = false;
    let mut received_any_frame = false;

    loop {
        let frame_res = if saw_terminal {
            // End or Error already forwarded: drain FinalResponse cleanly without killing
            // a healthy pooled worker if the consumer drops `rx` immediately after End/Error.
            timeout(idle_timeout, internal_rx.recv()).await
        } else {
            tokio::select! {
                _ = out_tx.closed() => {
                    if drain_has_clean_final(&mut internal_rx) {
                        if !is_pooled {
                            worker.shutdown_gracefully().await;
                        }
                        return;
                    }
                    tracing::debug!(plugin_id = %entry.id, "http stream receiver dropped; terminating plugin worker");
                    terminate_stream_worker_if_active(&weak_pool, &worker, req_id, is_pooled, true).await;
                    return;
                }
                res = timeout(idle_timeout, internal_rx.recv()) => res,
            }
        };

        match frame_res {
            Ok(Some(StreamEventFrame::HttpChunk(ev_res))) => {
                received_any_frame = true;
                worker.touch();
                match ev_res {
                    Ok(ev) => match &ev {
                        PluginHttpStreamEvent::Head { .. } => {
                            if saw_head || saw_terminal {
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                let _ = out_tx
                                    .send(Err(PluginError::ProtocolError(
                                        "duplicate or out-of-order http.chunk head frame"
                                            .to_string(),
                                    )))
                                    .await;
                                return;
                            }
                            saw_head = true;
                            if out_tx.send(Ok(ev)).await.is_err() {
                                if drain_has_clean_final(&mut internal_rx) {
                                    if !is_pooled {
                                        worker.shutdown_gracefully().await;
                                    }
                                    return;
                                }
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                return;
                            }
                        }
                        PluginHttpStreamEvent::BodyChunk { data_base64 } => {
                            if !saw_head || saw_terminal {
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                let _ = out_tx
                                    .send(Err(PluginError::ProtocolError(
                                        "http.chunk body_chunk received before head or after stream end"
                                            .to_string(),
                                    )))
                                    .await;
                                return;
                            }
                            if let Err(err) =
                                validate_base64_payload(data_base64, "http.chunk body_chunk")
                            {
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                let _ = out_tx.send(Err(err)).await;
                                return;
                            }
                            if out_tx.send(Ok(ev)).await.is_err() {
                                if drain_has_clean_final(&mut internal_rx) {
                                    if !is_pooled {
                                        worker.shutdown_gracefully().await;
                                    }
                                    return;
                                }
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                return;
                            }
                        }
                        PluginHttpStreamEvent::End => {
                            if !saw_head || saw_terminal {
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                let _ = out_tx
                                    .send(Err(PluginError::ProtocolError(
                                        "http.chunk end received before head or after stream end"
                                            .to_string(),
                                    )))
                                    .await;
                                return;
                            }
                            saw_terminal = true;
                            if out_tx.send(Ok(ev)).await.is_err() {
                                if drain_has_clean_final(&mut internal_rx) {
                                    if !is_pooled {
                                        worker.shutdown_gracefully().await;
                                    }
                                    return;
                                }
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                return;
                            }
                        }
                        PluginHttpStreamEvent::Error { .. } => {
                            if saw_terminal {
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                let _ = out_tx
                                    .send(Err(PluginError::ProtocolError(
                                        "http.chunk error received after stream end".to_string(),
                                    )))
                                    .await;
                                return;
                            }
                            saw_terminal = true;
                            if out_tx.send(Ok(ev)).await.is_err() {
                                if drain_has_clean_final(&mut internal_rx) {
                                    if !is_pooled {
                                        worker.shutdown_gracefully().await;
                                    }
                                    return;
                                }
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                return;
                            }
                        }
                    },
                    Err(err) => {
                        terminate_stream_worker_if_active(
                            &weak_pool, &worker, req_id, is_pooled, true,
                        )
                        .await;
                        let _ = out_tx.send(Err(err)).await;
                        return;
                    }
                }
            }
            Ok(Some(StreamEventFrame::ChatChunk(_))) => {
                terminate_stream_worker_if_active(&weak_pool, &worker, req_id, is_pooled, true)
                    .await;
                let _ = out_tx
                    .send(Err(PluginError::ProtocolError(
                        "unexpected stream.chunk notification during http.fetch".to_string(),
                    )))
                    .await;
                return;
            }
            Ok(Some(StreamEventFrame::FinalResponse(resp_res))) => {
                worker.touch();
                match resp_res {
                    Err(err) => {
                        if !is_pooled {
                            worker.shutdown_gracefully().await;
                        }
                        let _ = out_tx.send(Err(err)).await;
                        return;
                    }
                    Ok(maybe_result) => {
                        if saw_terminal {
                            if !is_pooled {
                                worker.shutdown_gracefully().await;
                            }
                            return;
                        }
                        if saw_head {
                            let _ = out_tx.send(Ok(PluginHttpStreamEvent::End)).await;
                            if !is_pooled {
                                worker.shutdown_gracefully().await;
                            }
                            return;
                        }

                        // Neither Head nor Error was streamed via `http.chunk`; allow unary
                        // fallback `{ status, headers, body_base64 }` only.
                        let Some(result) = maybe_result.filter(|v| v.get("status").is_some()) else {
                            terminate_stream_worker_if_active(
                                &weak_pool, &worker, req_id, is_pooled, true,
                            )
                            .await;
                            let _ = out_tx
                                .send(Err(PluginError::ProtocolError(
                                    "http.fetch completed without emitting head or error"
                                        .to_string(),
                                )))
                                .await;
                            return;
                        };

                        let unary: UnaryHttpFetchResult = match serde_json::from_value(result) {
                            Ok(parsed) => parsed,
                            Err(e) => {
                                terminate_stream_worker_if_active(
                                    &weak_pool, &worker, req_id, is_pooled, true,
                                )
                                .await;
                                let _ = out_tx
                                    .send(Err(PluginError::ProtocolError(format!(
                                        "invalid unary http.fetch result payload: {e}"
                                    ))))
                                    .await;
                                return;
                            }
                        };

                        if let Err(err) = validate_base64_payload(
                            &unary.body_base64,
                            "http.fetch unary result body_base64",
                        ) {
                            terminate_stream_worker_if_active(
                                &weak_pool, &worker, req_id, is_pooled, true,
                            )
                            .await;
                            let _ = out_tx.send(Err(err)).await;
                            return;
                        }

                        if out_tx
                            .send(Ok(PluginHttpStreamEvent::Head {
                                status: unary.status,
                                headers: unary.headers,
                            }))
                            .await
                            .is_err()
                        {
                            if !is_pooled {
                                worker.shutdown_gracefully().await;
                            }
                            return;
                        }
                        if !unary.body_base64.is_empty()
                            && out_tx
                                .send(Ok(PluginHttpStreamEvent::BodyChunk {
                                    data_base64: unary.body_base64,
                                }))
                                .await
                                .is_err()
                        {
                            if !is_pooled {
                                worker.shutdown_gracefully().await;
                            }
                            return;
                        }
                        let _ = out_tx.send(Ok(PluginHttpStreamEvent::End)).await;
                        if !is_pooled {
                            worker.shutdown_gracefully().await;
                        }
                        return;
                    }
                }
            }
            Ok(None) => {
                if reused && !received_any_frame {
                    if let Some(pool) = weak_pool.upgrade() {
                        pool.remove_worker_if_matching(&worker, false).await;
                        match spawn_and_start_fresh_stream(
                            &pool,
                            &entry,
                            METHOD_HTTP_FETCH,
                            StreamKind::Http,
                            &params,
                            idle_timeout,
                        )
                        .await
                        {
                            Ok((fresh_worker, fresh_pooled, fresh_req_id, fresh_rx)) => {
                                worker = fresh_worker;
                                is_pooled = fresh_pooled;
                                reused = false;
                                req_id = fresh_req_id;
                                internal_rx = fresh_rx;
                                continue;
                            }
                            Err(err) => {
                                let _ = out_tx.send(Err(err)).await;
                                return;
                            }
                        }
                    }
                }

                let stderr_note = worker.stderr_snapshot(true).await;
                let reason = worker.close_reason().await;
                let msg = match reason {
                    Some(r) if !stderr_note.is_empty() && !r.contains("stderr:") => {
                        format!("{r} (stderr: {stderr_note})")
                    }
                    Some(r) => r,
                    None if stderr_note.is_empty() => {
                        "plugin exited before completing http.fetch".to_string()
                    }
                    None => format!(
                        "plugin exited before completing http.fetch (stderr: {stderr_note})"
                    ),
                };
                let _ = out_tx.send(Err(PluginError::ProtocolError(msg))).await;
                return;
            }
            Err(_) => {
                terminate_stream_worker_if_active(&weak_pool, &worker, req_id, is_pooled, true)
                    .await;
                let _ = out_tx
                    .send(Err(PluginError::Timeout {
                        timeout_ms: idle_timeout.as_millis() as u64,
                    }))
                    .await;
                return;
            }
        }
    }
}

fn drain_has_clean_final(internal_rx: &mut mpsc::Receiver<StreamEventFrame>) -> bool {
    while let Ok(frame) = internal_rx.try_recv() {
        if let StreamEventFrame::FinalResponse(Ok(_)) = frame {
            return true;
        }
    }
    false
}

fn validate_base64_payload(encoded: &str, context: &str) -> Result<Vec<u8>> {
    if encoded.len() > MAX_NDJSON_LINE_BYTES {
        return Err(PluginError::ProtocolError(format!(
            "{context} exceeded max NDJSON frame size ({MAX_NDJSON_LINE_BYTES} bytes)"
        )));
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.as_bytes())
        .map_err(|e| PluginError::ProtocolError(format!("invalid base64 in {context}: {e}")))?;
    if decoded.len() > MAX_NDJSON_LINE_BYTES {
        return Err(PluginError::ProtocolError(format!(
            "{context} decoded payload exceeded max size ({MAX_NDJSON_LINE_BYTES} bytes)"
        )));
    }
    Ok(decoded)
}

async fn spawn_and_start_fresh_stream(
    pool: &Arc<PoolInner>,
    entry: &PluginEntry,
    method: &'static str,
    kind: StreamKind,
    params: &Value,
    idle_timeout: Duration,
) -> Result<(Arc<PluginWorker>, bool, u64, mpsc::Receiver<StreamEventFrame>)> {
    let (worker, _) = pool.get_or_spawn_worker(entry).await?;
    let (worker, is_pooled, req_id, internal_rx) = {
        let mut state = worker.state.lock().await;
        if !state.closed && state.active_stream_id.is_none() {
            let req_id = worker.next_request_id();
            let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
            state.active_stream_id = Some(req_id);
            state.pending.insert(req_id, PendingCall::Stream { kind, tx });
            drop(state);
            (worker, true, req_id, rx)
        } else {
            drop(state);
            let isolated = pool.spawn_isolated_worker(entry).await?;
            let req_id = isolated.next_request_id();
            let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
            {
                let mut iso_state = isolated.state.lock().await;
                iso_state.active_stream_id = Some(req_id);
                iso_state
                    .pending
                    .insert(req_id, PendingCall::Stream { kind, tx });
            }
            (isolated, false, req_id, rx)
        }
    };

    let rpc_req = JsonRpcRequest::new(req_id, method, Some(params.clone()));
    let mut payload = serde_json::to_vec(&rpc_req).map_err(|e| {
        PluginError::ProtocolError(format!("failed to encode RPC request: {e}"))
    })?;
    payload.push(b'\n');

    if let Err(err) = worker.write_request(&payload, idle_timeout).await {
        if is_pooled {
            pool.terminate_and_evict(&worker, true, Some(err.to_string()))
                .await;
        } else {
            worker.terminate(Some(err.to_string())).await;
        }
        return Err(err);
    }

    Ok((worker, is_pooled, req_id, internal_rx))
}

async fn terminate_stream_worker_if_active(
    weak_pool: &Weak<PoolInner>,
    worker: &PluginWorker,
    req_id: u64,
    is_pooled: bool,
    invalidate_manifest: bool,
) {
    let owns_active_stream = {
        let mut state = worker.state.lock().await;
        if state.active_stream_id == Some(req_id) {
            state.closed = true;
            state.active_stream_id = None;
            true
        } else {
            false
        }
    };

    if !owns_active_stream {
        if !is_pooled {
            worker.shutdown_gracefully().await;
        }
        return;
    }

    terminate_stream_worker(weak_pool, worker, is_pooled, invalidate_manifest).await;
}

async fn terminate_stream_worker(
    weak_pool: &Weak<PoolInner>,
    worker: &PluginWorker,
    is_pooled: bool,
    invalidate_manifest: bool,
) {
    if is_pooled {
        if let Some(pool) = weak_pool.upgrade() {
            pool.terminate_and_evict(worker, invalidate_manifest, None)
                .await;
            return;
        }
    }
    worker.terminate(None).await;
}

/// Spawns the background stdout demultiplexer task for a plugin worker.
fn spawn_stdout_reader(
    weak_pool: Weak<PoolInner>,
    worker: Arc<PluginWorker>,
    stdout: ChildStdout,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);

        loop {
            match read_bounded_line(&mut reader, MAX_NDJSON_LINE_BYTES).await {
                Ok(Some(line)) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    worker.touch();

                    let incoming: JsonRpcIncoming = match serde_json::from_str(trimmed) {
                        Ok(frame) => frame,
                        Err(e) => {
                            let reason = format!("invalid JSON-RPC frame from plugin: {e}");
                            handle_fatal_reader_error(&weak_pool, &worker, reason).await;
                            return;
                        }
                    };

                    if incoming.jsonrpc != JSONRPC_VERSION {
                        let reason = format!("unsupported jsonrpc version: {}", incoming.jsonrpc);
                        handle_fatal_reader_error(&weak_pool, &worker, reason).await;
                        return;
                    }

                    // Notification frame (`stream.chunk` or `http.chunk`).
                    if incoming.id.is_none() {
                        match incoming.method.as_deref() {
                            Some(METHOD_STREAM_CHUNK) => {
                                let target = {
                                    let state = worker.state.lock().await;
                                    state.active_stream_id.and_then(|sid| {
                                        match state.pending.get(&sid) {
                                            Some(PendingCall::Stream { kind, tx }) => {
                                                Some((*kind, tx.clone()))
                                            }
                                            _ => None,
                                        }
                                    })
                                };

                                if let Some((kind, tx)) = target {
                                    match kind {
                                        StreamKind::Chat => {
                                            let params_val = incoming.params.unwrap_or(Value::Null);
                                            let parsed = serde_json::from_value::<PluginStreamEvent>(
                                                params_val,
                                            )
                                            .map_err(|e| {
                                                PluginError::ProtocolError(format!(
                                                    "invalid stream.chunk event payload: {e}"
                                                ))
                                            });
                                            let _ =
                                                tx.send(StreamEventFrame::ChatChunk(parsed)).await;
                                        }
                                        StreamKind::Http => {
                                            let _ = tx
                                                .send(StreamEventFrame::HttpChunk(Err(
                                                    PluginError::ProtocolError(
                                                        "unexpected stream.chunk notification during http.fetch"
                                                            .to_string(),
                                                    ),
                                                )))
                                                .await;
                                        }
                                    }
                                }
                            }
                            Some(METHOD_HTTP_CHUNK) => {
                                let target = {
                                    let state = worker.state.lock().await;
                                    state.active_stream_id.and_then(|sid| {
                                        match state.pending.get(&sid) {
                                            Some(PendingCall::Stream { kind, tx }) => {
                                                Some((*kind, tx.clone()))
                                            }
                                            _ => None,
                                        }
                                    })
                                };

                                if let Some((kind, tx)) = target {
                                    match kind {
                                        StreamKind::Http => {
                                            let params_val = incoming.params.unwrap_or(Value::Null);
                                            let parsed =
                                                serde_json::from_value::<PluginHttpStreamEvent>(
                                                    params_val,
                                                )
                                                .map_err(|e| {
                                                    PluginError::ProtocolError(format!(
                                                        "invalid http.chunk event payload: {e}"
                                                    ))
                                                });
                                            let _ =
                                                tx.send(StreamEventFrame::HttpChunk(parsed)).await;
                                        }
                                        StreamKind::Chat => {
                                            let _ = tx
                                                .send(StreamEventFrame::ChatChunk(Err(
                                                    PluginError::ProtocolError(
                                                        "unexpected http.chunk notification during chat.send"
                                                            .to_string(),
                                                    ),
                                                )))
                                                .await;
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }

                    // Response frame routed by numeric `id`.
                    let resp_id = incoming.id.as_ref().and_then(Value::as_u64);
                    let (matched_call, had_pending) = {
                        let mut state = worker.state.lock().await;
                        let call = resp_id.and_then(|id| state.pending.remove(&id));
                        if call.is_some() && state.active_stream_id == resp_id {
                            state.active_stream_id = None;
                        }
                        let has_waiters = !state.pending.is_empty();
                        (call, has_waiters)
                    };

                    match matched_call {
                        Some(PendingCall::Unary(tx)) => {
                            if let Some(err) = incoming.error {
                                let _ = tx.send(Err(PluginError::RpcError {
                                    code: err.code,
                                    message: err.message,
                                    data: err.data,
                                }));
                            } else {
                                let _ = tx.send(Ok(incoming.result.unwrap_or(Value::Null)));
                            }
                        }
                        Some(PendingCall::Stream { tx, .. }) => {
                            let frame = if let Some(err) = incoming.error {
                                StreamEventFrame::FinalResponse(Err(PluginError::RpcError {
                                    code: err.code,
                                    message: err.message,
                                    data: err.data,
                                }))
                            } else {
                                StreamEventFrame::FinalResponse(Ok(incoming.result))
                            };
                            let _ = tx.send(frame).await;
                        }
                        None => {
                            if had_pending {
                                handle_fatal_reader_error(
                                    &weak_pool,
                                    &worker,
                                    "mismatched JSON-RPC response id".to_string(),
                                )
                                .await;
                                return;
                            }
                            tracing::debug!(
                                plugin_id = %worker.plugin_id,
                                response_id = ?incoming.id,
                                "ignoring unsolicited JSON-RPC response from plugin"
                            );
                        }
                    }
                }
                Ok(None) => {
                    // EOF on stdout: worker exited cleanly (e.g. single-shot plugin) or died mid-flight.
                    worker.alive.store(false, Ordering::Release);
                    let _ = worker.stdin.lock().await.take();

                    let drained: Vec<PendingCall> = {
                        let mut state = worker.state.lock().await;
                        state.closed = true;
                        state.active_stream_id = None;
                        state.pending.drain().map(|(_, call)| call).collect()
                    };

                    let died_mid_flight = !drained.is_empty();
                    if let Some(pool) = weak_pool.upgrade() {
                        // Invalidate cached manifest only if the worker crashed/died mid-flight;
                        // clean exit after answering leaves cache valid until restart.
                        pool.remove_worker_if_matching(&worker, died_mid_flight)
                            .await;
                    }

                    if died_mid_flight {
                        let stderr_note = worker.stderr_snapshot(true).await;
                        let msg = if stderr_note.is_empty() {
                            "plugin exited before responding".to_string()
                        } else {
                            format!("plugin exited before responding (stderr: {stderr_note})")
                        };
                        {
                            let mut state = worker.state.lock().await;
                            if state.close_reason.is_none() {
                                state.close_reason = Some(msg.clone());
                            }
                        }
                        for call in drained {
                            match call {
                                PendingCall::Unary(tx) => {
                                    let _ = tx.send(Err(PluginError::ProtocolError(msg.clone())));
                                }
                                PendingCall::Stream { tx, .. } => {
                                    drop(tx);
                                }
                            }
                        }
                    }

                    let maybe_child = worker.child.lock().await.take();
                    if let Some(mut child) = maybe_child {
                        finish_child_async(&mut child).await;
                    }
                    return;
                }
                Err(e) => {
                    let reason = format!("failed reading plugin stdout: {e}");
                    handle_fatal_reader_error(&weak_pool, &worker, reason).await;
                    return;
                }
            }
        }
    });
}

async fn handle_fatal_reader_error(
    weak_pool: &Weak<PoolInner>,
    worker: &PluginWorker,
    reason: String,
) {
    let stderr_note = worker.stderr_snapshot(false).await;
    let full_reason = if stderr_note.is_empty() {
        reason
    } else {
        format!("{reason} (stderr: {stderr_note})")
    };

    if let Some(pool) = weak_pool.upgrade() {
        pool.terminate_and_evict(worker, true, Some(full_reason))
            .await;
    } else {
        worker.terminate(Some(full_reason)).await;
    }
}

/// Verifies `entry.enabled` and SHA-256 digest (via `spawn_blocking` so Tokio workers never
/// block on disk I/O), then launches the plugin child process with a strictly sanitized
/// environment (`env_clear()` + minimal allowlist).
async fn spawn_verified_plugin(
    entry: &PluginEntry,
) -> Result<(
    Child,
    ChildStdin,
    ChildStdout,
    Arc<Mutex<VecDeque<u8>>>,
    Arc<Notify>,
    Arc<AtomicBool>,
)> {
    if !entry.enabled {
        return Err(PluginError::Disabled(entry.id.clone()));
    }

    // Fail-closed SHA-256 (+ optional SHA256SUMS full-tree) verification offloaded to blocking pool.
    let entry_for_verify = entry.clone();
    tokio::task::spawn_blocking(move || verify_plugin_binary(&entry_for_verify))
        .await
        .map_err(|e| PluginError::SpawnFailed {
            plugin_id: entry.id.clone(),
            reason: format!("verification task failed: {e}"),
        })??;

    tracing::debug!(
        plugin_id = %entry.id,
        "spawning verified plugin worker with sanitized environment"
    );

    let mut cmd = Command::new(&entry.executable);
    cmd.args(&entry.args);
    cmd.env_clear();
    for key in ALLOWED_ENV_VARS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.env("PICA_PLUGIN_ID", &entry.id);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|e| PluginError::SpawnFailed {
        plugin_id: entry.id.clone(),
        reason: e.to_string(),
    })?;

    let stdin = child.stdin.take().ok_or_else(|| PluginError::SpawnFailed {
        plugin_id: entry.id.clone(),
        reason: "child stdin pipe unavailable".to_string(),
    })?;
    let stdout = child.stdout.take().ok_or_else(|| PluginError::SpawnFailed {
        plugin_id: entry.id.clone(),
        reason: "child stdout pipe unavailable".to_string(),
    })?;
    let stderr = child.stderr.take();

    // Drain stderr asynchronously into a bounded 4 KiB ring buffer to prevent pipe deadlocks.
    let stderr_ring = Arc::new(Mutex::new(VecDeque::with_capacity(
        MAX_STDERR_CAPTURE_BYTES,
    )));
    let stderr_done = Arc::new(Notify::new());
    let stderr_finished = Arc::new(AtomicBool::new(false));

    let ring_clone = Arc::clone(&stderr_ring);
    let done_clone = Arc::clone(&stderr_done);
    let finished_clone = Arc::clone(&stderr_finished);

    tokio::spawn(async move {
        if let Some(mut err_pipe) = stderr {
            let mut chunk = [0u8; 1024];
            loop {
                match err_pipe.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut ring = ring_clone.lock().await;
                        if n >= MAX_STDERR_CAPTURE_BYTES {
                            ring.clear();
                            ring.extend(&chunk[n - MAX_STDERR_CAPTURE_BYTES..n]);
                        } else {
                            let overflow =
                                (ring.len() + n).saturating_sub(MAX_STDERR_CAPTURE_BYTES);
                            for _ in 0..overflow {
                                ring.pop_front();
                            }
                            ring.extend(&chunk[..n]);
                        }
                    }
                }
            }
        }
        finished_clone.store(true, Ordering::Release);
        done_clone.notify_waiters();
    });

    Ok((
        child,
        stdin,
        stdout,
        stderr_ring,
        stderr_done,
        stderr_finished,
    ))
}

async fn finish_child_async(child: &mut Child) {
    // Allow a brief grace window for clean exit, then force-kill the process group asynchronously.
    if timeout(Duration::from_millis(250), child.wait())
        .await
        .is_err()
    {
        kill_child_async(child).await;
    }
}

/// Terminates the child and its entire Unix process group asynchronously (zero blocking
/// `std::process::Command` on Tokio workers, zero `unsafe`).
async fn kill_child_async(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.start_kill();
    let _ = timeout(Duration::from_millis(500), child.wait()).await;
}

/// Reads a single UTF-8 NDJSON line up to `max_bytes`, preventing unbounded allocations.
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            let s = String::from_utf8(buf)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            return Ok(Some(s));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("NDJSON line exceeded maximum length of {max_bytes} bytes"),
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            let s = String::from_utf8(buf)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            return Ok(Some(s));
        }
        let len = available.len();
        if buf.len() + len > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("NDJSON line exceeded maximum length of {max_bytes} bytes"),
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}
