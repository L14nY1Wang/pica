//! Comprehensive end-to-end performance benchmark suite for `pica-gateway`.
//!
//! Run in release mode:
//!   cargo run --release -p pica-gateway --example gateway_perf_bench
//!
//! Optional CLI flags:
//!   --filter <substring>   Run only suites whose name contains <substring>
//!   --json-out <path>      Write structured benchmark results as JSON

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query};
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use chrono::{Duration as ChronoDuration, Utc};
use futures_util::StreamExt;
use pica_core::{
    AppConfig, AppPaths, ClientKeySpec, EncryptedFileVault, GroupMember, LocalAuthManager,
    MemorySecretStore, ModelInfo, ProviderConfig, ProviderKind, ProxyMode, QuotaSignal,
    RedactConfig, RedactMode, RoutingGroup, RoutingStrategy, SecretStore, StickyMode, UsageDb,
    UsageRecord, WireProtocol,
};
use pica_gateway::{build_router, GatewayState};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::runtime::{Builder as RuntimeBuilder, Runtime};
use tokio::sync::{mpsc, Notify};
use tokio_stream::wrappers::ReceiverStream;

const LOCAL_KEY: &str = "pica-local-benchadmin0123456789abcdef012345";
const MOCK_OPENAI_KEY: &str = "sk-bench-openai-mock-key-0123456789";
const MOCK_GEMINI_KEY: &str = "bench-gemini-mock-key-0123456789";

#[derive(Debug, Clone, Serialize)]
struct BenchResult {
    suite: String,
    case: String,
    concurrency: usize,
    requests: u64,
    errors: u64,
    duration_secs: f64,
    rps: f64,
    avg_ms: f64,
    p50_ms: f64,
    p90_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    p999_ms: f64,
    max_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttft_p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttft_p95_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttft_p99_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    throughput_mb_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chunks_per_sec: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct MemorySample {
    label: String,
    rss_mb: f64,
}

#[derive(Debug, Serialize)]
struct FullReport {
    cpu_cores: usize,
    runtime_topology: String,
    timestamp_utc: String,
    memory_samples: Vec<MemorySample>,
    results: Vec<BenchResult>,
}

struct Runtimes {
    upstream: Runtime,
    gateway: Runtime,
    client: Runtime,
}

impl Runtimes {
    fn new() -> Self {
        let upstream = RuntimeBuilder::new_multi_thread()
            .worker_threads(2)
            .thread_name("bench-upstream")
            .enable_all()
            .build()
            .expect("upstream runtime");
        let gateway = RuntimeBuilder::new_multi_thread()
            .worker_threads(4)
            .thread_name("bench-gateway")
            .enable_all()
            .build()
            .expect("gateway runtime");
        let client = RuntimeBuilder::new_multi_thread()
            .worker_threads(4)
            .thread_name("bench-client")
            .enable_all()
            .build()
            .expect("client runtime");
        Self {
            upstream,
            gateway,
            client,
        }
    }
}

fn current_rss_mb() -> f64 {
    let pid = std::process::id().to_string();
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output();
    match out {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout);
            s.trim().parse::<f64>().unwrap_or(0.0) / 1024.0
        }
        Err(_) => 0.0,
    }
}

fn percentile_ns(sorted: &[u64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((pct / 100.0) * (sorted.len().saturating_sub(1) as f64)).round() as usize;
    sorted[idx.min(sorted.len() - 1)] as f64 / 1_000_000.0
}

fn build_client(concurrency: usize) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .tcp_nodelay(true)
        .pool_max_idle_per_host(concurrency.max(128))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("reqwest client")
}

fn model_info(id: &str) -> ModelInfo {
    ModelInfo {
        id: id.to_string(),
        display_name: id.to_string(),
        context_window: 128_000,
        max_output_tokens: 8_192,
        input_price_per_m: 2.5,
        output_price_per_m: 10.0,
        cached_input_price_per_m: 1.25,
        cache_write_price_per_m: 0.0,
        supports_vision: false,
        supports_reasoning: false,
        supports_tools: true,
        reasoning_levels: Vec::new(),
        enabled: true,
        upstream_id: None,
        user_modified: false,
    }
}

fn make_provider(
    id: &str,
    protocol: WireProtocol,
    base_url: &str,
    models: Vec<ModelInfo>,
) -> ProviderConfig {
    ProviderConfig {
        id: id.to_string(),
        name: id.to_string(),
        kind: ProviderKind::ApiKey,
        protocol,
        base_url: base_url.to_string(),
        models,
        key_refs: vec![format!("provider:{id}:default")],
        keys: Vec::new(),
        enabled: true,
        proxy: None,
        proxy_mode: ProxyMode::Direct,
        key_strategy: RoutingStrategy::default(),
        timeout_secs: Some(30),
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
        icon_url: None,
    }
}

fn off_redaction() -> RedactConfig {
    RedactConfig {
        enabled: false,
        mode: RedactMode::Off,
        ..RedactConfig::default()
    }
}

#[derive(Clone, Copy)]
enum StorageMode {
    InMemory,
    OnDiskRealistic,
}

struct GatewayInstance {
    _tmp: TempDir,
    state: Arc<GatewayState>,
    base_url: String,
    shutdown: Arc<Notify>,
    handle: tokio::task::JoinHandle<()>,
}

impl GatewayInstance {
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn stop(self, rt: &Runtime) {
        self.shutdown.notify_waiters();
        let _ = rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(3), self.handle).await;
        });
    }
}

fn start_gateway(
    rt: &Runtime,
    mut config: AppConfig,
    secrets_seed: &[(&str, &str)],
    storage: StorageMode,
) -> GatewayInstance {
    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::from_root(tmp.path().join("pica-home"));
    paths.ensure_dirs().expect("dirs");
    let home_dir = tmp.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home");
    let fake_home = tmp.path().join("fake-home");
    std::fs::create_dir_all(&fake_home).expect("fake-home");

    let secrets: Arc<dyn SecretStore> = match storage {
        StorageMode::InMemory => {
            let mem = Arc::new(MemorySecretStore::new());
            for (k, v) in secrets_seed {
                mem.set(k, v).expect("seed mem secret");
            }
            mem
        }
        StorageMode::OnDiskRealistic => {
            let vault = Arc::new(
                EncryptedFileVault::open_with_keyfile(paths.vault_file(), paths.vault_key_file())
                    .expect("encrypted vault"),
            );
            for (k, v) in secrets_seed {
                vault.set(k, v).expect("seed vault secret");
            }
            vault
        }
    };

    let db = match storage {
        StorageMode::InMemory => Arc::new(UsageDb::open_in_memory().expect("mem db")),
        StorageMode::OnDiskRealistic => Arc::new(UsageDb::open(&paths.usage_db()).expect("disk db")),
    };

    config.gateway.host = "127.0.0.1".to_string();
    config.gateway.port = 0;

    let auth = Arc::new(LocalAuthManager::from_key(LOCAL_KEY).expect("auth"));
    let state = GatewayState::new_custom(paths, home_dir, config, secrets, auth, db).expect("state");
    let state = Arc::new(
        Arc::into_inner(state)
            .expect("unique state")
            .with_local_home_dir(Some(fake_home)),
    );

    let shutdown = Arc::new(Notify::new());
    let shutdown_clone = Arc::clone(&shutdown);
    let state_clone = Arc::clone(&state);

    let (base_url, handle) = rt.block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind gw");
        let addr = listener.local_addr().expect("addr");
        state_clone.set_runtime_listener("127.0.0.1", addr.port());
        let app = build_router(state_clone);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    shutdown_clone.notified().await;
                })
                .await;
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    });

    GatewayInstance {
        _tmp: tmp,
        state,
        base_url,
        shutdown,
        handle,
    }
}

// ---------- Mock Upstreams ----------

struct MockUpstreams {
    openai_url: String,
    gemini_url: String,
    openai_tool_url: String,
    sse_fast_url: String,
    sse_slow_url: String,
    redact_echo_url: String,
    failover_429_url: String,
    failover_429_hits: Arc<AtomicUsize>,
}

#[derive(Deserialize)]
struct SseParams {
    #[serde(default = "default_chunks")]
    chunks: usize,
    #[serde(default)]
    delay_ms: u64,
}

fn default_chunks() -> usize {
    50
}

fn start_mock_upstreams(rt: &Runtime) -> MockUpstreams {
    let openai_resp_bytes = Bytes::from_static(
        br#"{"id":"chatcmpl-bench","object":"chat.completion","created":1700000000,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"Benchmark response ok."},"finish_reason":"stop"}],"usage":{"prompt_tokens":32,"completion_tokens":16,"total_tokens":48}}"#,
    );

    let openai_tool_resp_bytes = Bytes::from_static(
        br#"{"id":"chatcmpl-tool","object":"chat.completion","created":1700000000,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"Inspecting file now.","tool_calls":[{"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"src/main.rs\",\"offset\":0}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":64,"completion_tokens":32,"total_tokens":96}}"#,
    );

    let gemini_resp_bytes = Bytes::from_static(
        br#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Gemini benchmark response ok."}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":32,"candidatesTokenCount":16,"totalTokenCount":48}}"#,
    );

    // Pre-build 50 SSE chunks for zero-alloc fast SSE upstream.
    let mut fast_chunks: Vec<Bytes> = Vec::with_capacity(52);
    for i in 0..50usize {
        let line = format!(
            "data: {{\"id\":\"chatcmpl-sse\",\"model\":\"gpt-4o\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"tok{i:02} \"}},\"finish_reason\":null}}]}}\n\n"
        );
        fast_chunks.push(Bytes::from(line));
    }
    fast_chunks.push(Bytes::from_static(
        b"data: {\"id\":\"chatcmpl-sse\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":32,\"completion_tokens\":50,\"total_tokens\":82}}\n\n",
    ));
    fast_chunks.push(Bytes::from_static(b"data: [DONE]\n\n"));
    let fast_chunks = Arc::new(fast_chunks);

    let failover_429_hits = Arc::new(AtomicUsize::new(0));
    let f_hits = Arc::clone(&failover_429_hits);

    let (
        openai_url,
        gemini_url,
        openai_tool_url,
        sse_fast_url,
        sse_slow_url,
        redact_echo_url,
        failover_429_url,
    ) = rt.block_on(async move {
        // 1. Fast OpenAI non-stream mock
        let b1 = openai_resp_bytes.clone();
        let openai_router = Router::new().route(
            "/v1/chat/completions",
            post(move |_body: Bytes| {
                let b = b1.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(b))
                        .unwrap()
                }
            }),
        );
        let openai_url = bind_mock(openai_router).await;

        // 2. OpenAI tool-call mock
        let b2 = openai_tool_resp_bytes.clone();
        let openai_tool_router = Router::new().route(
            "/v1/chat/completions",
            post(move |_body: Bytes| {
                let b = b2.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(b))
                        .unwrap()
                }
            }),
        );
        let openai_tool_url = bind_mock(openai_tool_router).await;

        // 3. Fast Gemini non-stream mock
        let b3 = gemini_resp_bytes.clone();
        let gemini_router = Router::new().route(
            "/v1beta/models/{*rest}",
            post(move |Path(_rest): Path<String>, _body: Bytes| {
                let b = b3.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(b))
                        .unwrap()
                }
            }),
        );
        let gemini_url = bind_mock(gemini_router).await;

        // 4. Fast OpenAI SSE mock (50 chunks streamed as individual frames, 0ms delay)
        let fc = Arc::clone(&fast_chunks);
        let sse_fast_router = Router::new().route(
            "/v1/chat/completions",
            post(move |_body: Bytes| {
                let chunks = Arc::clone(&fc);
                async move {
                    let stream = futures_util::stream::iter(
                        (0..chunks.len()).map(move |i| Ok::<Bytes, std::io::Error>(chunks[i].clone())),
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(stream))
                        .unwrap()
                }
            }),
        );
        let sse_fast_url = bind_mock(sse_fast_router).await;

        // 5. Configurable paced SSE mock (e.g. 20 chunks * 10ms for high-concurrency long streams)
        let sse_slow_router = Router::new().route(
            "/v1/chat/completions",
            post(move |Query(p): Query<SseParams>, _body: Bytes| async move {
                let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
                let chunks = p.chunks;
                let delay = Duration::from_millis(p.delay_ms);
                tokio::spawn(async move {
                    for i in 0..chunks {
                        if !delay.is_zero() && i > 0 {
                            tokio::time::sleep(delay).await;
                        }
                        let frame = format!(
                            "data: {{\"id\":\"chatcmpl-slow\",\"model\":\"gpt-4o\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"w{i} \"}},\"finish_reason\":null}}]}}\n\n"
                        );
                        if tx.send(Ok(Bytes::from(frame))).await.is_err() {
                            return;
                        }
                    }
                    let _ = tx
                        .send(Ok(Bytes::from_static(
                            b"data: {\"id\":\"chatcmpl-slow\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":20,\"total_tokens\":40}}\n\n",
                        )))
                        .await;
                    let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(ReceiverStream::new(rx)))
                    .unwrap()
            }),
        );
        let sse_slow_url = bind_mock(sse_slow_router).await;

        // 6. Redaction Echo mock (extracts first `{{PICA_...}}` placeholder and echoes it back,
        //    splitting it across 3 SSE chunks when streaming so StreamRestorer boundary logic runs)
        let redact_echo_router = Router::new().route(
            "/v1/chat/completions",
            post(move |body: Bytes| async move {
                let text = String::from_utf8_lossy(&body);
                let is_stream = text.contains("\"stream\":true");
                let placeholder = extract_first_placeholder(&text)
                    .unwrap_or_else(|| "no-placeholder".to_string());
                if is_stream {
                    let bytes = placeholder.as_bytes();
                    let p1 = String::from_utf8_lossy(&bytes[..bytes.len().min(6)]).into_owned();
                    let p2 = if bytes.len() > 6 {
                        String::from_utf8_lossy(&bytes[6..bytes.len().min(14)]).into_owned()
                    } else {
                        String::new()
                    };
                    let p3 = if bytes.len() > 14 {
                        String::from_utf8_lossy(&bytes[14..]).into_owned()
                    } else {
                        String::new()
                    };
                    let mut frames: Vec<Result<Bytes, std::io::Error>> = Vec::with_capacity(55);
                    frames.push(Ok(Bytes::from(format!(
                        "data: {{\"id\":\"chatcmpl-red\",\"model\":\"gpt-4o\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"Restored key: {}\"}},\"finish_reason\":null}}]}}\n\n",
                        p1
                    ))));
                    frames.push(Ok(Bytes::from(format!(
                        "data: {{\"id\":\"chatcmpl-red\",\"model\":\"gpt-4o\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{}\"}},\"finish_reason\":null}}]}}\n\n",
                        p2
                    ))));
                    frames.push(Ok(Bytes::from(format!(
                        "data: {{\"id\":\"chatcmpl-red\",\"model\":\"gpt-4o\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{} \"}},\"finish_reason\":null}}]}}\n\n",
                        p3
                    ))));
                    for i in 0..47usize {
                        frames.push(Ok(Bytes::from(format!(
                            "data: {{\"id\":\"chatcmpl-red\",\"model\":\"gpt-4o\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"t{i:02} \"}},\"finish_reason\":null}}]}}\n\n"
                        ))));
                    }
                    frames.push(Ok(Bytes::from_static(
                        b"data: {\"id\":\"chatcmpl-red\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":40,\"completion_tokens\":50,\"total_tokens\":90}}\n\n",
                    )));
                    frames.push(Ok(Bytes::from_static(b"data: [DONE]\n\n")));
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(futures_util::stream::iter(frames)))
                        .unwrap();
                }
                let payload = json!({
                    "id": "chatcmpl-red",
                    "object": "chat.completion",
                    "created": 1700000000,
                    "model": "gpt-4o",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": format!("Echo: {placeholder}") },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 40, "completion_tokens": 16, "total_tokens": 56 }
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                    .unwrap()
            }),
        );
        let redact_echo_url = bind_mock(redact_echo_router).await;

        // 7. Always-429 Failover mock (with Retry-After and ratelimit headers)
        let f_router = Router::new().route(
            "/v1/chat/completions",
            post(move |_body: Bytes| {
                let hits = Arc::clone(&f_hits);
                async move {
                    hits.fetch_add(1, Ordering::Relaxed);
                    Response::builder()
                        .status(StatusCode::TOO_MANY_REQUESTS)
                        .header("retry-after", "60")
                        .header("x-ratelimit-remaining-requests", "0")
                        .header("x-ratelimit-limit-requests", "100")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(&b"{\"error\":{\"message\":\"rate limited\"}}"[..]))
                        .unwrap()
                }
            }),
        );
        let failover_429_url = bind_mock(f_router).await;

        (
            openai_url,
            gemini_url,
            openai_tool_url,
            sse_fast_url,
            sse_slow_url,
            redact_echo_url,
            failover_429_url,
        )
    });

    MockUpstreams {
        openai_url,
        gemini_url,
        openai_tool_url,
        sse_fast_url,
        sse_slow_url,
        redact_echo_url,
        failover_429_url,
        failover_429_hits,
    }
}

fn extract_first_placeholder(s: &str) -> Option<String> {
    let start = s.find("{{PICA_")?;
    let rest = &s[start..];
    let end = rest.find("}}")?;
    Some(rest[..end + 2].to_string())
}

async fn bind_mock(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("mock addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://127.0.0.1:{}", addr.port())
}

// ---------- Generic Benchmark Runners ----------

#[derive(Clone)]
struct HttpSpec {
    method: reqwest::Method,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<Bytes>,
    expected_status: u16,
    verify_contains: Option<String>,
    verify_not_contains: Option<String>,
}

fn run_http_bench(
    rt: &Runtime,
    suite: &str,
    case: &str,
    spec: HttpSpec,
    concurrency: usize,
    warmup_reqs: usize,
    duration: Duration,
    note: Option<String>,
) -> BenchResult {
    rt.block_on(async move {
        let client = build_client(concurrency);

        // 1. Single semantic sanity check
        {
            let mut rb = client.request(spec.method.clone(), &spec.url);
            for (k, v) in &spec.headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            if let Some(ref b) = spec.body {
                rb = rb.body(b.clone());
            }
            let resp = rb
                .send()
                .await
                .unwrap_or_else(|e| panic!("[{suite}/{case}] sanity request failed: {e}"));
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            assert_eq!(
                status, spec.expected_status,
                "[{suite}/{case}] sanity status mismatch: got {status}, body={body}"
            );
            if let Some(ref needle) = spec.verify_contains {
                assert!(
                    body.contains(needle),
                    "[{suite}/{case}] sanity body missing '{needle}': {body}"
                );
            }
            if let Some(ref forbidden) = spec.verify_not_contains {
                assert!(
                    !body.contains(forbidden),
                    "[{suite}/{case}] sanity body unexpectedly contains '{forbidden}': {body}"
                );
            }
        }

        // 2. Warmup
        let warm_per_worker = (warmup_reqs / concurrency.max(1)).max(1);
        let mut warm_handles = Vec::with_capacity(concurrency);
        for _ in 0..concurrency {
            let c = client.clone();
            let sp = spec.clone();
            warm_handles.push(tokio::spawn(async move {
                for _ in 0..warm_per_worker {
                    let mut rb = c.request(sp.method.clone(), &sp.url);
                    for (k, v) in &sp.headers {
                        rb = rb.header(k.as_str(), v.as_str());
                    }
                    if let Some(ref b) = sp.body {
                        rb = rb.body(b.clone());
                    }
                    if let Ok(r) = rb.send().await {
                        let _ = r.bytes().await;
                    }
                }
            }));
        }
        for h in warm_handles {
            let _ = h.await;
        }

        // 3. Timed measurement
        let stop = Arc::new(AtomicBool::new(false));
        let stop_timer = Arc::clone(&stop);
        tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            stop_timer.store(true, Ordering::Relaxed);
        });

        let bench_start = Instant::now();
        let mut handles = Vec::with_capacity(concurrency);
        for _ in 0..concurrency {
            let c = client.clone();
            let sp = spec.clone();
            let st = Arc::clone(&stop);
            handles.push(tokio::spawn(async move {
                let mut lats: Vec<u64> = Vec::with_capacity(2048);
                let mut errs: u64 = 0;
                let mut total_bytes: u64 = 0;
                let req_bytes = sp.body.as_ref().map_or(0, |b| b.len() as u64);
                while !st.load(Ordering::Relaxed) {
                    let t0 = Instant::now();
                    let mut rb = c.request(sp.method.clone(), &sp.url);
                    for (k, v) in &sp.headers {
                        rb = rb.header(k.as_str(), v.as_str());
                    }
                    if let Some(ref b) = sp.body {
                        rb = rb.body(b.clone());
                    }
                    match rb.send().await {
                        Ok(resp) => {
                            let ok_status = resp.status().as_u16() == sp.expected_status;
                            match resp.bytes().await {
                                Ok(bytes) if ok_status => {
                                    total_bytes += req_bytes + bytes.len() as u64;
                                    lats.push(t0.elapsed().as_nanos() as u64);
                                }
                                _ => errs += 1,
                            }
                        }
                        Err(_) => errs += 1,
                    }
                }
                (lats, errs, total_bytes)
            }));
        }

        let mut all_lats: Vec<u64> = Vec::new();
        let mut total_errs: u64 = 0;
        let mut total_bytes: u64 = 0;
        for h in handles {
            let (lats, errs, bytes) = h.await.expect("worker join");
            all_lats.extend(lats);
            total_errs += errs;
            total_bytes += bytes;
        }
        let elapsed = bench_start.elapsed().as_secs_f64();

        all_lats.sort_unstable();
        let count = all_lats.len() as u64;
        let avg_ms = if count > 0 {
            (all_lats.iter().map(|&v| v as u128).sum::<u128>() as f64 / count as f64) / 1_000_000.0
        } else {
            0.0
        };
        let mb_s = if total_bytes > 0 && elapsed > 0.0 {
            Some((total_bytes as f64 / (1024.0 * 1024.0)) / elapsed)
        } else {
            None
        };

        let res = BenchResult {
            suite: suite.to_string(),
            case: case.to_string(),
            concurrency,
            requests: count,
            errors: total_errs,
            duration_secs: elapsed,
            rps: count as f64 / elapsed.max(1e-9),
            avg_ms,
            p50_ms: percentile_ns(&all_lats, 50.0),
            p90_ms: percentile_ns(&all_lats, 90.0),
            p95_ms: percentile_ns(&all_lats, 95.0),
            p99_ms: percentile_ns(&all_lats, 99.0),
            p999_ms: percentile_ns(&all_lats, 99.9),
            max_ms: percentile_ns(&all_lats, 100.0),
            ttft_p50_ms: None,
            ttft_p95_ms: None,
            ttft_p99_ms: None,
            throughput_mb_s: mb_s,
            chunks_per_sec: None,
            note,
        };
        print_result(&res);
        res
    })
}

fn run_http_bench_dynamic<F>(
    rt: &Runtime,
    suite: &str,
    case: &str,
    concurrency: usize,
    warmup_reqs: usize,
    duration: Duration,
    note: Option<String>,
    make_spec: F,
) -> BenchResult
where
    F: Fn(usize, u64) -> HttpSpec + Send + Sync + 'static,
{
    let make_spec = Arc::new(make_spec);
    rt.block_on(async move {
        let client = build_client(concurrency);

        // Sanity
        {
            let sp = make_spec(0, 0);
            let mut rb = client.request(sp.method.clone(), &sp.url);
            for (k, v) in &sp.headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            if let Some(ref b) = sp.body {
                rb = rb.body(b.clone());
            }
            let resp = rb
                .send()
                .await
                .unwrap_or_else(|e| panic!("[{suite}/{case}] sanity request failed: {e}"));
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            assert_eq!(
                status, sp.expected_status,
                "[{suite}/{case}] sanity status mismatch: got {status}, body={body}"
            );
            if let Some(ref needle) = sp.verify_contains {
                assert!(body.contains(needle), "[{suite}/{case}] missing '{needle}': {body}");
            }
        }

        // Warmup
        let warm_per_worker = (warmup_reqs / concurrency.max(1)).max(1);
        let mut wh = Vec::with_capacity(concurrency);
        for wid in 0..concurrency {
            let c = client.clone();
            let f = Arc::clone(&make_spec);
            wh.push(tokio::spawn(async move {
                for i in 0..warm_per_worker {
                    let sp = f(wid, i as u64);
                    let mut rb = c.request(sp.method.clone(), &sp.url);
                    for (k, v) in &sp.headers {
                        rb = rb.header(k.as_str(), v.as_str());
                    }
                    if let Some(ref b) = sp.body {
                        rb = rb.body(b.clone());
                    }
                    if let Ok(r) = rb.send().await {
                        let _ = r.bytes().await;
                    }
                }
            }));
        }
        for h in wh {
            let _ = h.await;
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_timer = Arc::clone(&stop);
        tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            stop_timer.store(true, Ordering::Relaxed);
        });

        let bench_start = Instant::now();
        let mut handles = Vec::with_capacity(concurrency);
        for wid in 0..concurrency {
            let c = client.clone();
            let f = Arc::clone(&make_spec);
            let st = Arc::clone(&stop);
            handles.push(tokio::spawn(async move {
                let mut lats: Vec<u64> = Vec::with_capacity(1024);
                let mut errs: u64 = 0;
                let mut seq: u64 = 1000;
                while !st.load(Ordering::Relaxed) {
                    seq += 1;
                    let sp = f(wid, seq);
                    let t0 = Instant::now();
                    let mut rb = c.request(sp.method.clone(), &sp.url);
                    for (k, v) in &sp.headers {
                        rb = rb.header(k.as_str(), v.as_str());
                    }
                    if let Some(ref b) = sp.body {
                        rb = rb.body(b.clone());
                    }
                    match rb.send().await {
                        Ok(resp) => {
                            let ok_status = resp.status().as_u16() == sp.expected_status;
                            match resp.bytes().await {
                                Ok(_) if ok_status => lats.push(t0.elapsed().as_nanos() as u64),
                                _ => errs += 1,
                            }
                        }
                        Err(_) => errs += 1,
                    }
                }
                (lats, errs)
            }));
        }

        let mut all_lats = Vec::new();
        let mut total_errs = 0;
        for h in handles {
            let (l, e) = h.await.expect("join");
            all_lats.extend(l);
            total_errs += e;
        }
        let elapsed = bench_start.elapsed().as_secs_f64();
        all_lats.sort_unstable();
        let count = all_lats.len() as u64;
        let avg_ms = if count > 0 {
            (all_lats.iter().map(|&v| v as u128).sum::<u128>() as f64 / count as f64) / 1_000_000.0
        } else {
            0.0
        };
        let res = BenchResult {
            suite: suite.to_string(),
            case: case.to_string(),
            concurrency,
            requests: count,
            errors: total_errs,
            duration_secs: elapsed,
            rps: count as f64 / elapsed.max(1e-9),
            avg_ms,
            p50_ms: percentile_ns(&all_lats, 50.0),
            p90_ms: percentile_ns(&all_lats, 90.0),
            p95_ms: percentile_ns(&all_lats, 95.0),
            p99_ms: percentile_ns(&all_lats, 99.0),
            p999_ms: percentile_ns(&all_lats, 99.9),
            max_ms: percentile_ns(&all_lats, 100.0),
            ttft_p50_ms: None,
            ttft_p95_ms: None,
            ttft_p99_ms: None,
            throughput_mb_s: None,
            chunks_per_sec: None,
            note,
        };
        print_result(&res);
        res
    })
}

fn run_sse_bench(
    rt: &Runtime,
    suite: &str,
    case: &str,
    spec: HttpSpec,
    concurrency: usize,
    warmup_reqs: usize,
    duration: Duration,
    expected_events_per_stream: u64,
    note: Option<String>,
) -> BenchResult {
    rt.block_on(async move {
        let client = build_client(concurrency);

        // Sanity check full SSE stream payload
        {
            let mut rb = client.request(spec.method.clone(), &spec.url);
            for (k, v) in &spec.headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            if let Some(ref b) = spec.body {
                rb = rb.body(b.clone());
            }
            let resp = rb
                .send()
                .await
                .unwrap_or_else(|e| panic!("[{suite}/{case}] SSE sanity failed: {e}"));
            assert_eq!(resp.status().as_u16(), spec.expected_status);
            let full = resp.text().await.expect("sse text");
            if let Some(ref needle) = spec.verify_contains {
                assert!(
                    full.contains(needle),
                    "[{suite}/{case}] SSE sanity missing '{needle}': {}",
                    &full[..full.len().min(500)]
                );
            }
            if let Some(ref forbidden) = spec.verify_not_contains {
                assert!(
                    !full.contains(forbidden),
                    "[{suite}/{case}] SSE sanity unexpectedly contains '{forbidden}': {}",
                    &full[..full.len().min(500)]
                );
            }
        }

        // Warmup
        let warm_per_worker = (warmup_reqs / concurrency.max(1)).max(1);
        let mut wh = Vec::with_capacity(concurrency);
        for _ in 0..concurrency {
            let c = client.clone();
            let sp = spec.clone();
            wh.push(tokio::spawn(async move {
                for _ in 0..warm_per_worker {
                    let mut rb = c.request(sp.method.clone(), &sp.url);
                    for (k, v) in &sp.headers {
                        rb = rb.header(k.as_str(), v.as_str());
                    }
                    if let Some(ref b) = sp.body {
                        rb = rb.body(b.clone());
                    }
                    if let Ok(r) = rb.send().await {
                        let mut s = r.bytes_stream();
                        while let Some(Ok(_)) = s.next().await {}
                    }
                }
            }));
        }
        for h in wh {
            let _ = h.await;
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_timer = Arc::clone(&stop);
        tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            stop_timer.store(true, Ordering::Relaxed);
        });

        let bench_start = Instant::now();
        let mut handles = Vec::with_capacity(concurrency);
        for _ in 0..concurrency {
            let c = client.clone();
            let sp = spec.clone();
            let st = Arc::clone(&stop);
            handles.push(tokio::spawn(async move {
                let mut total_lats: Vec<u64> = Vec::with_capacity(512);
                let mut ttft_lats: Vec<u64> = Vec::with_capacity(512);
                let mut errs: u64 = 0;
                let mut total_bytes: u64 = 0;
                while !st.load(Ordering::Relaxed) {
                    let t0 = Instant::now();
                    let mut rb = c.request(sp.method.clone(), &sp.url);
                    for (k, v) in &sp.headers {
                        rb = rb.header(k.as_str(), v.as_str());
                    }
                    if let Some(ref b) = sp.body {
                        rb = rb.body(b.clone());
                    }
                    match rb.send().await {
                        Ok(resp) if resp.status().as_u16() == sp.expected_status => {
                            let mut stream = resp.bytes_stream();
                            let mut first_chunk_ns: Option<u64> = None;
                            let mut failed = false;
                            let mut stream_bytes: u64 = 0;
                            while let Some(item) = stream.next().await {
                                match item {
                                    Ok(chunk) => {
                                        if first_chunk_ns.is_none() && !chunk.is_empty() {
                                            first_chunk_ns = Some(t0.elapsed().as_nanos() as u64);
                                        }
                                        stream_bytes += chunk.len() as u64;
                                    }
                                    Err(_) => {
                                        failed = true;
                                        break;
                                    }
                                }
                            }
                            if failed || first_chunk_ns.is_none() {
                                errs += 1;
                            } else {
                                total_bytes += stream_bytes;
                                ttft_lats.push(first_chunk_ns.unwrap());
                                total_lats.push(t0.elapsed().as_nanos() as u64);
                            }
                        }
                        _ => errs += 1,
                    }
                }
                (total_lats, ttft_lats, errs, total_bytes)
            }));
        }

        let mut all_lats = Vec::new();
        let mut all_ttft = Vec::new();
        let mut total_errs = 0;
        let mut total_bytes = 0;
        for h in handles {
            let (l, t, e, b) = h.await.expect("join");
            all_lats.extend(l);
            all_ttft.extend(t);
            total_errs += e;
            total_bytes += b;
        }
        let elapsed = bench_start.elapsed().as_secs_f64();
        all_lats.sort_unstable();
        all_ttft.sort_unstable();
        let count = all_lats.len() as u64;
        let avg_ms = if count > 0 {
            (all_lats.iter().map(|&v| v as u128).sum::<u128>() as f64 / count as f64) / 1_000_000.0
        } else {
            0.0
        };
        let res = BenchResult {
            suite: suite.to_string(),
            case: case.to_string(),
            concurrency,
            requests: count,
            errors: total_errs,
            duration_secs: elapsed,
            rps: count as f64 / elapsed.max(1e-9),
            avg_ms,
            p50_ms: percentile_ns(&all_lats, 50.0),
            p90_ms: percentile_ns(&all_lats, 90.0),
            p95_ms: percentile_ns(&all_lats, 95.0),
            p99_ms: percentile_ns(&all_lats, 99.0),
            p999_ms: percentile_ns(&all_lats, 99.9),
            max_ms: percentile_ns(&all_lats, 100.0),
            ttft_p50_ms: Some(percentile_ns(&all_ttft, 50.0)),
            ttft_p95_ms: Some(percentile_ns(&all_ttft, 95.0)),
            ttft_p99_ms: Some(percentile_ns(&all_ttft, 99.0)),
            throughput_mb_s: Some((total_bytes as f64 / (1024.0 * 1024.0)) / elapsed.max(1e-9)),
            chunks_per_sec: Some((count * expected_events_per_stream) as f64 / elapsed.max(1e-9)),
            note,
        };
        print_result(&res);
        res
    })
}

fn print_result(r: &BenchResult) {
    let extra = match (r.ttft_p50_ms, r.ttft_p99_ms, r.chunks_per_sec, r.throughput_mb_s) {
        (Some(t50), Some(t99), Some(cps), Some(mbs)) => format!(
            " | TTFT p50={t50:.2}ms p99={t99:.2}ms | {cps:.0} ev/s | {mbs:.1} MB/s"
        ),
        (None, None, None, Some(mbs)) if mbs >= 1.0 => format!(" | {mbs:.1} MB/s"),
        _ => String::new(),
    };
    let note_str = r
        .note
        .as_deref()
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    println!(
        "  [{:<40}] C={:<3} | {:>7.1} req/s | p50={:>6.2}ms p95={:>6.2}ms p99={:>6.2}ms max={:>6.2}ms | ok={} err={}{}{}",
        r.case,
        r.concurrency,
        r.rps,
        r.p50_ms,
        r.p95_ms,
        r.p99_ms,
        r.max_ms,
        r.requests,
        r.errors,
        extra,
        note_str
    );
}

fn openai_body(model: &str, content: &str, stream: bool) -> Bytes {
    Bytes::from(
        serde_json::to_vec(&json!({
            "model": model,
            "stream": stream,
            "messages": [
                { "role": "system", "content": "You are a concise coding assistant." },
                { "role": "user", "content": content }
            ]
        }))
        .unwrap(),
    )
}

fn anthropic_body(model: &str, content: &str, stream: bool) -> Bytes {
    Bytes::from(
        serde_json::to_vec(&json!({
            "model": model,
            "max_tokens": 256,
            "stream": stream,
            "system": "You are a concise coding assistant.",
            "messages": [
                { "role": "user", "content": content }
            ]
        }))
        .unwrap(),
    )
}

fn gemini_body(content: &str) -> Bytes {
    Bytes::from(
        serde_json::to_vec(&json!({
            "systemInstruction": { "parts": [{ "text": "You are a concise coding assistant." }] },
            "contents": [
                { "role": "user", "parts": [{ "text": content }] }
            ]
        }))
        .unwrap(),
    )
}

fn responses_body(model: &str, content: &str) -> Bytes {
    Bytes::from(
        serde_json::to_vec(&json!({
            "model": model,
            "instructions": "You are a concise coding assistant.",
            "input": content
        }))
        .unwrap(),
    )
}

fn auth_bearer_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("authorization".to_string(), format!("Bearer {token}")),
        ("content-type".to_string(), "application/json".to_string()),
    ]
}

fn seed_usage_records(db: &UsageDb, count: usize, client_key_id: Option<&str>) -> Duration {
    let t0 = Instant::now();
    let now = Utc::now();
    for i in 0..count {
        let rec = UsageRecord {
            id: format!("seed_{i:06}"),
            ts: now - ChronoDuration::seconds((i as i64) * 5),
            client_key_id: client_key_id.map(str::to_string),
            provider_id: if i % 2 == 0 { "openai" } else { "gemini" }.to_string(),
            model_id: if i % 2 == 0 {
                "gpt-4o"
            } else {
                "gemini-2.5-flash"
            }
            .to_string(),
            group_id: Some("bench-group".to_string()),
            protocol: "openai_chat".to_string(),
            status_code: 200,
            input_tokens: 120,
            output_tokens: 60,
            cache_read_tokens: 20,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.0005,
            latency_ms: 42,
            ttft_ms: Some(12),
            redacted_count: 0,
            streamed: i % 3 == 0,
            error_kind: None,
            agent_id: Some("claude-code".to_string()),
            source: Some("gateway".to_string()),
        };
        db.record_request(&rec).expect("seed usage");
    }
    t0.elapsed()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut filter: Option<String> = None;
    let mut json_out: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--filter" if i + 1 < args.len() => {
                filter = Some(args[i + 1].to_lowercase());
                i += 2;
            }
            "--json-out" if i + 1 < args.len() => {
                json_out = Some(args[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }

    let should_run = |name: &str| -> bool {
        match &filter {
            None => true,
            Some(f) => name.to_lowercase().contains(f),
        }
    };

    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    println!("==========================================================================");
    println!("  PICA GATEWAY PERFORMANCE BENCHMARK SUITE (RELEASE)");
    println!("  CPU cores: {cpu_cores} | Topology: upstream(2T) + gateway(4T) + client(4T)");
    println!("==========================================================================");

    let rts = Runtimes::new();
    let mocks = start_mock_upstreams(&rts.upstream);
    let mut results: Vec<BenchResult> = Vec::new();
    let mut memory_samples: Vec<MemorySample> = Vec::new();
    let mut record_mem = |label: &str| {
        let rss = current_rss_mb();
        println!("  [MEM] {label}: RSS = {rss:.2} MB");
        memory_samples.push(MemorySample {
            label: label.to_string(),
            rss_mb: rss,
        });
    };

    record_mem("baseline_before_suites");

    // =========================================================================
    // SUITE 1: Framework, Middleware, Static Assets & Auth Token Scaling
    // =========================================================================
    if should_run("suite1") {
        println!("\n=== Suite 1: Framework, Middleware, /v1/models & Auth Scaling ===");
        let mut cfg = AppConfig::default();
        cfg.redaction = off_redaction();
        for p in 0..10 {
            let models: Vec<ModelInfo> = (0..5)
                .map(|m| model_info(&format!("model-{p}-{m}")))
                .collect();
            cfg.upsert_provider(make_provider(
                &format!("prov-{p}"),
                WireProtocol::OpenAiChat,
                &mocks.openai_url,
                models,
            ));
        }
        let gw = start_gateway(&rts.gateway, cfg, &[], StorageMode::InMemory);

        for c in [1, 16, 64, 128] {
            results.push(run_http_bench(
                &rts.client,
                "suite1_framework",
                "GET /api/health (unauth)",
                HttpSpec {
                    method: reqwest::Method::GET,
                    url: gw.url("/api/health"),
                    headers: vec![],
                    body: None,
                    expected_status: 200,
                    verify_contains: Some("\"ok\":true".to_string()),
                    verify_not_contains: None,
                },
                c,
                200,
                Duration::from_secs(2),
                None,
            ));
        }

        for c in [1, 16, 64] {
            results.push(run_http_bench(
                &rts.client,
                "suite1_framework",
                "GET /v1/models (50 models, admin auth)",
                HttpSpec {
                    method: reqwest::Method::GET,
                    url: gw.url("/v1/models"),
                    headers: vec![("authorization".into(), format!("Bearer {LOCAL_KEY}"))],
                    body: None,
                    expected_status: 200,
                    verify_contains: Some("prov-9/model-9-4".to_string()),
                    verify_not_contains: None,
                },
                c,
                150,
                Duration::from_secs(2),
                None,
            ));
        }

        for c in [16, 64] {
            results.push(run_http_bench(
                &rts.client,
                "suite1_framework",
                "GET / (embedded Web Console HTML)",
                HttpSpec {
                    method: reqwest::Method::GET,
                    url: gw.url("/"),
                    headers: vec![],
                    body: None,
                    expected_status: 200,
                    verify_contains: Some("<!doctype html>".to_string()),
                    verify_not_contains: None,
                },
                c,
                100,
                Duration::from_secs(2),
                None,
            ));
        }
        gw.stop(&rts.gateway);

        // 1c. ClientKey O(N) scan scaling (1 vs 50 vs 200 keys, hitting the LAST key)
        for key_count in [1usize, 50, 200] {
            let mut cfg_k = AppConfig::default();
            cfg_k.redaction = off_redaction();
            let auth_tmp = LocalAuthManager::from_key(LOCAL_KEY).unwrap();
            let mut last_raw = String::new();
            for idx in 0..key_count {
                let (raw, ck) = auth_tmp.issue_scoped_client_key(ClientKeySpec {
                    name: format!("key-{idx}"),
                    ..ClientKeySpec::default()
                });
                last_raw = raw.to_string();
                cfg_k.upsert_client_key(ck);
            }
            cfg_k.upsert_provider(make_provider(
                "openai",
                WireProtocol::OpenAiChat,
                &mocks.openai_url,
                vec![model_info("gpt-4o")],
            ));
            let gw_k = start_gateway(&rts.gateway, cfg_k, &[], StorageMode::InMemory);
            results.push(run_http_bench(
                &rts.client,
                "suite1_auth_scaling",
                &format!("Auth ClientKey scan ({key_count} keys, last hit)"),
                HttpSpec {
                    method: reqwest::Method::GET,
                    url: gw_k.url("/v1/models"),
                    headers: vec![("authorization".into(), format!("Bearer {last_raw}"))],
                    body: None,
                    expected_status: 200,
                    verify_contains: Some("gpt-4o".to_string()),
                    verify_not_contains: None,
                },
                32,
                150,
                Duration::from_secs(2),
                None,
            ));
            gw_k.stop(&rts.gateway);
        }
    }

    // =========================================================================
    // SUITE 2: Non-Streaming Proxy Overhead (Direct vs In-Memory vs On-Disk)
    // =========================================================================
    if should_run("suite2") {
        println!("\n=== Suite 2: Non-Streaming Proxy End-to-End & Storage Impact ===");
        let req_body = openai_body("openai/gpt-4o", "Write hello world in Rust.", false);

        // 2a. Direct mock baseline
        for c in [1, 16, 64, 128] {
            results.push(run_http_bench(
                &rts.client,
                "suite2_proxy_baseline",
                "Direct -> Mock OpenAI (no gateway)",
                HttpSpec {
                    method: reqwest::Method::POST,
                    url: format!("{}/v1/chat/completions", mocks.openai_url),
                    headers: auth_bearer_headers(MOCK_OPENAI_KEY),
                    body: Some(req_body.clone()),
                    expected_status: 200,
                    verify_contains: Some("Benchmark response ok.".to_string()),
                    verify_not_contains: None,
                },
                c,
                200,
                Duration::from_secs(2),
                None,
            ));
        }

        // 2b. Gateway with In-Memory SQLite + MemorySecretStore (Redaction OFF)
        {
            let mut cfg = AppConfig::default();
            cfg.redaction = off_redaction();
            cfg.upsert_provider(make_provider(
                "openai",
                WireProtocol::OpenAiChat,
                &mocks.openai_url,
                vec![model_info("gpt-4o")],
            ));
            let gw = start_gateway(
                &rts.gateway,
                cfg,
                &[("provider:openai:default", MOCK_OPENAI_KEY)],
                StorageMode::InMemory,
            );
            for c in [1, 16, 64, 128] {
                results.push(run_http_bench(
                    &rts.client,
                    "suite2_proxy_inmem",
                    "Gateway InMem (MemDB+MemSecret, Redact=OFF)",
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw.url("/v1/chat/completions"),
                        headers: auth_bearer_headers(LOCAL_KEY),
                        body: Some(req_body.clone()),
                        expected_status: 200,
                        verify_contains: Some("Benchmark response ok.".to_string()),
                        verify_not_contains: None,
                    },
                    c,
                    200,
                    Duration::from_secs(2),
                    None,
                ));
            }
            gw.stop(&rts.gateway);
        }

        // 2c. Gateway with On-Disk WAL SQLite + EncryptedFileVault (Redaction OFF)
        {
            let mut cfg = AppConfig::default();
            cfg.redaction = off_redaction();
            cfg.upsert_provider(make_provider(
                "openai",
                WireProtocol::OpenAiChat,
                &mocks.openai_url,
                vec![model_info("gpt-4o")],
            ));
            let gw = start_gateway(
                &rts.gateway,
                cfg,
                &[("provider:openai:default", MOCK_OPENAI_KEY)],
                StorageMode::OnDiskRealistic,
            );
            for c in [1, 16, 64, 128] {
                results.push(run_http_bench(
                    &rts.client,
                    "suite2_proxy_ondisk",
                    "Gateway OnDisk (WAL DB+EncVault, Redact=OFF)",
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw.url("/v1/chat/completions"),
                        headers: auth_bearer_headers(LOCAL_KEY),
                        body: Some(req_body.clone()),
                        expected_status: 200,
                        verify_contains: Some("Benchmark response ok.".to_string()),
                        verify_not_contains: None,
                    },
                    c,
                    200,
                    Duration::from_secs(2),
                    None,
                ));
            }
            gw.stop(&rts.gateway);
        }

        // 2d. Gateway DEFAULT production config (On-Disk WAL + EncVault + Redact=ON default)
        {
            let mut cfg = AppConfig::default(); // redaction enabled + RedactMode::Redact by default
            cfg.upsert_provider(make_provider(
                "openai",
                WireProtocol::OpenAiChat,
                &mocks.openai_url,
                vec![model_info("gpt-4o")],
            ));
            let gw = start_gateway(
                &rts.gateway,
                cfg,
                &[("provider:openai:default", MOCK_OPENAI_KEY)],
                StorageMode::OnDiskRealistic,
            );
            for c in [1, 16, 64] {
                results.push(run_http_bench(
                    &rts.client,
                    "suite2_proxy_default",
                    "Gateway Default Prod (WAL+Vault+Redact=ON)",
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw.url("/v1/chat/completions"),
                        headers: auth_bearer_headers(LOCAL_KEY),
                        body: Some(req_body.clone()),
                        expected_status: 200,
                        verify_contains: Some("Benchmark response ok.".to_string()),
                        verify_not_contains: None,
                    },
                    c,
                    150,
                    Duration::from_secs(2),
                    None,
                ));
            }
            gw.stop(&rts.gateway);
        }
    }

    // =========================================================================
    // SUITE 3: Cross-Protocol Translation Matrix
    // =========================================================================
    if should_run("suite3") {
        println!("\n=== Suite 3: Multi-Protocol Translation Overhead ===");
        let mut cfg = AppConfig::default();
        cfg.redaction = off_redaction();
        cfg.upsert_provider(make_provider(
            "openai",
            WireProtocol::OpenAiChat,
            &mocks.openai_url,
            vec![model_info("gpt-4o")],
        ));
        cfg.upsert_provider(make_provider(
            "openai-tool",
            WireProtocol::OpenAiChat,
            &mocks.openai_tool_url,
            vec![model_info("gpt-4o")],
        ));
        cfg.upsert_provider(make_provider(
            "gemini",
            WireProtocol::Gemini,
            &mocks.gemini_url,
            vec![model_info("gemini-2.5-flash")],
        ));

        let gw = start_gateway(
            &rts.gateway,
            cfg,
            &[
                ("provider:openai:default", MOCK_OPENAI_KEY),
                ("provider:openai-tool:default", MOCK_OPENAI_KEY),
                ("provider:gemini:default", MOCK_GEMINI_KEY),
            ],
            StorageMode::InMemory,
        );

        let prompt = "Explain Rust ownership and borrowing briefly.";
        let proto_cases: Vec<(&str, HttpSpec)> = vec![
            (
                "OpenAI Chat -> OpenAI Chat",
                HttpSpec {
                    method: reqwest::Method::POST,
                    url: gw.url("/v1/chat/completions"),
                    headers: auth_bearer_headers(LOCAL_KEY),
                    body: Some(openai_body("openai/gpt-4o", prompt, false)),
                    expected_status: 200,
                    verify_contains: Some("Benchmark response ok.".into()),
                    verify_not_contains: None,
                },
            ),
            (
                "Anthropic -> OpenAI Chat (with tool_use)",
                HttpSpec {
                    method: reqwest::Method::POST,
                    url: gw.url("/v1/messages"),
                    headers: vec![
                        ("x-api-key".into(), LOCAL_KEY.into()),
                        ("content-type".into(), "application/json".into()),
                    ],
                    body: Some(anthropic_body("openai-tool/gpt-4o", prompt, false)),
                    expected_status: 200,
                    verify_contains: Some("\"type\":\"tool_use\"".into()),
                    verify_not_contains: None,
                },
            ),
            (
                "OpenAI Chat -> Gemini",
                HttpSpec {
                    method: reqwest::Method::POST,
                    url: gw.url("/v1/chat/completions"),
                    headers: auth_bearer_headers(LOCAL_KEY),
                    body: Some(openai_body("gemini/gemini-2.5-flash", prompt, false)),
                    expected_status: 200,
                    verify_contains: Some("Gemini benchmark response ok.".into()),
                    verify_not_contains: None,
                },
            ),
            (
                "Gemini -> OpenAI Chat",
                HttpSpec {
                    method: reqwest::Method::POST,
                    url: gw.url("/v1beta/models/openai/gpt-4o:generateContent"),
                    headers: vec![
                        ("x-goog-api-key".into(), LOCAL_KEY.into()),
                        ("content-type".into(), "application/json".into()),
                    ],
                    body: Some(gemini_body(prompt)),
                    expected_status: 200,
                    verify_contains: Some("Benchmark response ok.".into()),
                    verify_not_contains: None,
                },
            ),
            (
                "OpenAI Responses -> OpenAI Chat",
                HttpSpec {
                    method: reqwest::Method::POST,
                    url: gw.url("/v1/responses"),
                    headers: auth_bearer_headers(LOCAL_KEY),
                    body: Some(responses_body("openai/gpt-4o", prompt)),
                    expected_status: 200,
                    verify_contains: Some("Benchmark response ok.".into()),
                    verify_not_contains: None,
                },
            ),
        ];

        for (name, spec) in proto_cases {
            for c in [1, 32] {
                results.push(run_http_bench(
                    &rts.client,
                    "suite3_protocol_matrix",
                    name,
                    spec.clone(),
                    c,
                    120,
                    Duration::from_secs(2),
                    None,
                ));
            }
        }
        gw.stop(&rts.gateway);
    }

    // =========================================================================
    // SUITE 4: Large Payload (Long Context) Scaling
    // =========================================================================
    if should_run("suite4") {
        println!("\n=== Suite 4: Large Payload (Long Context) Scaling ===");
        let make_text = |bytes_target: usize, with_secrets: bool| -> String {
            let chunk = "fn compute_metrics(xs: &[f64]) -> f64 { xs.iter().sum::<f64>() / xs.len().max(1) as f64 }\n";
            let mut s = String::with_capacity(bytes_target + 256);
            if with_secrets {
                s.push_str("Config: key=sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEF email=ops@example.com ip=10.0.42.19\n");
            }
            while s.len() < bytes_target {
                s.push_str(chunk);
            }
            if with_secrets {
                s.push_str("\nBackup token: ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD\n");
            }
            s
        };

        // 4a. Redaction OFF across 1KB, 32KB, 128KB, 512KB
        {
            let mut cfg = AppConfig::default();
            cfg.redaction = off_redaction();
            cfg.upsert_provider(make_provider(
                "openai",
                WireProtocol::OpenAiChat,
                &mocks.openai_url,
                vec![model_info("gpt-4o")],
            ));
            let gw = start_gateway(
                &rts.gateway,
                cfg,
                &[("provider:openai:default", MOCK_OPENAI_KEY)],
                StorageMode::InMemory,
            );
            for kb in [1usize, 32, 128, 512] {
                let body = openai_body("openai/gpt-4o", &make_text(kb * 1024, false), false);
                for c in [1, 16] {
                    results.push(run_http_bench(
                        &rts.client,
                        "suite4_payload_scaling",
                        &format!("Payload {kb}KB (Redact=OFF)"),
                        HttpSpec {
                            method: reqwest::Method::POST,
                            url: gw.url("/v1/chat/completions"),
                            headers: auth_bearer_headers(LOCAL_KEY),
                            body: Some(body.clone()),
                            expected_status: 200,
                            verify_contains: Some("Benchmark response ok.".into()),
                            verify_not_contains: None,
                        },
                        c,
                        40,
                        Duration::from_secs(2),
                        None,
                    ));
                }
            }
            gw.stop(&rts.gateway);
        }

        // 4b. Redaction ON (clean vs with secrets, crossing 32KB spawn_blocking offload threshold)
        {
            let mut cfg = AppConfig::default(); // RedactMode::Redact enabled
            cfg.upsert_provider(make_provider(
                "openai",
                WireProtocol::OpenAiChat,
                &mocks.openai_url,
                vec![model_info("gpt-4o")],
            ));
            let gw = start_gateway(
                &rts.gateway,
                cfg,
                &[("provider:openai:default", MOCK_OPENAI_KEY)],
                StorageMode::InMemory,
            );
            for (kb, secrets) in [(1, true), (32, false), (128, false), (128, true)] {
                let body = openai_body("openai/gpt-4o", &make_text(kb * 1024, secrets), false);
                let label = if secrets {
                    format!("Payload {kb}KB (Redact=ON, 4 secrets)")
                } else {
                    format!("Payload {kb}KB (Redact=ON, clean)")
                };
                for c in [1, 16] {
                    results.push(run_http_bench(
                        &rts.client,
                        "suite4_payload_redaction",
                        &label,
                        HttpSpec {
                            method: reqwest::Method::POST,
                            url: gw.url("/v1/chat/completions"),
                            headers: auth_bearer_headers(LOCAL_KEY),
                            body: Some(body.clone()),
                            expected_status: 200,
                            verify_contains: Some("Benchmark response ok.".into()),
                            verify_not_contains: None,
                        },
                        c,
                        30,
                        Duration::from_secs(2),
                        None,
                    ));
                }
            }
            gw.stop(&rts.gateway);
        }
    }

    // =========================================================================
    // SUITE 5: SSE Streaming Pipeline (TTFT, Throughput, Translation, Redaction, High Concurrency)
    // =========================================================================
    if should_run("suite5") {
        println!("\n=== Suite 5: SSE Streaming Pipeline (TTFT, Throughput & Concurrency) ===");
        let stream_body = openai_body("sse-fast/gpt-4o", "Stream 50 tokens.", true);

        // 5a. Direct SSE Mock Baseline (50 chunks, 0ms delay)
        for c in [1, 32, 128] {
            results.push(run_sse_bench(
                &rts.client,
                "suite5_sse_baseline",
                "Direct -> Mock SSE (50 chunks, 0ms)",
                HttpSpec {
                    method: reqwest::Method::POST,
                    url: format!("{}/v1/chat/completions", mocks.sse_fast_url),
                    headers: auth_bearer_headers(MOCK_OPENAI_KEY),
                    body: Some(stream_body.clone()),
                    expected_status: 200,
                    verify_contains: Some("[DONE]".into()),
                    verify_not_contains: None,
                },
                c,
                80,
                Duration::from_secs(2),
                50,
                None,
            ));
        }

        // 5b & 5c. Gateway SSE (same-proto & cross-proto Anthropic->OpenAI), Redact=OFF
        {
            let mut cfg = AppConfig::default();
            cfg.redaction = off_redaction();
            cfg.upsert_provider(make_provider(
                "sse-fast",
                WireProtocol::OpenAiChat,
                &mocks.sse_fast_url,
                vec![model_info("gpt-4o")],
            ));
            let mut slow_prov = make_provider(
                "sse-slow",
                WireProtocol::OpenAiChat,
                &mocks.sse_slow_url,
                vec![model_info("gpt-4o")],
            );
            slow_prov
                .extra_query_params
                .insert("chunks".into(), "20".into());
            slow_prov
                .extra_query_params
                .insert("delay_ms".into(), "10".into());
            cfg.upsert_provider(slow_prov);

            let gw = start_gateway(
                &rts.gateway,
                cfg,
                &[
                    ("provider:sse-fast:default", MOCK_OPENAI_KEY),
                    ("provider:sse-slow:default", MOCK_OPENAI_KEY),
                ],
                StorageMode::InMemory,
            );

            for c in [1, 32, 128] {
                results.push(run_sse_bench(
                    &rts.client,
                    "suite5_sse_gateway",
                    "Gateway SSE OpenAI->OpenAI (50ch, Redact=OFF)",
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw.url("/v1/chat/completions"),
                        headers: auth_bearer_headers(LOCAL_KEY),
                        body: Some(stream_body.clone()),
                        expected_status: 200,
                        verify_contains: Some("[DONE]".into()),
                        verify_not_contains: None,
                    },
                    c,
                    80,
                    Duration::from_secs(2),
                    50,
                    None,
                ));
            }

            let anth_stream_body = anthropic_body("sse-fast/gpt-4o", "Stream 50 tokens.", true);
            for c in [1, 32, 128] {
                results.push(run_sse_bench(
                    &rts.client,
                    "suite5_sse_cross_proto",
                    "Gateway SSE Anthropic->OpenAI (50ch)",
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw.url("/v1/messages"),
                        headers: vec![
                            ("x-api-key".into(), LOCAL_KEY.into()),
                            ("content-type".into(), "application/json".into()),
                        ],
                        body: Some(anth_stream_body.clone()),
                        expected_status: 200,
                        verify_contains: Some("event: message_stop".into()),
                        verify_not_contains: None,
                    },
                    c,
                    80,
                    Duration::from_secs(2),
                    50,
                    None,
                ));
            }

            // 5e. High-concurrency sustained SSE streams (200 & 500 concurrent streams, ~200ms each)
            let slow_body = openai_body("sse-slow/gpt-4o", "Long stream", true);
            for c in [200usize, 500] {
                results.push(run_sse_bench(
                    &rts.client,
                    "suite5_sse_high_concurrency",
                    &format!("Sustained SSE streams (20ch x 10ms)"),
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw.url("/v1/chat/completions"),
                        headers: auth_bearer_headers(LOCAL_KEY),
                        body: Some(slow_body.clone()),
                        expected_status: 200,
                        verify_contains: Some("[DONE]".into()),
                        verify_not_contains: None,
                    },
                    c,
                    c, // warmup 1 wave
                    Duration::from_secs(3),
                    20,
                    Some("200ms paced upstream stream".into()),
                ));
                record_mem(&format!("after_sse_concurrency_{c}"));
            }
            gw.stop(&rts.gateway);
        }

        // 5d. Gateway SSE + Live Streaming Redaction & Split-Chunk Restoration
        {
            let mut cfg = AppConfig::default(); // RedactMode::Redact ON
            cfg.upsert_provider(make_provider(
                "redact-echo",
                WireProtocol::OpenAiChat,
                &mocks.redact_echo_url,
                vec![model_info("gpt-4o")],
            ));
            let gw = start_gateway(
                &rts.gateway,
                cfg,
                &[("provider:redact-echo:default", MOCK_OPENAI_KEY)],
                StorageMode::InMemory,
            );
            let secret_val = "sk-ant-api03-secretTokenValueForStreamBench1234567890";
            let red_stream_body = openai_body(
                "redact-echo/gpt-4o",
                &format!("Use key {secret_val} in this request."),
                true,
            );
            for c in [1, 32, 128] {
                results.push(run_sse_bench(
                    &rts.client,
                    "suite5_sse_redaction",
                    "Gateway SSE + Split-Chunk Redact Restore",
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw.url("/v1/chat/completions"),
                        headers: auth_bearer_headers(LOCAL_KEY),
                        body: Some(red_stream_body.clone()),
                        expected_status: 200,
                        verify_contains: Some(secret_val.into()),
                        verify_not_contains: Some("{{PICA_".into()),
                    },
                    c,
                    60,
                    Duration::from_secs(2),
                    50,
                    None,
                ));
            }
            gw.stop(&rts.gateway);
        }
    }

    // =========================================================================
    // SUITE 6: Privacy Redaction Modes & SessionVault Contention
    // =========================================================================
    if should_run("suite6") {
        println!("\n=== Suite 6: Privacy Redaction Modes (Off / Warn / Redact / Block) ===");
        let secret_val = "sk-ant-api03-benchSecretKeyValue9876543210abcdef";
        let secret_prompt = format!(
            "Deploy with key {secret_val}, contact alice@corp.example, phone 13800138000, host 192.168.10.25."
        );
        let clean_prompt = "Summarize the advantages of Rust zero-cost abstractions in three bullets.";

        for (mode_label, mode, prompt, expected_status, expect_text, forbid_text) in [
            ("Redact=OFF (baseline)", RedactMode::Off, secret_prompt.as_str(), 200, Some("Echo:"), None),
            ("Redact=ON (clean text, 0 hits)", RedactMode::Redact, clean_prompt, 200, Some("Echo:"), None),
            ("Redact=ON (4 hits + restore + audit DB)", RedactMode::Redact, secret_prompt.as_str(), 200, Some(secret_val), Some("{{PICA_")),
            ("Redact=WARN (4 hits + audit DB)", RedactMode::Warn, secret_prompt.as_str(), 200, Some("Echo:"), None),
            ("Redact=BLOCK (4 hits -> 403 + audit DB)", RedactMode::Block, secret_prompt.as_str(), 403, Some("blocked by redaction policy"), None),
        ] {
            let mut cfg = AppConfig::default();
            cfg.redaction.enabled = mode != RedactMode::Off;
            cfg.redaction.mode = mode;
            cfg.upsert_provider(make_provider(
                "redact-echo",
                WireProtocol::OpenAiChat,
                &mocks.redact_echo_url,
                vec![model_info("gpt-4o")],
            ));
            let gw = start_gateway(
                &rts.gateway,
                cfg,
                &[("provider:redact-echo:default", MOCK_OPENAI_KEY)],
                StorageMode::OnDiskRealistic,
            );
            let body = openai_body("redact-echo/gpt-4o", prompt, false);
            for c in [1, 32] {
                results.push(run_http_bench(
                    &rts.client,
                    "suite6_redaction_modes",
                    mode_label,
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw.url("/v1/chat/completions"),
                        headers: auth_bearer_headers(LOCAL_KEY),
                        body: Some(body.clone()),
                        expected_status,
                        verify_contains: expect_text.map(str::to_string),
                        verify_not_contains: forbid_text.map(str::to_string),
                    },
                    c,
                    80,
                    Duration::from_secs(2),
                    Some("OnDisk WAL DB".into()),
                ));
            }
            gw.stop(&rts.gateway);
        }
    }

    // =========================================================================
    // SUITE 7: Routing Strategies, Failover & Scoped ClientKey Budget Queries
    // =========================================================================
    if should_run("suite7") {
        println!("\n=== Suite 7: Routing Strategies, Failover & ClientKey Budgets ===");
        let mut cfg = AppConfig::default();
        cfg.redaction = off_redaction();
        let mut seeds: Vec<(String, String)> = Vec::new();
        let mut members = Vec::new();
        for idx in 0..8 {
            let pid = format!("p{idx}");
            cfg.upsert_provider(make_provider(
                &pid,
                WireProtocol::OpenAiChat,
                &mocks.openai_url,
                vec![model_info("gpt-4o")],
            ));
            seeds.push((format!("provider:{pid}:default"), MOCK_OPENAI_KEY.to_string()));
            members.push(GroupMember {
                provider_id: pid.clone(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some(format!("provider:{pid}:default")),
                weight: (idx as u32) + 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            });
        }
        for (gid, strategy, sticky_mode) in [
            ("g-order", RoutingStrategy::Order, StickyMode::Off),
            ("g-rotate", RoutingStrategy::Rotate, StickyMode::Off),
            ("g-weighted", RoutingStrategy::Weighted, StickyMode::Off),
            ("g-usage", RoutingStrategy::Usage, StickyMode::Off),
            ("g-smart", RoutingStrategy::Smart, StickyMode::Off),
            ("g-smart-sticky", RoutingStrategy::Smart, StickyMode::On),
        ] {
            cfg.upsert_group(RoutingGroup {
                id: gid.to_string(),
                name: gid.to_string(),
                strategy,
                sticky_mode,
                sticky_ttl_secs: 300,
                members: members.clone(),
                enabled: true,
                ..RoutingGroup::default()
            });
        }

        // Failover group: primary always 429 -> secondary healthy
        cfg.upsert_provider(make_provider(
            "bad429",
            WireProtocol::OpenAiChat,
            &mocks.failover_429_url,
            vec![model_info("gpt-4o")],
        ));
        seeds.push(("provider:bad429:default".into(), MOCK_OPENAI_KEY.into()));
        cfg.upsert_group(RoutingGroup {
            id: "g-failover".to_string(),
            name: "g-failover".to_string(),
            strategy: RoutingStrategy::Order,
            sticky_mode: StickyMode::Off,
            sticky_ttl_secs: 0,
            members: vec![
                GroupMember {
                    provider_id: "bad429".into(),
                    model_id: "gpt-4o".into(),
                    key_ref: Some("provider:bad429:default".into()),
                    weight: 1,
                    enabled: true,
                    max_rpm: None,
                    target_group: None,
                },
                GroupMember {
                    provider_id: "p0".into(),
                    model_id: "gpt-4o".into(),
                    key_ref: Some("provider:p0:default".into()),
                    weight: 1,
                    enabled: true,
                    max_rpm: None,
                    target_group: None,
                },
            ],
            enabled: true,
            ..RoutingGroup::default()
        });

        let seed_refs: Vec<(&str, &str)> = seeds
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let gw = start_gateway(&rts.gateway, cfg, &seed_refs, StorageMode::InMemory);

        // Ingest quota signals for Smart strategy
        let now = Utc::now();
        for idx in 0..8 {
            gw.state.router.ingest_quota(QuotaSignal {
                member_key: format!("p{idx}:gpt-4o:provider:p{idx}:default"),
                window_name: "5h".to_string(),
                remaining_pct: 40.0 + (idx as f64) * 7.0,
                resets_at: Some(now + ChronoDuration::minutes(30 * (idx as i64 + 1))),
                remaining_usd: None,
                updated_at: now,
            });
        }

        for (gid, label) in [
            ("group/g-order", "Group(8m) Order"),
            ("group/g-rotate", "Group(8m) Rotate"),
            ("group/g-weighted", "Group(8m) Weighted"),
            ("group/g-usage", "Group(8m) Usage"),
            ("group/g-smart", "Group(8m) Smart (quota-aware)"),
            ("group/g-smart-sticky", "Group(8m) Smart+Sticky (same session)"),
        ] {
            let mut hdrs = auth_bearer_headers(LOCAL_KEY);
            hdrs.push(("x-session-affinity".into(), "bench-sticky-session-1".into()));
            results.push(run_http_bench(
                &rts.client,
                "suite7_routing_strategies",
                label,
                HttpSpec {
                    method: reqwest::Method::POST,
                    url: gw.url("/v1/chat/completions"),
                    headers: hdrs,
                    body: Some(openai_body(gid, "hello", false)),
                    expected_status: 200,
                    verify_contains: Some("Benchmark response ok.".into()),
                    verify_not_contains: None,
                },
                32,
                150,
                Duration::from_secs(2),
                None,
            ));
        }

        // Dynamic unique sessions on Smart+Sticky (sticky miss every time -> cache churn)
        {
            let url = gw.url("/v1/chat/completions");
            let body = openai_body("group/g-smart-sticky", "hello", false);
            results.push(run_http_bench_dynamic(
                &rts.client,
                "suite7_routing_strategies",
                "Group(8m) Smart+Sticky (unique sessions)",
                32,
                100,
                Duration::from_secs(2),
                None,
                move |wid, seq| {
                    let mut hdrs = auth_bearer_headers(LOCAL_KEY);
                    hdrs.push(("x-session-affinity".into(), format!("sess-{wid}-{seq}")));
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: url.clone(),
                        headers: hdrs,
                        body: Some(body.clone()),
                        expected_status: 200,
                        verify_contains: Some("Benchmark response ok.".into()),
                        verify_not_contains: None,
                    }
                },
            ));
        }

        // 7b. Failover 429 first-hit + post-cooldown steady state
        mocks.failover_429_hits.store(0, Ordering::Relaxed);
        let first_failover_ms = rts.client.block_on(async {
            let client = build_client(1);
            let t0 = Instant::now();
            let resp = client
                .post(gw.url("/v1/chat/completions"))
                .header("authorization", format!("Bearer {LOCAL_KEY}"))
                .header("content-type", "application/json")
                .body(openai_body("group/g-failover", "trigger failover", false))
                .send()
                .await
                .expect("failover req");
            assert_eq!(resp.status(), 200);
            let _ = resp.bytes().await;
            t0.elapsed().as_secs_f64() * 1000.0
        });
        let hits_after_first = mocks.failover_429_hits.load(Ordering::Relaxed);
        println!(
            "  [Failover cold 429 -> secondary] latency={first_failover_ms:.2}ms (primary 429 hits={hits_after_first})"
        );
        results.push(run_http_bench(
            &rts.client,
            "suite7_failover",
            "Group Failover (post-cooldown steady)",
            HttpSpec {
                method: reqwest::Method::POST,
                url: gw.url("/v1/chat/completions"),
                headers: auth_bearer_headers(LOCAL_KEY),
                body: Some(openai_body("group/g-failover", "steady after cooldown", false)),
                expected_status: 200,
                verify_contains: Some("Benchmark response ok.".into()),
                verify_not_contains: None,
            },
            32,
            100,
            Duration::from_secs(2),
            Some(format!(
                "cold_failover={first_failover_ms:.2}ms, total_primary_429_hits={}",
                mocks.failover_429_hits.load(Ordering::Relaxed)
            )),
        ));
        gw.stop(&rts.gateway);

        // 7c. Scoped ClientKey Budget Enforcement on 10,000-row On-Disk WAL SQLite
        {
            let auth_tmp = LocalAuthManager::from_key(LOCAL_KEY).unwrap();
            let (raw_unbounded, ck_unbounded) = auth_tmp.issue_scoped_client_key(ClientKeySpec {
                name: "unbounded-key".into(),
                ..ClientKeySpec::default()
            });
            let (raw_budgeted, ck_budgeted) = auth_tmp.issue_scoped_client_key(ClientKeySpec {
                name: "budgeted-key".into(),
                daily_budget_usd: Some(10_000.0),
                monthly_budget_usd: Some(100_000.0),
                daily_token_limit: Some(100_000_000),
                monthly_token_limit: Some(1_000_000_000),
                rpm_limit: Some(1_000_000),
                ..ClientKeySpec::default()
            });
            let budgeted_id = ck_budgeted.id.clone();

            let mut cfg_b = AppConfig::default();
            cfg_b.redaction = off_redaction();
            cfg_b.upsert_client_key(ck_unbounded);
            cfg_b.upsert_client_key(ck_budgeted);
            cfg_b.upsert_provider(make_provider(
                "openai",
                WireProtocol::OpenAiChat,
                &mocks.openai_url,
                vec![model_info("gpt-4o")],
            ));
            let gw_b = start_gateway(
                &rts.gateway,
                cfg_b,
                &[("provider:openai:default", MOCK_OPENAI_KEY)],
                StorageMode::OnDiskRealistic,
            );
            let seed_dur = seed_usage_records(&gw_b.state.db, 10_000, Some(&budgeted_id));
            println!(
                "  [DB Seed] Inserted 10,000 usage rows into On-Disk WAL SQLite in {:.2}s ({:.0} inserts/s)",
                seed_dur.as_secs_f64(),
                10_000.0 / seed_dur.as_secs_f64()
            );

            let body = openai_body("openai/gpt-4o", "budget check", false);
            for c in [1, 32] {
                results.push(run_http_bench(
                    &rts.client,
                    "suite7_client_budget",
                    "ClientKey NO budget (10k WAL DB)",
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw_b.url("/v1/chat/completions"),
                        headers: auth_bearer_headers(&raw_unbounded),
                        body: Some(body.clone()),
                        expected_status: 200,
                        verify_contains: Some("Benchmark response ok.".into()),
                        verify_not_contains: None,
                    },
                    c,
                    80,
                    Duration::from_secs(2),
                    None,
                ));
            }
            for c in [1, 32] {
                results.push(run_http_bench(
                    &rts.client,
                    "suite7_client_budget",
                    "ClientKey Daily+Monthly+RPM (10k WAL DB)",
                    HttpSpec {
                        method: reqwest::Method::POST,
                        url: gw_b.url("/v1/chat/completions"),
                        headers: auth_bearer_headers(&raw_budgeted),
                        body: Some(body.clone()),
                        expected_status: 200,
                        verify_contains: Some("Benchmark response ok.".into()),
                        verify_not_contains: None,
                    },
                    c,
                    80,
                    Duration::from_secs(2),
                    Some("2 SQLite SUM queries per req".into()),
                ));
            }
            gw_b.stop(&rts.gateway);
        }
    }

    // =========================================================================
    // SUITE 8: Mixed Workload — Management API Reads Under Proxy Write Load
    // =========================================================================
    if should_run("suite8") {
        println!("\n=== Suite 8: SQLite Read/Write Contention (Proxy Writes vs Management API) ===");
        let mut cfg = AppConfig::default();
        cfg.redaction = off_redaction();
        cfg.upsert_provider(make_provider(
            "openai",
            WireProtocol::OpenAiChat,
            &mocks.openai_url,
            vec![model_info("gpt-4o")],
        ));
        let gw = start_gateway(
            &rts.gateway,
            cfg,
            &[("provider:openai:default", MOCK_OPENAI_KEY)],
            StorageMode::OnDiskRealistic,
        );
        let seed_dur = seed_usage_records(&gw.state.db, 10_000, None);
        println!(
            "  [DB Seed] 10,000 rows seeded in {:.2}s",
            seed_dur.as_secs_f64()
        );

        let admin_hdr = vec![("authorization".into(), format!("Bearer {LOCAL_KEY}"))];
        // 8a. Idle management API latencies (no concurrent proxy writes)
        for (label, path, needle) in [
            ("GET /api/usage?hours=168&source=gateway (idle)", "/api/usage?hours=168&source=gateway", "\"summary\""),
            ("GET /api/overview (idle)", "/api/overview", "\"usage_24h\""),
            ("GET /api/routing/live (idle)", "/api/routing/live", "\"usage_recent\""),
        ] {
            results.push(run_http_bench(
                &rts.client,
                "suite8_mgmt_idle",
                label,
                HttpSpec {
                    method: reqwest::Method::GET,
                    url: gw.url(path),
                    headers: admin_hdr.clone(),
                    body: None,
                    expected_status: 200,
                    verify_contains: Some(needle.into()),
                    verify_not_contains: None,
                },
                4,
                10,
                Duration::from_secs(2),
                Some("10k WAL DB, no proxy writes".into()),
            ));
        }

        // 8b. Start 32 concurrent proxy writers, measure proxy throughput WITHOUT & WITH concurrent /api/usage polling
        let proxy_body = openai_body("openai/gpt-4o", "background write traffic", false);
        results.push(run_http_bench(
            &rts.client,
            "suite8_mixed_contention",
            "Proxy C=32 solo (10k WAL DB, no UI poll)",
            HttpSpec {
                method: reqwest::Method::POST,
                url: gw.url("/v1/chat/completions"),
                headers: auth_bearer_headers(LOCAL_KEY),
                body: Some(proxy_body.clone()),
                expected_status: 200,
                verify_contains: Some("Benchmark response ok.".into()),
                verify_not_contains: None,
            },
            32,
            100,
            Duration::from_secs(2),
            None,
        ));

        // Now run background 32 proxy writers + foreground 4 /api/usage readers simultaneously for 3s
        let (proxy_res, usage_res) = rts.client.block_on(async {
            let stop = Arc::new(AtomicBool::new(false));
            let stop_t = Arc::clone(&stop);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                stop_t.store(true, Ordering::Relaxed);
            });

            let proxy_client = build_client(32);
            let usage_client = build_client(4);
            let proxy_url = gw.url("/v1/chat/completions");
            let usage_url = gw.url("/api/usage?hours=168&source=gateway");
            let p_body = proxy_body.clone();
            let t_start = Instant::now();

            let mut p_handles = Vec::with_capacity(32);
            for _ in 0..32 {
                let c = proxy_client.clone();
                let u = proxy_url.clone();
                let b = p_body.clone();
                let st = Arc::clone(&stop);
                p_handles.push(tokio::spawn(async move {
                    let mut lats = Vec::with_capacity(1024);
                    let mut errs = 0u64;
                    while !st.load(Ordering::Relaxed) {
                        let t0 = Instant::now();
                        match c
                            .post(&u)
                            .header("authorization", format!("Bearer {LOCAL_KEY}"))
                            .header("content-type", "application/json")
                            .body(b.clone())
                            .send()
                            .await
                        {
                            Ok(r) if r.status() == 200 => {
                                if r.bytes().await.is_ok() {
                                    lats.push(t0.elapsed().as_nanos() as u64);
                                } else {
                                    errs += 1;
                                }
                            }
                            _ => errs += 1,
                        }
                    }
                    (lats, errs)
                }));
            }

            let mut u_handles = Vec::with_capacity(4);
            for _ in 0..4 {
                let c = usage_client.clone();
                let u = usage_url.clone();
                let st = Arc::clone(&stop);
                u_handles.push(tokio::spawn(async move {
                    let mut lats = Vec::with_capacity(256);
                    let mut errs = 0u64;
                    while !st.load(Ordering::Relaxed) {
                        let t0 = Instant::now();
                        match c
                            .get(&u)
                            .header("authorization", format!("Bearer {LOCAL_KEY}"))
                            .send()
                            .await
                        {
                            Ok(r) if r.status() == 200 => {
                                if r.bytes().await.is_ok() {
                                    lats.push(t0.elapsed().as_nanos() as u64);
                                } else {
                                    errs += 1;
                                }
                            }
                            _ => errs += 1,
                        }
                    }
                    (lats, errs)
                }));
            }

            let mut p_lats = Vec::new();
            let mut p_errs = 0u64;
            for h in p_handles {
                let (l, e) = h.await.unwrap();
                p_lats.extend(l);
                p_errs += e;
            }
            let mut u_lats = Vec::new();
            let mut u_errs = 0u64;
            for h in u_handles {
                let (l, e) = h.await.unwrap();
                u_lats.extend(l);
                u_errs += e;
            }
            let elapsed = t_start.elapsed().as_secs_f64();

            p_lats.sort_unstable();
            u_lats.sort_unstable();
            let mk = |case: &str, c: usize, lats: &[u64], errs: u64, note: &str| -> BenchResult {
                let cnt = lats.len() as u64;
                let avg = if cnt > 0 {
                    (lats.iter().map(|&v| v as u128).sum::<u128>() as f64 / cnt as f64) / 1_000_000.0
                } else {
                    0.0
                };
                BenchResult {
                    suite: "suite8_mixed_contention".into(),
                    case: case.into(),
                    concurrency: c,
                    requests: cnt,
                    errors: errs,
                    duration_secs: elapsed,
                    rps: cnt as f64 / elapsed.max(1e-9),
                    avg_ms: avg,
                    p50_ms: percentile_ns(lats, 50.0),
                    p90_ms: percentile_ns(lats, 90.0),
                    p95_ms: percentile_ns(lats, 95.0),
                    p99_ms: percentile_ns(lats, 99.0),
                    p999_ms: percentile_ns(lats, 99.9),
                    max_ms: percentile_ns(lats, 100.0),
                    ttft_p50_ms: None,
                    ttft_p95_ms: None,
                    ttft_p99_ms: None,
                    throughput_mb_s: None,
                    chunks_per_sec: None,
                    note: Some(note.into()),
                }
            };
            (
                mk(
                    "Proxy C=32 DURING /api/usage C=4 load",
                    32,
                    &p_lats,
                    p_errs,
                    "contending on UsageDb Mutex<Connection>",
                ),
                mk(
                    "GET /api/usage C=4 DURING Proxy C=32 load",
                    4,
                    &u_lats,
                    u_errs,
                    "contending on UsageDb Mutex<Connection>",
                ),
            )
        });
        print_result(&proxy_res);
        print_result(&usage_res);
        results.push(proxy_res);
        results.push(usage_res);
        gw.stop(&rts.gateway);
    }

    record_mem("final_after_all_suites");

    let total_errors: u64 = results.iter().map(|r| r.errors).sum();
    let total_requests: u64 = results.iter().map(|r| r.requests).sum();
    println!("\n==========================================================================");
    println!("  DONE: {} benchmark cases | {} total requests | {} errors", results.len(), total_requests, total_errors);
    println!("==========================================================================");

    if let Some(out_path) = json_out {
        let report = FullReport {
            cpu_cores,
            runtime_topology: "upstream(2T) + gateway(4T) + client(4T)".to_string(),
            timestamp_utc: Utc::now().to_rfc3339(),
            memory_samples,
            results,
        };
        if let Some(parent) = std::path::Path::new(&out_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&out_path, serde_json::to_string_pretty(&report).unwrap())
            .expect("write json report");
        println!("  Saved JSON report to: {out_path}");
    }
}
