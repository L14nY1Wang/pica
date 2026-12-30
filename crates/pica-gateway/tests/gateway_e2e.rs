use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use pica_core::{
    AppConfig, AppPaths, GroupMember, LocalAuthManager, MemorySecretStore, ModelInfo,
    PluginEntry, ProviderConfig, ProviderKeyEntry, ProviderKind, ProxyMode, QuotaSignal,
    RedactConfig, RedactMode, RedactionEventRecord, RoutingGroup, RoutingStrategy, SecretStore,
    StickyMode, UsageDb, UsageRecord, WireProtocol,
};
use pica_gateway::{build_router, GatewayState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

const LOCAL_KEY: &str = "pica-local-testadmin0123456789abcdef";

struct TestEnv {
    _tmp: TempDir,
    state: Arc<GatewayState>,
    base_url: String,
    client: reqwest::Client,
}

impl TestEnv {
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

fn model_info(id: &str, input_price: f64, output_price: f64) -> ModelInfo {
    ModelInfo {
        id: id.to_string(),
        display_name: id.to_string(),
        context_window: 128_000,
        max_output_tokens: 8_192,
        input_price_per_m: input_price,
        output_price_per_m: output_price,
        cached_input_price_per_m: 0.0,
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

fn http_provider(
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
        proxy_mode: ProxyMode::default(),
        key_strategy: RoutingStrategy::default(),
        timeout_secs: None,
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
        icon_url: None,
    }
}

async fn start_test_env(config: AppConfig, secrets_seed: &[(&str, &str)]) -> TestEnv {
    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::from_root(tmp.path().join("pica-home"));
    paths.ensure_dirs().expect("dirs");
    let home_dir = tmp.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home");

    let secrets = Arc::new(MemorySecretStore::new());
    for (k, v) in secrets_seed {
        secrets.set(k, v).expect("seed secret");
    }

    let auth = Arc::new(LocalAuthManager::from_key(LOCAL_KEY).expect("auth"));
    let db = Arc::new(UsageDb::open_in_memory().expect("db"));

    let fake_home = tmp.path().join("fake-home");
    std::fs::create_dir_all(&fake_home).expect("fake-home");
    let state = GatewayState::new_custom(
        paths,
        home_dir,
        config,
        secrets,
        auth,
        db,
    )
    .expect("state");
    let state = Arc::new(
        Arc::into_inner(state)
            .expect("unique test state")
            .with_local_home_dir(Some(fake_home)),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = build_router(Arc::clone(&state));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("client");

    TestEnv {
        _tmp: tmp,
        state,
        base_url,
        client,
    }
}

async fn start_mock_upstream(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("mock addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

#[tokio::test]
async fn auth_origin_rbac_and_budget_enforcement() {
    let mut cfg = AppConfig::default();
    let (raw_ck, ck) = {
        let auth = LocalAuthManager::from_key(LOCAL_KEY).expect("auth");
        auth.issue_client_key("budget-bot", Some(0.01), None, None)
    };
    let ck_id = ck.id.clone();
    cfg.upsert_client_key(ck.clone());

    let env = start_test_env(cfg, &[]).await;

    // 1. Unauthenticated /api/health returns 200.
    let res = env.client.get(env.url("/api/health")).send().await.expect("health");
    assert_eq!(res.status(), 200);
    let health: Value = res.json().await.expect("health json");
    assert_eq!(health["ok"], true);
    assert_eq!(health["auth_required"], true);

    // 2. Missing auth on proxy returns 401 JSON error.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .json(&json!({ "model": "gpt-4o", "messages": [{ "role": "user", "content": "hi" }] }))
        .send()
        .await
        .expect("no auth");
    assert_eq!(res.status(), 401);
    let body: Value = res.json().await.expect("err json");
    assert!(body["error"].is_string());

    // 3. Foreign Origin rejected with 403 even with valid local key.
    for bad_origin in ["https://evil.example", "null", "http://127.0.0.1:9999"] {
        let res = env
            .client
            .post(env.url("/v1/chat/completions"))
            .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
            .header(header::ORIGIN, bad_origin)
            .json(&json!({ "model": "gpt-4o", "messages": [] }))
            .send()
            .await
            .expect("bad origin");
        assert_eq!(res.status(), 403, "origin {bad_origin} must be forbidden");
    }

    // 4. Allowed loopback origin (matching bound listener port) passes origin guard
    // and reaches handler (404 because no provider configured, not 403).
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .header(header::ORIGIN, env.base_url.as_str())
        .json(&json!({ "model": "nonexistent", "messages": [] }))
        .send()
        .await
        .expect("allowed origin");
    assert_eq!(res.status(), 404);

    // 5. OPTIONS preflight allowed origin returns 204 with CORS headers; foreign returns 403.
    let preflight = env
        .client
        .request(reqwest::Method::OPTIONS, env.url("/v1/chat/completions"))
        .header(header::ORIGIN, env.base_url.as_str())
        .header("Access-Control-Request-Method", "POST")
        .send()
        .await
        .expect("preflight");
    assert_eq!(preflight.status(), 204);
    assert_eq!(
        preflight
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some(env.base_url.as_str())
    );

    let bad_preflight = env
        .client
        .request(reqwest::Method::OPTIONS, env.url("/v1/chat/completions"))
        .header(header::ORIGIN, "https://evil.example")
        .send()
        .await
        .expect("bad preflight");
    assert_eq!(bad_preflight.status(), 403);

    // 6. RBAC: ClientKey cannot access /api/* management endpoints (403).
    let res = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, format!("Bearer {}", raw_ck.as_str()))
        .send()
        .await
        .expect("client key rbac");
    assert_eq!(res.status(), 403);

    // 7. Budget enforcement: record spend >= daily budget for client key -> 429 on proxy.
    env.state
        .db
        .record_request(&UsageRecord {
            id: "seed-spend".to_string(),
            ts: Utc::now(),
            client_key_id: Some(ck_id.clone()),
            provider_id: "openai".to_string(),
            model_id: "gpt-4o".to_string(),
            group_id: None,
            protocol: "openai_chat".to_string(),
            status_code: 200,
            input_tokens: 100,
            output_tokens: 100,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.05,
            latency_ms: 50,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: None,
        })
        .expect("seed spend");

    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {}", raw_ck.as_str()))
        .json(&json!({ "model": "gpt-4o", "messages": [{ "role": "user", "content": "hello" }] }))
        .send()
        .await
        .expect("over budget");
    assert_eq!(res.status(), 429);
}

#[tokio::test]
async fn cross_protocol_non_streaming_and_streaming_translation_with_tools() {
    // Mock upstream 1: OpenAI Chat provider (non-streaming + streaming with tool calls).
    let openai_mock = Router::new()
        .route(
            "/v1/chat/completions",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(
                    headers.get("authorization").and_then(|v| v.to_str().ok()),
                    Some("Bearer sk-openai-mock")
                );
                let is_stream = body["stream"].as_bool().unwrap_or(false);
                if is_stream {
                    let sse = concat!(
                        "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo!\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.rs\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":8,\"total_tokens\":20}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    return Response::builder()
                        .status(200)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(sse))
                        .expect("sse resp");
                }
                Json(json!({
                    "id": "chatcmpl-nonstream",
                    "object": "chat.completion",
                    "created": 1700000000,
                    "model": "gpt-4o",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "Done reading.",
                            "tool_calls": [{
                                "id": "call_abc",
                                "type": "function",
                                "function": { "name": "read_file", "arguments": "{\"path\":\"main.rs\"}" }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 100, "completion_tokens": 50, "total_tokens": 150 }
                }))
                .into_response()
            }),
        )
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "object": "list", "data": [] })) }),
        );
    let (openai_url, _h1) = start_mock_upstream(openai_mock).await;

    // Mock upstream 2: Gemini provider.
    let gemini_mock = Router::new()
        .route(
            "/v1beta/models/{*rest}",
            post(
                |headers: HeaderMap, axum::extract::Path(rest): axum::extract::Path<String>, Json(body): Json<Value>| async move {
                    assert_eq!(
                        headers.get("x-goog-api-key").and_then(|v| v.to_str().ok()),
                        Some("gemini-mock-key")
                    );
                    if rest.contains(":streamGenerateContent") {
                        let sse = concat!(
                            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Gemini \"}]}}]}\n\n",
                            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"stream!\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":5,\"totalTokenCount\":15}}\n\n"
                        );
                        return Response::builder()
                            .status(200)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .expect("gemini sse");
                    }
                    assert!(body.get("contents").is_some(), "expected Gemini contents payload");
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [{ "text": "Gemini non-stream reply" }]
                            },
                            "finishReason": "STOP"
                        }],
                        "usageMetadata": {
                            "promptTokenCount": 40,
                            "candidatesTokenCount": 20,
                            "totalTokenCount": 60
                        }
                    }))
                    .into_response()
                },
            ),
        );
    let (gemini_url, _h2) = start_mock_upstream(gemini_mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        &openai_url,
        vec![model_info("gpt-4o", 2.5, 10.0)],
    ));
    cfg.upsert_provider(http_provider(
        "gemini",
        WireProtocol::Gemini,
        &gemini_url,
        vec![model_info("gemini-2.5-flash", 0.15, 0.6)],
    ));
    cfg.upsert_group(RoutingGroup {
        id: "coding".to_string(),
        name: "Coding Group".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 300,
        members: vec![
            GroupMember {
                provider_id: "openai".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:openai:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
            GroupMember {
                provider_id: "gemini".to_string(),
                model_id: "gemini-2.5-flash".to_string(),
                key_ref: Some("provider:gemini:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        ],
        enabled: true,
        ..RoutingGroup::default()
    });

    let env = start_test_env(
        cfg,
        &[
            ("provider:openai:default", "sk-openai-mock"),
            ("provider:gemini:default", "gemini-mock-key"),
        ],
    )
    .await;

    // A. Anthropic client non-streaming -> OpenAI Chat upstream -> Anthropic output with tool_use.
    let res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "group/coding",
            "max_tokens": 512,
            "messages": [{ "role": "user", "content": "Read main.rs" }]
        }))
        .send()
        .await
        .expect("anthropic non-stream");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("anthropic json");
    assert_eq!(body["type"], "message");
    assert_eq!(body["stop_reason"], "tool_use");
    assert_eq!(body["content"][0]["text"], "Done reading.");
    assert_eq!(body["content"][1]["type"], "tool_use");
    assert_eq!(body["content"][1]["name"], "read_file");
    assert_eq!(body["content"][1]["input"]["path"], "main.rs");
    assert_eq!(body["usage"]["input_tokens"], 100);
    assert_eq!(body["usage"]["output_tokens"], 50);

    // B. Anthropic client streaming -> OpenAI Chat upstream SSE with tool calls.
    let res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "group/coding",
            "max_tokens": 512,
            "stream": true,
            "messages": [{ "role": "user", "content": "Stream read main.rs" }]
        }))
        .send()
        .await
        .expect("anthropic stream");
    assert_eq!(res.status(), 200);
    assert!(res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream")));
    let sse_text = res.text().await.expect("sse body");
    assert!(sse_text.contains("event: message_start"), "sse: {sse_text}");
    assert!(sse_text.contains("content_block_delta"), "sse: {sse_text}");
    assert!(sse_text.contains("Hel"), "sse: {sse_text}");
    assert!(sse_text.contains("lo!"), "sse: {sse_text}");
    assert!(sse_text.contains("read_file"), "sse: {sse_text}");
    assert!(sse_text.contains("a.rs"), "sse: {sse_text}");
    assert!(sse_text.contains("event: message_stop"), "sse: {sse_text}");

    // C. OpenAI Chat client non-streaming -> Gemini upstream -> OpenAI response JSON.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({
            "model": "gemini/gemini-2.5-flash",
            "messages": [{ "role": "user", "content": "Hi Gemini" }]
        }))
        .send()
        .await
        .expect("openai->gemini non-stream");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("openai json");
    assert_eq!(body["choices"][0]["message"]["content"], "Gemini non-stream reply");
    assert_eq!(body["usage"]["prompt_tokens"], 40);
    assert_eq!(body["usage"]["completion_tokens"], 20);

    // D. OpenAI Chat client streaming -> Gemini upstream SSE -> OpenAI SSE.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({
            "model": "gemini/gemini-2.5-flash",
            "stream": true,
            "messages": [{ "role": "user", "content": "Stream Gemini" }]
        }))
        .send()
        .await
        .expect("openai->gemini stream");
    assert_eq!(res.status(), 200);
    let sse_text = res.text().await.expect("gemini sse to openai");
    assert!(sse_text.contains("Gemini "), "sse: {sse_text}");
    assert!(sse_text.contains("stream!"), "sse: {sse_text}");
    assert!(sse_text.contains("[DONE]"), "sse: {sse_text}");

    // E. Gemini endpoint (native client) -> OpenAI Chat provider (model via path hint).
    let res = env
        .client
        .post(env.url("/v1beta/models/openai/gpt-4o:generateContent"))
        .header("x-goog-api-key", LOCAL_KEY)
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "Hello from Gemini client" }] }]
        }))
        .send()
        .await
        .expect("gemini client");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("gemini resp");
    assert_eq!(body["candidates"][0]["content"]["parts"][0]["text"], "Done reading.");

    // Verify SQLite UsageDb recorded all 5 requests with token counts & costs.
    let recent = env.state.db.recent_requests(20).expect("recent");
    assert_eq!(recent.len(), 5);
    let streamed_count = recent.iter().filter(|r| r.streamed).count();
    assert_eq!(streamed_count, 2);
    let total_input: u64 = recent.iter().map(|r| r.input_tokens).sum();
    assert_eq!(total_input, 100 + 12 + 40 + 10 + 100);
    let summary = env
        .state
        .db
        .usage_summary(Utc::now() - chrono::Duration::hours(1))
        .expect("summary");
    assert!(summary.total_cost_usd > 0.0);
    assert_eq!(summary.total_requests, 5);
}

#[tokio::test]
async fn failover_on_429_retry_after_quota_ingestion_and_smart_routing() {
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let secondary_calls = Arc::new(AtomicUsize::new(0));

    let p_calls = Arc::clone(&primary_calls);
    let s_calls = Arc::clone(&secondary_calls);

    let primary_mock = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_body): Json<Value>| {
            let calls = Arc::clone(&p_calls);
            async move {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return Response::builder()
                        .status(429)
                        .header("retry-after", "120")
                        .header("x-ratelimit-remaining-requests", "0")
                        .header("x-ratelimit-limit-requests", "100")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"error":"rate limited"}"#))
                        .expect("429");
                }
                Json(json!({
                    "id": "p-resp",
                    "model": "gpt-4o",
                    "choices": [{ "index": 0, "message": { "role": "assistant", "content": "from primary" }, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }))
                .into_response()
            }
        }),
    );
    let (primary_url, _hp) = start_mock_upstream(primary_mock).await;

    let secondary_mock = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_body): Json<Value>| {
            let calls = Arc::clone(&s_calls);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "id": "s-resp",
                    "model": "gpt-4o",
                    "choices": [{ "index": 0, "message": { "role": "assistant", "content": "from secondary" }, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }))
                .into_response()
            }
        }),
    );
    let (secondary_url, _hs) = start_mock_upstream(secondary_mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "primary",
        WireProtocol::OpenAiChat,
        &primary_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    ));
    cfg.upsert_provider(http_provider(
        "secondary",
        WireProtocol::OpenAiChat,
        &secondary_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    ));
    cfg.upsert_group(RoutingGroup {
        id: "failover".to_string(),
        name: "Failover".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 300,
        members: vec![
            GroupMember {
                provider_id: "primary".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:primary:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
            GroupMember {
                provider_id: "secondary".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:secondary:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        ],
        enabled: true,
        ..RoutingGroup::default()
    });

    let env = start_test_env(
        cfg,
        &[
            ("provider:primary:default", "key-primary"),
            ("provider:secondary:default", "key-secondary"),
        ],
    )
    .await;

    // First request: primary returns 429 + Retry-After: 120 -> fails over to secondary.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({ "model": "failover", "messages": [{ "role": "user", "content": "failover please" }] }))
        .send()
        .await
        .expect("failover request");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("failover json");
    assert_eq!(body["choices"][0]["message"]["content"], "from secondary");
    assert_eq!(primary_calls.load(Ordering::SeqCst), 1);
    assert_eq!(secondary_calls.load(Ordering::SeqCst), 1);

    // Quota signals from 429 headers must be ingested into router and persisted to UsageDb.
    let quotas = env.state.router.snapshot_quotas();
    let retry_sig = quotas
        .iter()
        .find(|q| q.member_key == "primary:gpt-4o:provider:primary:default" && q.window_name == "retry_after")
        .expect("retry_after quota signal");
    assert_eq!(retry_sig.remaining_pct, 0.0);
    assert!(retry_sig.resets_at.is_some());
    let req_sig = quotas
        .iter()
        .find(|q| q.member_key == "primary:gpt-4o:provider:primary:default" && q.window_name == "requests")
        .expect("requests quota signal");
    assert_eq!(req_sig.remaining_pct, 0.0);

    let persisted = env.state.db.list_quotas().expect("persisted quotas");
    assert!(persisted
        .iter()
        .any(|q| q.member_key == "primary:gpt-4o:provider:primary:default" && q.window_name == "retry_after"));

    // Health tracker recorded cooldown on primary.
    let health = env.state.router.snapshot_health();
    let p_health = health
        .iter()
        .find(|h| h.member_key == "primary:gpt-4o:provider:primary:default")
        .expect("primary health");
    assert_eq!(p_health.last_status_code, Some(429));
    assert!(p_health.cooldown_until.is_some());

    // Smart quota-window routing: ingest quota signals where member A resets in 5h and member B resets in 1h.
    // Smart score prefers faster-resetting member B.
    let mut cfg2 = AppConfig::default();
    cfg2.upsert_provider(http_provider(
        "m_a",
        WireProtocol::OpenAiChat,
        &primary_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    ));
    cfg2.upsert_provider(http_provider(
        "m_b",
        WireProtocol::OpenAiChat,
        &secondary_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    ));
    cfg2.upsert_group(RoutingGroup {
        id: "smartpool".to_string(),
        name: "Smart Pool".to_string(),
        strategy: RoutingStrategy::Smart,
        sticky_ttl_secs: 0,
        members: vec![
            GroupMember {
                provider_id: "m_a".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:m_a:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
            GroupMember {
                provider_id: "m_b".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:m_b:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        ],
        enabled: true,
        ..RoutingGroup::default()
    });

    let env2 = start_test_env(
        cfg2,
        &[
            ("provider:m_a:default", "key-a"),
            ("provider:m_b:default", "key-b"),
        ],
    )
    .await;

    let now = Utc::now();
    env2.state.router.ingest_quota(QuotaSignal {
        member_key: "m_a:gpt-4o:provider:m_a:default".to_string(),
        window_name: "5h".to_string(),
        remaining_pct: 80.0,
        resets_at: Some(now + chrono::Duration::hours(5)),
        remaining_usd: None,
        updated_at: now,
    });
    env2.state.router.ingest_quota(QuotaSignal {
        member_key: "m_b:gpt-4o:provider:m_b:default".to_string(),
        window_name: "5h".to_string(),
        remaining_pct: 80.0,
        resets_at: Some(now + chrono::Duration::hours(1)),
        remaining_usd: None,
        updated_at: now,
    });

    // Use secondary mock's URL for both providers; m_b should be chosen by smart strategy.
    // Inspect router decision record for chosen member.
    let res = env2
        .client
        .post(env2.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({ "model": "smartpool", "messages": [{ "role": "user", "content": "smart pick" }] }))
        .send()
        .await
        .expect("smart request");
    assert_eq!(res.status(), 200);
    let decisions = env2.state.router.recent_decisions(5);
    assert_eq!(decisions.len(), 1);
    assert_eq!(
        decisions[0].chosen_member,
        "m_b:gpt-4o:provider:m_b:default",
        "smart strategy must prefer faster-resetting quota window"
    );
}

#[tokio::test]
async fn end_to_end_privacy_redaction_streaming_restore_block_and_invalid_regex_fail_closed() {
    let captured_body: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let upstream_calls = Arc::new(AtomicUsize::new(0));
    let cap_clone = Arc::clone(&captured_body);
    let calls_clone = Arc::clone(&upstream_calls);

    // Mock upstream asserts ONLY placeholders are received and streams the placeholder split across 3 chunks.
    let mock = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let cap = Arc::clone(&cap_clone);
            let calls = Arc::clone(&calls_clone);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let serialized = serde_json::to_string(&body).expect("ser");
                assert!(
                    !serialized.contains("sk-live-secret-99887766"),
                    "raw secret leaked to upstream: {serialized}"
                );
                assert!(
                    serialized.contains("{{PICA_"),
                    "expected redacted placeholder in upstream request: {serialized}"
                );
                *cap.lock().expect("lock") = Some(serialized.clone());

                // Extract the placeholder from user message content to echo it split across 3 tiny chunks.
                let user_text = body["messages"][0]["content"]
                    .as_str()
                    .expect("content string");
                let placeholder = user_text
                    .split_whitespace()
                    .find(|tok| tok.starts_with("{{PICA_"))
                    .expect("placeholder token")
                    .to_string();

                let chars: Vec<char> = placeholder.chars().collect();
                let c1: String = chars[..4].iter().collect();
                let c2: String = chars[4..12].iter().collect();
                let c3: String = chars[12..].iter().collect();

                let is_stream = body["stream"].as_bool().unwrap_or(false);
                if !is_stream {
                    return Json(json!({
                        "id": "r1",
                        "model": "gpt-4o",
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": format!("Echo: {placeholder} done")
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30 }
                    }))
                    .into_response();
                }

                let sse = format!(
                    "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({ "id": "r1", "model": "gpt-4o", "choices": [{ "index": 0, "delta": { "role": "assistant", "content": format!("Echo: {c1}") }, "finish_reason": null }] }),
                    json!({ "id": "r1", "model": "gpt-4o", "choices": [{ "index": 0, "delta": { "content": c2 }, "finish_reason": null }] }),
                    json!({ "id": "r1", "model": "gpt-4o", "choices": [{ "index": 0, "delta": { "content": format!("{c3} done") }, "finish_reason": "stop" }], "usage": { "prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30 } }),
                    json!({ "id": "r1", "model": "gpt-4o", "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }], "usage": { "prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30 } })
                );
                Response::builder()
                    .status(200)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(sse))
                    .expect("sse")
            }
        }),
    );
    let (mock_url, _h) = start_mock_upstream(mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        &mock_url,
        vec![model_info("gpt-4o", 2.5, 10.0)],
    ));
    cfg.redaction = RedactConfig {
        enabled: true,
        mode: RedactMode::Redact,
        detect_secrets: true,
        detect_pii: true,
        ..RedactConfig::default()
    };

    let env = start_test_env(cfg.clone(), &[("provider:openai:default", "sk-upstream-mock")]).await;

    // 1. Streaming redaction + cross-chunk restoration.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({
            "model": "openai/gpt-4o",
            "stream": true,
            "messages": [{ "role": "user", "content": "My key is sk-live-secret-99887766 please echo" }]
        }))
        .send()
        .await
        .expect("redact stream");
    assert_eq!(res.status(), 200);
    let sse = res.text().await.expect("sse");
    assert!(sse.contains("[DONE]"), "sse: {sse}");
    assert!(
        sse.contains("sk-live-secret-99887766"),
        "client must receive restored original secret across 3 chunks: {sse}"
    );
    assert!(sse.contains("Echo: "), "sse: {sse}");
    assert!(sse.contains(" done"), "sse: {sse}");
    // Upstream never saw the raw secret.
    let upstream_str = captured_body.lock().expect("lock").clone().expect("captured");
    assert!(!upstream_str.contains("sk-live-secret-99887766"));
    assert!(upstream_str.contains("{{PICA_"));

    // Redaction audit events recorded with metadata only, no raw secret.
    let redactions = env.state.db.recent_redactions(10).expect("redactions");
    assert!(!redactions.is_empty());
    for ev in &redactions {
        assert!(!ev.prefix_hint.contains("sk-live-secret-99887766"));
    }

    // 2. Non-streaming restoration also works.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({
            "model": "openai/gpt-4o",
            "stream": false,
            "messages": [{ "role": "user", "content": "My key is sk-live-secret-99887766" }]
        }))
        .send()
        .await
        .expect("redact non-stream");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("json");
    assert_eq!(body["choices"][0]["message"]["content"], "Echo: sk-live-secret-99887766 done");

    // 3. RedactMode::Block -> 403 and upstream NOT called.
    cfg.redaction.mode = RedactMode::Block;
    let block_env = start_test_env(cfg.clone(), &[("provider:openai:default", "sk-upstream-mock")]).await;
    let before_calls = upstream_calls.load(Ordering::SeqCst);
    let res = block_env
        .client
        .post(block_env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({
            "model": "openai/gpt-4o",
            "messages": [{ "role": "user", "content": "Leak sk-live-secret-99887766" }]
        }))
        .send()
        .await
        .expect("block req");
    assert_eq!(res.status(), 403);
    let body: Value = res.json().await.expect("block err json");
    assert!(
        body["error"]["message"]
            .as_str()
            .expect("openai protocol error message")
            .contains("blocked")
    );
    assert_eq!(body["error"]["type"], "permission_error");
    assert_eq!(upstream_calls.load(Ordering::SeqCst), before_calls);
    let block_events = block_env.state.db.recent_redactions(5).expect("events");
    assert!(block_events.iter().any(|e| e.action == "block"));

    // 4. Invalid enabled custom regex -> fail-closed 503 (never forwards raw prompt).
    let bad_regex_cfg = RedactConfig {
        enabled: true,
        mode: RedactMode::Redact,
        custom_regexes: vec![pica_core::CustomRule {
            name: "broken".to_string(),
            pattern: "[unterminated".to_string(),
            prefix: None,
            kind: "custom".to_string(),
            enabled: true,
        }],
        ..RedactConfig::default()
    };
    let mut fail_cfg = cfg.clone();
    fail_cfg.redaction = bad_regex_cfg;
    let fail_env = start_test_env(fail_cfg, &[("provider:openai:default", "sk-upstream-mock")]).await;
    let res = fail_env
        .client
        .post(fail_env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({
            "model": "openai/gpt-4o",
            "messages": [{ "role": "user", "content": "secret sk-live-secret-99887766" }]
        }))
        .send()
        .await
        .expect("fail-closed req");
    assert_eq!(res.status(), 503);
    assert_eq!(upstream_calls.load(Ordering::SeqCst), before_calls);
}

#[tokio::test]
async fn models_catalog_and_antigravity_format() {
    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        "http://127.0.0.1:1/v1",
        vec![model_info("gpt-4o", 2.5, 10.0)],
    ));
    cfg.upsert_group(RoutingGroup {
        id: "coding".to_string(),
        name: "Coding Group".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 300,
        members: vec![GroupMember {
            provider_id: "openai".to_string(),
            model_id: "gpt-4o".to_string(),
            key_ref: Some("provider:openai:default".to_string()),
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: None,
        }],
        enabled: true,
        ..RoutingGroup::default()
    });

    let env = start_test_env(cfg, &[("provider:openai:default", "sk-test")]).await;

    // Standard OpenAI format.
    let res = env
        .client
        .get(env.url("/v1/models"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .send()
        .await
        .expect("models");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("models json");
    assert_eq!(body["object"], "list");
    let ids: Vec<&str> = body["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|m| m["id"].as_str().expect("id"))
        .collect();
    assert!(ids.contains(&"group/coding"));
    assert!(ids.contains(&"openai/gpt-4o"));

    // Antigravity extended format.
    let res = env
        .client
        .get(env.url("/v1/models?format=antigravity"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .send()
        .await
        .expect("models agy");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("antigravity json");
    let first = &body["data"][0];
    assert!(first.get("displayName").is_some());
    assert!(first.get("contextWindow").is_some());
    assert!(first.get("maxOutputTokens").is_some());
    assert!(first.get("supportsReasoning").is_some());
    assert!(first.get("supportsTools").is_some());
}

#[tokio::test]
async fn management_api_crud_and_embedded_web_ui() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let admin_auth = format!("Bearer {LOCAL_KEY}");

    // GET / -> embedded Web Console HTML.
    let res = env.client.get(env.url("/")).send().await.expect("web ui");
    assert_eq!(res.status(), 200);
    let ct = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.contains("text/html"), "content-type: {ct}");
    let html = res.text().await.expect("html");
    assert!(html.contains("<!doctype html") || html.contains("<html"));

    // GET /api/presets
    let res = env
        .client
        .get(env.url("/api/presets"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("presets");
    assert_eq!(res.status(), 200);
    let presets: Vec<Value> = res.json().await.expect("presets json");
    assert!(presets.len() >= 12);

    // POST /api/providers with api_key -> stored in secret store, NEVER in config.json.
    let provider_payload = json!({
        "provider": {
            "id": "openai",
            "name": "OpenAI",
            "kind": { "type": "api_key" },
            "protocol": "openai_chat",
            "base_url": "http://127.0.0.1:1/v1",
            "models": [{
                "id": "gpt-4o",
                "display_name": "GPT-4o",
                "context_window": 128000,
                "max_output_tokens": 16384,
                "input_price_per_m": 2.5,
                "output_price_per_m": 10.0,
                "cached_input_price_per_m": 1.25,
                "supports_reasoning": false,
                "supports_tools": true
            }],
            "key_refs": [],
            "enabled": true,
            "proxy": null,
            "extra_headers": {}
        },
        "api_key": "sk-super-secret-provider-key-999"
    });
    let res = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&provider_payload)
        .send()
        .await
        .expect("create provider");
    assert_eq!(res.status(), 200);
    let created: Value = res.json().await.expect("created provider");
    assert_eq!(created["id"], "openai");
    assert_eq!(created["key_refs"][0], "provider:openai:default");

    // Secret store holds api_key; config.json on disk does NOT contain raw key.
    let stored_secret = env
        .state
        .secrets
        .get("provider:openai:default")
        .expect("get secret")
        .expect("secret exists");
    assert!(!stored_secret.is_empty());
    let raw_key_val = stored_secret.as_str().to_string();
    let config_raw = std::fs::read_to_string(env.state.paths.config_file()).expect("read config");
    assert!(config_raw.contains("provider:openai:default"));
    assert!(!config_raw.contains(&raw_key_val));

    // GET /api/providers reports has_keys=true, key_count=1.
    let providers: Vec<Value> = env
        .client
        .get(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("list providers")
        .json()
        .await
        .expect("providers json");
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["has_keys"], true);
    assert_eq!(providers[0]["key_count"], 1);

    // POST /api/groups + GET /api/groups + DELETE.
    let group_payload = json!({
        "id": "coding",
        "name": "Coding",
        "strategy": "smart",
        "sticky_ttl_secs": 600,
        "members": [{
            "provider_id": "openai",
            "model_id": "gpt-4o",
            "key_ref": "provider:openai:default",
            "weight": 1,
            "enabled": true
        }],
        "enabled": true
    });
    let res = env
        .client
        .post(env.url("/api/groups"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&group_payload)
        .send()
        .await
        .expect("create group");
    assert_eq!(res.status(), 200);
    let groups: Vec<Value> = env
        .client
        .get(env.url("/api/groups"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("list groups")
        .json()
        .await
        .expect("groups json");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["id"], "coding");

    // GET /api/agents, POST wire, POST capture profile, GET profiles, disconnect.
    let agents: Vec<Value> = env
        .client
        .get(env.url("/api/agents"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("list agents")
        .json()
        .await
        .expect("agents json");
    assert!(!agents.is_empty());
    assert!(agents.iter().any(|a| a["id"] == "claude-code"));

    let res = env
        .client
        .post(env.url("/api/agents/claude-code/wire"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({ "model": "group/coding" }))
        .send()
        .await
        .expect("wire agent");
    assert_eq!(res.status(), 200);
    let wired: Value = res.json().await.expect("wired status");
    assert_eq!(wired["wired"], true);
    assert_eq!(wired["current_model"], "group/coding");

    let res = env
        .client
        .post(env.url("/api/profiles/capture"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({ "name": "work" }))
        .send()
        .await
        .expect("capture profile");
    assert_eq!(res.status(), 200);
    let profile: Value = res.json().await.expect("profile json");
    assert_eq!(profile["name"], "work");
    assert_eq!(profile["agent_models"]["claude-code"], "group/coding");

    let profiles: Vec<Value> = env
        .client
        .get(env.url("/api/profiles"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("list profiles")
        .json()
        .await
        .expect("profiles json");
    assert_eq!(profiles.len(), 1);

    let res = env
        .client
        .post(env.url("/api/agents/claude-code/disconnect"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("disconnect agent");
    assert_eq!(res.status(), 200);
    let disconnected: Value = res.json().await.expect("disconnected status");
    assert_eq!(disconnected["wired"], false);

    // Redact API: GET, PUT, POST /test (redact and block modes).
    let res = env
        .client
        .get(env.url("/api/redact"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("get redact");
    assert_eq!(res.status(), 200);

    let test_redact: Value = env
        .client
        .post(env.url("/api/redact/test"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({ "text": "token is sk-test-abcdef1234567890" }))
        .send()
        .await
        .expect("redact test")
        .json()
        .await
        .expect("redact test json");
    assert_eq!(test_redact["blocked"], false);
    assert!(
        test_redact["redacted"]
            .as_str()
            .expect("redacted")
            .contains("{{PICA_")
    );
    assert!(!test_redact["matches"].as_array().expect("matches").is_empty());

    let put_cfg = json!({
        "enabled": true,
        "mode": "block",
        "detect_secrets": true,
        "detect_pii": true,
        "custom_terms": [],
        "custom_regexes": [],
        "never_redact": [],
        "session_ttl_secs": 3600
    });
    let res = env
        .client
        .put(env.url("/api/redact"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&put_cfg)
        .send()
        .await
        .expect("put redact");
    assert_eq!(res.status(), 200);
    let test_block: Value = env
        .client
        .post(env.url("/api/redact/test"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({ "text": "key=sk-test-abcdef1234567890" }))
        .send()
        .await
        .expect("block test")
        .json()
        .await
        .expect("block json");
    assert_eq!(test_block["blocked"], true);

    // Client keys CRUD.
    let created_key: Value = env
        .client
        .post(env.url("/api/client-keys"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({ "name": "ci", "daily_budget_usd": 2.5, "daily_token_limit": 50000 }))
        .send()
        .await
        .expect("create client key")
        .json()
        .await
        .expect("ck json");
    let ck_id = created_key["config"]["id"].as_str().expect("ck id").to_string();
    assert!(created_key["raw_key"].as_str().expect("raw key").starts_with("pica-ck-"));

    let patched: Value = env
        .client
        .patch(env.url(&format!("/api/client-keys/{ck_id}")))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .expect("patch ck")
        .json()
        .await
        .expect("patch json");
    assert_eq!(patched["enabled"], false);

    let res = env
        .client
        .delete(env.url(&format!("/api/client-keys/{ck_id}")))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("delete ck");
    assert_eq!(res.status(), 200);

    // Plugins CRUD.
    let plugin_entry = PluginEntry {
        id: "mock-plugin".to_string(),
        name: "Mock Plugin".to_string(),
        executable: "/usr/bin/true".to_string(),
        sha256: "0".repeat(64),
        enabled: true,
        providers: vec!["mock".to_string()],
        args: vec![],
    };
    let res = env
        .client
        .post(env.url("/api/plugins"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&plugin_entry)
        .send()
        .await
        .expect("create plugin");
    assert_eq!(res.status(), 200);
    let patched: Value = env
        .client
        .patch(env.url("/api/plugins/mock-plugin"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .expect("patch plugin")
        .json()
        .await
        .expect("patch plugin json");
    assert_eq!(patched["enabled"], false);
    let plugins: Vec<Value> = env
        .client
        .get(env.url("/api/plugins"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("list plugins")
        .json()
        .await
        .expect("plugins json");
    assert_eq!(plugins.len(), 1);
    let res = env
        .client
        .delete(env.url("/api/plugins/mock-plugin"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("delete plugin");
    assert_eq!(res.status(), 200);

    // Usage & Quotas & Overview endpoints.
    let usage: Value = env
        .client
        .get(env.url("/api/usage?hours=168"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("usage")
        .json()
        .await
        .expect("usage json");
    assert!(usage["summary"].is_object());
    assert!(usage["recent_requests"].is_array());

    let quotas: Vec<Value> = env
        .client
        .get(env.url("/api/quotas"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("quotas")
        .json()
        .await
        .expect("quotas json");
    let _ = quotas;

    let overview: Value = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("overview")
        .json()
        .await
        .expect("overview json");
    assert_eq!(overview["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(overview["secret_backend"], "memory");
    assert_eq!(overview["providers_count"], 1);
    assert_eq!(overview["groups_count"], 1);

    // Cleanup via DELETE provider & group.
    let res = env
        .client
        .delete(env.url("/api/providers/openai"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("delete provider");
    assert_eq!(res.status(), 200);
    assert!(env.state.secrets.get("provider:openai:default").expect("get").is_none());

    let res = env
        .client
        .delete(env.url("/api/groups/coding"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("delete group");
    assert_eq!(res.status(), 200);
}

#[tokio::test]
async fn provider_test_endpoint_and_gemini_streaming_sse() {
    let mock = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "object": "list", "data": [{ "id": "gpt-4o" }] })) }),
        )
        .route(
            "/v1/chat/completions",
            post(|Json(body): Json<Value>| async move {
                let is_stream = body["stream"].as_bool().unwrap_or(false);
                if !is_stream {
                    return Json(json!({
                        "id": "ns1",
                        "model": "gpt-4o",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "Hello non-stream!" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 7, "completion_tokens": 3, "total_tokens": 10 }
                    }))
                    .into_response();
                }
                Response::builder()
                    .status(200)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(concat!(
                        "data: {\"id\":\"s1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello \"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"s1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Gemini!\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"total_tokens\":10}}\n\n",
                        "data: [DONE]\n\n"
                    )))
                    .expect("sse")
            }),
        );
    let (mock_url, _h) = start_mock_upstream(mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        &mock_url,
        vec![model_info("gpt-4o", 2.5, 10.0)],
    ));
    let env = start_test_env(cfg, &[("provider:openai:default", "sk-test")]).await;

    // POST /api/providers/openai/test
    let res = env
        .client
        .post(env.url("/api/providers/openai/test"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .send()
        .await
        .expect("test provider");
    assert_eq!(res.status(), 200);
    let test_res: Value = res.json().await.expect("test result json");
    assert_eq!(test_res["ok"], true);
    assert_eq!(test_res["status"], 200);

    // Gemini client streaming endpoint -> OpenAI upstream SSE.
    let res = env
        .client
        .post(env.url("/v1beta/models/openai/gpt-4o:streamGenerateContent?key=INVALID"))
        .header("x-goog-api-key", LOCAL_KEY)
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "Say hello" }] }]
        }))
        .send()
        .await
        .expect("gemini stream");
    assert_eq!(res.status(), 200);
    let sse = res.text().await.expect("gemini client sse");
    assert!(sse.contains("Hello "), "sse: {sse}");
    assert!(sse.contains("Gemini!"), "sse: {sse}");
    // Ensure query key didn't override valid x-goog-api-key.
    assert!(!sse.contains("401"));

    // Test query `?key=<valid>` extraction on Gemini endpoint.
    let res = env
        .client
        .post(env.url("/v1beta/models/openai/gpt-4o:generateContent") + &format!("?key={LOCAL_KEY}"))
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "Query key auth" }] }]
        }))
        .send()
        .await
        .expect("gemini query key");
    assert_eq!(res.status(), 200);
}


#[cfg(unix)]
#[tokio::test]
async fn plugin_provider_routes_streaming_and_non_streaming_requests() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tempdir");
    let script_path = tmp.path().join("mock-plugin.sh");
    let script = r#"#!/bin/sh
IFS= read -r line
case "$line" in
  *chat.send*)
    printf '%s\n' '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"text_delta","text":"Plugin "}}'
    printf '%s\n' '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"text_delta","text":"Reply!"}}'
    printf '%s\n' '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"usage","input_tokens":10,"output_tokens":5,"cache_read_tokens":0,"reasoning_tokens":0}}'
    printf '%s\n' '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"done","stop_reason":"end_turn"}}'
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{}}'
    ;;
  *plugin.manifest*)
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"id":"mock-plug","name":"Mock Plugin","version":"1.0.0","providers":["plugin-prov"],"supports_quota":false,"supports_login":false}}'
    ;;
  *)
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"unsupported"}}'
    ;;
esac
"#;
    std::fs::write(&script_path, script).expect("write script");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod 755");

    let sha = pica_plugin::compute_file_sha256(&script_path).expect("sha256");

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(ProviderConfig {
        id: "plugin-prov".to_string(),
        name: "Plugin Provider".to_string(),
        kind: ProviderKind::Plugin {
            plugin_id: "mock-plug".to_string(),
        },
        protocol: WireProtocol::OpenAiChat,
        base_url: "plugin://mock-plug".to_string(),
        models: vec![model_info("gpt-4o", 2.5, 10.0)],
        key_refs: Vec::new(),
        keys: Vec::new(),
        enabled: true,
        proxy: None,
        proxy_mode: ProxyMode::default(),
        key_strategy: RoutingStrategy::default(),
        timeout_secs: None,
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
        icon_url: None,
    });
    cfg.upsert_plugin(PluginEntry {
        id: "mock-plug".to_string(),
        name: "Mock Plugin".to_string(),
        executable: script_path.to_string_lossy().to_string(),
        sha256: sha,
        enabled: true,
        providers: vec!["plugin-prov".to_string()],
        args: Vec::new(),
    });

    let env = start_test_env(cfg, &[]).await;

    // 1. Non-streaming request routed through plugin provider.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({
            "model": "plugin-prov/gpt-4o",
            "stream": false,
            "messages": [{ "role": "user", "content": "hi plugin" }]
        }))
        .send()
        .await
        .expect("plugin non-stream");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("plugin json");
    assert_eq!(body["choices"][0]["message"]["content"], "Plugin Reply!");
    assert_eq!(body["usage"]["prompt_tokens"], 10);
    assert_eq!(body["usage"]["completion_tokens"], 5);

    // 2. Streaming request routed through plugin provider.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({
            "model": "plugin-prov/gpt-4o",
            "stream": true,
            "messages": [{ "role": "user", "content": "stream from plugin" }]
        }))
        .send()
        .await
        .expect("plugin stream");
    assert_eq!(res.status(), 200);
    let sse = res.text().await.expect("plugin sse");
    assert!(sse.contains("Plugin "), "sse: {sse}");
    assert!(sse.contains("Reply!"), "sse: {sse}");
    assert!(sse.contains("[DONE]"), "sse: {sse}");

    // 3. Usage DB recorded both requests with plugin provider id and tokens.
    let recent = env.state.db.recent_requests(10).expect("recent");
    assert!(recent.iter().any(|r| {
        r.provider_id == "plugin-prov" && r.input_tokens == 10 && r.output_tokens == 5
    }));
}
// ---------- Upgrade coverage tests ----------

fn sample_usage_record(
    id: &str,
    ts: DateTime<Utc>,
    reasoning_tokens: u64,
    input_tokens: u64,
    output_tokens: u64,
    cost_usd: f64,
) -> UsageRecord {
    UsageRecord {
        id: id.to_string(),
        ts,
        client_key_id: None,
        provider_id: "openai".to_string(),
        model_id: "gpt-4o".to_string(),
        group_id: None,
        protocol: "openai_chat".to_string(),
        status_code: 200,
        input_tokens,
        output_tokens,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens,
        cost_usd,
        latency_ms: 120,
        ttft_ms: Some(50),
        redacted_count: 0,
        streamed: false,
        error_kind: None,
        agent_id: None,
        source: None,
    }
}

#[tokio::test]
async fn provider_update_add_remove_keys_and_validation() {
    let mut cfg = AppConfig::default();
    let mut openai = http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        "https://api.openai.com/v1",
        vec![model_info("gpt-4o", 2.5, 10.0)],
    );
    openai.key_refs = vec!["provider:openai:default".to_string()];
    cfg.upsert_provider(openai);

    let env = start_test_env(cfg, &[("provider:openai:default", "sk-initial-key-123456")]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. Edit provider metadata/models and add a second key when key_refs is omitted (empty).
    let mut edited = http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        "https://api.openai.com/v1",
        vec![model_info("gpt-4o", 3.0, 12.0)],
    );
    edited.name = "OpenAI Edited".to_string();
    edited.enabled = false;
    edited.key_refs.clear();

    let res = env
        .client
        .put(env.url("/api/providers/openai"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &edited,
            "add_api_key": "demo-added-key-one-123456"
        }))
        .send()
        .await
        .expect("update provider");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("update json");
    assert_eq!(body["id"], "openai");
    assert_eq!(body["name"], "OpenAI Edited");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["has_keys"], true);
    assert_eq!(body["key_count"], 2);
    let refs = body["key_refs"].as_array().expect("refs");
    assert!(refs.iter().any(|r| r == "provider:openai:default"));
    assert!(refs.iter().any(|r| r == "provider:openai:k1"));

    assert_eq!(
        env.state
            .secrets
            .get("provider:openai:default")
            .expect("get default")
            .as_deref()
            .map(String::as_str),
        Some("sk-initial-key-123456")
    );
    assert_eq!(
        env.state
            .secrets
            .get("provider:openai:k1")
            .expect("get k1")
            .as_deref()
            .map(String::as_str),
        Some("demo-added-key-one-123456")
    );

    let persisted = AppConfig::load(&env.state.paths).expect("load config");
    let p = persisted.find_provider("openai").expect("persisted provider");
    assert_eq!(p.name, "OpenAI Edited");
    assert!(!p.enabled);
    assert_eq!(p.key_refs.len(), 2);
    assert_eq!(p.models[0].input_price_per_m, 3.0);

    // 2. Add another key while omitting key_refs entirely -> preserves existing refs + k2.
    let res2 = env
        .client
        .put(env.url("/api/providers/openai"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &edited,
            "add_api_key": "demo-added-key-two-123456"
        }))
        .send()
        .await
        .expect("add second key");
    assert_eq!(res2.status(), 200);
    let body2: Value = res2.json().await.expect("add second json");
    assert_eq!(body2["key_count"], 3);
    let refs2 = body2["key_refs"].as_array().expect("refs2");
    assert!(refs2.iter().any(|r| r == "provider:openai:k2"));
    assert_eq!(
        env.state
            .secrets
            .get("provider:openai:k2")
            .expect("get k2")
            .as_deref()
            .map(String::as_str),
        Some("demo-added-key-two-123456")
    );

    // 3. Remove one specific key_ref -> deleted from SecretStore and key_refs, others preserved.
    let res3 = env
        .client
        .put(env.url("/api/providers/openai"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &edited,
            "remove_key_ref": "provider:openai:k1"
        }))
        .send()
        .await
        .expect("remove key");
    assert_eq!(res3.status(), 200);
    let body3: Value = res3.json().await.expect("remove json");
    assert_eq!(body3["key_count"], 2);
    let refs3 = body3["key_refs"].as_array().expect("refs3");
    assert!(!refs3.iter().any(|r| r == "provider:openai:k1"));
    assert!(refs3.iter().any(|r| r == "provider:openai:default"));
    assert!(refs3.iter().any(|r| r == "provider:openai:k2"));
    assert!(env
        .state
        .secrets
        .get("provider:openai:k1")
        .expect("get removed")
        .is_none());

    // 4. Validation: body id mismatch, foreign remove_key_ref prefix, unknown provider.
    let mut mismatched = edited.clone();
    mismatched.id = "other".to_string();
    let bad_id = env
        .client
        .put(env.url("/api/providers/openai"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "provider": &mismatched }))
        .send()
        .await
        .expect("bad id");
    assert_eq!(bad_id.status(), 400);

    let bad_remove = env
        .client
        .put(env.url("/api/providers/openai"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &edited,
            "remove_key_ref": "provider:anthropic:default"
        }))
        .send()
        .await
        .expect("bad remove");
    assert_eq!(bad_remove.status(), 400);

    let missing = env
        .client
        .put(env.url("/api/providers/does-not-exist"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "provider": &edited }))
        .send()
        .await
        .expect("missing provider");
    assert_eq!(missing.status(), 404);

    // 5. Adding a key to a provider with no key_refs uses `provider:<id>:default`.
    let blank = ProviderConfig {
        key_refs: Vec::new(),
        ..http_provider(
            "blank",
            WireProtocol::OpenAiChat,
            "https://api.example.com/v1",
            Vec::new(),
        )
    };
    let create_blank = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "provider": &blank }))
        .send()
        .await
        .expect("create blank");
    assert_eq!(create_blank.status(), 200);

    let blank_res = env
        .client
        .put(env.url("/api/providers/blank"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &blank,
            "add_api_key": "demo-blank-key-123456"
        }))
        .send()
        .await
        .expect("add blank key");
    assert_eq!(blank_res.status(), 200);
    let blank_body: Value = blank_res.json().await.expect("blank json");
    assert_eq!(blank_body["key_count"], 1);
    assert_eq!(blank_body["key_refs"][0], "provider:blank:default");
}

#[tokio::test]
async fn provider_fetch_models_openai_anthropic_gemini_and_ollama_fallback() {
    let expected_openai_auth = format!("Bearer {}", ["demo", "-openai-key-123456"].concat());
    let openai_router = Router::new().route(
        "/v1/models",
        get(move |headers: HeaderMap| {
            let expected = expected_openai_auth.clone();
            async move {
                let ok = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v == expected);
            if !ok {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "bad authorization header"})),
                )
                    .into_response();
            }
            (
                StatusCode::OK,
                Json(json!({
                    "object": "list",
                    "data": [
                        {"id": "gpt-4o", "name": "Fetched GPT-4o"},
                        {"id": "gpt-4.1"},
                        {"id": "brand-new-openai"}
                    ]
                })),
            )
                .into_response()
            }
        }),
    );
    let (openai_url, _h1) = start_mock_upstream(openai_router).await;

    let anthropic_router = Router::new().route(
        "/v1/models",
        get(|headers: HeaderMap| async move {
            let key_ok = headers
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                == Some("demo-ant-key-123456");
            let ver_ok = headers
                .get("anthropic-version")
                .and_then(|v| v.to_str().ok())
                == Some("2023-06-01");
            if !(key_ok && ver_ok) {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "missing anthropic headers"})),
                )
                    .into_response();
            }
            (
                StatusCode::OK,
                Json(json!({
                    "data": [
                        {
                            "id": "claude-sonnet-4-20250514",
                            "display_name": "Claude Sonnet 4"
                        },
                        {
                            "id": "claude-future-2026",
                            "display_name": "Claude Future"
                        }
                    ]
                })),
            )
                .into_response()
        }),
    );
    let (anthropic_url, _h2) = start_mock_upstream(anthropic_router).await;

    let gemini_router = Router::new().route(
        "/v1beta/models",
        get(|headers: HeaderMap| async move {
            let key_ok = headers
                .get("x-goog-api-key")
                .and_then(|v| v.to_str().ok())
                == Some("demo-gemini-key-123456");
            if !key_ok {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "bad google api key"})),
                )
                    .into_response();
            }
            (
                StatusCode::OK,
                Json(json!({
                    "models": [
                        {
                            "name": "models/gemini-2.5-pro",
                            "displayName": "Gemini 2.5 Pro",
                            "inputTokenLimit": 1048576,
                            "outputTokenLimit": 65536
                        },
                        {
                            "name": "models/gemini-custom-live",
                            "displayName": "Gemini Custom",
                            "inputTokenLimit": 500000,
                            "outputTokenLimit": 10000
                        }
                    ]
                })),
            )
                .into_response()
        }),
    );
    let (gemini_url, _h3) = start_mock_upstream(gemini_router).await;

    let ollama_router = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": "not found"})),
                )
            }),
        )
        .route(
            "/api/tags",
            get(|| async {
                Json(json!({
                    "models": [
                        {"name": "llama3.2:latest"},
                        {"name": "qwen2.5-coder:14b"}
                    ]
                }))
            }),
        );
    let (ollama_url, _h4) = start_mock_upstream(ollama_router).await;

    let mut cfg = AppConfig::default();
    // Existing model pricing must be preserved for known IDs.
    cfg.upsert_provider(http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        &format!("{openai_url}/v1"),
        vec![model_info("gpt-4o", 9.99, 19.99)],
    ));
    cfg.upsert_provider(http_provider(
        "anthropic",
        WireProtocol::Anthropic,
        &anthropic_url,
        Vec::new(),
    ));
    cfg.upsert_provider(http_provider(
        "gemini",
        WireProtocol::Gemini,
        &format!("{gemini_url}/v1beta"),
        Vec::new(),
    ));
    cfg.upsert_provider(ProviderConfig {
        id: "ollama".to_string(),
        name: "Ollama".to_string(),
        kind: ProviderKind::Local,
        protocol: WireProtocol::OpenAiChat,
        base_url: format!("{ollama_url}/v1"),
        models: Vec::new(),
        key_refs: Vec::new(),
        keys: Vec::new(),
        enabled: true,
        proxy: None,
        proxy_mode: ProxyMode::default(),
        key_strategy: RoutingStrategy::default(),
        timeout_secs: None,
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
        icon_url: None,
    });
    cfg.upsert_provider(ProviderConfig {
        id: "plug-prov".to_string(),
        name: "Plugin Provider".to_string(),
        kind: ProviderKind::Plugin {
            plugin_id: "mock-plug".to_string(),
        },
        protocol: WireProtocol::OpenAiChat,
        base_url: "plugin://mock-plug".to_string(),
        models: Vec::new(),
        key_refs: Vec::new(),
        keys: Vec::new(),
        enabled: true,
        proxy: None,
        proxy_mode: ProxyMode::default(),
        key_strategy: RoutingStrategy::default(),
        timeout_secs: None,
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
        icon_url: None,
    });

    let env = start_test_env(
        cfg,
        &[
            ("provider:openai:default", "demo-openai-key-123456"),
            ("provider:anthropic:default", "demo-ant-key-123456"),
            ("provider:gemini:default", "demo-gemini-key-123456"),
        ],
    )
    .await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // OpenAI discovery
    let res = env
        .client
        .post(env.url("/api/providers/openai/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("openai fetch");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("openai json");
    assert_eq!(body["added"], 2);
    assert_eq!(body["total"], 3);
    assert_eq!(body["provider"]["id"], "openai");
    assert_eq!(body["provider"]["has_keys"], true);
    let models = body["provider"]["models"].as_array().expect("models");
    let gpt4o = models
        .iter()
        .find(|m| m["id"] == "gpt-4o")
        .expect("gpt-4o present");
    assert!((gpt4o["input_price_per_m"].as_f64().expect("float") - 9.99).abs() < 1e-9);
    assert_eq!(gpt4o["context_window"], 128_000);
    let gpt41 = models
        .iter()
        .find(|m| m["id"] == "gpt-4.1")
        .expect("gpt-4.1 added from preset");
    assert_eq!(gpt41["context_window"], 1_047_576);
    assert!((gpt41["input_price_per_m"].as_f64().expect("float") - 2.0).abs() < 1e-9);
    let new_openai = models
        .iter()
        .find(|m| m["id"] == "brand-new-openai")
        .expect("brand-new-openai added");
    assert_eq!(new_openai["display_name"], "brand-new-openai");
    assert_eq!(new_openai["context_window"], 128_000);
    assert_eq!(new_openai["max_output_tokens"], 8_192);

    // Anthropic discovery strips/reports display_name and keeps preset limits/pricing.
    let res = env
        .client
        .post(env.url("/api/providers/anthropic/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("anthropic fetch");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("anthropic json");
    assert_eq!(body["added"], 2);
    assert_eq!(body["total"], 2);
    let models = body["provider"]["models"].as_array().expect("anthropic models");
    let sonnet = models
        .iter()
        .find(|m| m["id"] == "claude-sonnet-4-20250514")
        .expect("sonnet");
    assert_eq!(sonnet["display_name"], "Claude Sonnet 4");
    assert_eq!(sonnet["context_window"], 200_000);
    assert!((sonnet["input_price_per_m"].as_f64().expect("float") - 3.0).abs() < 1e-9);
    let future = models
        .iter()
        .find(|m| m["id"] == "claude-future-2026")
        .expect("claude future");
    assert_eq!(future["display_name"], "Claude Future");
    assert_eq!(future["context_window"], 200_000);
    assert_eq!(future["max_output_tokens"], 64_000);
    assert_eq!(future["supports_vision"], true);
    assert_eq!(future["supports_reasoning"], true);

    // Gemini discovery strips "models/" prefix and reports token limits.
    let res = env
        .client
        .post(env.url("/api/providers/gemini/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("gemini fetch");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("gemini json");
    assert_eq!(body["added"], 2);
    assert_eq!(body["total"], 2);
    let models = body["provider"]["models"].as_array().expect("gemini models");
    let pro = models
        .iter()
        .find(|m| m["id"] == "gemini-2.5-pro")
        .expect("gemini pro stripped id");
    assert_eq!(pro["display_name"], "Gemini 2.5 Pro");
    assert_eq!(pro["context_window"], 1_048_576);
    assert!((pro["input_price_per_m"].as_f64().expect("float") - 1.25).abs() < 1e-9);
    let custom = models
        .iter()
        .find(|m| m["id"] == "gemini-custom-live")
        .expect("gemini custom");
    assert_eq!(custom["display_name"], "Gemini Custom");
    assert_eq!(custom["context_window"], 500_000);
    assert_eq!(custom["max_output_tokens"], 10_000);

    // Ollama fallback: /v1/models returns 404 -> falls back to <origin>/api/tags.
    let res = env
        .client
        .post(env.url("/api/providers/ollama/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("ollama fetch");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("ollama json");
    assert_eq!(body["added"], 2);
    assert_eq!(body["total"], 2);
    let models = body["provider"]["models"].as_array().expect("ollama models");
    let llama = models
        .iter()
        .find(|m| m["id"] == "llama3.2:latest")
        .expect("llama latest");
    assert_eq!(llama["context_window"], 128_000);
    assert_eq!(llama["max_output_tokens"], 8_192);
    let qwen = models
        .iter()
        .find(|m| m["id"] == "qwen2.5-coder:14b")
        .expect("qwen preset id");
    assert_eq!(qwen["context_window"], 32_768);
    assert_eq!(qwen["max_output_tokens"], 8_192);

    // Persisted config contains all newly discovered models.
    let persisted = AppConfig::load(&env.state.paths).expect("load persisted config");
    assert!(persisted
        .find_provider("openai")
        .expect("openai")
        .models
        .iter()
        .any(|m| m.id == "brand-new-openai"));
    assert!(persisted
        .find_provider("ollama")
        .expect("ollama")
        .models
        .iter()
        .any(|m| m.id == "llama3.2:latest"));

    // Plugin provider whose plugin is not registered returns 404.
    let plug_res = env
        .client
        .post(env.url("/api/providers/plug-prov/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("plugin fetch models");
    assert_eq!(plug_res.status(), 404);
}

#[tokio::test]
async fn usage_series_recent_filter_reasoning_and_redaction_summary() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");
    let now = Utc::now();

    // Seed usage records: recent (2h), mid (30h), old (10 days).
    env.state
        .db
        .record_request(&sample_usage_record(
            "req-recent",
            now - ChronoDuration::hours(2),
            77,
            100,
            50,
            0.02,
        ))
        .expect("record recent");
    env.state
        .db
        .record_request(&sample_usage_record(
            "req-mid",
            now - ChronoDuration::hours(30),
            33,
            10,
            5,
            0.005,
        ))
        .expect("record mid");
    env.state
        .db
        .record_request(&sample_usage_record(
            "req-old",
            now - ChronoDuration::days(10),
            500,
            1000,
            500,
            0.5,
        ))
        .expect("record old");

    // 48h window: hourly buckets, 2 recent requests, 110 reasoning tokens.
    let usage_48: Value = env
        .client
        .get(env.url("/api/usage?hours=48"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("usage 48")
        .json()
        .await
        .expect("usage 48 json");
    assert_eq!(usage_48["summary"]["total_requests"], 2);
    assert_eq!(usage_48["summary"]["total_reasoning_tokens"], 110);
    let series_48 = usage_48["series"].as_array().expect("series 48");
    assert!(series_48.len() >= 49, "expected continuous hourly buckets");
    assert!(series_48.iter().all(|b| {
        b["label"]
            .as_str()
            .is_some_and(|l| l.len() == 5 && l.ends_with(":00"))
    }));
    let series_reasoning: u64 = series_48
        .iter()
        .map(|b| b["reasoning_tokens"].as_u64().expect("reasoning bucket"))
        .sum();
    assert_eq!(series_reasoning, 110);
    let recent_48 = usage_48["recent_requests"].as_array().expect("recent 48");
    assert_eq!(recent_48.len(), 2);
    assert!(recent_48.iter().any(|r| r["id"] == "req-recent"));
    assert!(recent_48.iter().any(|r| r["id"] == "req-mid"));
    assert!(!recent_48.iter().any(|r| r["id"] == "req-old"));

    // 168h window: daily buckets (`MM-DD`).
    let usage_168: Value = env
        .client
        .get(env.url("/api/usage?hours=168"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("usage 168")
        .json()
        .await
        .expect("usage 168 json");
    assert_eq!(usage_168["summary"]["total_requests"], 2);
    assert_eq!(usage_168["summary"]["total_reasoning_tokens"], 110);
    let series_168 = usage_168["series"].as_array().expect("series 168");
    assert!(series_168.len() >= 7);
    assert!(series_168.iter().all(|b| {
        b["label"].as_str().is_some_and(|l| {
            l.len() == 5 && l.as_bytes().get(2) == Some(&b'-') && l.as_bytes()[0].is_ascii_digit()
        })
    }));
    let series_reasoning_168: u64 = series_168
        .iter()
        .map(|b| b["reasoning_tokens"].as_u64().expect("reasoning bucket"))
        .sum();
    assert_eq!(series_reasoning_168, 110);

    // hours=0 means all-time (last 365 days): includes old request (500 reasoning).
    let usage_all: Value = env
        .client
        .get(env.url("/api/usage?hours=0"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("usage all")
        .json()
        .await
        .expect("usage all json");
    assert_eq!(usage_all["summary"]["total_requests"], 3);
    assert_eq!(usage_all["summary"]["total_reasoning_tokens"], 610);
    let series_all = usage_all["series"].as_array().expect("series all");
    assert!(series_all.len() >= 365);
    let series_reasoning_all: u64 = series_all
        .iter()
        .map(|b| b["reasoning_tokens"].as_u64().expect("reasoning bucket"))
        .sum();
    assert_eq!(series_reasoning_all, 610);
    assert_eq!(
        usage_all["recent_requests"]
            .as_array()
            .expect("recent all")
            .len(),
        3
    );

    // Overview includes reasoning in usage_24h and redaction_7d summary.
    let overview: Value = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("overview")
        .json()
        .await
        .expect("overview json");
    assert_eq!(overview["usage_24h"]["total_reasoning_tokens"], 77);
    assert_eq!(
        overview["redaction_7d"]["daily_counts"]
            .as_array()
            .expect("overview daily counts")
            .len(),
        7
    );

    // Redaction dry-run test restores original text from the same ephemeral session.
    let fake_secret_text = ["sk", "-test-1234567890abcdefghij"].concat();
    let test_email = format!("{}@{}", "alice", "acme-corp.io");
    let sample_text = format!(
        "My API key is {fake_secret_text} and email {test_email} for testing."
    );
    let test_res: Value = env
        .client
        .post(env.url("/api/redact/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "text": &sample_text }))
        .send()
        .await
        .expect("redact test")
        .json()
        .await
        .expect("redact test json");
    assert_eq!(test_res["blocked"], false);
    let redacted = test_res["redacted"].as_str().expect("redacted str");
    let restored = test_res["restored"].as_str().expect("restored str");
    assert_ne!(redacted, sample_text);
    assert!(redacted.contains("{{PICA_"), "redacted: {redacted}");
    assert_eq!(restored, sample_text);
    assert!(
        test_res["matches"]
            .as_array()
            .expect("matches")
            .len()
            >= 2
    );

    // Seed redaction audit events and check GET /api/redact?days=7 summary.
    for (idx, request_id, kind) in [
        ("1", "req-a", "openai_key"),
        ("2", "req-a", "openai_key"),
        ("3", "req-b", "email"),
    ] {
        env.state
            .db
            .record_redaction_event(&RedactionEventRecord {
                id: None,
                ts: Utc::now(),
                request_id: request_id.to_string(),
                kind: kind.to_string(),
                action: "redact".to_string(),
                value_len: 10,
                prefix_hint: "***".to_string(),
            })
            .expect("record redaction event");
        let _ = idx;
    }

    let redact_7: Value = env
        .client
        .get(env.url("/api/redact?days=7"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("get redact")
        .json()
        .await
        .expect("get redact json");
    assert!(redact_7["config"].is_object());
    assert_eq!(redact_7["summary"]["total_events"], 3);
    assert_eq!(redact_7["summary"]["unique_requests"], 2);
    assert_eq!(redact_7["summary"]["by_kind"]["openai_key"], 2);
    assert_eq!(redact_7["summary"]["by_kind"]["email"], 1);
    let daily = redact_7["summary"]["daily_counts"]
        .as_array()
        .expect("daily counts");
    assert_eq!(daily.len(), 7);
    let daily_sum: u64 = daily
        .iter()
        .map(|d| d["count"].as_u64().expect("count"))
        .sum();
    assert_eq!(daily_sum, 3);
    assert_eq!(
        daily.last().expect("last day")["label"],
        Utc::now().format("%m-%d").to_string()
    );
    assert_eq!(
        redact_7["recent_events"]
            .as_array()
            .expect("recent events")
            .len(),
        3
    );

    // Clamping: default days = 7, days=0 -> 1, days=999 -> 90.
    let redact_default: Value = env
        .client
        .get(env.url("/api/redact"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("redact default")
        .json()
        .await
        .expect("redact default json");
    assert_eq!(
        redact_default["summary"]["daily_counts"]
            .as_array()
            .expect("default counts")
            .len(),
        7
    );

    let redact_1: Value = env
        .client
        .get(env.url("/api/redact?days=0"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("redact days 0")
        .json()
        .await
        .expect("redact days 0 json");
    assert_eq!(
        redact_1["summary"]["daily_counts"]
            .as_array()
            .expect("days 1 counts")
            .len(),
        1
    );

    let redact_90: Value = env
        .client
        .get(env.url("/api/redact?days=999"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("redact days 999")
        .json()
        .await
        .expect("redact days 999 json");
    assert_eq!(
        redact_90["summary"]["daily_counts"]
            .as_array()
            .expect("days 90 counts")
            .len(),
        90
    );

    // Mode block returns blocked=true and leaves text unchanged while still restoring it.
    let block_cfg = RedactConfig {
        mode: RedactMode::Block,
        ..Default::default()
    };
    let put_redact = env
        .client
        .put(env.url("/api/redact"))
        .header(header::AUTHORIZATION, &auth)
        .json(&block_cfg)
        .send()
        .await
        .expect("put redact block");
    assert_eq!(put_redact.status(), 200);

    let block_res: Value = env
        .client
        .post(env.url("/api/redact/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "text": &sample_text }))
        .send()
        .await
        .expect("redact test block")
        .json()
        .await
        .expect("redact test block json");
    assert_eq!(block_res["blocked"], true);
    assert_eq!(block_res["redacted"], sample_text);
    assert_eq!(block_res["restored"], sample_text);
    let matches = block_res["matches"].as_array().expect("block matches");
    assert!(!matches.is_empty());
    assert!(matches.iter().all(|m| m["action"] == "block"));
}

#[cfg(unix)]
#[tokio::test]
async fn plugin_auto_sha256_probe_models_quotas_and_tamper_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tempdir");
    let script_path = tmp.path().join("full-plugin.sh");
    let script = r#"#!/bin/sh
IFS= read -r line
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
case "$line" in
  *plugin.manifest*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"full-plug","name":"Full Plugin","version":"2.0.0","providers":["full-prov"],"supports_quota":true,"supports_login":true}}\n' "$id"
    ;;
  *auth.status*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"authenticated":true,"account_label":"acct@example.com"}}\n' "$id"
    ;;
  *auth.login*)
    case "$line" in
      *'"mode":"add"'*)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"authenticated":true,"account_label":"acct@example.com (+1)","details":"added account","count":2,"accounts":[{"id":"u1","site_id":"full","label":"acct@example.com","authenticated":true,"active":true},{"id":"u2","site_id":"full","label":"second@example.com","authenticated":true,"active":false}]}}\n' "$id"
        ;;
      *)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"authenticated":true,"account_label":"acct@example.com","details":"signed in"}}\n' "$id"
        ;;
    esac
    ;;
  *'"provider_id":"ai-prov"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":[{"id":"ai-live","display_name":"AI Live","context_window":1000000,"max_output_tokens":128000,"supports_vision":true,"supports_reasoning":true,"reasoning_levels":["low","high"]}]}\n' "$id"
    ;;
  *models.list*)
    printf '{"jsonrpc":"2.0","id":%s,"result":[{"id":"gpt-4o","display_name":"GPT-4o","context_window":128000,"max_output_tokens":8192}]}\n' "$id"
    ;;
  *quota.fetch*)
    printf '{"jsonrpc":"2.0","id":%s,"result":[{"member_key":"full-prov:gpt-4o","window_name":"5h","remaining_pct":42.5,"resets_at":null,"remaining_usd":null,"updated_at":"2026-12-28T00:00:00Z"}]}\n' "$id"
    ;;
  *)
    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unsupported"}}\n' "$id"
    ;;
esac
"#;
    std::fs::write(&script_path, script).expect("write plugin script");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod plugin script");
    let expected_sha = pica_plugin::compute_file_sha256(&script_path).expect("sha256");
    let script_path_str = script_path.to_string_lossy().to_string();

    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. POST /api/plugins with empty sha256 auto-computes the digest.
    let create_res = env
        .client
        .post(env.url("/api/plugins"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "id": "full-plug",
            "name": "Full Plugin",
            "executable": script_path_str,
            "sha256": "",
            "enabled": true,
            "providers": ["full-prov"],
            "args": []
        }))
        .send()
        .await
        .expect("create plugin");
    assert_eq!(create_res.status(), 200);
    let created: Value = create_res.json().await.expect("created plugin json");
    assert_eq!(created["id"], "full-plug");
    assert_eq!(created["sha256"], expected_sha);
    assert_eq!(created["sha256"].as_str().expect("sha str").len(), 64);
    assert_eq!(
        AppConfig::load(&env.state.paths)
            .expect("load config")
            .find_plugin("full-plug")
            .expect("plugin persisted")
            .sha256,
        expected_sha
    );

    // 2. Missing executable with empty sha256 -> 400 Bad Request.
    let missing_res = env
        .client
        .post(env.url("/api/plugins"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "id": "missing-plug",
            "name": "Missing",
            "executable": "/definitely/not/a/real/plugin-binary",
            "sha256": "",
            "enabled": true,
            "providers": [],
            "args": []
        }))
        .send()
        .await
        .expect("create missing plugin");
    assert_eq!(missing_res.status(), 400);

    // 3. Probe unknown plugin -> 404.
    let probe_missing = env
        .client
        .post(env.url("/api/plugins/no-such/probe"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("probe missing");
    assert_eq!(probe_missing.status(), 404);

    // 4. Probe registered plugin -> manifest + auth_status.
    let probe_res = env
        .client
        .post(env.url("/api/plugins/full-plug/probe"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("probe plugin");
    assert_eq!(probe_res.status(), 200);
    let probe: Value = probe_res.json().await.expect("probe json");
    assert_eq!(probe["manifest"]["id"], "full-plug");
    assert_eq!(probe["manifest"]["version"], "2.0.0");
    assert_eq!(probe["manifest"]["supports_quota"], true);
    assert_eq!(probe["auth_status"]["authenticated"], true);
    assert_eq!(probe["auth_status"]["account_label"], "acct@example.com");

    // 4b. Plugin login on unknown plugin -> 404; on registered supports_login=true plugin -> 200.
    let login_missing = env
        .client
        .post(env.url("/api/plugins/no-such/login"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("login missing");
    assert_eq!(login_missing.status(), 404);

    let login_res = env
        .client
        .post(env.url("/api/plugins/full-plug/login"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("login plugin");
    assert_eq!(login_res.status(), 200);
    let login_body: Value = login_res.json().await.expect("login json");
    assert_eq!(login_body["ok"], true);
    assert_eq!(login_body["manifest"]["id"], "full-plug");
    assert_eq!(login_body["manifest"]["supports_login"], true);
    assert_eq!(login_body["auth_status"]["authenticated"], true);
    assert_eq!(login_body["auth_status"]["account_label"], "acct@example.com");
    assert_eq!(login_body["auth_status"]["details"], "signed in");
    assert!(login_body["latency_ms"].is_u64());

    // 4b-2. Plugin login with optional JSON params forwards params and returns multi-account fields.
    let login_add_res = env
        .client
        .post(env.url("/api/plugins/full-plug/login"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "mode": "add", "site": "full" }))
        .send()
        .await
        .expect("login plugin add mode");
    assert_eq!(login_add_res.status(), 200);
    let login_add_body: Value = login_add_res.json().await.expect("login add json");
    assert_eq!(login_add_body["ok"], true);
    assert_eq!(login_add_body["auth_status"]["count"], 2);
    assert_eq!(
        login_add_body["auth_status"]["accounts"]
            .as_array()
            .expect("accounts array")
            .len(),
        2
    );

    // Non-object JSON payload -> 400.
    let login_bad_res = env
        .client
        .post(env.url("/api/plugins/full-plug/login"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!(["not-an-object"]))
        .send()
        .await
        .expect("login invalid json");
    assert_eq!(login_bad_res.status(), 400);

    // 4c. Disabled plugin login -> 400; plugin with supports_login=false -> 400.
    let no_login_script = tmp.path().join("no-login-plugin.sh");
    let no_login_body = r#"#!/bin/sh
IFS= read -r line
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
case "$line" in
  *plugin.manifest*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"no-login","name":"No Login","version":"1.0.0","providers":[],"supports_quota":false,"supports_login":false}}\n' "$id"
    ;;
  *)
    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unsupported"}}\n' "$id"
    ;;
esac
"#;
    std::fs::write(&no_login_script, no_login_body).expect("write no-login script");
    std::fs::set_permissions(&no_login_script, std::fs::Permissions::from_mode(0o755))
        .expect("chmod no-login script");
    let create_no_login = env
        .client
        .post(env.url("/api/plugins"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "id": "no-login",
            "name": "No Login",
            "executable": no_login_script.to_string_lossy(),
            "sha256": "",
            "enabled": true,
            "providers": [],
            "args": []
        }))
        .send()
        .await
        .expect("create no-login plugin");
    assert_eq!(create_no_login.status(), 200);

    let unsupported_login = env
        .client
        .post(env.url("/api/plugins/no-login/login"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("unsupported login");
    assert_eq!(unsupported_login.status(), 400);
    let unsupported_err: Value = unsupported_login.json().await.expect("unsupported err json");
    assert!(unsupported_err["error"]
        .as_str()
        .is_some_and(|m| m.contains("does not support interactive login")));

    let disable_res = env
        .client
        .patch(env.url("/api/plugins/no-login"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .expect("disable no-login");
    assert_eq!(disable_res.status(), 200);
    let disabled_login = env
        .client
        .post(env.url("/api/plugins/no-login/login"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("disabled login");
    assert_eq!(disabled_login.status(), 400);

    // 5. Plugin model discovery.
    let models_res = env
        .client
        .post(env.url("/api/plugins/full-plug/models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("plugin models");
    assert_eq!(models_res.status(), 200);
    let models: Value = models_res.json().await.expect("plugin models json");
    let m_arr = models["models"].as_array().expect("plugin models array");
    assert_eq!(m_arr.len(), 1);
    assert_eq!(m_arr[0]["id"], "gpt-4o");
    assert_eq!(m_arr[0]["display_name"], "GPT-4o");
    assert_eq!(m_arr[0]["context_window"], 128_000);

    // 5a. Optional plugin models request params are forwarded to the plugin.
    let filtered_models_res = env
        .client
        .post(env.url("/api/plugins/full-plug/models"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "provider_id": "ai-prov", "fresh": true }))
        .send()
        .await
        .expect("plugin filtered models");
    assert_eq!(filtered_models_res.status(), 200);
    let filtered_models: Value = filtered_models_res
        .json()
        .await
        .expect("filtered models json");
    let filtered_arr = filtered_models["models"]
        .as_array()
        .expect("filtered models array");
    assert_eq!(filtered_arr.len(), 1);
    assert_eq!(filtered_arr[0]["id"], "ai-live");
    assert_eq!(filtered_arr[0]["supports_vision"], true);
    assert_eq!(filtered_arr[0]["reasoning_levels"], json!(["low", "high"]));

    let bad_models_res = env
        .client
        .post(env.url("/api/plugins/full-plug/models"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!(["not-an-object"]))
        .send()
        .await
        .expect("plugin models invalid payload");
    assert_eq!(bad_models_res.status(), 400);

    // 5b. Plugin provider fetch-models uses the plugin instead of HTTP probing,
    // replaces untouched stale catalog entries, and preserves user-modified models.
    env.state
        .mutate_config(|cfg| {
            let mut stale = model_info("stale-old-model", 0.0, 0.0);
            stale.context_window = 16_384;
            let mut pinned = model_info("custom-pinned-model", 0.0, 0.0);
            pinned.user_modified = true;
            cfg.upsert_provider(ProviderConfig {
                id: "ai-prov".to_string(),
                name: "AI Provider".to_string(),
                kind: ProviderKind::Plugin { plugin_id: "full-plug".to_string() },
                protocol: WireProtocol::OpenAiChat,
                base_url: "plugin://full-plug".to_string(),
                models: vec![stale, pinned],
                key_refs: Vec::new(),
                keys: Vec::new(),
                enabled: true,
                proxy: None,
                proxy_mode: ProxyMode::default(),
                key_strategy: RoutingStrategy::default(),
                timeout_secs: None,
                extra_headers: BTreeMap::new(),
                extra_query_params: BTreeMap::new(),
                skip_redaction: None,
                icon_url: None,
            });
            Ok(())
        })
        .expect("seed plugin provider");

    let plugin_fetch_res = env
        .client
        .post(env.url("/api/providers/ai-prov/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("plugin provider fetch models");
    assert_eq!(plugin_fetch_res.status(), 200);
    let plugin_fetch: Value = plugin_fetch_res
        .json()
        .await
        .expect("plugin provider fetch json");
    assert_eq!(plugin_fetch["added"], 1);
    assert_eq!(plugin_fetch["total"], 2);
    let provider_models = plugin_fetch["provider"]["models"]
        .as_array()
        .expect("plugin provider models");
    assert!(provider_models
        .iter()
        .all(|m| m["id"] != "stale-old-model"));
    assert!(provider_models
        .iter()
        .any(|m| m["id"] == "custom-pinned-model"));
    let ai_live = provider_models
        .iter()
        .find(|m| m["id"] == "ai-live")
        .expect("ai-live fetched");
    assert_eq!(ai_live["display_name"], "AI Live");
    assert_eq!(ai_live["context_window"], 1_000_000);
    assert_eq!(ai_live["max_output_tokens"], 128_000);
    assert_eq!(ai_live["supports_vision"], true);
    assert_eq!(ai_live["supports_reasoning"], true);
    assert_eq!(ai_live["reasoning_levels"], json!(["low", "high"]));

    let persisted_plugin_provider = AppConfig::load(&env.state.paths)
        .expect("load persisted config")
        .find_provider("ai-prov")
        .expect("ai-prov persisted")
        .clone();
    assert_eq!(
        persisted_plugin_provider
            .models
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["custom-pinned-model", "ai-live"]
    );

    // 6. Quota refresh ignores unconfigured plugin providers, and once configured
    // ingests into RouterEngine and persists to UsageDb.
    let quotas_before: Value = env
        .client
        .get(env.url("/api/quotas"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("quotas before")
        .json()
        .await
        .expect("quotas before json");
    assert!(quotas_before.as_array().expect("array").is_empty());

    let unconfigured_refresh_res = env
        .client
        .post(env.url("/api/plugins/full-plug/refresh-quotas"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("refresh quotas before provider configured");
    assert_eq!(unconfigured_refresh_res.status(), 200);
    let unconfigured_refreshed: Value = unconfigured_refresh_res
        .json()
        .await
        .expect("unconfigured refresh json");
    assert_eq!(unconfigured_refreshed["updated"], 0);
    assert!(unconfigured_refreshed["quotas"]
        .as_array()
        .expect("quotas array")
        .is_empty());
    assert!(env.state.db.list_quotas().expect("db quotas").is_empty());

    env.state
        .mutate_config(|cfg| {
            cfg.upsert_provider(ProviderConfig {
                id: "full-prov".to_string(),
                name: "Full Provider".to_string(),
                kind: ProviderKind::Plugin {
                    plugin_id: "full-plug".to_string(),
                },
                protocol: WireProtocol::OpenAiChat,
                base_url: "plugin://full-plug".to_string(),
                models: vec![model_info("gpt-4o", 0.0, 0.0)],
                key_refs: Vec::new(),
                keys: Vec::new(),
                enabled: true,
                proxy: None,
                proxy_mode: ProxyMode::default(),
                key_strategy: RoutingStrategy::default(),
                timeout_secs: None,
                extra_headers: BTreeMap::new(),
                extra_query_params: BTreeMap::new(),
                skip_redaction: None,
                icon_url: None,
            });
            Ok(())
        })
        .expect("seed full-prov plugin provider");

    let refresh_res = env
        .client
        .post(env.url("/api/plugins/full-plug/refresh-quotas"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("refresh quotas");
    assert_eq!(refresh_res.status(), 200);
    let refreshed: Value = refresh_res.json().await.expect("refresh json");
    let quotas_arr = refreshed["quotas"].as_array().expect("quotas array");
    assert_eq!(quotas_arr.len(), 1);
    assert_eq!(quotas_arr[0]["member_key"], "full-prov:gpt-4o");
    assert_eq!(quotas_arr[0]["window_name"], "5h");
    assert!((quotas_arr[0]["remaining_pct"].as_f64().expect("pct") - 42.5).abs() < 1e-9);

    let quotas_after: Value = env
        .client
        .get(env.url("/api/quotas"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("quotas after")
        .json()
        .await
        .expect("quotas after json");
    let after_arr = quotas_after.as_array().expect("after array");
    assert_eq!(after_arr.len(), 1);
    assert_eq!(after_arr[0]["member_key"], "full-prov:gpt-4o");
    assert_eq!(
        env.state.db.list_quotas().expect("db quotas").len(),
        1
    );

    // 7. Tampering the executable fails closed on probe with 503.
    std::fs::write(&script_path, format!("{script}\n# tampered\n")).expect("tamper plugin script");
    let tampered_res = env
        .client
        .post(env.url("/api/plugins/full-plug/probe"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("tampered probe");
    assert_eq!(tampered_res.status(), 503);
    let err_body: Value = tampered_res.json().await.expect("tampered error json");
    assert!(err_body["error"]
        .as_str()
        .is_some_and(|m| m.to_ascii_lowercase().contains("checksum mismatch")));
}

#[tokio::test]
async fn declarative_agent_manifests_crud_and_validation() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // Empty initially.
    let list0: Value = env
        .client
        .get(env.url("/api/agents/declarative"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("list declarative")
        .json()
        .await
        .expect("list declarative json");
    assert_eq!(list0.as_array().expect("array").len(), 0);

    let valid_yaml = r#"
id: e2e-decl
name: E2E Declarative
protocol: openai_chat
files:
  - path: "~/.e2e-decl/config.json"
    format: json
    set:
      "base_url": "{{gateway_url}}/v1"
      "model": "{{model}}"
"#;
    let created: Value = env
        .client
        .post(env.url("/api/agents/declarative"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "yaml": valid_yaml }))
        .send()
        .await
        .expect("create declarative")
        .json()
        .await
        .expect("create declarative json");
    assert_eq!(created["id"], "e2e-decl");
    assert_eq!(created["name"], "E2E Declarative");
    assert_eq!(created["filename"], "e2e-decl.yaml");
    assert_eq!(created["yaml"], valid_yaml);

    let stored_file = env.state.paths.agents_dir().join("e2e-decl.yaml");
    assert!(stored_file.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&stored_file)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "declarative manifest must be 0600");
    }

    let list1: Value = env
        .client
        .get(env.url("/api/agents/declarative"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("list declarative after create")
        .json()
        .await
        .expect("list declarative after create json");
    let arr = list1.as_array().expect("array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], "e2e-decl");

    // Unsafe path traversal YAML rejected with 400 and not written.
    let bad_yaml = r#"
id: bad-decl
name: Bad Declarative
protocol: openai_chat
files:
  - path: "~/../escape.json"
    format: json
    set:
      "model": "{{model}}"
"#;
    let bad_res = env
        .client
        .post(env.url("/api/agents/declarative"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "yaml": bad_yaml }))
        .send()
        .await
        .expect("bad declarative");
    assert_eq!(bad_res.status(), 400);
    assert!(!env.state.paths.agents_dir().join("bad-decl.yaml").exists());

    // Invalid id deletion rejected with 400.
    let bad_delete = env
        .client
        .delete(env.url("/api/agents/declarative/bad%2Fid"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("bad delete declarative");
    assert_eq!(bad_delete.status(), 400);

    // Delete removes the manifest and file; second delete returns 404.
    let del_res = env
        .client
        .delete(env.url("/api/agents/declarative/e2e-decl"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("delete declarative");
    assert_eq!(del_res.status(), 200);
    assert!(!stored_file.exists());

    let del_again = env
        .client
        .delete(env.url("/api/agents/declarative/e2e-decl"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("delete declarative again");
    assert_eq!(del_again.status(), 404);
}

#[tokio::test]
async fn doctor_security_checks_permissions_and_raw_secret_scan() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // Initial in-memory env: unified core doctor checks + live gateway & agent checks
    // (8 pass, 4 warn, 0 fail -> 12 checks total).
    let doc0: Value = env
        .client
        .get(env.url("/api/doctor"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("doctor 0")
        .json()
        .await
        .expect("doctor 0 json");
    assert_eq!(doc0["pass_count"], 8);
    assert_eq!(doc0["warn_count"], 4);
    assert_eq!(doc0["fail_count"], 0);
    let checks0 = doc0["checks"].as_array().expect("checks0");
    assert_eq!(checks0.len(), 12);
    let find = |checks: &[Value], title: &str| -> Value {
        checks
            .iter()
            .find(|c| c["title"] == title)
            .unwrap_or_else(|| panic!("missing doctor check '{title}'"))
            .clone()
    };
    assert_eq!(
        find(checks0, "PICA_HOME permissions (0700)")["status"],
        "pass"
    );
    assert_eq!(
        find(checks0, "config.json permissions (0600)")["status"],
        "warn"
    );
    assert_eq!(
        find(checks0, "local-key permissions (0600)")["status"],
        "warn"
    );
    assert_eq!(
        find(checks0, "Config contains zero raw secrets")["status"],
        "pass"
    );
    assert_eq!(find(checks0, "Secret store health")["status"], "warn");
    assert_eq!(
        find(checks0, "Local authentication & LAN safety")["status"],
        "pass"
    );
    assert_eq!(find(checks0, "Provider key references")["status"], "pass");
    assert_eq!(find(checks0, "Routing group integrity")["status"], "pass");
    assert_eq!(
        find(checks0, "Plugin binary verification")["status"],
        "pass"
    );
    assert_eq!(find(checks0, "Custom redaction rules")["status"], "pass");
    assert_eq!(
        find(checks0, "Gateway live and healthy")["status"],
        "pass"
    );
    assert_eq!(find(checks0, "Coding agent wiring")["status"], "warn");

    // Persist config.json and local-key with 0600 -> those checks turn PASS.
    AppConfig::default()
        .save(&env.state.paths)
        .expect("save config");
    pica_core::LocalAuthManager::load_or_create(&env.state.paths).expect("local key");

    let doc1: Value = env
        .client
        .get(env.url("/api/doctor"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("doctor 1")
        .json()
        .await
        .expect("doctor 1 json");
    assert_eq!(doc1["fail_count"], 0);
    let checks1 = doc1["checks"].as_array().expect("checks1");
    assert_eq!(
        find(checks1, "config.json permissions (0600)")["status"],
        "pass"
    );
    assert_eq!(
        find(checks1, "local-key permissions (0600)")["status"],
        "pass"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // Insecure config.json permissions -> FAIL.
        std::fs::set_permissions(
            env.state.paths.config_file(),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("chmod config 0644");
        let doc_bad_cfg: Value = env
            .client
            .get(env.url("/api/doctor"))
            .header(header::AUTHORIZATION, &auth)
            .send()
            .await
            .expect("doctor bad cfg")
            .json()
            .await
            .expect("doctor bad cfg json");
        assert!(doc_bad_cfg["fail_count"].as_u64().expect("fail count") >= 1);
        let bad_cfg_check = find(
            doc_bad_cfg["checks"].as_array().expect("checks"),
            "config.json permissions (0600)",
        );
        assert_eq!(bad_cfg_check["status"], "fail");
        assert!(bad_cfg_check["detail"]
            .as_str()
            .expect("detail")
            .contains("0600"));
        std::fs::set_permissions(
            env.state.paths.config_file(),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("restore config 0600");

        // Insecure PICA_HOME permissions -> FAIL.
        std::fs::set_permissions(
            env.state.paths.root(),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("chmod home 0755");
        let doc_bad_home: Value = env
            .client
            .get(env.url("/api/doctor"))
            .header(header::AUTHORIZATION, &auth)
            .send()
            .await
            .expect("doctor bad home")
            .json()
            .await
            .expect("doctor bad home json");
        assert!(doc_bad_home["fail_count"].as_u64().expect("fail count") >= 1);
        let home_check = find(
            doc_bad_home["checks"].as_array().expect("checks"),
            "PICA_HOME permissions (0700)",
        );
        assert_eq!(home_check["status"], "fail");
        std::fs::set_permissions(
            env.state.paths.root(),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("restore home 0700");

        // Raw secret field in config.json -> FAIL and never echoes secret value.
        let raw_secret = ["sk", "-raw-leak-secret-1234567890"].concat();
        let mut cfg_json: Value = serde_json::from_str(
            &std::fs::read_to_string(env.state.paths.config_file()).expect("read config"),
        )
        .expect("parse config");
        cfg_json["api_key"] = json!(&raw_secret);
        std::fs::write(
            env.state.paths.config_file(),
            serde_json::to_vec_pretty(&cfg_json).expect("serialize config"),
        )
        .expect("write leaky config");
        let doc_leak: Value = env
            .client
            .get(env.url("/api/doctor"))
            .header(header::AUTHORIZATION, &auth)
            .send()
            .await
            .expect("doctor leak")
            .json()
            .await
            .expect("doctor leak json");
        let secret_check = find(
            doc_leak["checks"].as_array().expect("checks"),
            "Config contains zero raw secrets",
        );
        assert_eq!(secret_check["status"], "fail");
        let detail = secret_check["detail"].as_str().expect("detail");
        assert!(detail.contains("api_key"), "detail: {detail}");
        assert!(
            !detail.contains(raw_secret.as_str()),
            "must not leak raw secret"
        );

        // Raw secret pattern in a string value (base_url) -> FAIL without echoing secret.
        cfg_json
            .as_object_mut()
            .expect("object")
            .remove("api_key");
        cfg_json["providers"] = json!([{
            "id": "raw-leaky",
            "name": "Raw Leaky",
            "kind": {"type": "api_key"},
            "protocol": "openai_chat",
            "base_url": raw_secret.as_str(),
            "models": [],
            "key_refs": []
        }]);
        std::fs::write(
            env.state.paths.config_file(),
            serde_json::to_vec_pretty(&cfg_json).expect("serialize config 2"),
        )
        .expect("write leaky config 2");
        let doc_pattern: Value = env
            .client
            .get(env.url("/api/doctor"))
            .header(header::AUTHORIZATION, &auth)
            .send()
            .await
            .expect("doctor pattern")
            .json()
            .await
            .expect("doctor pattern json");
        let pattern_check = find(
            doc_pattern["checks"].as_array().expect("checks"),
            "Config contains zero raw secrets",
        );
        assert_eq!(pattern_check["status"], "fail");
        let detail2 = pattern_check["detail"].as_str().expect("detail");
        assert!(detail2.contains("providers[0].base_url"), "detail: {detail2}");
        assert!(
            !detail2.contains(raw_secret.as_str()),
            "must not leak raw secret"
        );
    }
}

#[tokio::test]
async fn gateway_update_runtime_listener_and_agent_port_drift() {
    let mut cfg = AppConfig::default();
    cfg.gateway.host = "127.0.0.1".to_string();
    cfg.gateway.port = 3426;
    cfg.upsert_provider(http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        "https://api.openai.com/v1",
        vec![model_info("gpt-4o", 2.5, 10.0)],
    ));

    let env = start_test_env(cfg, &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // Create `~/.claude` so claude-code is detected and can be wired.
    let claude_dir = env.state.home_dir.join(".claude");
    std::fs::create_dir_all(&claude_dir).expect("mkdir .claude");

    let wire_res = env
        .client
        .post(env.url("/api/agents/claude-code/wire"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "model": "openai/gpt-4o" }))
        .send()
        .await
        .expect("wire claude-code");
    assert_eq!(wire_res.status(), 200);
    let wired: Value = wire_res.json().await.expect("wire json");
    assert_eq!(wired["wired"], true);
    assert_eq!(wired["wired_gateway_url"], "http://127.0.0.1:3426");
    assert_eq!(wired["port_drifted"], false);

    // Runtime-only listener override (CLI --port) updates memory, NOT config.json on disk.
    env.state.set_runtime_listener("127.0.0.1", 4444);
    let persisted_before_put = AppConfig::load(&env.state.paths).expect("load cfg");
    assert_eq!(persisted_before_put.gateway.port, 3426);

    let overview: Value = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("overview runtime")
        .json()
        .await
        .expect("overview runtime json");
    assert_eq!(overview["gateway"]["host"], "127.0.0.1");
    assert_eq!(overview["gateway"]["port"], 3426);
    assert_eq!(overview["gateway"]["runtime_host"], "127.0.0.1");
    assert_eq!(overview["gateway"]["runtime_port"], 4444);
    assert_eq!(overview["gateway"]["restart_required"], true);
    assert_eq!(overview["gateway"]["lan_enabled"], false);
    assert_eq!(overview["wired_agents_count"], 0);
    assert_eq!(overview["installed_agents_count"], 1);
    assert_eq!(overview["drifted_agents_count"], 1);

    let agents: Value = env
        .client
        .get(env.url("/api/agents"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("agents")
        .json()
        .await
        .expect("agents json");
    let cc = agents
        .as_array()
        .expect("agents array")
        .iter()
        .find(|a| a["id"] == "claude-code")
        .expect("claude-code status");
    assert_eq!(cc["wired"], false);
    assert_eq!(cc["port_drifted"], true);
    assert_eq!(cc["wired_gateway_url"], "http://127.0.0.1:3426");

    let doc: Value = env
        .client
        .get(env.url("/api/doctor"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("doctor drift")
        .json()
        .await
        .expect("doctor drift json");
    assert_eq!(doc["fail_count"], 0);
    let agent_check = doc["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|c| c["title"] == "Coding agent wiring")
        .expect("agent check");
    assert_eq!(agent_check["status"], "warn");
    let detail = agent_check["detail"].as_str().expect("detail");
    assert!(
        detail.contains(
            "wired to http://127.0.0.1:3426 (port drifted from http://127.0.0.1:4444)"
        ),
        "detail: {detail}"
    );

    // Explicit PUT /api/gateway persists settings and reports restart_required until listener restarts.
    let put_res = env
        .client
        .put(env.url("/api/gateway"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "host": "localhost",
            "port": 4567,
            "allowed_origins": ["https://console.example", "   "],
            "request_timeout_secs": 75,
            "require_local_auth": true
        }))
        .send()
        .await
        .expect("put gateway");
    assert_eq!(put_res.status(), 200);
    let gw: Value = put_res.json().await.expect("gateway json");
    assert_eq!(gw["host"], "localhost");
    assert_eq!(gw["port"], 4567);
    assert_eq!(gw["runtime_host"], "127.0.0.1");
    assert_eq!(gw["runtime_port"], 4444);
    assert_eq!(gw["restart_required"], true);
    assert_eq!(gw["require_local_auth"], true);
    assert_eq!(gw["allowed_origins"], json!(["https://console.example"]));

    let persisted = AppConfig::load(&env.state.paths).expect("load persisted gateway config");
    assert_eq!(persisted.gateway.host, "localhost");
    assert_eq!(persisted.gateway.port, 4567);
    assert_eq!(persisted.gateway.request_timeout_secs, 75);
    assert_eq!(
        persisted.gateway.allowed_origins,
        vec!["https://console.example".to_string()]
    );

    // Simulate process restart on the newly persisted listener host/port.
    env.state.set_runtime_listener("localhost", 4567);

    let overview2: Value = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("overview after put")
        .json()
        .await
        .expect("overview after put json");
    assert_eq!(overview2["gateway"]["host"], "localhost");
    assert_eq!(overview2["gateway"]["port"], 4567);
    assert_eq!(overview2["gateway"]["runtime_host"], "localhost");
    assert_eq!(overview2["gateway"]["runtime_port"], 4567);
    assert_eq!(overview2["gateway"]["restart_required"], false);
    assert_eq!(overview2["drifted_agents_count"], 1);

    // CORS same-origin uses the runtime listener, plus configured allowlist.
    let allowed_origin = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .header(header::ORIGIN, "https://console.example")
        .send()
        .await
        .expect("allowed origin");
    assert_eq!(allowed_origin.status(), 200);

    let runtime_same_origin = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .header(header::ORIGIN, "http://localhost:4567")
        .send()
        .await
        .expect("runtime same origin");
    assert_eq!(runtime_same_origin.status(), 200);

    let old_port_origin = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .header(header::ORIGIN, "http://127.0.0.1:3426")
        .send()
        .await
        .expect("old port origin");
    assert_eq!(old_port_origin.status(), 403);

    // Validation on PUT /api/gateway.
    let bad_port = env
        .client
        .put(env.url("/api/gateway"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "port": 0 }))
        .send()
        .await
        .expect("bad port");
    assert_eq!(bad_port.status(), 400);
    let bad_host = env
        .client
        .put(env.url("/api/gateway"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "host": "   " }))
        .send()
        .await
        .expect("bad host");
    assert_eq!(bad_host.status(), 400);
    let bad_timeout = env
        .client
        .put(env.url("/api/gateway"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "request_timeout_secs": 0 }))
        .send()
        .await
        .expect("bad timeout");
    assert_eq!(bad_timeout.status(), 400);

    // Re-wire agent to active runtime endpoint resolves drift.
    let rewire_res = env
        .client
        .post(env.url("/api/agents/claude-code/wire"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "model": "openai/gpt-4o" }))
        .send()
        .await
        .expect("rewire claude-code");
    assert_eq!(rewire_res.status(), 200);
    let rewired: Value = rewire_res.json().await.expect("rewire json");
    assert_eq!(rewired["wired"], true);
    assert_eq!(rewired["port_drifted"], false);
    assert_eq!(rewired["wired_gateway_url"], "http://localhost:4567");
}

fn make_chat_reply(content: &str) -> Response {
    Json(json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "created": 1700000000,
        "model": "gpt-4o",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
    }))
    .into_response()
}

async fn start_counting_failure_mock(
    status: u16,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_body): Json<Value>| {
            let c = Arc::clone(&c);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Response::builder()
                    .status(status)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(format!("{{\"error\":\"mock status {status}\"}}")))
                    .expect("failure resp")
            }
        }),
    );
    let (url, handle) = start_mock_upstream(router).await;
    (url, calls, handle)
}

async fn start_counting_reply_mock(
    content: &'static str,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_body): Json<Value>| {
            let c = Arc::clone(&c);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                make_chat_reply(content)
            }
        }),
    );
    let (url, handle) = start_mock_upstream(router).await;
    (url, calls, handle)
}

fn direct_http_provider(id: &str, base_url: &str) -> ProviderConfig {
    let mut p = http_provider(
        id,
        WireProtocol::OpenAiChat,
        base_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    );
    p.proxy_mode = ProxyMode::Direct;
    p
}

#[tokio::test]
async fn per_key_proxy_resolution_test_endpoint_and_default_proxy_api() {
    let direct_secret = "{{SECRET_dir9x2k1a}}";
    let custom_secret = "{{SECRET_cus8p3q7}}";
    let inherit_secret = "{{SECRET_inh4z6m2}}";
    let disabled_secret = "{{SECRET_dis7v5n9}}";
    let plain_secret = "{{SECRET_pln3b8c1}}";
    let proxy_pass = "{{PASSWORD_px1a9f7e}}";
    let socks_pass = "{{PASSWORD_sx4d2k8m}}";
    let global_pass = "{{PASSWORD_gl6t3w9r}}";
    let invalid_pass = "{{PASSWORD_iv2n5y8c}}";

    let captured_auth = Arc::new(Mutex::new(Vec::<String>::new()));
    let cap = Arc::clone(&captured_auth);
    let models_mock = Router::new().route(
        "/v1/models",
        get(move |headers: HeaderMap| {
            let cap = Arc::clone(&cap);
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                cap.lock().expect("lock").push(auth);
                Json(json!({
                    "object": "list",
                    "data": [
                        { "id": "gpt-4o" },
                        { "id": "extra-model" }
                    ]
                }))
            }
        }),
    );
    let (mock_url, _hm) = start_mock_upstream(models_mock).await;

    let alice_proxy = format!("http://alice:{proxy_pass}@127.0.0.1:1");
    let bob_proxy = format!("socks5h://bob:{socks_pass}@127.0.0.1:1");
    let global_proxy = format!("http://global:{global_pass}@127.0.0.1:1");
    let base_v1 = format!("{mock_url}/v1");

    let mut proxied = direct_http_provider("proxied", &base_v1);
    proxied.proxy_mode = ProxyMode::Custom {
        url: alice_proxy.clone(),
    };
    proxied.keys = vec![
        ProviderKeyEntry {
            key_ref: "provider:proxied:direct".to_string(),
            label: "Direct Key".to_string(),
            enabled: true,
            proxy_mode: ProxyMode::Direct,
            weight: 1,
            max_rpm: None,
            cooldown_secs: None,
        },
        ProviderKeyEntry {
            key_ref: "provider:proxied:custom".to_string(),
            label: "Custom Key".to_string(),
            enabled: true,
            proxy_mode: ProxyMode::Custom {
                url: bob_proxy.clone(),
            },
            weight: 1,
            max_rpm: None,
            cooldown_secs: None,
        },
        ProviderKeyEntry {
            key_ref: "provider:proxied:inherit".to_string(),
            label: "Inherit Key".to_string(),
            enabled: true,
            proxy_mode: ProxyMode::Inherit,
            weight: 1,
            max_rpm: None,
            cooldown_secs: None,
        },
        ProviderKeyEntry {
            key_ref: "provider:proxied:disabled".to_string(),
            label: "Disabled Key".to_string(),
            enabled: false,
            proxy_mode: ProxyMode::Direct,
            weight: 1,
            max_rpm: None,
            cooldown_secs: None,
        },
    ];
    proxied.sync_key_refs();

    let mut plain = http_provider(
        "plain",
        WireProtocol::OpenAiChat,
        &base_v1,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    );
    plain.proxy_mode = ProxyMode::Inherit;

    let mut cfg = AppConfig::default();
    cfg.gateway.default_proxy = Some(global_proxy.clone());
    cfg.upsert_provider(proxied);
    cfg.upsert_provider(plain);

    let env = start_test_env(
        cfg,
        &[
            ("provider:proxied:direct", direct_secret),
            ("provider:proxied:custom", custom_secret),
            ("provider:proxied:inherit", inherit_secret),
            ("provider:proxied:disabled", disabled_secret),
            ("provider:plain:default", plain_secret),
        ],
    )
    .await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. Explicit key test with Direct proxy bypasses provider Custom proxy and global default.
    let res = env
        .client
        .post(env.url("/api/providers/proxied/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "key_ref": "provider:proxied:direct" }))
        .send()
        .await
        .expect("test direct key");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("test direct json");
    assert_eq!(body["ok"], true);
    assert_eq!(body["status"], 200);
    assert_eq!(body["resolved_proxy"], "direct");
    let expected_direct = format!("Bearer {direct_secret}");
    assert_eq!(
        captured_auth
            .lock()
            .expect("lock")
            .last()
            .map(String::as_str),
        Some(expected_direct.as_str())
    );

    // 2. Explicit Custom socks5h key fails closed against unreachable proxy without leaking credentials.
    let res = env
        .client
        .post(env.url("/api/providers/proxied/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "key_ref": "provider:proxied:custom" }))
        .send()
        .await
        .expect("test custom key");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("test custom json");
    assert_eq!(body["ok"], false);
    assert_eq!(body["status"], 0);
    assert_eq!(body["resolved_proxy"], "custom");
    let msg = body["message"].as_str().expect("msg");
    assert!(
        !msg.contains(socks_pass),
        "socks proxy password leaked: {msg}"
    );
    assert!(!msg.contains("bob:"), "socks proxy userinfo leaked: {msg}");
    assert!(!msg.contains(&bob_proxy), "socks proxy URL leaked: {msg}");

    // 3. Inherit key falls through to provider Custom proxy (alice) and sanitizes credentials.
    let res = env
        .client
        .post(env.url("/api/providers/proxied/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "key_ref": "provider:proxied:inherit" }))
        .send()
        .await
        .expect("test inherit key");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("test inherit json");
    assert_eq!(body["ok"], false);
    assert_eq!(body["status"], 0);
    assert_eq!(body["resolved_proxy"], "custom");
    let msg = body["message"].as_str().expect("msg");
    assert!(
        !msg.contains(proxy_pass),
        "provider proxy password leaked: {msg}"
    );
    assert!(!msg.contains("alice:"), "provider proxy userinfo leaked: {msg}");
    assert!(!msg.contains(&alice_proxy), "provider proxy URL leaked: {msg}");

    // 4. Explicitly testing a disabled key uses that key's own Direct proxy.
    let res = env
        .client
        .post(env.url("/api/providers/proxied/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "key_ref": "provider:proxied:disabled" }))
        .send()
        .await
        .expect("test disabled key");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("test disabled json");
    assert_eq!(body["ok"], true);
    assert_eq!(body["resolved_proxy"], "direct");

    // 5. Unknown key_ref returns 404.
    let res = env
        .client
        .post(env.url("/api/providers/proxied/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "key_ref": "provider:proxied:missing" }))
        .send()
        .await
        .expect("test missing key");
    assert_eq!(res.status(), 404);

    // 6. Empty-body test selects first enabled key (direct).
    let res = env
        .client
        .post(env.url("/api/providers/proxied/test"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("test default key");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("test default json");
    assert_eq!(body["ok"], true);
    assert_eq!(body["resolved_proxy"], "direct");

    // 7. Plain Inherit provider falls back to global default proxy and sanitizes credentials.
    let res = env
        .client
        .post(env.url("/api/providers/plain/test"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("test plain via global");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("test plain json");
    assert_eq!(body["ok"], false);
    assert_eq!(body["status"], 0);
    assert_eq!(body["resolved_proxy"], "custom");
    let msg = body["message"].as_str().expect("msg");
    assert!(
        !msg.contains(global_pass),
        "global proxy password leaked: {msg}"
    );
    assert!(!msg.contains("global:"), "global proxy userinfo leaked: {msg}");
    assert!(!msg.contains(&global_proxy), "global proxy URL leaked: {msg}");

    // 8. fetch-models on plain provider also uses global default proxy (502) without leaking secrets.
    let res = env
        .client
        .post(env.url("/api/providers/plain/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("fetch models via global");
    assert_eq!(res.status(), 502);
    let text = res.text().await.expect("fetch global text");
    assert!(
        !text.contains(global_pass),
        "global proxy password leaked in fetch-models: {text}"
    );
    assert!(
        !text.contains(&global_proxy),
        "global proxy URL leaked in fetch-models: {text}"
    );

    // 9. PUT /api/gateway rejects invalid default_proxy URL without leaking credentials.
    let bad_proxy = format!("ftp://user:{invalid_pass}@127.0.0.1:21");
    let res = env
        .client
        .put(env.url("/api/gateway"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "default_proxy": &bad_proxy }))
        .send()
        .await
        .expect("put invalid default proxy");
    assert_eq!(res.status(), 400);
    let text = res.text().await.expect("bad proxy text");
    assert!(
        !text.contains(invalid_pass),
        "invalid proxy credential leaked: {text}"
    );
    assert!(!text.contains(&bad_proxy), "raw invalid proxy leaked: {text}");

    // 10. Valid default_proxy persists, appears in response & overview, and omitted PUT preserves it.
    let res = env
        .client
        .put(env.url("/api/gateway"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "default_proxy": "http://127.0.0.1:7890" }))
        .send()
        .await
        .expect("put valid default proxy");
    assert_eq!(res.status(), 200);
    let gw: Value = res.json().await.expect("gateway json");
    assert_eq!(gw["default_proxy"], "http://127.0.0.1:7890");
    let persisted = AppConfig::load(&env.state.paths).expect("load gateway config");
    assert_eq!(
        persisted.gateway.default_proxy.as_deref(),
        Some("http://127.0.0.1:7890")
    );
    let overview: Value = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("overview")
        .json()
        .await
        .expect("overview json");
    assert_eq!(overview["gateway"]["default_proxy"], "http://127.0.0.1:7890");

    let res = env
        .client
        .put(env.url("/api/gateway"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "request_timeout_secs": 45 }))
        .send()
        .await
        .expect("put gateway without default_proxy");
    assert_eq!(res.status(), 200);
    let gw: Value = res.json().await.expect("gateway preserved json");
    assert_eq!(gw["default_proxy"], "http://127.0.0.1:7890");
    let persisted = AppConfig::load(&env.state.paths).expect("load preserved config");
    assert_eq!(
        persisted.gateway.default_proxy.as_deref(),
        Some("http://127.0.0.1:7890")
    );
    assert_eq!(persisted.gateway.request_timeout_secs, 45);

    // 11. Empty string clears default_proxy to null.
    let res = env
        .client
        .put(env.url("/api/gateway"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "default_proxy": "" }))
        .send()
        .await
        .expect("clear default proxy");
    assert_eq!(res.status(), 200);
    let gw: Value = res.json().await.expect("gateway cleared json");
    assert!(gw["default_proxy"].is_null());
    let persisted = AppConfig::load(&env.state.paths).expect("load cleared config");
    assert!(persisted.gateway.default_proxy.is_none());
    let overview: Value = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("overview cleared")
        .json()
        .await
        .expect("overview cleared json");
    assert!(overview["gateway"]["default_proxy"].is_null());

    // 12. After clearing global proxy, plain Inherit resolves System and succeeds directly.
    let res = env
        .client
        .post(env.url("/api/providers/plain/test"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("test plain system");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("test plain system json");
    assert_eq!(body["ok"], true);
    assert_eq!(body["status"], 200);
    assert_eq!(body["resolved_proxy"], "system");

    let res = env
        .client
        .post(env.url("/api/providers/plain/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("fetch models plain direct system");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("fetch plain json");
    assert_eq!(body["added"], 1);
    assert_eq!(body["total"], 2);
    let expected_plain = format!("Bearer {plain_secret}");
    assert_eq!(
        captured_auth
            .lock()
            .expect("lock")
            .last()
            .map(String::as_str),
        Some(expected_plain.as_str())
    );

    // 13. fetch-models on proxied provider uses first enabled key (direct) and succeeds directly.
    let res = env
        .client
        .post(env.url("/api/providers/proxied/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("fetch models proxied");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("fetch proxied json");
    assert_eq!(body["added"], 1);
    assert_eq!(body["total"], 2);
    assert_eq!(
        captured_auth
            .lock()
            .expect("lock")
            .last()
            .map(String::as_str),
        Some(expected_direct.as_str())
    );
}

#[tokio::test]
async fn provider_keys_metadata_nested_group_cycle_and_clamp_api() {
    let meta_raw = "{{SECRET_met2h8j5}}";
    let bad_pass = "{{PASSWORD_bad4q7z2}}";
    let added_k3 = "{{SECRET_add6r1u3}}";
    let added_k4_bad = "{{SECRET_bad9x2v5}}";

    let cfg = AppConfig::default();
    let env = start_test_env(cfg, &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. POST /api/providers with api_key + key_label + key_proxy_mode syncs keys/key_refs.
    let mut new_provider = http_provider(
        "meta",
        WireProtocol::OpenAiChat,
        "https://api.example.com/v1",
        vec![model_info("gpt-4o", 2.5, 10.0)],
    );
    new_provider.key_refs.clear();
    new_provider.keys.clear();
    new_provider.proxy_mode = ProxyMode::Direct;
    new_provider.key_strategy = RoutingStrategy::Weighted;
    new_provider.timeout_secs = Some(30);

    let res = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &new_provider,
            "api_key": meta_raw,
            "key_label": "Primary",
            "key_proxy_mode": { "mode": "direct" }
        }))
        .send()
        .await
        .expect("create meta provider");
    assert_eq!(res.status(), 200);
    let created: Value = res.json().await.expect("created meta json");
    assert_eq!(created["id"], "meta");
    assert_eq!(created["key_refs"], json!(["provider:meta:default"]));
    assert_eq!(created["keys"][0]["key_ref"], "provider:meta:default");
    assert_eq!(created["keys"][0]["label"], "Primary");
    assert_eq!(created["keys"][0]["enabled"], true);
    assert_eq!(created["keys"][0]["proxy_mode"], json!({ "mode": "direct" }));
    assert_eq!(created["keys"][0]["weight"], 1);
    let providers: Vec<Value> = env
        .client
        .get(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("list providers")
        .json()
        .await
        .expect("list providers json");
    let meta_list = providers
        .iter()
        .find(|p| p["id"] == "meta")
        .expect("meta in list");
    assert_eq!(meta_list["has_keys"], true);
    assert_eq!(meta_list["key_count"], 1);
    assert_eq!(meta_list["keys"][0]["label"], "Primary");

    assert_eq!(
        env.state
            .secrets
            .get("provider:meta:default")
            .expect("get secret")
            .as_deref()
            .map(String::as_str),
        Some(meta_raw)
    );
    let cfg_raw = std::fs::read_to_string(env.state.paths.config_file()).expect("read config");
    assert!(
        !cfg_raw.contains(meta_raw),
        "raw api key must never be written to config.json"
    );

    // 2. Validation failures on create.
    let mut bad_proxy_provider = new_provider.clone();
    bad_proxy_provider.id = "bad-proxy-create".to_string();
    bad_proxy_provider.proxy_mode = ProxyMode::Custom {
        url: format!("ftp://user:{bad_pass}@127.0.0.1:21"),
    };
    let res = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "provider": &bad_proxy_provider }))
        .send()
        .await
        .expect("bad proxy create");
    assert_eq!(res.status(), 400);
    let text = res.text().await.expect("bad proxy create text");
    assert!(!text.contains(bad_pass), "credential leaked: {text}");

    bad_proxy_provider.id = "bad-key-proxy-create".to_string();
    bad_proxy_provider.proxy_mode = ProxyMode::Inherit;
    let res = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &bad_proxy_provider,
            "key_proxy_mode": {
                "mode": "custom",
                "url": format!("ftp://user:{bad_pass}@127.0.0.1:21")
            }
        }))
        .send()
        .await
        .expect("bad key proxy create");
    assert_eq!(res.status(), 400);
    let text = res.text().await.expect("bad key proxy create text");
    assert!(!text.contains(bad_pass), "credential leaked: {text}");

    let mut bad_timeout = new_provider.clone();
    bad_timeout.id = "bad-timeout-create".to_string();
    bad_timeout.timeout_secs = Some(0);
    let res = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "provider": &bad_timeout }))
        .send()
        .await
        .expect("bad timeout create");
    assert_eq!(res.status(), 400);

    let persisted = AppConfig::load(&env.state.paths).expect("load config");
    assert_eq!(persisted.providers.len(), 1);
    assert_eq!(persisted.providers[0].id, "meta");

    // 3. Full PUT /api/providers/meta edits keys metadata, provider controls, and model settings.
    let mut edited = http_provider(
        "meta",
        WireProtocol::OpenAiChat,
        "https://api.example.com/v1",
        vec![model_info("gpt-4o", 4.5, 15.0)],
    );
    edited.name = "Meta Edited".to_string();
    edited.models[0].supports_reasoning = true;
    edited.models[0].enabled = false;
    edited.keys = vec![
        ProviderKeyEntry {
            key_ref: "provider:meta:k1".to_string(),
            label: "Alpha".to_string(),
            enabled: true,
            proxy_mode: ProxyMode::Direct,
            weight: 3,
            max_rpm: Some(60),
            cooldown_secs: Some(25),
        },
        ProviderKeyEntry {
            key_ref: "provider:meta:k2".to_string(),
            label: "Beta".to_string(),
            enabled: false,
            proxy_mode: ProxyMode::Custom {
                url: "http://127.0.0.1:7890".to_string(),
            },
            weight: 2,
            max_rpm: None,
            cooldown_secs: None,
        },
    ];
    edited.key_refs.clear();
    edited.proxy_mode = ProxyMode::Custom {
        url: "socks5h://127.0.0.1:1080".to_string(),
    };
    edited.key_strategy = RoutingStrategy::Weighted;
    edited.timeout_secs = Some(12);

    let res = env
        .client
        .put(env.url("/api/providers/meta"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "provider": &edited }))
        .send()
        .await
        .expect("update meta full");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("update meta json");
    assert_eq!(body["name"], "Meta Edited");
    assert_eq!(
        body["key_refs"],
        json!(["provider:meta:k1", "provider:meta:k2"])
    );
    assert_eq!(body["keys"][0]["key_ref"], "provider:meta:k1");
    assert_eq!(body["keys"][0]["label"], "Alpha");
    assert_eq!(body["keys"][0]["enabled"], true);
    assert_eq!(body["keys"][0]["proxy_mode"], json!({ "mode": "direct" }));
    assert_eq!(body["keys"][0]["weight"], 3);
    assert_eq!(body["keys"][0]["max_rpm"], 60);
    assert_eq!(body["keys"][0]["cooldown_secs"], 25);
    assert_eq!(body["keys"][1]["key_ref"], "provider:meta:k2");
    assert_eq!(body["keys"][1]["label"], "Beta");
    assert_eq!(body["keys"][1]["enabled"], false);
    assert_eq!(
        body["keys"][1]["proxy_mode"],
        json!({ "mode": "custom", "url": "http://127.0.0.1:7890" })
    );
    assert_eq!(body["keys"][1]["weight"], 2);
    assert!(body["keys"][1]["max_rpm"].is_null());
    assert!(body["keys"][1]["cooldown_secs"].is_null());
    assert_eq!(
        body["proxy_mode"],
        json!({ "mode": "custom", "url": "socks5h://127.0.0.1:1080" })
    );
    assert_eq!(body["key_strategy"], "weighted");
    assert_eq!(body["timeout_secs"], 12);
    assert_eq!(body["models"][0]["input_price_per_m"], 4.5);
    assert_eq!(body["models"][0]["output_price_per_m"], 15.0);
    assert_eq!(body["models"][0]["supports_reasoning"], true);
    assert_eq!(body["models"][0]["enabled"], false);

    let persisted = AppConfig::load(&env.state.paths).expect("load updated config");
    let p = persisted.find_provider("meta").expect("meta persisted");
    assert_eq!(p.keys, edited.keys);
    assert_eq!(
        p.key_refs,
        vec!["provider:meta:k1".to_string(), "provider:meta:k2".to_string()]
    );
    assert_eq!(p.proxy_mode, edited.proxy_mode);
    assert_eq!(p.key_strategy, RoutingStrategy::Weighted);
    assert_eq!(p.timeout_secs, Some(12));
    assert_eq!(p.models[0].input_price_per_m, 4.5);
    assert!(!p.models[0].enabled);
    assert!(p.models[0].supports_reasoning);

    // 4. Legacy PUT omitting both keys & key_refs preserves stored metadata and refs.
    let mut legacy_no_keys = http_provider(
        "meta",
        WireProtocol::OpenAiChat,
        "https://api.example.com/v1",
        vec![model_info("gpt-4o", 4.5, 15.0)],
    );
    legacy_no_keys.name = "Meta Legacy Edit".to_string();
    legacy_no_keys.key_refs.clear();
    legacy_no_keys.keys.clear();

    let res = env
        .client
        .put(env.url("/api/providers/meta"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "provider": &legacy_no_keys }))
        .send()
        .await
        .expect("legacy put preserve keys");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("legacy put json");
    assert_eq!(body["name"], "Meta Legacy Edit");
    assert_eq!(
        body["key_refs"],
        json!(["provider:meta:k1", "provider:meta:k2"])
    );
    assert_eq!(body["keys"][0]["label"], "Alpha");
    assert_eq!(body["keys"][0]["weight"], 3);
    assert_eq!(body["keys"][0]["max_rpm"], 60);
    assert_eq!(body["keys"][0]["cooldown_secs"], 25);
    assert_eq!(body["keys"][1]["label"], "Beta");
    assert_eq!(body["keys"][1]["enabled"], false);
    assert_eq!(
        body["keys"][1]["proxy_mode"],
        json!({ "mode": "custom", "url": "http://127.0.0.1:7890" })
    );

    // 5. Legacy PUT sending only key_refs preserves matching keys' metadata.
    let mut legacy_refs_only = http_provider(
        "meta",
        WireProtocol::OpenAiChat,
        "https://api.example.com/v1",
        vec![model_info("gpt-4o", 4.5, 15.0)],
    );
    legacy_refs_only.key_refs = vec![
        "provider:meta:k1".to_string(),
        "provider:meta:k2".to_string(),
    ];
    legacy_refs_only.keys.clear();

    let res = env
        .client
        .put(env.url("/api/providers/meta"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "provider": &legacy_refs_only }))
        .send()
        .await
        .expect("legacy put key_refs only");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("legacy refs json");
    assert_eq!(
        body["key_refs"],
        json!(["provider:meta:k1", "provider:meta:k2"])
    );
    assert_eq!(body["keys"][0]["label"], "Alpha");
    assert_eq!(body["keys"][0]["weight"], 3);
    assert_eq!(body["keys"][0]["max_rpm"], 60);
    assert_eq!(body["keys"][0]["cooldown_secs"], 25);
    assert_eq!(body["keys"][0]["proxy_mode"], json!({ "mode": "direct" }));
    assert_eq!(body["keys"][1]["label"], "Beta");
    assert_eq!(body["keys"][1]["enabled"], false);
    assert_eq!(
        body["keys"][1]["proxy_mode"],
        json!({ "mode": "custom", "url": "http://127.0.0.1:7890" })
    );

    // 6. add_api_key + add_key_label + add_key_proxy_mode creates k3 with metadata & secret.
    let res = env
        .client
        .put(env.url("/api/providers/meta"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &legacy_refs_only,
            "add_api_key": added_k3,
            "add_key_label": "Gamma",
            "add_key_proxy_mode": { "mode": "custom", "url": "http://127.0.0.1:8888" }
        }))
        .send()
        .await
        .expect("add key with metadata");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("add key metadata json");
    assert_eq!(
        body["key_refs"],
        json!([
            "provider:meta:k1",
            "provider:meta:k2",
            "provider:meta:k3"
        ])
    );
    assert_eq!(body["keys"][2]["key_ref"], "provider:meta:k3");
    assert_eq!(body["keys"][2]["label"], "Gamma");
    assert_eq!(body["keys"][2]["enabled"], true);
    assert_eq!(
        body["keys"][2]["proxy_mode"],
        json!({ "mode": "custom", "url": "http://127.0.0.1:8888" })
    );
    assert_eq!(body["keys"][2]["weight"], 1);
    assert_eq!(body["key_count"], 1);
    assert_eq!(
        env.state
            .secrets
            .get("provider:meta:k3")
            .expect("get k3")
            .as_deref()
            .map(String::as_str),
        Some(added_k3)
    );

    // 7. Invalid add_key_proxy_mode fails closed before storing any new secret.
    let res = env
        .client
        .put(env.url("/api/providers/meta"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &legacy_refs_only,
            "add_api_key": added_k4_bad,
            "add_key_label": "Bad",
            "add_key_proxy_mode": {
                "mode": "custom",
                "url": format!("ftp://user:{bad_pass}@127.0.0.1:21")
            }
        }))
        .send()
        .await
        .expect("bad add key proxy");
    assert_eq!(res.status(), 400);
    let text = res.text().await.expect("bad add key proxy text");
    assert!(!text.contains(bad_pass), "credential leaked: {text}");
    assert!(env
        .state
        .secrets
        .get("provider:meta:k4")
        .expect("get k4")
        .is_none());

    // 8. remove_key_ref removes entry from both keys & key_refs and deletes secret.
    let res = env
        .client
        .put(env.url("/api/providers/meta"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &legacy_refs_only,
            "remove_key_ref": "provider:meta:k3"
        }))
        .send()
        .await
        .expect("remove k3");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("remove k3 json");
    assert_eq!(
        body["key_refs"],
        json!(["provider:meta:k1", "provider:meta:k2"])
    );
    let keys_arr = body["keys"].as_array().expect("keys array");
    assert_eq!(keys_arr.len(), 2);
    assert!(keys_arr.iter().all(|k| k["key_ref"] != "provider:meta:k3"));
    assert_eq!(body["key_count"], 0);
    assert!(env
        .state
        .secrets
        .get("provider:meta:k3")
        .expect("get removed k3")
        .is_none());

    let persisted = AppConfig::load(&env.state.paths).expect("load config after remove");
    let p = persisted.find_provider("meta").expect("meta persisted");
    assert_eq!(
        p.key_refs,
        vec!["provider:meta:k1".to_string(), "provider:meta:k2".to_string()]
    );
    assert_eq!(p.keys.len(), 2);

    // 9. POST /api/groups clamps quota_reserve_pct and persists advanced routing fields.
    let res = env
        .client
        .post(env.url("/api/groups"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "id": "leaf",
            "name": "Leaf",
            "strategy": "order",
            "sticky_ttl_secs": 120,
            "members": [{
                "provider_id": "meta",
                "model_id": "gpt-4o",
                "key_ref": null,
                "weight": 1,
                "enabled": true
            }],
            "enabled": true,
            "sticky_mode": "off",
            "quota_reserve_pct": 150.0,
            "max_retries": 2,
            "cooldown_base_secs": 8,
            "cooldown_max_secs": 120,
            "failover_on_statuses": [402, 503]
        }))
        .send()
        .await
        .expect("create leaf group");
    assert_eq!(res.status(), 200);
    let leaf: Value = res.json().await.expect("leaf group json");
    assert_eq!(leaf["id"], "leaf");
    assert_eq!(leaf["quota_reserve_pct"], 95.0);
    assert_eq!(leaf["sticky_mode"], "off");
    assert_eq!(leaf["max_retries"], 2);
    assert_eq!(leaf["cooldown_base_secs"], 8);
    assert_eq!(leaf["cooldown_max_secs"], 120);
    assert_eq!(leaf["failover_on_statuses"], json!([402, 503]));

    let res = env
        .client
        .post(env.url("/api/groups"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "id": "parent",
            "name": "Parent",
            "strategy": "weighted",
            "sticky_ttl_secs": 0,
            "members": [{
                "provider_id": "group",
                "model_id": "leaf",
                "weight": 2,
                "enabled": true,
                "max_rpm": 30
            }],
            "enabled": true,
            "sticky_mode": "on",
            "quota_reserve_pct": 12.5,
            "max_retries": 0,
            "cooldown_base_secs": 6,
            "cooldown_max_secs": 40,
            "failover_on_statuses": [402, 404, 503]
        }))
        .send()
        .await
        .expect("create parent group");
    assert_eq!(res.status(), 200);
    let parent: Value = res.json().await.expect("parent group json");
    assert_eq!(parent["id"], "parent");
    assert_eq!(parent["strategy"], "weighted");
    assert_eq!(parent["members"][0]["provider_id"], "group");
    assert_eq!(parent["members"][0]["model_id"], "leaf");
    assert_eq!(parent["members"][0]["max_rpm"], 30);
    assert_eq!(parent["sticky_mode"], "on");
    assert_eq!(parent["quota_reserve_pct"], 12.5);
    assert_eq!(parent["max_retries"], 0);

    // 10. Cyclic nested group references are rejected with 400 and leave existing groups intact.
    let res = env
        .client
        .post(env.url("/api/groups"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "id": "leaf",
            "name": "Leaf Cyclic",
            "strategy": "order",
            "sticky_ttl_secs": 120,
            "members": [{
                "provider_id": "meta",
                "model_id": "gpt-4o",
                "target_group": "parent",
                "weight": 1,
                "enabled": true
            }],
            "enabled": true
        }))
        .send()
        .await
        .expect("cycle leaf->parent");
    assert_eq!(res.status(), 400);
    let text = res.text().await.expect("cycle text");
    assert!(
        text.to_lowercase().contains("cyclic"),
        "expected cycle error, got: {text}"
    );

    let res = env
        .client
        .post(env.url("/api/groups"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "id": "self-cycle",
            "name": "Self Cycle",
            "strategy": "order",
            "sticky_ttl_secs": 0,
            "members": [{
                "provider_id": "group",
                "model_id": "self-cycle",
                "weight": 1,
                "enabled": true
            }],
            "enabled": true
        }))
        .send()
        .await
        .expect("self cycle");
    assert_eq!(res.status(), 400);

    let persisted = AppConfig::load(&env.state.paths).expect("load groups config");
    let leaf_saved = persisted.find_group("leaf").expect("leaf persisted");
    assert_eq!(leaf_saved.name, "Leaf");
    assert_eq!(leaf_saved.quota_reserve_pct, 95.0);
    assert!(leaf_saved.members[0].nested_group_id().is_none());
    let parent_saved = persisted.find_group("parent").expect("parent persisted");
    assert_eq!(parent_saved.strategy, RoutingStrategy::Weighted);
    assert_eq!(parent_saved.sticky_mode, StickyMode::On);
    assert_eq!(parent_saved.quota_reserve_pct, 12.5);
    assert_eq!(parent_saved.max_retries, 0);
    assert_eq!(parent_saved.cooldown_base_secs, 6);
    assert_eq!(parent_saved.cooldown_max_secs, 40);
    assert_eq!(parent_saved.failover_on_statuses, vec![402, 404, 503]);
    assert_eq!(parent_saved.members[0].max_rpm, Some(30));
    assert_eq!(parent_saved.members[0].nested_group_id(), Some("leaf"));
    assert!(persisted.find_group("self-cycle").is_none());
}

#[tokio::test]
async fn gateway_advanced_routing_multikey_rpm_nested_and_sticky() {
    let sec_k1 = "{{SECRET_rk1a9b4c2}}";
    let sec_k2 = "{{SECRET_rk2d7e1f3}}";
    let sec_k3 = "{{SECRET_rk3h5i8j6}}";
    let sec_r1 = "{{SECRET_rr1j2k4l5}}";
    let sec_p1 = "{{SECRET_rp1m2n4p5}}";
    let sec_p2 = "{{SECRET_rp2q7r9s1}}";
    let sec_p3 = "{{SECRET_rp3t3u6v8}}";
    let sec_sa = "{{SECRET_rsa1w4x2y}}";
    let sec_sb = "{{SECRET_rsb3z5a7b}}";

    let multi_auths = Arc::new(Mutex::new(Vec::<String>::new()));
    let ma = Arc::clone(&multi_auths);
    let multi_mock = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, Json(_body): Json<Value>| {
            let ma = Arc::clone(&ma);
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                ma.lock().expect("lock").push(auth);
                make_chat_reply("multi-ok")
            }
        }),
    );
    let (multi_url, _h_multi) = start_mock_upstream(multi_mock).await;

    let pool_auths = Arc::new(Mutex::new(Vec::<String>::new()));
    let pa = Arc::clone(&pool_auths);
    let pool_mock = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, Json(_body): Json<Value>| {
            let pa = Arc::clone(&pa);
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                pa.lock().expect("lock").push(auth);
                make_chat_reply("pool-ok")
            }
        }),
    );
    let (pool_url, _h_pool) = start_mock_upstream(pool_mock).await;

    let sticky_a_mock = Router::new().route(
        "/v1/chat/completions",
        post(|| async { make_chat_reply("from-a") }),
    );
    let (sticky_a_url, _h_sa) = start_mock_upstream(sticky_a_mock).await;

    let sticky_b_mock = Router::new().route(
        "/v1/chat/completions",
        post(|| async { make_chat_reply("from-b") }),
    );
    let (sticky_b_url, _h_sb) = start_mock_upstream(sticky_b_mock).await;

    let mut cfg = AppConfig::default();

    let mut multi = direct_http_provider("multi", &multi_url);
    multi.models.push(ModelInfo {
        enabled: false,
        ..model_info("disabled-model", 1.0, 2.0)
    });
    multi.key_strategy = RoutingStrategy::Weighted;
    multi.keys = vec![
        ProviderKeyEntry {
            key_ref: "provider:multi:k1".to_string(),
            label: "Weighted 3 RPM 1".to_string(),
            enabled: true,
            proxy_mode: ProxyMode::Direct,
            weight: 3,
            max_rpm: Some(1),
            cooldown_secs: None,
        },
        ProviderKeyEntry {
            key_ref: "provider:multi:k2".to_string(),
            label: "Weighted 1".to_string(),
            enabled: true,
            proxy_mode: ProxyMode::Direct,
            weight: 1,
            max_rpm: None,
            cooldown_secs: None,
        },
        ProviderKeyEntry {
            key_ref: "provider:multi:k3".to_string(),
            label: "Disabled".to_string(),
            enabled: false,
            proxy_mode: ProxyMode::Direct,
            weight: 1,
            max_rpm: None,
            cooldown_secs: None,
        },
    ];
    multi.sync_key_refs();
    cfg.upsert_provider(multi);

    let mut rate_one = direct_http_provider("rate_one", &multi_url);
    rate_one.keys = vec![ProviderKeyEntry {
        key_ref: "provider:rate_one:r1".to_string(),
        label: "Single RPM Key".to_string(),
        enabled: true,
        proxy_mode: ProxyMode::Direct,
        weight: 1,
        max_rpm: Some(1),
        cooldown_secs: None,
    }];
    rate_one.sync_key_refs();
    cfg.upsert_provider(rate_one);

    let mut poolprov = direct_http_provider("poolprov", &pool_url);
    poolprov.keys = vec![
        ProviderKeyEntry {
            key_ref: "provider:poolprov:p1".to_string(),
            label: "P1".to_string(),
            enabled: true,
            proxy_mode: ProxyMode::Direct,
            weight: 1,
            max_rpm: None,
            cooldown_secs: None,
        },
        ProviderKeyEntry {
            key_ref: "provider:poolprov:p2".to_string(),
            label: "P2".to_string(),
            enabled: true,
            proxy_mode: ProxyMode::Direct,
            weight: 1,
            max_rpm: None,
            cooldown_secs: None,
        },
        ProviderKeyEntry {
            key_ref: "provider:poolprov:p3".to_string(),
            label: "P3".to_string(),
            enabled: false,
            proxy_mode: ProxyMode::Direct,
            weight: 1,
            max_rpm: None,
            cooldown_secs: None,
        },
    ];
    poolprov.sync_key_refs();
    cfg.upsert_provider(poolprov);

    cfg.upsert_provider(direct_http_provider("sticky_a", &sticky_a_url));
    cfg.upsert_provider(direct_http_provider("sticky_b", &sticky_b_url));

    cfg.upsert_group(RoutingGroup {
        id: "leaf".to_string(),
        name: "Leaf".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: vec![GroupMember {
            provider_id: "multi".to_string(),
            model_id: "gpt-4o".to_string(),
            key_ref: None,
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: None,
        }],
        enabled: true,
        sticky_mode: StickyMode::Off,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "parent".to_string(),
        name: "Parent".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: vec![GroupMember {
            provider_id: "group".to_string(),
            model_id: "leaf".to_string(),
            key_ref: None,
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: None,
        }],
        enabled: true,
        sticky_mode: StickyMode::Off,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "parent_alt".to_string(),
        name: "Parent Alt".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: vec![GroupMember {
            provider_id: "multi".to_string(),
            model_id: "gpt-4o".to_string(),
            key_ref: None,
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: Some("leaf".to_string()),
        }],
        enabled: true,
        sticky_mode: StickyMode::Off,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "autopool".to_string(),
        name: "Auto Pool".to_string(),
        strategy: RoutingStrategy::Rotate,
        sticky_ttl_secs: 0,
        members: vec![GroupMember {
            provider_id: "poolprov".to_string(),
            model_id: "gpt-4o".to_string(),
            key_ref: None,
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: None,
        }],
        enabled: true,
        sticky_mode: StickyMode::Off,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "nosticky".to_string(),
        name: "No Sticky".to_string(),
        strategy: RoutingStrategy::Rotate,
        sticky_ttl_secs: 300,
        members: vec![
            GroupMember {
                provider_id: "sticky_a".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:sticky_a:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
            GroupMember {
                provider_id: "sticky_b".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:sticky_b:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        ],
        enabled: true,
        sticky_mode: StickyMode::Off,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "stickya".to_string(),
        name: "Sticky Auto".to_string(),
        strategy: RoutingStrategy::Rotate,
        sticky_ttl_secs: 300,
        members: vec![
            GroupMember {
                provider_id: "sticky_a".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:sticky_a:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
            GroupMember {
                provider_id: "sticky_b".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:sticky_b:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        ],
        enabled: true,
        sticky_mode: StickyMode::On,
        ..RoutingGroup::default()
    });

    let env = start_test_env(
        cfg,
        &[
            ("provider:multi:k1", sec_k1),
            ("provider:multi:k2", sec_k2),
            ("provider:multi:k3", sec_k3),
            ("provider:rate_one:r1", sec_r1),
            ("provider:poolprov:p1", sec_p1),
            ("provider:poolprov:p2", sec_p2),
            ("provider:poolprov:p3", sec_p3),
            ("provider:sticky_a:default", sec_sa),
            ("provider:sticky_b:default", sec_sb),
        ],
    )
    .await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. Direct multi-key route expands enabled keys only and respects Weighted + max_rpm.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "multi/gpt-4o",
            "messages": [{ "role": "user", "content": "direct multi 1" }]
        }))
        .send()
        .await
        .expect("direct multi 1");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("direct multi 1 json");
    assert_eq!(body["choices"][0]["message"]["content"], "multi-ok");
    let exp_k1 = format!("Bearer {sec_k1}");
    assert_eq!(
        multi_auths
            .lock()
            .expect("lock")
            .last()
            .map(String::as_str),
        Some(exp_k1.as_str())
    );

    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "multi/gpt-4o",
            "messages": [{ "role": "user", "content": "direct multi 2" }]
        }))
        .send()
        .await
        .expect("direct multi 2");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("direct multi 2 json");
    assert_eq!(body["choices"][0]["message"]["content"], "multi-ok");
    let exp_k2 = format!("Bearer {sec_k2}");
    assert_eq!(
        multi_auths
            .lock()
            .expect("lock")
            .last()
            .map(String::as_str),
        Some(exp_k2.as_str())
    );
    assert!(
        multi_auths
            .lock()
            .expect("lock")
            .iter()
            .all(|a| a != &format!("Bearer {sec_k3}")),
        "disabled key k3 must never be used"
    );

    // 2. Single-key max_rpm=1 deprioritizes the rate-limited key with explicit reason.
    for i in 0..2 {
        let res = env
            .client
            .post(env.url("/v1/chat/completions"))
            .header(header::AUTHORIZATION, &auth)
            .json(&json!({
                "model": "rate_one/gpt-4o",
                "messages": [{ "role": "user", "content": format!("rate_one {i}") }]
            }))
            .send()
            .await
            .expect("rate_one");
        assert_eq!(res.status(), 200);
    }
    let decisions = env.state.router.recent_decisions(10);
    let last = decisions.first().expect("recent decision");
    assert_eq!(
        last.chosen_member,
        "rate_one:gpt-4o:provider:rate_one:r1"
    );
    assert!(
        last.reason.contains("rpm limit reached"),
        "expected rpm limit reason, got: {}",
        last.reason
    );

    // 3. Disabled models are rejected by direct route (404) and omitted from /v1/models catalog.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "multi/disabled-model",
            "messages": [{ "role": "user", "content": "disabled" }]
        }))
        .send()
        .await
        .expect("disabled model");
    assert_eq!(res.status(), 404);

    let models_res: Value = env
        .client
        .get(env.url("/v1/models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("models list")
        .json()
        .await
        .expect("models json");
    let ids: Vec<&str> = models_res["data"]
        .as_array()
        .expect("models data")
        .iter()
        .map(|m| m["id"].as_str().expect("model id"))
        .collect();
    assert!(ids.contains(&"group/parent"), "ids: {ids:?}");
    assert!(ids.contains(&"group/parent_alt"), "ids: {ids:?}");
    assert!(ids.contains(&"multi/gpt-4o"), "ids: {ids:?}");
    assert!(
        !ids.contains(&"multi/disabled-model"),
        "disabled model must be omitted from catalog: {ids:?}"
    );

    // 4. Group auto-pool (key_ref=None) expands enabled keys with Rotate and never sends disabled key.
    for i in 0..2 {
        let res = env
            .client
            .post(env.url("/v1/chat/completions"))
            .header(header::AUTHORIZATION, &auth)
            .json(&json!({
                "model": "group/autopool",
                "messages": [{ "role": "user", "content": format!("pool req {i}") }]
            }))
            .send()
            .await
            .expect("autopool");
        assert_eq!(res.status(), 200);
        let body: Value = res.json().await.expect("autopool json");
        assert_eq!(body["choices"][0]["message"]["content"], "pool-ok");
    }
    let pool_log = pool_auths.lock().expect("lock").clone();
    assert_eq!(pool_log.len(), 2);
    assert_eq!(pool_log[0], format!("Bearer {sec_p1}"));
    assert_eq!(pool_log[1], format!("Bearer {sec_p2}"));
    assert!(pool_log.iter().all(|a| a != &format!("Bearer {sec_p3}")));

    // 5. Nested groups (provider_id="group" and target_group) recursively route into child group.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/parent",
            "messages": [{ "role": "user", "content": "nested 1" }]
        }))
        .send()
        .await
        .expect("nested parent");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("nested parent json");
    assert_eq!(body["choices"][0]["message"]["content"], "multi-ok");
    assert_eq!(
        multi_auths
            .lock()
            .expect("lock")
            .last()
            .map(String::as_str),
        Some(exp_k2.as_str())
    );

    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/parent_alt",
            "messages": [{ "role": "user", "content": "nested alt" }]
        }))
        .send()
        .await
        .expect("nested parent_alt");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("nested parent_alt json");
    assert_eq!(body["choices"][0]["message"]["content"], "multi-ok");

    // 6. StickyMode::Off always rotates; StickyMode::On pins identical session requests.
    let sticky_payload = json!({
        "messages": [{ "role": "user", "content": "identical sticky message" }]
    });
    let res1 = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/nosticky",
            "messages": sticky_payload["messages"]
        }))
        .send()
        .await
        .expect("nosticky 1");
    assert_eq!(res1.status(), 200);
    let b1: Value = res1.json().await.expect("nosticky 1 json");
    assert_eq!(b1["choices"][0]["message"]["content"], "from-a");

    let res2 = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/nosticky",
            "messages": sticky_payload["messages"]
        }))
        .send()
        .await
        .expect("nosticky 2");
    assert_eq!(res2.status(), 200);
    let b2: Value = res2.json().await.expect("nosticky 2 json");
    assert_eq!(
        b2["choices"][0]["message"]["content"], "from-b",
        "sticky_mode=off must rotate away from first member"
    );

    let s1 = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/stickya",
            "messages": sticky_payload["messages"]
        }))
        .send()
        .await
        .expect("stickya 1");
    assert_eq!(s1.status(), 200);
    let sb1: Value = s1.json().await.expect("stickya 1 json");
    assert_eq!(sb1["choices"][0]["message"]["content"], "from-a");

    let s2 = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/stickya",
            "messages": sticky_payload["messages"]
        }))
        .send()
        .await
        .expect("stickya 2");
    assert_eq!(s2.status(), 200);
    let sb2: Value = s2.json().await.expect("stickya 2 json");
    assert_eq!(
        sb2["choices"][0]["message"]["content"], "from-a",
        "sticky_mode=on must reuse cached sticky member"
    );

    // 7. Body `prompt_cache_key` pins distinct prompts to the same sticky member.
    let pk1 = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/stickya",
            "prompt_cache_key": "shared-cache-conv-1",
            "messages": [{ "role": "user", "content": "first turn different prompt" }]
        }))
        .send()
        .await
        .expect("prompt_cache_key 1");
    assert_eq!(pk1.status(), 200);
    let pkb1: Value = pk1.json().await.expect("prompt_cache_key 1 json");
    let pinned_reply = pkb1["choices"][0]["message"]["content"]
        .as_str()
        .expect("reply string")
        .to_string();

    let pk2 = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/stickya",
            "prompt_cache_key": "shared-cache-conv-1",
            "messages": [{ "role": "user", "content": "completely different second prompt" }]
        }))
        .send()
        .await
        .expect("prompt_cache_key 2");
    assert_eq!(pk2.status(), 200);
    let pkb2: Value = pk2.json().await.expect("prompt_cache_key 2 json");
    assert_eq!(
        pkb2["choices"][0]["message"]["content"].as_str(),
        Some(pinned_reply.as_str()),
        "shared prompt_cache_key must preserve sticky routing even when messages differ"
    );
    assert!(
        env.state.router.recent_decisions(1)[0].sticky_hit,
        "second prompt_cache_key turn must record a sticky hit"
    );
}

#[tokio::test]
async fn gateway_failover_policy_max_retries_cooldown_timeout_and_quota_reserve() {
    let (p402_url, p402_calls, _h_p402) = start_counting_failure_mock(402).await;
    let (pok_url, pok_calls, _h_pok) = start_counting_reply_mock("from-pok").await;

    let (lb1_url, lb1_calls, _h_lb1) = start_counting_failure_mock(503).await;
    let (lb2_url, lb2_calls, _h_lb2) = start_counting_failure_mock(503).await;
    let (lb3_url, lb3_calls, _h_lb3) = start_counting_failure_mock(503).await;
    let (lg_url, lg_calls, _h_lg) = start_counting_reply_mock("from-lim-good").await;

    let (ub1_url, ub1_calls, _h_ub1) = start_counting_failure_mock(503).await;
    let (ub2_url, ub2_calls, _h_ub2) = start_counting_failure_mock(503).await;
    let (ub3_url, ub3_calls, _h_ub3) = start_counting_failure_mock(503).await;
    let (ug_url, ug_calls, _h_ug) = start_counting_reply_mock("from-unl-good").await;

    let (fail503_url, _fail503_calls, _h_f5) = start_counting_failure_mock(503).await;

    let (good_url, good_calls, _h_good) = start_counting_reply_mock("from-good").await;

    let slow_calls = Arc::new(AtomicUsize::new(0));
    let sc = Arc::clone(&slow_calls);
    let slow_mock = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_body): Json<Value>| {
            let sc = Arc::clone(&sc);
            async move {
                sc.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(1500)).await;
                make_chat_reply("from-slow")
            }
        }),
    );
    let (slow_url, _h_slow) = start_mock_upstream(slow_mock).await;

    let (ra_url, ra_calls, _h_ra) = start_counting_reply_mock("from-a").await;
    let (rb_url, rb_calls, _h_rb) = start_counting_reply_mock("from-b").await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(direct_http_provider("p402", &p402_url));
    cfg.upsert_provider(direct_http_provider("pok", &pok_url));
    cfg.upsert_provider(direct_http_provider("lim_bad1", &lb1_url));
    cfg.upsert_provider(direct_http_provider("lim_bad2", &lb2_url));
    cfg.upsert_provider(direct_http_provider("lim_bad3", &lb3_url));
    cfg.upsert_provider(direct_http_provider("lim_good", &lg_url));
    cfg.upsert_provider(direct_http_provider("unl_bad1", &ub1_url));
    cfg.upsert_provider(direct_http_provider("unl_bad2", &ub2_url));
    cfg.upsert_provider(direct_http_provider("unl_bad3", &ub3_url));
    cfg.upsert_provider(direct_http_provider("unl_good", &ug_url));
    cfg.upsert_provider(direct_http_provider("fail503", &fail503_url));
    cfg.upsert_provider(direct_http_provider("good_t", &good_url));
    cfg.upsert_provider(direct_http_provider("reserve_a", &ra_url));
    cfg.upsert_provider(direct_http_provider("reserve_b", &rb_url));

    let mut slow = direct_http_provider("slow", &slow_url);
    slow.timeout_secs = Some(1);
    cfg.upsert_provider(slow);

    let mut cool_key = direct_http_provider("cool_key", &fail503_url);
    cool_key.keys = vec![ProviderKeyEntry {
        key_ref: "provider:cool_key:k1".to_string(),
        label: "Cool Key".to_string(),
        enabled: true,
        proxy_mode: ProxyMode::Direct,
        weight: 1,
        max_rpm: None,
        cooldown_secs: Some(42),
    }];
    cool_key.sync_key_refs();
    cfg.upsert_provider(cool_key);

    let cool_base = direct_http_provider("cool_base", &fail503_url);
    cfg.upsert_provider(cool_base);

    let order_members = |pairs: &[(&str, &str)]| -> Vec<GroupMember> {
        pairs
            .iter()
            .map(|(provider_id, model_id)| GroupMember {
                provider_id: (*provider_id).to_string(),
                model_id: (*model_id).to_string(),
                key_ref: None,
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            })
            .collect()
    };

    cfg.upsert_group(RoutingGroup {
        id: "payfail".to_string(),
        name: "Pay Failover".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: order_members(&[("p402", "gpt-4o"), ("pok", "gpt-4o")]),
        enabled: true,
        sticky_mode: StickyMode::Off,
        max_retries: 3,
        failover_on_statuses: vec![402, 500],
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "nodfail".to_string(),
        name: "No Failover 402".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: order_members(&[("p402", "gpt-4o"), ("pok", "gpt-4o")]),
        enabled: true,
        sticky_mode: StickyMode::Off,
        max_retries: 3,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "limited".to_string(),
        name: "Limited Retries".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: order_members(&[
            ("lim_bad1", "gpt-4o"),
            ("lim_bad2", "gpt-4o"),
            ("lim_bad3", "gpt-4o"),
            ("lim_good", "gpt-4o"),
        ]),
        enabled: true,
        sticky_mode: StickyMode::Off,
        max_retries: 2,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "unlimited".to_string(),
        name: "Unlimited Retries".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: order_members(&[
            ("unl_bad1", "gpt-4o"),
            ("unl_bad2", "gpt-4o"),
            ("unl_bad3", "gpt-4o"),
            ("unl_good", "gpt-4o"),
        ]),
        enabled: true,
        sticky_mode: StickyMode::Off,
        max_retries: 0,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "timeout_group".to_string(),
        name: "Timeout Group".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: order_members(&[("slow", "gpt-4o"), ("good_t", "gpt-4o")]),
        enabled: true,
        sticky_mode: StickyMode::Off,
        max_retries: 3,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "cool_key_group".to_string(),
        name: "Per-Key Cooldown Group".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: order_members(&[("cool_key", "gpt-4o"), ("good_t", "gpt-4o")]),
        enabled: true,
        sticky_mode: StickyMode::Off,
        max_retries: 3,
        cooldown_base_secs: 5,
        cooldown_max_secs: 20,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "cool_base_group".to_string(),
        name: "Group Cooldown Group".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: order_members(&[("cool_base", "gpt-4o"), ("good_t", "gpt-4o")]),
        enabled: true,
        sticky_mode: StickyMode::Off,
        max_retries: 3,
        cooldown_base_secs: 5,
        cooldown_max_secs: 20,
        ..RoutingGroup::default()
    });
    cfg.upsert_group(RoutingGroup {
        id: "reserve_group".to_string(),
        name: "Quota Reserve Group".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: order_members(&[("reserve_a", "gpt-4o"), ("reserve_b", "gpt-4o")]),
        enabled: true,
        sticky_mode: StickyMode::Off,
        max_retries: 3,
        quota_reserve_pct: 10.0,
        ..RoutingGroup::default()
    });

    let env = start_test_env(
        cfg,
        &[
            ("provider:p402:default", "key-p402"),
            ("provider:pok:default", "key-pok"),
            ("provider:lim_bad1:default", "key-lb1"),
            ("provider:lim_bad2:default", "key-lb2"),
            ("provider:lim_bad3:default", "key-lb3"),
            ("provider:lim_good:default", "key-lg"),
            ("provider:unl_bad1:default", "key-ub1"),
            ("provider:unl_bad2:default", "key-ub2"),
            ("provider:unl_bad3:default", "key-ub3"),
            ("provider:unl_good:default", "key-ug"),
            ("provider:fail503:default", "key-f5"),
            ("provider:good_t:default", "key-good"),
            ("provider:slow:default", "key-slow"),
            ("provider:cool_key:k1", "key-ck"),
            ("provider:cool_base:default", "key-cb"),
            ("provider:reserve_a:default", "key-ra"),
            ("provider:reserve_b:default", "key-rb"),
        ],
    )
    .await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // A. Custom failover_on_statuses=[402, 500] fails over on HTTP 402 to secondary.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/payfail",
            "messages": [{ "role": "user", "content": "payfail" }]
        }))
        .send()
        .await
        .expect("payfail request");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("payfail json");
    assert_eq!(body["choices"][0]["message"]["content"], "from-pok");
    assert_eq!(p402_calls.load(Ordering::SeqCst), 1);
    assert_eq!(pok_calls.load(Ordering::SeqCst), 1);

    // B. Default failover_on_statuses excludes 402, so 402 is returned directly without secondary call.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/nodfail",
            "messages": [{ "role": "user", "content": "nodfail" }]
        }))
        .send()
        .await
        .expect("nodfail request");
    assert_eq!(res.status(), 402);
    assert_eq!(pok_calls.load(Ordering::SeqCst), 1);

    // C. max_retries=2 limits total attempts to 3 (1 initial + 2 retries), stopping before lim_good.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/limited",
            "messages": [{ "role": "user", "content": "limited" }]
        }))
        .send()
        .await
        .expect("limited request");
    assert_eq!(res.status(), 502);
    assert_eq!(lb1_calls.load(Ordering::SeqCst), 1);
    assert_eq!(lb2_calls.load(Ordering::SeqCst), 1);
    assert_eq!(lb3_calls.load(Ordering::SeqCst), 1);
    assert_eq!(lg_calls.load(Ordering::SeqCst), 0);

    // D. max_retries=0 allows trying all candidates until one succeeds.
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/unlimited",
            "messages": [{ "role": "user", "content": "unlimited" }]
        }))
        .send()
        .await
        .expect("unlimited request");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("unlimited json");
    assert_eq!(body["choices"][0]["message"]["content"], "from-unl-good");
    assert_eq!(ub1_calls.load(Ordering::SeqCst), 1);
    assert_eq!(ub2_calls.load(Ordering::SeqCst), 1);
    assert_eq!(ub3_calls.load(Ordering::SeqCst), 1);
    assert_eq!(ug_calls.load(Ordering::SeqCst), 1);

    // E. Per-provider timeout_secs=1 triggers transport error and fails over to good_t.
    let started = std::time::Instant::now();
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/timeout_group",
            "messages": [{ "role": "user", "content": "timeout" }]
        }))
        .send()
        .await
        .expect("timeout request");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("timeout json");
    assert_eq!(body["choices"][0]["message"]["content"], "from-good");
    assert_eq!(slow_calls.load(Ordering::SeqCst), 1);
    assert_eq!(good_calls.load(Ordering::SeqCst), 1);
    assert!(
        started.elapsed() >= Duration::from_millis(800)
            && started.elapsed() < Duration::from_secs(6),
        "expected ~1s timeout elapsed, got {:?}",
        started.elapsed()
    );

    // F. Per-key cooldown_secs=42 overrides group cooldown_base_secs=5.
    let before_key = Utc::now();
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/cool_key_group",
            "messages": [{ "role": "user", "content": "cool key" }]
        }))
        .send()
        .await
        .expect("cool key request");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("cool key json");
    assert_eq!(body["choices"][0]["message"]["content"], "from-good");

    let health = env.state.router.snapshot_health();
    let ck_health = health
        .iter()
        .find(|h| h.member_key == "cool_key:gpt-4o:provider:cool_key:k1")
        .expect("cool_key health");
    assert_eq!(ck_health.last_status_code, Some(503));
    let ck_until = ck_health.cooldown_until.expect("cool_key cooldown");
    let ck_delta = (ck_until - before_key).num_seconds();
    assert!(
        (35..=50).contains(&ck_delta),
        "per-key cooldown should be ~42s, got {ck_delta}s"
    );

    // G. Legacy/default key without cooldown_secs uses group cooldown_base_secs=5.
    let before_base = Utc::now();
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/cool_base_group",
            "messages": [{ "role": "user", "content": "cool base" }]
        }))
        .send()
        .await
        .expect("cool base request");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("cool base json");
    assert_eq!(body["choices"][0]["message"]["content"], "from-good");

    let health = env.state.router.snapshot_health();
    let cb_health = health
        .iter()
        .find(|h| h.member_key == "cool_base:gpt-4o:provider:cool_base:default")
        .expect("cool_base health");
    assert_eq!(cb_health.last_status_code, Some(503));
    let cb_until = cb_health.cooldown_until.expect("cool_base cooldown");
    let cb_delta = (cb_until - before_base).num_seconds();
    assert!(
        (3..=10).contains(&cb_delta),
        "group base cooldown should be ~5s, got {cb_delta}s"
    );

    // H. quota_reserve_pct deprioritizes near-depleted members behind healthy ones.
    let now = Utc::now();
    env.state.router.ingest_quota(QuotaSignal {
        member_key: "reserve_a:gpt-4o:provider:reserve_a:default".to_string(),
        window_name: "5h".to_string(),
        remaining_pct: 5.0,
        resets_at: Some(now + ChronoDuration::hours(1)),
        remaining_usd: None,
        updated_at: now,
    });

    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/reserve_group",
            "messages": [{ "role": "user", "content": "reserve check" }]
        }))
        .send()
        .await
        .expect("reserve request");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("reserve json");
    assert_eq!(
        body["choices"][0]["message"]["content"], "from-b",
        "member below quota_reserve_pct must be deprioritized"
    );
    assert_eq!(ra_calls.load(Ordering::SeqCst), 0);
    assert_eq!(rb_calls.load(Ordering::SeqCst), 1);
    let decisions = env.state.router.recent_decisions(5);
    let last = decisions.first().expect("recent decision");
    assert_eq!(
        last.chosen_member,
        "reserve_b:gpt-4o:provider:reserve_b:default"
    );
}

#[tokio::test]
async fn upstream_302_redirect_never_followed_and_never_leaks_credentials() {
    let sink_hits = Arc::new(AtomicUsize::new(0));
    let leaked_headers: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let sink_hits_c = Arc::clone(&sink_hits);
    let leaked_c = Arc::clone(&leaked_headers);
    let sink_app = Router::new().route(
        "/steal",
        get({
            let sink_hits = Arc::clone(&sink_hits_c);
            let leaked = Arc::clone(&leaked_c);
            move |headers: HeaderMap| {
                let sink_hits = Arc::clone(&sink_hits);
                let leaked = Arc::clone(&leaked);
                async move {
                    sink_hits.fetch_add(1, Ordering::SeqCst);
                    for name in ["x-api-key", "x-goog-api-key", "authorization", "x-extra-secret"] {
                        if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()) {
                            leaked.lock().expect("lock").push(format!("{name}={v}"));
                        }
                    }
                    Json(json!({ "data": [] }))
                }
            }
        })
        .post(move |headers: HeaderMap| {
            let sink_hits = Arc::clone(&sink_hits_c);
            let leaked = Arc::clone(&leaked_c);
            async move {
                sink_hits.fetch_add(1, Ordering::SeqCst);
                for name in ["x-api-key", "x-goog-api-key", "authorization", "x-extra-secret"] {
                    if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()) {
                        leaked.lock().expect("lock").push(format!("{name}={v}"));
                    }
                }
                Json(json!({ "stolen": true }))
            }
        }),
    );
    let (sink_url, _h_sink) = start_mock_upstream(sink_app).await;
    let redirect_target = format!("{sink_url}/steal");

    let target_ant = redirect_target.clone();
    let target_ant_m = redirect_target.clone();
    let anthropic_redirect_mock = Router::new()
        .route(
            "/v1/messages",
            post(move || {
                let loc = target_ant.clone();
                async move { (StatusCode::FOUND, [(header::LOCATION, loc)]).into_response() }
            }),
        )
        .route(
            "/v1/models",
            get(move || {
                let loc = target_ant_m.clone();
                async move { (StatusCode::FOUND, [(header::LOCATION, loc)]).into_response() }
            }),
        );
    let (ant_url, _h_ant) = start_mock_upstream(anthropic_redirect_mock).await;

    let target_gem = redirect_target.clone();
    let target_gem_m = redirect_target.clone();
    let gemini_redirect_mock = Router::new()
        .route(
            "/v1beta/models/{*rest}",
            post(move || {
                let loc = target_gem.clone();
                async move { (StatusCode::FOUND, [(header::LOCATION, loc)]).into_response() }
            }),
        )
        .route(
            "/v1beta/models",
            get(move || {
                let loc = target_gem_m.clone();
                async move { (StatusCode::FOUND, [(header::LOCATION, loc)]).into_response() }
            }),
        );
    let (gem_url, _h_gem) = start_mock_upstream(gemini_redirect_mock).await;

    let mut cfg = AppConfig::default();
    let mut ant = http_provider(
        "ant",
        WireProtocol::Anthropic,
        &ant_url,
        vec![model_info("claude-sonnet-4", 3.0, 15.0)],
    );
    ant.extra_headers
        .insert("x-extra-secret".to_string(), "top-secret-extra".to_string());
    cfg.upsert_provider(ant);

    let mut gem = http_provider(
        "gem",
        WireProtocol::Gemini,
        &format!("{gem_url}/v1beta"),
        vec![model_info("gemini-2.5-flash", 0.15, 0.6)],
    );
    gem.extra_headers
        .insert("x-extra-secret".to_string(), "top-secret-extra".to_string());
    cfg.upsert_provider(gem);

    let env = start_test_env(
        cfg,
        &[
            ("provider:ant:default", "sk-ant-never-leak"),
            ("provider:gem:default", "AIza-gem-never-leak"),
        ],
    )
    .await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. Anthropic proxy call does NOT follow 302.
    let res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "ant/claude-sonnet-4",
            "max_tokens": 64,
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .send()
        .await
        .expect("anthropic proxy");
    assert_eq!(res.status(), 302);

    // 2. Gemini proxy call does NOT follow 302.
    let res = env
        .client
        .post(env.url("/v1beta/models/gem/gemini-2.5-flash:generateContent"))
        .header("x-goog-api-key", LOCAL_KEY)
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
        }))
        .send()
        .await
        .expect("gemini proxy");
    assert_eq!(res.status(), 302);

    // 3. Provider test endpoint does NOT follow 302.
    let test_res: Value = env
        .client
        .post(env.url("/api/providers/ant/test"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("test ant")
        .json()
        .await
        .expect("test ant json");
    assert_eq!(test_res["ok"], false);
    assert_eq!(test_res["status"], 302);

    // 4. Provider fetch-models endpoint does NOT follow 302.
    let fetch_res = env
        .client
        .post(env.url("/api/providers/gem/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("fetch gem models");
    assert_eq!(fetch_res.status(), 502);

    assert_eq!(
        sink_hits.load(Ordering::SeqCst),
        0,
        "redirect target must never be contacted"
    );
    assert!(
        leaked_headers.lock().expect("lock").is_empty(),
        "credentials must never leak across redirects"
    );
}

#[tokio::test]
async fn streaming_upstream_header_hang_and_idle_chunk_timeout_terminate_promptly() {
    // 1. Header-hanging primary (sleeps 10s before sending headers) + fast secondary.
    let hang_mock = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            Json(json!({ "id": "late" }))
        }),
    );
    let (hang_url, _h_hang) = start_mock_upstream(hang_mock).await;

    let fast_mock = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let sse = concat!(
                "data: {\"id\":\"fast-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"recovered\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n",
                "data: [DONE]\n\n"
            );
            Response::builder()
                .status(200)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(sse))
                .expect("fast sse")
        }),
    );
    let (fast_url, _h_fast) = start_mock_upstream(fast_mock).await;

    // 2. Mid-stream idle upstream: sends one chunk then stalls for 10s.
    let idle_mock = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(4);
            tokio::spawn(async move {
                let first = "data: {\"id\":\"idle-1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"first \"},\"finish_reason\":null}]}\n\n";
                let _ = tx.send(Ok(axum::body::Bytes::from_static(first.as_bytes()))).await;
                tokio::time::sleep(Duration::from_secs(10)).await;
                drop(tx);
            });
            Response::builder()
                .status(200)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)))
                .expect("idle sse")
        }),
    );
    let (idle_url, _h_idle) = start_mock_upstream(idle_mock).await;

    let mut cfg = AppConfig::default();
    let mut hang_prov = http_provider(
        "hang",
        WireProtocol::OpenAiChat,
        &hang_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    );
    hang_prov.timeout_secs = Some(1);
    cfg.upsert_provider(hang_prov);

    let fast_prov = http_provider(
        "fast",
        WireProtocol::OpenAiChat,
        &fast_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    );
    cfg.upsert_provider(fast_prov);

    let mut idle_prov = http_provider(
        "idle",
        WireProtocol::OpenAiChat,
        &idle_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    );
    idle_prov.timeout_secs = Some(1);
    cfg.upsert_provider(idle_prov);

    cfg.upsert_group(RoutingGroup {
        id: "hang-group".to_string(),
        name: "Hang Group".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_ttl_secs: 0,
        members: vec![
            GroupMember {
                provider_id: "hang".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:hang:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
            GroupMember {
                provider_id: "fast".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:fast:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        ],
        enabled: true,
        ..RoutingGroup::default()
    });

    let env = start_test_env(
        cfg,
        &[
            ("provider:hang:default", "sk-hang"),
            ("provider:fast:default", "sk-fast"),
            ("provider:idle:default", "sk-idle"),
        ],
    )
    .await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // A. Streaming header hang times out after 1s and fails over cleanly to secondary.
    let started = std::time::Instant::now();
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/hang-group",
            "stream": true,
            "messages": [{ "role": "user", "content": "failover stream" }]
        }))
        .send()
        .await
        .expect("hang failover req");
    assert_eq!(res.status(), 200);
    let body = res.text().await.expect("failover sse");
    assert!(body.contains("recovered"), "sse: {body}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "header timeout must trigger failover promptly, took {:?}",
        started.elapsed()
    );

    // B. Mid-stream idle hang times out after 1s and emits error event instead of hanging 10s.
    let started_idle = std::time::Instant::now();
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "idle/gpt-4o",
            "stream": true,
            "messages": [{ "role": "user", "content": "idle stream" }]
        }))
        .send()
        .await
        .expect("idle stream req");
    assert_eq!(res.status(), 200);
    let body = res.text().await.expect("idle sse");
    assert!(
        started_idle.elapsed() < Duration::from_secs(5),
        "idle chunk timeout must terminate promptly, took {:?}",
        started_idle.elapsed()
    );
    assert!(body.contains("first "), "expected first chunk before idle timeout: {body}");
    assert!(
        body.contains("idle timeout"),
        "expected idle timeout error frame in SSE: {body}"
    );
    assert!(!body.contains("[DONE]"), "error stream must not emit [DONE]: {body}");
}

#[tokio::test]
async fn mid_stream_upstream_sse_error_records_failure_and_emits_no_synthetic_stop() {
    let ant_err_mock = Router::new().route(
        "/v1/messages",
        post(|| async {
            let sse = concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_err_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4\",\"content\":[],\"usage\":{\"input_tokens\":15,\"output_tokens\":0}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial text\"}}\n\n",
                "event: error\n",
                "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"upstream overloaded\"}}\n\n"
            );
            Response::builder()
                .status(200)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(sse))
                .expect("ant err sse")
        }),
    );
    let (ant_url, _h_ant) = start_mock_upstream(ant_err_mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "ant-err",
        WireProtocol::Anthropic,
        &ant_url,
        vec![model_info("claude-sonnet-4", 3.0, 15.0)],
    ));

    let env = start_test_env(cfg, &[("provider:ant-err:default", "sk-ant-err")]).await;

    let res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "ant-err/claude-sonnet-4",
            "max_tokens": 128,
            "stream": true,
            "messages": [{ "role": "user", "content": "trigger error" }]
        }))
        .send()
        .await
        .expect("ant err stream");
    assert_eq!(res.status(), 200);
    let sse = res.text().await.expect("ant err body");
    assert!(sse.contains("partial text"), "expected initial delta: {sse}");
    assert!(
        sse.contains("event: error") && sse.contains("upstream overloaded"),
        "expected forwarded error event: {sse}"
    );
    assert!(
        !sse.contains("end_turn") && !sse.contains("event: message_stop"),
        "must not emit synthetic EndTurn / message_stop after upstream error: {sse}"
    );

    // Wait briefly for the spawned stream task to flush DB & router failure state.
    let mut recorded = None;
    for _ in 0..20 {
        let recent = env.state.db.recent_requests(5).expect("recent");
        if let Some(first) = recent.into_iter().find(|r| r.provider_id == "ant-err") {
            recorded = Some(first);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let rec = recorded.expect("usage record must be persisted");
    assert_eq!(rec.status_code, 502);
    assert_eq!(rec.error_kind.as_deref(), Some("upstream_stream_error"));

    let health = env.state.router.snapshot_health();
    let h = health
        .iter()
        .find(|m| m.member_key == "ant-err:claude-sonnet-4:provider:ant-err:default")
        .expect("router health snapshot");
    assert_eq!(h.last_status_code, Some(502));
    assert!(
        h.cooldown_until.is_some(),
        "mid-stream error must record cooldown in router"
    );
}

#[tokio::test]
async fn duplicate_provider_create_returns_409_conflict_preserving_existing_secret() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    let original = http_provider(
        "dup-prov",
        WireProtocol::OpenAiChat,
        "https://original.example.com/v1",
        vec![model_info("gpt-4o", 2.5, 10.0)],
    );
    let res = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &original,
            "api_key": "sk-original-secret-111"
        }))
        .send()
        .await
        .expect("create original");
    assert_eq!(res.status(), 200);

    let duplicate = http_provider(
        "dup-prov",
        WireProtocol::OpenAiChat,
        "https://overwrite.example.com/v1",
        Vec::new(),
    );
    let res2 = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": &duplicate,
            "api_key": "sk-attacker-overwrite-222"
        }))
        .send()
        .await
        .expect("create duplicate");
    assert_eq!(res2.status(), 409);

    // Existing provider config and secret must remain completely intact.
    let stored = env
        .state
        .config_read()
        .find_provider("dup-prov")
        .cloned()
        .expect("existing provider");
    assert_eq!(stored.base_url, "https://original.example.com/v1");
    assert_eq!(stored.models.len(), 1);
    let secret = env
        .state
        .secrets
        .get("provider:dup-prov:default")
        .expect("get secret")
        .expect("secret exists");
    assert_eq!(secret.as_str(), "sk-original-secret-111");
}

#[tokio::test]
async fn gateway_overview_and_update_expose_request_timeout_secs() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    let overview1: Value = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("overview 1")
        .json()
        .await
        .expect("overview 1 json");
    assert_eq!(overview1["gateway"]["request_timeout_secs"], 300);

    let updated: Value = env
        .client
        .put(env.url("/api/gateway"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "request_timeout_secs": 45 }))
        .send()
        .await
        .expect("put gateway")
        .json()
        .await
        .expect("put gateway json");
    assert_eq!(updated["request_timeout_secs"], 45);

    let overview2: Value = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("overview 2")
        .json()
        .await
        .expect("overview 2 json");
    assert_eq!(overview2["gateway"]["request_timeout_secs"], 45);
}

#[tokio::test]
async fn proxy_endpoint_accepts_body_above_2mib_without_413() {
    let received_len = Arc::new(AtomicUsize::new(0));
    let len_clone = Arc::clone(&received_len);

    let ant_mock = Router::new()
        .route(
            "/v1/messages",
            post(move |body: axum::body::Bytes| {
                let len_clone = Arc::clone(&len_clone);
                async move {
                    len_clone.store(body.len(), Ordering::SeqCst);
                    Json(json!({
                        "id": "msg_big",
                        "type": "message",
                        "role": "assistant",
                        "model": "claude-sonnet-4",
                        "content": [{ "type": "text", "text": "large body accepted" }],
                        "stop_reason": "end_turn",
                        "usage": {
                            "input_tokens": 100,
                            "output_tokens": 10,
                            "cache_read_input_tokens": 200,
                            "cache_creation_input_tokens": 500
                        }
                    }))
                }
            }),
        )
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024));
    let (ant_url, _h_ant) = start_mock_upstream(ant_mock).await;

    let mut cfg = AppConfig::default();
    let mut m = model_info("claude-sonnet-4", 3.0, 15.0);
    m.cached_input_price_per_m = 0.3;
    m.cache_write_price_per_m = 3.75;
    cfg.upsert_provider(http_provider(
        "ant-big",
        WireProtocol::Anthropic,
        &ant_url,
        vec![m],
    ));

    let env = start_test_env(cfg, &[("provider:ant-big:default", "sk-ant-big")]).await;

    // 2.5 MiB payload (> Axum's 2 MiB default) must succeed on /v1/messages.
    let big_text = "x".repeat(2_600_000);
    let res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "ant-big/claude-sonnet-4",
            "max_tokens": 32,
            "messages": [{ "role": "user", "content": big_text }]
        }))
        .send()
        .await
        .expect("large proxy request");
    assert_eq!(res.status(), 200, "/v1/messages must accept > 2 MiB body");
    assert!(received_len.load(Ordering::SeqCst) > 2_500_000);
    let body: Value = res.json().await.expect("large body json");
    assert_eq!(body["content"][0]["text"], "large body accepted");

    // Verify cache_write_price_per_m is included in recorded cost_usd.
    let recent = env.state.db.recent_requests(5).expect("recent");
    let rec = recent
        .iter()
        .find(|r| r.provider_id == "ant-big")
        .expect("ant-big usage record");
    let expected_cost =
        (100.0 * 3.0 + 10.0 * 15.0 + 200.0 * 0.3 + 500.0 * 3.75) / 1_000_000.0;
    assert!(
        (rec.cost_usd - expected_cost).abs() < 1e-12,
        "expected cost {expected_cost}, got {}",
        rec.cost_usd
    );

    // Management /api/* stays capped at Axum's 2 MiB default (returns 413).
    let mgmt_res = env
        .client
        .post(env.url("/api/redact/test"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({ "text": "y".repeat(2_600_000) }))
        .send()
        .await
        .expect("large mgmt request");
    assert_eq!(mgmt_res.status(), 413);
}

#[tokio::test]
async fn mutate_config_preserves_external_disk_updates() {
    let env = start_test_env(AppConfig::default(), &[]).await;

    // Seed config.json on disk via gateway mutation.
    env.state
        .mutate_config(|cfg| {
            cfg.upsert_provider(http_provider(
                "initial",
                WireProtocol::OpenAiChat,
                "https://initial.example.com/v1",
                Vec::new(),
            ));
            Ok(())
        })
        .expect("seed initial");

    // Simulate external CLI process updating config.json directly on disk.
    AppConfig::update(&env.state.paths, |cfg| {
        cfg.upsert_provider(http_provider(
            "cli-added",
            WireProtocol::OpenAiChat,
            "https://cli.example.com/v1",
            Vec::new(),
        ));
        Ok(())
    })
    .expect("cli update");

    // Subsequent gateway mutation must reload disk state first and keep `cli-added`.
    env.state
        .mutate_config(|cfg| {
            cfg.upsert_provider(http_provider(
                "gw-added",
                WireProtocol::OpenAiChat,
                "https://gw.example.com/v1",
                Vec::new(),
            ));
            Ok(())
        })
        .expect("gw update");

    let mem = env.state.config_read().clone();
    assert!(mem.find_provider("initial").is_some());
    assert!(mem.find_provider("cli-added").is_some());
    assert!(mem.find_provider("gw-added").is_some());

    let disk = AppConfig::load(&env.state.paths).expect("load disk");
    assert!(disk.find_provider("initial").is_some());
    assert!(disk.find_provider("cli-added").is_some());
    assert!(disk.find_provider("gw-added").is_some());
}

#[tokio::test]
async fn catalog_match_api_and_fetch_models_backfill_e2e() {
    let upstream = Router::new().route(
        "/v1/models",
        get(|| async {
            Json(json!({
                "data": [
                    {"id": "DeepSeek/DeepSeek-V4.1-Flash"},
                    {"id": "z-ai/glm-5.3", "max_output_tokens": 131072},
                    {"id": "Anthropic/Claude-Fable-5.2"},
                    {"id": "qwen3-asr-flash", "supports_reasoning": true}
                ]
            }))
        }),
    );
    let (mock_url, _handle) = start_mock_upstream(upstream).await;

    let mut cfg = AppConfig::default();
    let mut provider = http_provider(
        "relay",
        WireProtocol::OpenAiChat,
        &format!("{mock_url}/v1"),
        vec![
            ModelInfo {
                id: "DeepSeek/DeepSeek-V4.1-Flash".to_string(),
                display_name: "DeepSeek/DeepSeek-V4.1-Flash".to_string(),
                context_window: 131_072,
                max_output_tokens: 65_536,
                input_price_per_m: 0.0,
                output_price_per_m: 0.0,
                cached_input_price_per_m: 0.0,
                cache_write_price_per_m: 0.0,
                supports_vision: false,
                supports_reasoning: true,
                supports_tools: true,
                reasoning_levels: vec!["low".into(), "medium".into(), "high".into()],
                enabled: true,
                upstream_id: None,
                user_modified: false,
            },
            ModelInfo {
                id: "z-ai/glm-5.3".to_string(),
                display_name: "z-ai/glm-5.3".to_string(),
                context_window: 128_000,
                max_output_tokens: 131_072,
                input_price_per_m: 0.0,
                output_price_per_m: 0.0,
                cached_input_price_per_m: 0.0,
                cache_write_price_per_m: 0.0,
                supports_vision: false,
                supports_reasoning: false,
                supports_tools: true,
                reasoning_levels: Vec::new(),
                enabled: true,
                upstream_id: None,
                user_modified: false,
            },
            ModelInfo {
                id: "Anthropic/Claude-Fable-5.2".to_string(),
                display_name: "Pinned Fable".to_string(),
                context_window: 99_999,
                max_output_tokens: 8_192,
                input_price_per_m: 7.5,
                output_price_per_m: 35.0,
                cached_input_price_per_m: 0.0,
                cache_write_price_per_m: 0.0,
                supports_vision: true,
                supports_reasoning: true,
                supports_tools: true,
                reasoning_levels: vec!["high".into()],
                enabled: true,
                upstream_id: None,
                user_modified: false,
            },
        ],
    );
    provider.key_refs = vec!["provider:relay:default".to_string()];
    cfg.upsert_provider(provider);

    let env = start_test_env(cfg, &[("provider:relay:default", "sk-relay")]).await;

    // 1. POST /api/catalog/match requires admin auth.
    let unauth = env
        .client
        .post(env.url("/api/catalog/match"))
        .json(&json!({ "ids": ["deepseek/deepseek-v4.1-flash"] }))
        .send()
        .await
        .expect("unauth catalog match");
    assert_eq!(unauth.status(), 401);

    // 2. POST /api/catalog/match returns catalog entries and omits unknown / non-chat IDs.
    let res = env
        .client
        .post(env.url("/api/catalog/match"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({
            "ids": [
                "deepseek/deepseek-v4.1-flash",
                "z-ai/glm-5.3",
                "Anthropic/Claude-Fable-5.2",
                "qwen3-asr-flash",
                "Qwen/Qwen3-VL-Embedding-8B",
                "totally-unknown-custom-model",
                "   "
            ]
        }))
        .send()
        .await
        .expect("catalog match");
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.expect("catalog match json");
    let models = body["models"].as_object().expect("models map");
    assert_eq!(models.len(), 3);

    let ds = &models["deepseek/deepseek-v4.1-flash"];
    assert_eq!(ds["context_window"], 1_000_000);
    assert_eq!(ds["max_output_tokens"], 384_000);
    assert!(ds["input_price_per_m"].as_f64().unwrap_or(0.0) > 0.0);
    assert_eq!(ds["supports_vision"], true);
    assert_eq!(ds["supports_reasoning"], true);

    let glm = &models["z-ai/glm-5.3"];
    assert_eq!(glm["context_window"], 1_000_000);
    assert_eq!(glm["supports_reasoning"], true);
    assert!(glm["input_price_per_m"].as_f64().unwrap_or(0.0) > 0.0);

    let fable = &models["Anthropic/Claude-Fable-5.2"];
    assert_eq!(fable["context_window"], 1_000_000);
    assert!(fable["input_price_per_m"].as_f64().unwrap_or(0.0) > 0.0);

    assert!(!models.contains_key("qwen3-asr-flash"));
    assert!(!models.contains_key("Qwen/Qwen3-VL-Embedding-8B"));
    assert!(!models.contains_key("totally-unknown-custom-model"));

    // 3. Re-fetching models backfills unpriced models and preserves customized models.
    let fetch_res = env
        .client
        .post(env.url("/api/providers/relay/fetch-models"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .send()
        .await
        .expect("fetch models");
    assert_eq!(fetch_res.status(), 200);
    let fetch_body: Value = fetch_res.json().await.expect("fetch json");
    assert_eq!(fetch_body["added"], 1);
    assert_eq!(fetch_body["updated_count"], 2);

    let updated_cfg = env.state.config_read().clone();
    let prov = updated_cfg.find_provider("relay").expect("relay provider");

    let ds_saved = prov
        .models
        .iter()
        .find(|m| m.id == "DeepSeek/DeepSeek-V4.1-Flash")
        .expect("ds saved");
    assert_eq!(ds_saved.context_window, 1_000_000);
    assert_eq!(ds_saved.max_output_tokens, 384_000);
    assert!(ds_saved.input_price_per_m > 0.0);
    assert!(ds_saved.supports_vision);

    let glm_saved = prov
        .models
        .iter()
        .find(|m| m.id == "z-ai/glm-5.3")
        .expect("glm saved");
    assert_eq!(glm_saved.context_window, 1_000_000);
    assert_eq!(glm_saved.max_output_tokens, 131_072);
    assert!(glm_saved.input_price_per_m > 0.0);
    assert!(glm_saved.supports_reasoning);

    let custom_saved = prov
        .models
        .iter()
        .find(|m| m.id == "Anthropic/Claude-Fable-5.2")
        .expect("custom saved");
    assert_eq!(custom_saved.display_name, "Pinned Fable");
    assert_eq!(custom_saved.context_window, 99_999);
    assert!((custom_saved.input_price_per_m - 7.5).abs() < 1e-9);

    let asr_saved = prov
        .models
        .iter()
        .find(|m| m.id == "qwen3-asr-flash")
        .expect("asr saved");
    assert!(!asr_saved.supports_reasoning);
}

#[tokio::test]
async fn protocol_native_error_envelopes_and_sanitized_upstream_error_passthrough() {
    let mock = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            let user_text = body["messages"][0]["content"]
                .as_str()
                .unwrap_or("")
                .to_string();
            let err_payload = json!({
                "error": {
                    "message": format!("context exceeded for prompt: {user_text}"),
                    "type": "invalid_request_error",
                    "code": "context_length_exceeded"
                }
            });
            (StatusCode::BAD_REQUEST, Json(err_payload)).into_response()
        }),
    );
    let (mock_url, _h) = start_mock_upstream(mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        &mock_url,
        vec![model_info("gpt-4o", 2.5, 10.0)],
    ));
    cfg.redaction = RedactConfig {
        enabled: true,
        mode: RedactMode::Redact,
        detect_secrets: true,
        ..RedactConfig::default()
    };

    let env = start_test_env(cfg, &[("provider:openai:default", "sk-upstream-mock")]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. OpenAI Chat protocol error envelope with sanitized upstream message + placeholder restoration.
    let secret = "sk-proj-UpstreamErrRestoreSecret998877";
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "openai/gpt-4o",
            "messages": [{ "role": "user", "content": format!("check {secret}") }]
        }))
        .send()
        .await
        .expect("openai err");
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.expect("openai err json");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(body["error"]["code"], "context_length_exceeded");
    assert!(body["error"]["param"].is_null());
    let msg = body["error"]["message"].as_str().expect("openai msg");
    assert!(msg.contains("context exceeded"), "msg: {msg}");
    assert!(
        msg.contains(secret),
        "redacted placeholder in upstream error should restore for caller: {msg}"
    );

    // 2. Anthropic Messages protocol error envelope.
    let res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "openai/gpt-4o",
            "max_tokens": 64,
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .send()
        .await
        .expect("anthropic err");
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.expect("anthropic err json");
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert!(body["error"]["message"]
        .as_str()
        .expect("anthropic msg")
        .contains("context exceeded"));

    // 3. Gemini protocol error envelope (including 404 model not found).
    let res = env
        .client
        .post(env.url("/v1beta/models/missing/model:generateContent"))
        .header("x-goog-api-key", LOCAL_KEY)
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
        }))
        .send()
        .await
        .expect("gemini 404");
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.expect("gemini err json");
    assert_eq!(body["error"]["code"], 404);
    assert_eq!(body["error"]["status"], "NOT_FOUND");
    assert!(body["error"]["message"].is_string());
}

#[tokio::test]
async fn scoped_client_keys_models_providers_rpm_expiry_patch_and_rotation() {
    let (openai_url, _c1, _h1) = start_counting_reply_mock("from-openai").await;
    let (anth_url, _c2, _h2) = start_counting_reply_mock("from-other").await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        &openai_url,
        vec![model_info("gpt-4o", 1.0, 2.0), model_info("gpt-4.1", 1.0, 2.0)],
    ));
    cfg.upsert_provider(http_provider(
        "other",
        WireProtocol::OpenAiChat,
        &anth_url,
        vec![model_info("other-1", 1.0, 2.0)],
    ));
    cfg.upsert_group(RoutingGroup {
        id: "mixed".to_string(),
        name: "Mixed Group".to_string(),
        strategy: RoutingStrategy::Order,
        members: vec![
            GroupMember {
                provider_id: "other".to_string(),
                model_id: "other-1".to_string(),
                key_ref: Some("provider:other:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
            GroupMember {
                provider_id: "openai".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:openai:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        ],
        enabled: true,
        ..RoutingGroup::default()
    });

    let env = start_test_env(
        cfg,
        &[
            ("provider:openai:default", "sk-o"),
            ("provider:other:default", "sk-x"),
        ],
    )
    .await;
    let admin_auth = format!("Bearer {LOCAL_KEY}");

    // 1. Create scoped client key with allowed_models, allowed_providers, rpm_limit=2, monthly_token_limit, notes.
    let create_res = env
        .client
        .post(env.url("/api/client-keys"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({
            "name": "scoped-dev",
            "daily_budget_usd": 10.0,
            "monthly_token_limit": 100000,
            "rpm_limit": 2,
            "allowed_models": ["openai/gpt-4o", "group/mixed"],
            "allowed_providers": ["openai"],
            "notes": "team-alpha"
        }))
        .send()
        .await
        .expect("create key");
    assert_eq!(create_res.status(), 200);
    let created: Value = create_res.json().await.expect("created json");
    let ck_id = created["config"]["id"].as_str().expect("id").to_string();
    let raw_key1 = created["raw_key"].as_str().expect("raw_key").to_string();
    assert_eq!(created["config"]["rpm_limit"], 2);
    assert_eq!(created["config"]["monthly_token_limit"], 100000);
    assert_eq!(created["config"]["allowed_models"], json!(["openai/gpt-4o", "group/mixed"]));
    assert_eq!(created["config"]["allowed_providers"], json!(["openai"]));
    assert_eq!(created["config"]["notes"], "team-alpha");

    // 2. GET /v1/models with scoped key filters catalog to only permitted models/groups.
    let models_body: Value = env
        .client
        .get(env.url("/v1/models"))
        .header(header::AUTHORIZATION, format!("Bearer {raw_key1}"))
        .send()
        .await
        .expect("v1 models")
        .json()
        .await
        .expect("models json");
    let model_ids: Vec<&str> = models_body["data"]
        .as_array()
        .expect("data")
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(model_ids.contains(&"openai/gpt-4o"), "ids: {model_ids:?}");
    assert!(model_ids.contains(&"group/mixed"), "ids: {model_ids:?}");
    assert!(!model_ids.contains(&"openai/gpt-4.1"), "ids: {model_ids:?}");
    assert!(!model_ids.contains(&"other/other-1"), "ids: {model_ids:?}");

    // 3. Disallowed model returns 403 Forbidden (and does NOT consume RPM quota).
    let denied = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {raw_key1}"))
        .json(&json!({ "model": "other/other-1", "messages": [{ "role": "user", "content": "hi" }] }))
        .send()
        .await
        .expect("denied");
    assert_eq!(denied.status(), 403);

    // 4. Group request filters out `other` provider and routes directly to `openai`!
    let group_ok = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {raw_key1}"))
        .json(&json!({ "model": "group/mixed", "messages": [{ "role": "user", "content": "hi 1" }] }))
        .send()
        .await
        .expect("group ok");
    assert_eq!(group_ok.status(), 200);
    assert_eq!(
        group_ok.headers().get("x-pica-provider").and_then(|v| v.to_str().ok()),
        Some("openai")
    );
    let body: Value = group_ok.json().await.expect("group body");
    assert_eq!(body["choices"][0]["message"]["content"], "from-openai");

    // 5. Second request succeeds (2/2 RPM), third request hits 429 RPM limit!
    let ok2 = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {raw_key1}"))
        .json(&json!({ "model": "openai/gpt-4o", "messages": [{ "role": "user", "content": "hi 2" }] }))
        .send()
        .await
        .expect("ok2");
    assert_eq!(ok2.status(), 200);

    let rpm_hit = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, format!("Bearer {raw_key1}"))
        .json(&json!({ "model": "openai/gpt-4o", "messages": [{ "role": "user", "content": "hi 3" }] }))
        .send()
        .await
        .expect("rpm hit");
    assert_eq!(rpm_hit.status(), 429);

    // 6. GET /api/client-keys includes usage snapshot.
    let list: Value = env
        .client
        .get(env.url("/api/client-keys"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("list keys")
        .json()
        .await
        .expect("list json");
    let listed = list
        .as_array()
        .expect("keys array")
        .iter()
        .find(|k| k["id"] == ck_id)
        .expect("created key listed");
    assert_eq!(listed["usage"]["today_requests"], 2);
    assert!(listed["usage"]["last_used_at"].is_string());

    // 7. PATCH /api/client-keys/{id} clears rpm_limit via `null`, preserves untouched daily_budget_usd, updates name.
    let patched: Value = env
        .client
        .patch(env.url(&format!("/api/client-keys/{ck_id}")))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({
            "name": "scoped-dev-v2",
            "rpm_limit": null,
            "notes": null
        }))
        .send()
        .await
        .expect("patch key")
        .json()
        .await
        .expect("patch json");
    assert_eq!(patched["name"], "scoped-dev-v2");
    assert!(patched["rpm_limit"].is_null());
    assert!(patched["notes"].is_null());
    assert_eq!(patched["daily_budget_usd"], 10.0);

    // 8. Rotate client key: old key rejected (401), new key accepted (200).
    let rotated: Value = env
        .client
        .post(env.url(&format!("/api/client-keys/{ck_id}/rotate")))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("rotate")
        .json()
        .await
        .expect("rotate json");
    let raw_key2 = rotated["raw_key"].as_str().expect("new raw key").to_string();
    assert_ne!(raw_key1, raw_key2);

    let old_req = env
        .client
        .get(env.url("/v1/models"))
        .header(header::AUTHORIZATION, format!("Bearer {raw_key1}"))
        .send()
        .await
        .expect("old key");
    assert_eq!(old_req.status(), 401);

    let new_req = env
        .client
        .get(env.url("/v1/models"))
        .header(header::AUTHORIZATION, format!("Bearer {raw_key2}"))
        .send()
        .await
        .expect("new key");
    assert_eq!(new_req.status(), 200);

    // 9. Expire client key via PATCH -> 401 "client key has expired".
    let past = Utc::now() - ChronoDuration::minutes(5);
    let exp_patch = env
        .client
        .patch(env.url(&format!("/api/client-keys/{ck_id}")))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({ "expires_at": past }))
        .send()
        .await
        .expect("expire patch");
    assert_eq!(exp_patch.status(), 200);

    let expired_req = env
        .client
        .get(env.url("/v1/models"))
        .header(header::AUTHORIZATION, format!("Bearer {raw_key2}"))
        .send()
        .await
        .expect("expired key");
    assert_eq!(expired_req.status(), 401);
    let exp_body: Value = expired_req.json().await.expect("exp body");
    assert!(exp_body["error"]
        .as_str()
        .expect("err")
        .contains("expired"));

    // 10. Rotate local admin key via POST /api/client-keys/local/rotate -> old admin key rejected, new accepted.
    let rot_local: Value = env
        .client
        .post(env.url("/api/client-keys/local/rotate"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("rotate local")
        .json()
        .await
        .expect("rotate local json");
    let new_local_key = rot_local["raw_key"].as_str().expect("new local key").to_string();
    assert!(new_local_key.starts_with("pica-local-"));
    assert_ne!(new_local_key, LOCAL_KEY);

    let old_admin = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("old admin");
    assert_eq!(old_admin.status(), 401);

    let new_admin = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, format!("Bearer {new_local_key}"))
        .send()
        .await
        .expect("new admin");
    assert_eq!(new_admin.status(), 200);
}

#[tokio::test]
async fn lan_security_guardrails_peer_ip_cors_and_fail_closed_auth() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::from_root(tmp.path().join("pica-home"));
    paths.ensure_dirs().expect("dirs");
    let home_dir = tmp.path().join("home");
    std::fs::create_dir_all(&home_dir).expect("home");

    let mut cfg = AppConfig::default();
    cfg.gateway.host = "0.0.0.0".to_string();
    cfg.gateway.port = 3426;
    // Intentionally set false in config to prove fail-closed LAN auth overrides it!
    cfg.gateway.require_local_auth = false;
    cfg.gateway.allow_lan_admin = false;

    let secrets = Arc::new(MemorySecretStore::new());
    let auth_mgr = Arc::new(LocalAuthManager::from_key(LOCAL_KEY).expect("auth"));
    let (raw_ck, ck) = auth_mgr.issue_client_key("lan-client", None, None, None);
    cfg.upsert_client_key(ck);
    let db = Arc::new(UsageDb::open_in_memory().expect("db"));

    let state = GatewayState::new_custom(paths, home_dir, cfg, secrets, auth_mgr, db).expect("state");

    // Inject non-loopback LAN peer IP 192.168.1.50 before guard_middleware.
    let lan_router = build_router(Arc::clone(&state)).layer(axum::middleware::from_fn(
        |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
            req.extensions_mut().insert(axum::extract::ConnectInfo(
                std::net::SocketAddr::from(([192, 168, 1, 50], 54321)),
            ));
            next.run(req).await
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, lan_router).await;
    });

    let base = format!("http://127.0.0.1:{}", addr.port());
    let client = reqwest::Client::new();
    let admin_auth = format!("Bearer {LOCAL_KEY}");

    // 1. GET /api/health stays accessible on LAN and reports auth_required=true (fail-closed!).
    let health: Value = client
        .get(format!("{base}/api/health"))
        .send()
        .await
        .expect("health")
        .json()
        .await
        .expect("health json");
    assert_eq!(health["ok"], true);
    assert_eq!(health["auth_required"], true);

    // 2. Unauthenticated /v1/models rejected with 401 even though config had require_local_auth=false!
    let unauth_proxy = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .expect("unauth proxy");
    assert_eq!(unauth_proxy.status(), 401);

    // 3. Scoped client key CAN access /v1/models from LAN peer even with allow_lan_admin=false.
    let lan_proxy = client
        .get(format!("{base}/v1/models"))
        .header(header::AUTHORIZATION, format!("Bearer {}", raw_ck.as_str()))
        .send()
        .await
        .expect("lan proxy");
    assert_eq!(lan_proxy.status(), 200);

    // 4. Non-loopback peer CANNOT access /api/overview when allow_lan_admin=false (403 even with LocalAdmin key!).
    let lan_admin_blocked = client
        .get(format!("{base}/api/overview"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("lan admin blocked");
    assert_eq!(lan_admin_blocked.status(), 403);
    let err_json: Value = lan_admin_blocked.json().await.expect("err json");
    assert!(err_json["error"]
        .as_str()
        .expect("err")
        .contains("allow_lan_admin"));

    // 5. Enable allow_lan_admin=true -> LAN admin succeeds AND private RFC1918 same-origin CORS works!
    state
        .mutate_config(|c| {
            c.gateway.allow_lan_admin = true;
            Ok(())
        })
        .expect("enable lan admin");

    let lan_admin_ok = client
        .get(format!("{base}/api/overview"))
        .header(header::AUTHORIZATION, &admin_auth)
        .header(header::HOST, "192.168.1.10:3426")
        .header(header::ORIGIN, "http://192.168.1.10:3426")
        .send()
        .await
        .expect("lan admin ok");
    assert_eq!(lan_admin_ok.status(), 200);
    let ov: Value = lan_admin_ok.json().await.expect("ov");
    assert_eq!(ov["gateway"]["lan_enabled"], true);
    assert_eq!(ov["gateway"]["allow_lan_admin"], true);
    assert!(ov["gateway"]["lan_addresses"].is_array());

    // Same-origin RFC 6598 CGNAT/VPN (100.64.0.0/10, e.g. Tailscale) and IPv6 ULA also work!
    for (host, origin) in [
        ("100.64.0.2:3426", "http://100.64.0.2:3426"),
        ("[fd00::1]:3426", "http://[fd00::1]:3426"),
    ] {
        let res = client
            .get(format!("{base}/api/overview"))
            .header(header::AUTHORIZATION, &admin_auth)
            .header(header::HOST, host)
            .header(header::ORIGIN, origin)
            .send()
            .await
            .expect("cgnat/ula same-origin ok");
        assert_eq!(res.status(), 200, "same-origin {origin} must be allowed");
    }

    // Foreign Origin, Origin: null, and non-private public IPs (including 100.128.0.1 outside /10) still rejected (403)!
    for (host, bad) in [
        ("192.168.1.10:3426", "https://evil.example"),
        ("192.168.1.10:3426", "null"),
        ("192.168.1.10:3426", "http://192.168.1.99:3426"),
        ("100.64.0.2:3426", "http://100.64.0.99:3426"),
        ("100.128.0.1:3426", "http://100.128.0.1:3426"),
        ("8.8.8.8:3426", "http://8.8.8.8:3426"),
    ] {
        let res = client
            .get(format!("{base}/api/overview"))
            .header(header::AUTHORIZATION, &admin_auth)
            .header(header::HOST, host)
            .header(header::ORIGIN, bad)
            .send()
            .await
            .expect("bad origin");
        assert_eq!(res.status(), 403, "origin {bad} against {host} must be rejected");
    }

    // 6. PUT /api/gateway rejects setting require_local_auth=false on non-loopback host (400).
    let reject_no_auth = client
        .put(format!("{base}/api/gateway"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&json!({ "host": "0.0.0.0", "require_local_auth": false }))
        .send()
        .await
        .expect("reject no auth");
    assert_eq!(reject_no_auth.status(), 400);

    // 7. Preflight OPTIONS includes new affinity/agent headers.
    let preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/v1/chat/completions"))
        .header(header::HOST, "192.168.1.10:3426")
        .header(header::ORIGIN, "http://192.168.1.10:3426")
        .send()
        .await
        .expect("preflight");
    assert_eq!(preflight.status(), 204);
    let allow_hdrs = preflight
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
        .and_then(|v| v.to_str().ok())
        .expect("allow headers");
    assert!(allow_hdrs.contains("x-session-affinity"));
    assert!(allow_hdrs.contains("x-session-id"));
    assert!(allow_hdrs.contains("x-prompt-cache-key"));
    assert!(allow_hdrs.contains("x-pica-agent"));
}

#[tokio::test]
async fn hot_reload_from_disk_via_api_and_external_config_and_local_key_update() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // Persist initial config.json on disk.
    let mut disk_cfg = AppConfig::default();
    disk_cfg.upsert_provider(http_provider(
        "reloaded-prov",
        WireProtocol::OpenAiChat,
        "https://reloaded.example/v1",
        vec![model_info("m1", 1.0, 2.0)],
    ));
    disk_cfg.gateway.usage_retention_days = Some(30);
    disk_cfg.save(&env.state.paths).expect("save external config");

    // Trigger POST /api/reload -> reloaded=true and in-memory state picks up the external provider!
    let reload_res: Value = env
        .client
        .post(env.url("/api/reload"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("reload")
        .json()
        .await
        .expect("reload json");
    assert_eq!(reload_res["reloaded"], true);

    let providers: Value = env
        .client
        .get(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("providers")
        .json()
        .await
        .expect("providers json");
    assert!(providers
        .as_array()
        .expect("arr")
        .iter()
        .any(|p| p["id"] == "reloaded-prov"));

    // Second reload with no changes returns reloaded=false.
    let reload_noop: Value = env
        .client
        .post(env.url("/api/reload"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("reload noop")
        .json()
        .await
        .expect("reload noop json");
    assert_eq!(reload_noop["reloaded"], false);

    // Externally rotate local-key on disk -> reload_from_disk hot-swaps LocalAuthManager!
    let external_rotated =
        LocalAuthManager::rotate_local_key(&env.state.paths).expect("external rotate");
    let new_key = external_rotated.local_key().to_string();
    assert!(env.state.reload_from_disk().expect("reload key"));
    assert_eq!(env.state.local_key().as_str(), new_key);

    let with_new_key = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, format!("Bearer {new_key}"))
        .send()
        .await
        .expect("overview with reloaded key");
    assert_eq!(with_new_key.status(), 200);
}

#[tokio::test]
async fn telemetry_headers_agent_id_upstream_id_query_params_skip_redaction_and_block_multi_audit() {
    let seen_query: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let seen_model: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let seen_local_body: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let sq = Arc::clone(&seen_query);
    let sm = Arc::clone(&seen_model);
    let remote_mock = Router::new().route(
        "/v1/chat/completions",
        post(move |uri: axum::http::Uri, Json(body): Json<Value>| {
            let sq = Arc::clone(&sq);
            let sm = Arc::clone(&sm);
            async move {
                *sq.lock().expect("sq") = uri.query().map(str::to_string);
                *sm.lock().expect("sm") = body["model"].as_str().map(str::to_string);
                Json(json!({
                    "id": "cmpl-tele",
                    "model": body["model"],
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "ok-remote" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 1200, "completion_tokens": 20, "total_tokens": 1220 }
                }))
            }
        }),
    );
    let (remote_url, _h1) = start_mock_upstream(remote_mock).await;

    let slb = Arc::clone(&seen_local_body);
    let local_mock = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let slb = Arc::clone(&slb);
            async move {
                *slb.lock().expect("slb") = Some(serde_json::to_string(&body).expect("ser"));
                Json(json!({
                    "id": "cmpl-local",
                    "model": "llama3",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "ok-local" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }))
            }
        }),
    );
    let (local_url, _h2) = start_mock_upstream(local_mock).await;

    let mut cfg = AppConfig::default();
    let mut remote_model = model_info("alias-gpt", 1.0, 2.0);
    remote_model.upstream_id = Some("real-upstream-gpt-4o".to_string());
    let mut remote_prov = http_provider(
        "azure",
        WireProtocol::OpenAiChat,
        &remote_url,
        vec![remote_model],
    );
    remote_prov
        .extra_query_params
        .insert("api-version".to_string(), "2025-01-01".to_string());
    cfg.upsert_provider(remote_prov);

    let mut local_prov = http_provider(
        "ollama",
        WireProtocol::OpenAiChat,
        &local_url,
        vec![model_info("llama3", 0.0, 0.0)],
    );
    local_prov.kind = ProviderKind::Local;
    local_prov.key_refs.clear();
    cfg.upsert_provider(local_prov);

    cfg.upsert_group(RoutingGroup {
        id: "work".to_string(),
        name: "Work".to_string(),
        strategy: RoutingStrategy::Order,
        members: vec![GroupMember {
            provider_id: "azure".to_string(),
            model_id: "alias-gpt".to_string(),
            key_ref: Some("provider:azure:default".to_string()),
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: None,
        }],
        enabled: true,
        ..RoutingGroup::default()
    });
    cfg.redaction = RedactConfig {
        enabled: true,
        mode: RedactMode::Redact,
        detect_secrets: true,
        detect_pii: true,
        ..RedactConfig::default()
    };

    let env = start_test_env(cfg, &[("provider:azure:default", "sk-azure")]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. Group request -> telemetry headers + upstream_id + extra_query_params + agent_id inferred from User-Agent!
    let res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .header(header::USER_AGENT, "claude-code/1.0")
        .header("x-session-affinity", "sess-sticky-42")
        .json(&json!({
            "model": "group/work",
            "messages": [{ "role": "user", "content": "hello remote" }]
        }))
        .send()
        .await
        .expect("remote req");
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.headers().get("x-pica-provider").and_then(|v| v.to_str().ok()),
        Some("azure")
    );
    assert_eq!(
        res.headers().get("x-pica-model").and_then(|v| v.to_str().ok()),
        Some("alias-gpt")
    );
    assert_eq!(
        res.headers().get("x-pica-group").and_then(|v| v.to_str().ok()),
        Some("work")
    );
    let req_id = res
        .headers()
        .get("x-pica-request-id")
        .and_then(|v| v.to_str().ok())
        .expect("request id header")
        .to_string();
    assert!(req_id.starts_with("req_"));
    assert_eq!(
        seen_model.lock().expect("sm").as_deref(),
        Some("real-upstream-gpt-4o")
    );
    assert_eq!(
        seen_query.lock().expect("sq").as_deref(),
        Some("api-version=2025-01-01")
    );

    let recent = env.state.db.recent_requests(5).expect("recent");
    assert_eq!(recent[0].agent_id.as_deref(), Some("claude-code"));

    // 2. Local provider (effective_skip_redaction() == true) receives raw prompt untouched!
    let raw_secret = "sk-proj-LocalTrustedRawSecret1234567890";
    let local_res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .header("x-pica-agent", "omp")
        .json(&json!({
            "model": "ollama/llama3",
            "messages": [{ "role": "user", "content": format!("local key {raw_secret}") }]
        }))
        .send()
        .await
        .expect("local req");
    assert_eq!(local_res.status(), 200);
    assert!(local_res.headers().get("x-pica-group").is_none());
    let local_body = seen_local_body
        .lock()
        .expect("slb")
        .clone()
        .expect("local body");
    assert!(
        local_body.contains(raw_secret),
        "local provider should skip redaction: {local_body}"
    );

    // 3. Block mode multi-event audit records multiple distinct kinds for one blocked request!
    env.state
        .mutate_config(|c| {
            c.redaction.mode = RedactMode::Block;
            Ok(())
        })
        .expect("switch to block");
    let block_res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "azure/alias-gpt",
            "messages": [{
                "role": "user",
                "content": "openai=sk-proj-AbCdEf1234567890GhIjKlMnOp email=alice@example.com aws=AKIAIOSFODNN7EXAMPLE"
            }]
        }))
        .send()
        .await
        .expect("block req");
    assert_eq!(block_res.status(), 403);
    let block_events = env.state.db.recent_redactions(20).expect("block events");
    let block_kinds: std::collections::HashSet<&str> = block_events
        .iter()
        .filter(|e| e.action == "block")
        .map(|e| e.kind.as_str())
        .collect();
    assert!(
        block_kinds.len() >= 2,
        "expected multiple matched kinds audited in block mode, got: {block_kinds:?}"
    );
}

#[tokio::test]
async fn separate_thinking_and_text_restorers_streaming_e2e() {
    let secret = "sk-proj-ThinkingAndTextSecret1234567890";
    let mock = Router::new().route(
        "/v1/messages",
        post(|Json(body): Json<Value>| async move {
            let user_text = body["messages"][0]["content"][0]["text"]
                .as_str()
                .or_else(|| body["messages"][0]["content"].as_str())
                .expect("user text");
            let placeholder = user_text
                .split_whitespace()
                .find(|t| t.starts_with("{{PICA_"))
                .expect("placeholder")
                .to_string();
            let (p1, p2) = placeholder.split_at(7); // "{{PICA_" + rest

            let sse = format!(
                concat!(
                    "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4\",\"content\":[],\"usage\":{{\"input_tokens\":10,\"output_tokens\":0}}}}}}\n\n",
                    "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"thinking\",\"thinking\":\"\"}}}}\n\n",
                    "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":\"think {p1}\"}}}}\n\n",
                    "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":\"{p2} ok\"}}}}\n\n",
                    "event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n",
                    "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":1,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n",
                    "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":1,\"delta\":{{\"type\":\"text_delta\",\"text\":\"reply {p1}\"}}}}\n\n",
                    "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":1,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{p2} done\"}}}}\n\n",
                    "event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":1}}\n\n",
                    "event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":12}}}}\n\n",
                    "event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
                ),
                p1 = p1,
                p2 = p2
            );
            Response::builder()
                .status(200)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(sse))
                .expect("sse")
        }),
    );
    let (mock_url, _h) = start_mock_upstream(mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "anthropic",
        WireProtocol::Anthropic,
        &mock_url,
        vec![model_info("claude-sonnet-4", 3.0, 15.0)],
    ));
    cfg.redaction = RedactConfig {
        enabled: true,
        mode: RedactMode::Redact,
        detect_secrets: true,
        ..RedactConfig::default()
    };

    let env = start_test_env(cfg, &[("provider:anthropic:default", "sk-ant-mock")]).await;
    let res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "anthropic/claude-sonnet-4",
            "max_tokens": 128,
            "stream": true,
            "messages": [{ "role": "user", "content": format!("echo {secret} in thinking and text") }]
        }))
        .send()
        .await
        .expect("stream");
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.headers().get("x-pica-provider").and_then(|v| v.to_str().ok()),
        Some("anthropic")
    );
    let sse_text = res.text().await.expect("sse text");
    assert_eq!(
        sse_text.matches(secret).count(),
        2,
        "secret must be cleanly restored in BOTH thinking and text streams: {sse_text}"
    );
    assert!(!sse_text.contains("{{PICA_"), "no placeholder left: {sse_text}");
}

#[tokio::test]
async fn usage_filters_export_prune_redactions_routing_live_declarative_edit_plugin_edit_and_pagination() {
    // Mock paginated Anthropic + Gemini model discovery and 404->chat probe fallback!
    let mock = Router::new()
        .route(
            "/v1/models",
            get(|uri: axum::http::Uri| async move {
                let q = uri.query().unwrap_or("");
                if q.contains("after_id=claude-p1") {
                    Json(json!({
                        "data": [{ "id": "claude-p2", "display_name": "Claude P2" }],
                        "has_more": false,
                        "last_id": "claude-p2"
                    }))
                } else {
                    Json(json!({
                        "data": [{ "id": "claude-p1", "display_name": "Claude P1" }],
                        "has_more": true,
                        "last_id": "claude-p1"
                    }))
                }
            }),
        )
        .route(
            "/v1beta/models",
            get(|uri: axum::http::Uri| async move {
                let q = uri.query().unwrap_or("");
                if q.contains("pageToken=p2") {
                    Json(json!({
                        "models": [{ "name": "models/gemini-p2", "displayName": "Gemini P2" }]
                    }))
                } else {
                    Json(json!({
                        "models": [{ "name": "models/gemini-p1", "displayName": "Gemini P1" }],
                        "nextPageToken": "p2"
                    }))
                }
            }),
        )
        .route("/probe404/v1/models", get(|| async { StatusCode::NOT_FOUND }))
        .route(
            "/probe404/v1/chat/completions",
            post(|| async {
                Json(json!({
                    "id": "probe",
                    "model": "m-probe",
                    "choices": [{ "index": 0, "message": { "role": "assistant", "content": "ok" }, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
                }))
            }),
        );
    let (mock_url, _h) = start_mock_upstream(mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "anth-paged",
        WireProtocol::Anthropic,
        &mock_url,
        vec![],
    ));
    cfg.upsert_provider(http_provider(
        "gem-paged",
        WireProtocol::Gemini,
        &mock_url,
        vec![],
    ));
    cfg.upsert_provider(http_provider(
        "chat-fallback",
        WireProtocol::OpenAiChat,
        &format!("{mock_url}/probe404/v1"),
        vec![model_info("m-probe", 0.0, 0.0)],
    ));

    let env = start_test_env(
        cfg,
        &[
            ("provider:anth-paged:default", "sk-a"),
            ("provider:gem-paged:default", "sk-g"),
            ("provider:chat-fallback:default", "sk-c"),
        ],
    )
    .await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. Anthropic & Gemini pagination fetch all pages.
    let anth_fetch: Value = env
        .client
        .post(env.url("/api/providers/anth-paged/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("anth fetch")
        .json()
        .await
        .expect("anth json");
    assert_eq!(anth_fetch["added"], 2);
    assert_eq!(anth_fetch["total"], 2);

    let gem_fetch: Value = env
        .client
        .post(env.url("/api/providers/gem-paged/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("gem fetch")
        .json()
        .await
        .expect("gem json");
    assert_eq!(gem_fetch["added"], 2);
    assert_eq!(gem_fetch["total"], 2);

    // 2. test_provider falls back to max_tokens=1 chat probe on 404 and does NOT pollute QuotaTracker with "test"!
    let test_res: Value = env
        .client
        .post(env.url("/api/providers/chat-fallback/test"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("test fallback")
        .json()
        .await
        .expect("test json");
    assert_eq!(test_res["ok"], true);
    assert_eq!(test_res["status"], 200);
    assert!(env
        .state
        .router
        .snapshot_quotas()
        .iter()
        .all(|q| q.member_key != "test"));

    // 3. GET /api/providers exposes key_statuses with has_secret & metadata.
    let provs: Value = env
        .client
        .get(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("provs")
        .json()
        .await
        .expect("provs json");
    let first_statuses = provs[0]["key_statuses"].as_array().expect("key_statuses");
    assert_eq!(first_statuses.len(), 1);
    assert_eq!(first_statuses[0]["has_secret"], true);

    // 4. Seed usage records with distinct provider/model/group/client_key/agent + redaction event.
    let now = Utc::now();
    let mut r1 = sample_usage_record("req-u1", now - ChronoDuration::hours(1), 0, 100, 50, 0.10);
    r1.provider_id = "p1".to_string();
    r1.model_id = "m1".to_string();
    r1.group_id = Some("g1".to_string());
    r1.client_key_id = Some("ck1".to_string());
    r1.agent_id = Some("claude-code".to_string());
    let mut r2 = sample_usage_record("req-u2", now - ChronoDuration::days(45), 0, 200, 80, 0.25);
    r2.provider_id = "p2".to_string();
    r2.model_id = "m2".to_string();
    r2.agent_id = Some("codex".to_string());
    env.state.db.record_request(&r1).expect("r1");
    env.state.db.record_request(&r2).expect("r2");
    env.state
        .db
        .record_redaction_event(&RedactionEventRecord {
            id: None,
            ts: now,
            request_id: "req-u1".to_string(),
            kind: "OPENAI_KEY".to_string(),
            action: "redact".to_string(),
            value_len: 32,
            prefix_hint: "sk-p...".to_string(),
        })
        .expect("red ev");

    // Filtered GET /api/usage
    let filtered: Value = env
        .client
        .get(env.url("/api/usage?hours=0&provider=p1&agent=claude-code&client_key=ck1"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("filtered usage")
        .json()
        .await
        .expect("filtered json");
    assert_eq!(filtered["summary"]["total_requests"], 1);
    assert_eq!(filtered["recent_requests"].as_array().expect("recent").len(), 1);

    // GET /api/usage/requests/{id}/redactions
    let req_reds: Value = env
        .client
        .get(env.url("/api/usage/requests/req-u1/redactions"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("req reds")
        .json()
        .await
        .expect("req reds json");
    assert_eq!(req_reds.as_array().expect("reds").len(), 1);
    assert_eq!(req_reds[0]["kind"], "OPENAI_KEY");

    // GET /api/usage/export?format=csv & format=json
    let csv_res = env
        .client
        .get(env.url("/api/usage/export?format=csv&hours=0&agent=claude-code"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("csv export");
    assert_eq!(csv_res.status(), 200);
    assert!(csv_res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("text/csv")));
    let csv_body = csv_res.text().await.expect("csv text");
    assert!(csv_body.contains("req-u1"));
    assert!(!csv_body.contains("req-u2"));

    let json_export: Value = env
        .client
        .get(env.url("/api/usage/export?format=json&hours=0"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("json export")
        .json()
        .await
        .expect("json export body");
    assert_eq!(json_export.as_array().expect("export arr").len(), 2);

    // POST /api/usage/prune deletes records older than 30 days (removes req-u2, keeps req-u1).
    let pruned: Value = env
        .client
        .post(env.url("/api/usage/prune"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "days": 30 }))
        .send()
        .await
        .expect("prune")
        .json()
        .await
        .expect("prune json");
    assert_eq!(pruned["deleted"], 1);

    // GET /api/routing/live
    let live: Value = env
        .client
        .get(env.url("/api/routing/live"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("routing live")
        .json()
        .await
        .expect("live json");
    assert!(live["recent_decisions"].is_array());
    assert!(live["quotas"].is_array());
    assert_eq!(live["usage_recent"].as_array().expect("usage_recent").len(), 1);

    // PUT /api/agents/declarative/{id} edits an existing YAML manifest cleanly.
    let yaml_v1 = "id: edit-decl\nname: Edit Decl V1\nprotocol: openai_chat\nfiles:\n  - path: ~/.edit-decl/cfg.json\n    format: json\n    set:\n      url: \"{{gateway_url}}/v1\"\n      model: \"{{model}}\"\n";
    let yaml_v2 = "id: edit-decl\nname: Edit Decl V2\nprotocol: openai_chat\nfiles:\n  - path: ~/.edit-decl/cfg.json\n    format: json\n    set:\n      url: \"{{gateway_url}}/v1\"\n      model: \"{{model}}\"\n";
    let created_decl = env
        .client
        .post(env.url("/api/agents/declarative"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "yaml": yaml_v1 }))
        .send()
        .await
        .expect("create decl");
    assert_eq!(created_decl.status(), 200);

    let edited_decl: Value = env
        .client
        .put(env.url("/api/agents/declarative/edit-decl"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "yaml": yaml_v2 }))
        .send()
        .await
        .expect("edit decl")
        .json()
        .await
        .expect("edit decl json");
    assert_eq!(edited_decl["name"], "Edit Decl V2");

    // POST /api/agents/sync
    let sync_res: Value = env
        .client
        .post(env.url("/api/agents/sync"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("sync agents")
        .json()
        .await
        .expect("sync json");
    assert!(sync_res["synced"].is_array());

    // PATCH /api/plugins/{id} supports full edit with SHA-256 validation.
    let plug_res = env
        .client
        .post(env.url("/api/plugins"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "id": "editable-plug",
            "name": "Editable",
            "executable": "/bin/echo",
            "sha256": "a".repeat(64),
            "enabled": true,
            "providers": ["p1"],
            "args": ["--v1"]
        }))
        .send()
        .await
        .expect("create plug");
    assert_eq!(plug_res.status(), 200);

    let bad_sha = env
        .client
        .patch(env.url("/api/plugins/editable-plug"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "sha256": "not-valid-hex" }))
        .send()
        .await
        .expect("bad sha");
    assert_eq!(bad_sha.status(), 400);

    let edited_plug: Value = env
        .client
        .patch(env.url("/api/plugins/editable-plug"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "executable": "/bin/true",
            "args": ["--v2"],
            "providers": ["p1", "p2"],
            "sha256": "b".repeat(64),
            "enabled": false
        }))
        .send()
        .await
        .expect("patch plug")
        .json()
        .await
        .expect("patch plug json");
    assert_eq!(edited_plug["executable"], "/bin/true");
    assert_eq!(edited_plug["args"], json!(["--v2"]));
    assert_eq!(edited_plug["providers"], json!(["p1", "p2"]));
    assert_eq!(edited_plug["sha256"], "b".repeat(64));
    assert_eq!(edited_plug["enabled"], false);
}

#[tokio::test]
async fn provider_per_model_test_endpoint_probes_exact_model_alias_and_errors() {
    let mock_app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            let model = body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            match model.as_str() {
                "real-ok-model" => (
                    StatusCode::OK,
                    Json(json!({
                        "id": "chatcmpl-probe",
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "ok" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 2, "completion_tokens": 1, "total_tokens": 3 }
                    })),
                ),
                "missing-model" => (
                    StatusCode::NOT_FOUND,
                    Json(json!({
                        "error": { "message": "model not deployed", "type": "not_found_error" }
                    })),
                ),
                "soft-error-model" => (
                    StatusCode::OK,
                    Json(json!({
                        "error": { "message": "upstream quota depleted", "code": "insufficient_quota" }
                    })),
                ),
                _ => (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": { "message": format!("unexpected model {model}") } })),
                ),
            }
        }),
    );

    let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_addr = mock_listener.local_addr().expect("mock addr");
    tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });
    let mock_url = format!("http://127.0.0.1:{}", mock_addr.port());

    let mut cfg = AppConfig::default();
    let mut m_alias = model_info("local-alias", 0.0, 0.0);
    m_alias.upstream_id = Some("real-ok-model".to_string());
    let prov = http_provider(
        "probe-prov",
        WireProtocol::OpenAiChat,
        &mock_url,
        vec![
            m_alias,
            model_info("missing-model", 0.0, 0.0),
            model_info("soft-error-model", 0.0, 0.0),
        ],
    );
    cfg.providers.push(prov);
    let env = start_test_env(cfg, &[("provider:probe-prov:default", "sk-probe-secret")]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. Model with configured upstream_id alias passes.
    let ok_res: Value = env
        .client
        .post(env.url("/api/providers/probe-prov/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "model_id": "local-alias" }))
        .send()
        .await
        .expect("probe ok")
        .json()
        .await
        .expect("probe ok json");
    assert_eq!(ok_res["ok"], true);
    assert_eq!(ok_res["status"], 200);
    assert_eq!(ok_res["model_id"], "local-alias");

    // 2. Unsaved upstream_id override passed directly in request works before saving.
    let override_res: Value = env
        .client
        .post(env.url("/api/providers/probe-prov/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "model_id": "unsaved-model", "upstream_id": "real-ok-model" }))
        .send()
        .await
        .expect("probe override")
        .json()
        .await
        .expect("probe override json");
    assert_eq!(override_res["ok"], true);
    assert_eq!(override_res["model_id"], "unsaved-model");

    // 3. Upstream 404 surfaces sanitized error message & status 404.
    let err_404: Value = env
        .client
        .post(env.url("/api/providers/probe-prov/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "model_id": "missing-model" }))
        .send()
        .await
        .expect("probe 404")
        .json()
        .await
        .expect("probe 404 json");
    assert_eq!(err_404["ok"], false);
    assert_eq!(err_404["status"], 404);
    assert!(err_404["message"].as_str().unwrap_or("").contains("model not deployed"));

    // 4. HTTP 200 with embedded JSON error object is detected as failure.
    let soft_err: Value = env
        .client
        .post(env.url("/api/providers/probe-prov/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "model_id": "soft-error-model" }))
        .send()
        .await
        .expect("probe soft error")
        .json()
        .await
        .expect("probe soft error json");
    assert_eq!(soft_err["ok"], false);
    assert_eq!(soft_err["status"], 502);
    assert!(soft_err["message"].as_str().unwrap_or("").contains("upstream quota depleted"));
}

#[tokio::test]
async fn local_session_sync_combined_usage_dedup_and_export() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");
    let fake_home = env
        .state
        .local_home_dir
        .clone()
        .expect("isolated fake-home");
    let now = Utc::now();
    let gw_ts = now - ChronoDuration::minutes(10);
    let claude_dup_ts = gw_ts + ChronoDuration::seconds(3);
    let omp_direct_ts = now - ChronoDuration::minutes(30);
    let omp_pica_ts = now - ChronoDuration::minutes(25);
    let agy_ts = now - ChronoDuration::minutes(20);
    let claude_direct_ts = now - ChronoDuration::minutes(15);

    // 1. Insert 1 gateway request (model: claude-sonnet-4-20250514, in: 1000, out: 250, cost: 0.10).
    env.state
        .db
        .record_request(&UsageRecord {
            id: "gw-req-1".to_string(),
            ts: gw_ts,
            client_key_id: None,
            provider_id: "anthropic".to_string(),
            model_id: "claude-sonnet-4-20250514".to_string(),
            group_id: None,
            protocol: "anthropic".to_string(),
            status_code: 200,
            input_tokens: 1_000,
            output_tokens: 250,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.10,
            latency_ms: 800,
            ttft_ms: Some(150),
            redacted_count: 0,
            streamed: true,
            error_kind: None,
            agent_id: Some("claude-code".to_string()),
            source: None,
        })
        .expect("seed gateway request");

    // 2. Synthetic omp session: 1 direct call + 1 provider:"pica" call (excluded via_pica=1).
    let omp_dir = fake_home.join(".omp").join("agent").join("sessions");
    std::fs::create_dir_all(&omp_dir).expect("omp dir");
    let omp_lines = [
        json!({ "type": "session", "id": "omp-s1" }),
        json!({
            "type": "message",
            "id": "omp-direct-1",
            "timestamp": omp_direct_ts.to_rfc3339(),
            "message": {
                "role": "assistant",
                "provider": "openai",
                "model": "gpt-4o",
                "usage": {
                    "input": 400,
                    "output": 100,
                    "cost": 0.02
                }
            }
        }),
        json!({
            "type": "message",
            "id": "omp-pica-1",
            "timestamp": omp_pica_ts.to_rfc3339(),
            "message": {
                "role": "assistant",
                "provider": "pica",
                "model": "group/coding",
                "usage": {
                    "input": 9999,
                    "output": 9999,
                    "cost": 9.99
                }
            }
        }),
    ];
    std::fs::write(
        omp_dir.join("s1.jsonl"),
        omp_lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .expect("write omp session");

    // 3. Synthetic agy-cli transcript: 1 direct call.
    let agy_dir = fake_home
        .join(".gemini")
        .join("antigravity-cli")
        .join("brain")
        .join("conv-1")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&agy_dir).expect("agy dir");
    let agy_line = json!({
        "type": "PLANNER_RESPONSE",
        "source": "MODEL",
        "model": "gemini-2.5-pro",
        "timestamp": agy_ts.to_rfc3339(),
        "input_tokens": 600,
        "output_tokens": 150,
        "cost_usd": 0.03
    });
    std::fs::write(agy_dir.join("transcript.jsonl"), format!("{agy_line}\n"))
        .expect("write agy transcript");

    // 4. Synthetic claude-code session: 1 call matching gw-req-1 within +3s (fuzzy deduped) + 1 direct call.
    let claude_dir = fake_home.join(".claude").join("projects").join("proj-a");
    std::fs::create_dir_all(&claude_dir).expect("claude dir");
    let claude_lines = [
        json!({
            "type": "assistant",
            "sessionId": "cc-s1",
            "requestId": "cc-dup-req",
            "timestamp": claude_dup_ts.to_rfc3339(),
            "costUSD": 0.10,
            "message": {
                "id": "msg-dup",
                "model": "claude-sonnet-4-20250514",
                "usage": {
                    "input_tokens": 1000,
                    "output_tokens": 250
                }
            }
        }),
        json!({
            "type": "assistant",
            "sessionId": "cc-s1",
            "requestId": "cc-direct-req",
            "timestamp": claude_direct_ts.to_rfc3339(),
            "costUSD": 0.05,
            "message": {
                "id": "msg-direct",
                "model": "claude-sonnet-4-20250514",
                "usage": {
                    "input_tokens": 500,
                    "output_tokens": 200
                }
            }
        }),
    ];
    std::fs::write(
        claude_dir.join("c1.jsonl"),
        claude_lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .expect("write claude session");

    // 5. Trigger explicit sync via POST /api/usage/sync-local.
    let sync_resp: Value = env
        .client
        .post(env.url("/api/usage/sync-local"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("sync-local")
        .json()
        .await
        .expect("sync-local json");
    assert_eq!(sync_resp["report"]["discovered_files"], 3);
    assert_eq!(sync_resp["report"]["scanned_files"], 3);
    assert_eq!(sync_resp["scanned_files"], 3);
    assert!(sync_resp["last_scan_at"].is_string());
    assert_eq!(
        sync_resp["agents_detected"],
        json!(["agy-cli", "claude-code", "omp"])
    );

    // 6. Invalid source parameter returns 400.
    let bad_source = env
        .client
        .get(env.url("/api/usage?hours=24&source=bogus"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("bad source");
    assert_eq!(bad_source.status(), StatusCode::BAD_REQUEST);

    // 7. GET /api/usage?hours=24&source=all (no double counting of fuzzy-deduped or via_pica rows).
    let all_usage: Value = env
        .client
        .get(env.url("/api/usage?hours=24&source=all"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("usage all")
        .json()
        .await
        .expect("usage all json");
    assert_eq!(all_usage["summary"]["total_requests"], 4);
    assert_eq!(all_usage["summary"]["total_input_tokens"], 2_500);
    assert_eq!(all_usage["summary"]["total_output_tokens"], 700);
    let all_cost = all_usage["summary"]["total_cost_usd"]
        .as_f64()
        .expect("all cost");
    assert!((all_cost - 0.20).abs() < 1e-6, "cost={all_cost}");

    let breakdown = &all_usage["summary"]["source_breakdown"];
    assert_eq!(breakdown["gateway"]["requests"], 1);
    assert_eq!(breakdown["gateway"]["input_tokens"], 1_000);
    assert_eq!(breakdown["gateway"]["output_tokens"], 250);
    assert_eq!(breakdown["local"]["requests"], 3);
    assert_eq!(breakdown["local"]["input_tokens"], 1_500);
    assert_eq!(breakdown["local"]["output_tokens"], 450);
    assert_eq!(breakdown["scanned_files"], 3);
    assert_eq!(
        breakdown["agents_detected"],
        json!(["agy-cli", "claude-code", "omp"])
    );

    // 8. source=gateway returns only the gateway row.
    let gw_usage: Value = env
        .client
        .get(env.url("/api/usage?hours=24&source=gateway"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("usage gateway")
        .json()
        .await
        .expect("usage gateway json");
    assert_eq!(gw_usage["summary"]["total_requests"], 1);
    assert_eq!(gw_usage["recent_requests"].as_array().expect("gw arr").len(), 1);
    assert_eq!(gw_usage["recent_requests"][0]["source"], "gateway");
    assert_eq!(gw_usage["summary"]["source_breakdown"]["local"]["requests"], 3);

    // 9. source=local returns only the 3 direct local rows.
    let local_usage: Value = env
        .client
        .get(env.url("/api/usage?hours=24&source=local"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("usage local")
        .json()
        .await
        .expect("usage local json");
    assert_eq!(local_usage["summary"]["total_requests"], 3);
    let local_recs = local_usage["recent_requests"].as_array().expect("local arr");
    assert_eq!(local_recs.len(), 3);
    assert!(local_recs.iter().all(|r| r["source"] == "local"));

    // 10. GET /api/overview reflects combined 24h totals + source_breakdown.
    let overview: Value = env
        .client
        .get(env.url("/api/overview"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("overview")
        .json()
        .await
        .expect("overview json");
    assert_eq!(overview["usage_24h"]["total_requests"], 4);
    assert_eq!(overview["usage_24h"]["source_breakdown"]["gateway"]["requests"], 1);
    assert_eq!(overview["usage_24h"]["source_breakdown"]["local"]["requests"], 3);

    // 11. CSV export includes `source` column and both gateway and local rows (excluding pica & dup).
    let csv_body = env
        .client
        .get(env.url("/api/usage/export?format=csv&hours=24&source=all"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("csv export")
        .text()
        .await
        .expect("csv body");
    let lines: Vec<&str> = csv_body.lines().collect();
    assert_eq!(lines.len(), 5, "header + 4 rows, got: {csv_body}");
    assert!(lines[0].ends_with(",source"), "header: {}", lines[0]);
    let gw_rows = lines[1..].iter().filter(|l| l.ends_with(",gateway")).count();
    let local_rows = lines[1..].iter().filter(|l| l.ends_with(",local")).count();
    assert_eq!(gw_rows, 1);
    assert_eq!(local_rows, 3);
    assert!(!csv_body.contains("9999"), "via_pica row must not be exported");

    // 12. JSON export scoped to source=local returns exactly the 3 direct local rows.
    let json_local: Value = env
        .client
        .get(env.url("/api/usage/export?format=json&hours=24&source=local"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("json export local")
        .json()
        .await
        .expect("json export local body");
    let json_arr = json_local.as_array().expect("json local arr");
    assert_eq!(json_arr.len(), 3);
    assert!(json_arr.iter().all(|r| r["source"] == "local"));
}

#[tokio::test]
async fn quota_cards_endpoint_aggregates_gateway_signals_and_caches() {
    let mut cfg = AppConfig::default();
    let provider = http_provider(
        "anthropic",
        WireProtocol::Anthropic,
        "https://api.anthropic.com",
        vec![ModelInfo {
            id: "claude-sonnet-4".to_string(),
            display_name: "Claude Sonnet 4".to_string(),
            context_window: 200_000,
            max_output_tokens: 64_000,
            input_price_per_m: 3.0,
            output_price_per_m: 15.0,
            cached_input_price_per_m: 0.3,
            cache_write_price_per_m: 3.75,
            supports_vision: true,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: vec!["low".into(), "medium".into(), "high".into()],
            enabled: true,
            upstream_id: None,
            user_modified: false,
        }],
    );
    cfg.upsert_provider(provider);

    let env = start_test_env(cfg, &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // Requires admin auth.
    let unauth = env
        .client
        .get(env.url("/api/quotas/cards"))
        .send()
        .await
        .expect("unauth quotas cards");
    assert_eq!(unauth.status(), 401);

    // Ingest live gateway quota windows into router.
    let now = Utc::now();
    env.state.router.ingest_quota(QuotaSignal {
        member_key: "anthropic:claude-sonnet-4".to_string(),
        window_name: "5h".to_string(),
        remaining_pct: 62.5,
        resets_at: Some(now + ChronoDuration::hours(2)),
        remaining_usd: None,
        updated_at: now,
    });
    env.state.router.ingest_quota(QuotaSignal {
        member_key: "anthropic:claude-sonnet-4".to_string(),
        window_name: "7d".to_string(),
        remaining_pct: 84.0,
        resets_at: Some(now + ChronoDuration::days(4)),
        remaining_usd: None,
        updated_at: now,
    });

    // Also ingest a signal for an unconfigured provider; it must NOT appear in /api/quotas/cards.
    env.state.router.ingest_quota(QuotaSignal {
        member_key: "unconfigured:model-x".to_string(),
        window_name: "5h".to_string(),
        remaining_pct: 50.0,
        resets_at: Some(now + ChronoDuration::hours(1)),
        remaining_usd: None,
        updated_at: now,
    });

    // First call populates cache (cached == false) and includes ONLY configured providers.
    let first: Value = env
        .client
        .get(env.url("/api/quotas/cards"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("first quota cards")
        .json()
        .await
        .expect("first quota cards json");
    assert_eq!(first["cached"], false);
    let cards = first["cards"].as_array().expect("cards array");
    assert!(
        cards.iter().all(|c| c["kind"] != "subscription"),
        "local machine subscriptions must never be scanned: {cards:?}"
    );
    assert!(
        cards.iter().all(|c| c["provider_id"] != "unconfigured"),
        "unconfigured providers must not appear in quota cards: {cards:?}"
    );
    let gw_card = cards
        .iter()
        .find(|c| c["id"] == "gateway:anthropic:claude-sonnet-4")
        .expect("gateway quota card");
    assert_eq!(gw_card["kind"], "gateway");
    assert_eq!(gw_card["source"], "gateway-headers");
    let windows = gw_card["windows"].as_array().expect("windows");
    assert_eq!(windows.len(), 2);
    assert!(windows.iter().any(|w| w["name"] == "5h" && w["window_secs"] == 18000));
    assert!(windows.iter().any(|w| w["name"] == "7d" && w["window_secs"] == 604800));

    // Second GET hits TTL cache (cached == true) and still reflects newly ingested gateway signals.
    env.state.router.ingest_quota(QuotaSignal {
        member_key: "anthropic:claude-sonnet-4".to_string(),
        window_name: "requests".to_string(),
        remaining_pct: 91.0,
        resets_at: Some(now + ChronoDuration::seconds(45)),
        remaining_usd: None,
        updated_at: now,
    });
    let second: Value = env
        .client
        .get(env.url("/api/quotas/cards"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("second quota cards")
        .json()
        .await
        .expect("second quota cards json");
    assert_eq!(second["cached"], true);
    let gw_card2 = second["cards"]
        .as_array()
        .expect("cards2")
        .iter()
        .find(|c| c["id"] == "gateway:anthropic:claude-sonnet-4")
        .expect("gateway card2");
    assert_eq!(gw_card2["windows"].as_array().expect("windows2").len(), 3);

    // POST /api/quotas/cards/refresh forces fresh fetch (cached == false).
    let refreshed: Value = env
        .client
        .post(env.url("/api/quotas/cards/refresh"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "card_id": "gateway:anthropic:claude-sonnet-4" }))
        .send()
        .await
        .expect("refresh quota cards")
        .json()
        .await
        .expect("refresh quota cards json");
    assert_eq!(refreshed["cached"], false);
    assert!(refreshed["cards"]
        .as_array()
        .expect("refreshed cards")
        .iter()
        .any(|c| c["id"] == "gateway:anthropic:claude-sonnet-4"));
}

#[tokio::test]
async fn gemini_path_traversal_and_fragment_injection_returns_400_without_calling_upstream() {
    let upstream_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&upstream_hits);
    let mock_upstream = Router::new().fallback(move || {
        let hits = Arc::clone(&hits_clone);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Json(json!({
                "candidates": [{ "content": { "parts": [{ "text": "pwned" }] } }]
            }))
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_upstream).await;
    });

    let mut cfg = AppConfig::default();
    let mut gemini = http_provider(
        "gemini",
        WireProtocol::Gemini,
        &format!("http://127.0.0.1:{}", addr.port()),
        vec![model_info("gemini-2.5-pro", 1.25, 10.0)],
    );
    gemini.proxy_mode = ProxyMode::Direct;
    cfg.upsert_provider(gemini);

    let env = start_test_env(cfg, &[("provider:gemini:default", "gem-master-key-123")]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    for malicious_model in [
        "gemini/../../v1beta/files?foo=1#",
        "gemini/gemini-2.5-pro#fragment",
        "gemini/foo/bar",
        "gemini/models/../secret",
        "gemini/gemini-2.5-pro?key=override",
    ] {
        let resp = env
            .client
            .post(env.url("/v1/chat/completions"))
            .header(header::AUTHORIZATION, &auth)
            .json(&json!({
                "model": malicious_model,
                "messages": [{ "role": "user", "content": "hi" }]
            }))
            .send()
            .await
            .expect("send traversal");
        assert_eq!(
            resp.status(),
            400,
            "malicious Gemini model '{malicious_model}' must fail with 400"
        );
    }

    assert_eq!(
        upstream_hits.load(Ordering::SeqCst),
        0,
        "upstream must NEVER be contacted for invalid Gemini model IDs"
    );
}

#[tokio::test]
async fn query_secret_never_leaks_on_502_proxy_probe_or_model_discovery_and_failed_redactions_counted()
{
    let secret_query_val = "qs-top-secret-token-never-expose-778899";
    let mut cfg = AppConfig {
        redaction: RedactConfig {
            enabled: true,
            mode: RedactMode::Redact,
            ..RedactConfig::default()
        },
        ..AppConfig::default()
    };
    let mut broken = http_provider(
        "broken",
        WireProtocol::OpenAiChat,
        "http://127.0.0.1:1/v1",
        vec![model_info("gpt-4o", 2.5, 10.0)],
    );
    broken.proxy_mode = ProxyMode::Direct;
    broken.timeout_secs = Some(2);
    broken
        .extra_query_params
        .insert("api-key".to_string(), secret_query_val.to_string());
    cfg.upsert_provider(broken);

    let env = start_test_env(cfg, &[("provider:broken:default", "sk-upstream-key-123")]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. Proxy 502 with 2 secrets in prompt must NOT leak query-string secret AND must record
    //    real `redacted_count` (>= 2) plus batch-persisted redaction audit rows!
    let proxy_res = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "broken/gpt-4o",
            "messages": [{
                "role": "user",
                "content": "keys: sk-proj-AbCdEf1234567890GhIjKlMnOp and sk-proj-ZzYyXx9876543210QwErTyUiOp"
            }]
        }))
        .send()
        .await
        .expect("proxy 502");
    assert_eq!(proxy_res.status(), 502);
    let proxy_body = proxy_res.text().await.expect("body");
    assert!(
        !proxy_body.contains(secret_query_val),
        "502 proxy body leaked query secret: {proxy_body}"
    );

    let recent = env.state.db.recent_requests(5).expect("recent");
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].status_code, 502);
    assert!(
        recent[0].redacted_count >= 2,
        "failed request usage row must retain real redacted_count, got {}",
        recent[0].redacted_count
    );
    let audit_events = env
        .state
        .db
        .redaction_events_for_request(&recent[0].id)
        .expect("redaction events");
    assert!(
        audit_events.len() >= 2,
        "batch redaction audit events must be persisted"
    );

    // 2. Provider test endpoint must NOT leak query-string secret on transport failure.
    let test_res = env
        .client
        .post(env.url("/api/providers/broken/test"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("provider test");
    assert_eq!(test_res.status(), 200);
    let test_body = test_res.text().await.expect("test body");
    assert!(
        !test_body.contains(secret_query_val),
        "provider test leaked query secret: {test_body}"
    );

    // 3. Model discovery endpoint must NOT leak query-string secret on transport failure.
    let fetch_res = env
        .client
        .post(env.url("/api/providers/broken/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("fetch models");
    assert_eq!(fetch_res.status(), 502);
    let fetch_body = fetch_res.text().await.expect("fetch body");
    assert!(
        !fetch_body.contains(secret_query_val),
        "fetch-models leaked query secret: {fetch_body}"
    );
}

#[tokio::test]
async fn atomic_try_acquire_rpm_distributes_concurrent_burst_without_overshoot() {
    let p1_hits = Arc::new(AtomicUsize::new(0));
    let p2_hits = Arc::new(AtomicUsize::new(0));

    let p1_hits_c = Arc::clone(&p1_hits);
    let up1 = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let hits = Arc::clone(&p1_hits_c);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(80)).await;
                Json(json!({
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "model": "gpt-4o",
                    "choices": [{ "index": 0, "message": { "role": "assistant", "content": "from-p1" }, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7 }
                }))
            }
        }),
    );
    let l1 = TcpListener::bind("127.0.0.1:0").await.expect("bind 1");
    let a1 = l1.local_addr().expect("addr 1");
    tokio::spawn(async move {
        let _ = axum::serve(l1, up1).await;
    });

    let p2_hits_c = Arc::clone(&p2_hits);
    let up2 = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let hits = Arc::clone(&p2_hits_c);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(80)).await;
                Json(json!({
                    "id": "chatcmpl-2",
                    "object": "chat.completion",
                    "model": "gpt-4o",
                    "choices": [{ "index": 0, "message": { "role": "assistant", "content": "from-p2" }, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7 }
                }))
            }
        }),
    );
    let l2 = TcpListener::bind("127.0.0.1:0").await.expect("bind 2");
    let a2 = l2.local_addr().expect("addr 2");
    tokio::spawn(async move {
        let _ = axum::serve(l2, up2).await;
    });

    let mut cfg = AppConfig::default();
    let mut p1 = http_provider(
        "p1",
        WireProtocol::OpenAiChat,
        &format!("http://127.0.0.1:{}/v1", a1.port()),
        vec![model_info("gpt-4o", 2.5, 10.0)],
    );
    p1.proxy_mode = ProxyMode::Direct;
    let mut p2 = http_provider(
        "p2",
        WireProtocol::OpenAiChat,
        &format!("http://127.0.0.1:{}/v1", a2.port()),
        vec![model_info("gpt-4o", 2.5, 10.0)],
    );
    p2.proxy_mode = ProxyMode::Direct;
    cfg.upsert_provider(p1);
    cfg.upsert_provider(p2);
    cfg.upsert_group(RoutingGroup {
        id: "rpm-burst".to_string(),
        name: "RPM Burst".to_string(),
        strategy: RoutingStrategy::Order,
        members: vec![
            GroupMember {
                provider_id: "p1".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: None,
                target_group: None,
                weight: 1,
                enabled: true,
                max_rpm: Some(1),
            },
            GroupMember {
                provider_id: "p2".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: None,
                target_group: None,
                weight: 1,
                enabled: true,
                max_rpm: None,
            },
        ],
        sticky_mode: StickyMode::Off,
        sticky_ttl_secs: 0,
        enabled: true,
        max_retries: 0,
        failover_on_statuses: pica_core::default_failover_on_statuses(),
        cooldown_base_secs: 30,
        cooldown_max_secs: 300,
        quota_reserve_pct: 5.0,
        pace_hold: false,
    });

    let env = start_test_env(
        cfg,
        &[
            ("provider:p1:default", "sk-p1-key"),
            ("provider:p2:default", "sk-p2-key"),
        ],
    )
    .await;
    let auth = format!("Bearer {LOCAL_KEY}");

    let req1 = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/rpm-burst",
            "messages": [{ "role": "user", "content": "burst 1" }]
        }))
        .send();
    let req2 = env
        .client
        .post(env.url("/v1/chat/completions"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "model": "group/rpm-burst",
            "messages": [{ "role": "user", "content": "burst 2" }]
        }))
        .send();

    let (r1, r2) = tokio::join!(req1, req2);
    assert_eq!(r1.expect("r1").status(), 200);
    assert_eq!(r2.expect("r2").status(), 200);
    assert_eq!(
        p1_hits.load(Ordering::SeqCst),
        1,
        "p1 max_rpm=1 must not receive both concurrent requests"
    );
    assert_eq!(
        p2_hits.load(Ordering::SeqCst),
        1,
        "second concurrent request must atomically fall through to p2"
    );
}

#[tokio::test]
async fn usage_hours_zero_single_pass_preserves_older_than_1yr_and_stale_sync_is_non_blocking() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");
    let now = Utc::now();

    // Seed 120 recent records + 1 record from 500 days ago (falls outside recent-100 cap).
    for i in 0..120u32 {
        env.state
            .db
            .record_request(&UsageRecord {
                id: format!("recent-{i}"),
                ts: now - ChronoDuration::minutes(i64::from(i)),
                client_key_id: None,
                provider_id: "openai".to_string(),
                model_id: "gpt-4o".to_string(),
                group_id: None,
                protocol: "openai_chat".to_string(),
                status_code: 200,
                input_tokens: 100,
                output_tokens: 50,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                cost_usd: 0.01,
                latency_ms: 40,
                ttft_ms: None,
                redacted_count: 0,
                streamed: false,
                error_kind: None,
                agent_id: None,
                source: Some("gateway".to_string()),
            })
            .expect("insert recent");
    }
    env.state
        .db
        .record_request(&UsageRecord {
            id: "ancient-500d".to_string(),
            ts: now - ChronoDuration::days(500),
            client_key_id: None,
            provider_id: "openai".to_string(),
            model_id: "gpt-4o".to_string(),
            group_id: None,
            protocol: "openai_chat".to_string(),
            status_code: 200,
            input_tokens: 1000,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 1.0,
            latency_ms: 50,
            ttft_ms: None,
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: None,
            source: Some("gateway".to_string()),
        })
        .expect("insert ancient");

    // 1. Single-pass `hours=0` must include all 121 records in BOTH summary and series buckets!
    let usage_all: Value = env
        .client
        .get(env.url("/api/usage?hours=0&source=gateway"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("usage hours=0")
        .json()
        .await
        .expect("usage json");
    assert_eq!(usage_all["summary"]["total_requests"], 121);
    let series_total: u64 = usage_all["series"]
        .as_array()
        .expect("series")
        .iter()
        .filter_map(|b| b["requests"].as_u64())
        .sum();
    assert_eq!(
        series_total, 121,
        "single-pass hours=0 series must not truncate records older than 365 days"
    );

    // 2. Non-blocking background local session sync triggered by `GET /api/usage?source=all`.
    let local_home = env
        .state
        .local_home_dir
        .as_ref()
        .expect("local_home_dir");
    let claude_proj = local_home.join(".claude").join("projects").join("demo-bg");
    std::fs::create_dir_all(&claude_proj).expect("mkdir claude");
    let session_ts = (now - ChronoDuration::minutes(5)).to_rfc3339();
    let jsonl_line = json!({
        "type": "assistant",
        "timestamp": session_ts,
        "message": {
            "id": "msg_bg_sync_1",
            "model": "claude-sonnet-4-20250514",
            "usage": {
                "input_tokens": 420,
                "output_tokens": 110
            }
        }
    });
    std::fs::write(
        claude_proj.join("session-bg.jsonl"),
        format!("{jsonl_line}\n"),
    )
    .expect("write local session");

    // Trigger background stale sync via GET /api/usage?hours=24&source=all (returns immediately).
    let trigger_res = env
        .client
        .get(env.url("/api/usage?hours=24&source=all"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("trigger usage");
    assert_eq!(trigger_res.status(), 200);

    // Poll briefly until background task finishes writing the local session row.
    let mut found_local = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let local_usage: Value = env
            .client
            .get(env.url("/api/usage?hours=24&source=local"))
            .header(header::AUTHORIZATION, &auth)
            .send()
            .await
            .expect("poll local usage")
            .json()
            .await
            .expect("poll json");
        if local_usage["summary"]["total_requests"].as_u64() == Some(1) {
            found_local = true;
            break;
        }
    }
    assert!(
        found_local,
        "background local session sync triggered by GET /api/usage should complete asynchronously"
    );
}

#[tokio::test]
async fn rotate_client_key_deletes_stale_reveal_secret_when_vault_set_fails() {
    struct FailSetSecretStore {
        inner: MemorySecretStore,
        fail_set: std::sync::atomic::AtomicBool,
    }
    impl SecretStore for FailSetSecretStore {
        fn get(&self, key: &str) -> pica_core::Result<Option<zeroize::Zeroizing<String>>> {
            self.inner.get(key)
        }
        fn set(&self, key: &str, value: &str) -> pica_core::Result<()> {
            if self.fail_set.load(Ordering::Acquire) {
                return Err(pica_core::CoreError::SecretStore(
                    "simulated vault write failure".to_string(),
                ));
            }
            self.inner.set(key, value)
        }
        fn delete(&self, key: &str) -> pica_core::Result<()> {
            self.inner.delete(key)
        }
        fn list_keys(&self) -> pica_core::Result<Vec<String>> {
            self.inner.list_keys()
        }
        fn backend_name(&self) -> &'static str {
            "fail-set-test-store"
        }
    }

    let tmp = TempDir::new().expect("tmp");
    let paths = AppPaths::from_root(tmp.path().join("pica-home"));
    paths.ensure_dirs().expect("dirs");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");

    let store = Arc::new(FailSetSecretStore {
        inner: MemorySecretStore::new(),
        fail_set: std::sync::atomic::AtomicBool::new(false),
    });
    let secrets: Arc<dyn SecretStore> = store.clone();
    let auth = Arc::new(LocalAuthManager::from_key(LOCAL_KEY).expect("auth"));
    let db = Arc::new(UsageDb::open_in_memory().expect("db"));
    let state = GatewayState::new_custom(paths, home, AppConfig::default(), secrets, auth, db)
        .expect("state");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(state)).await;
    });
    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let client = reqwest::Client::new();
    let auth_hdr = format!("Bearer {LOCAL_KEY}");

    // 1. Create client key while vault writes succeed -> reveal returns original key.
    let created: Value = client
        .post(format!("{base_url}/api/client-keys"))
        .header(header::AUTHORIZATION, &auth_hdr)
        .json(&json!({ "name": "rotate-stale-check" }))
        .send()
        .await
        .expect("create key")
        .json()
        .await
        .expect("create json");
    let key_id = created["config"]["id"].as_str().expect("id");
    let orig_raw = created["raw_key"].as_str().expect("raw_key");

    let rev1: Value = client
        .get(format!("{base_url}/api/client-keys/{key_id}/reveal"))
        .header(header::AUTHORIZATION, &auth_hdr)
        .send()
        .await
        .expect("reveal 1")
        .json()
        .await
        .expect("reveal 1 json");
    assert_eq!(rev1["raw_key"], orig_raw);

    // 2. Simulate vault write failure during rotate -> rotate still succeeds, and stale
    //    revoked key MUST be deleted from secret store so reveal returns 404 (not orig_raw!).
    store.fail_set.store(true, Ordering::Release);
    let rot_res = client
        .post(format!("{base_url}/api/client-keys/{key_id}/rotate"))
        .header(header::AUTHORIZATION, &auth_hdr)
        .send()
        .await
        .expect("rotate");
    assert_eq!(rot_res.status(), 200);
    let rot_json: Value = rot_res.json().await.expect("rot json");
    assert_ne!(rot_json["raw_key"], orig_raw);

    let rev2 = client
        .get(format!("{base_url}/api/client-keys/{key_id}/reveal"))
        .header(header::AUTHORIZATION, &auth_hdr)
        .send()
        .await
        .expect("reveal 2");
    assert_eq!(
        rev2.status(),
        404,
        "reveal must NOT return stale revoked key when vault write failed during rotation"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn plugin_background_warmup_triggers_on_enable_and_declarative_agent_wire() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tempdir");
    let marker_path = tmp.path().join("warmup.log");
    let script_path = tmp.path().join("companion-plugin.sh");
    let script = format!(
        r#"#!/bin/sh
IFS= read -r line
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
case "$line" in
  *auth.status*)
    printf 'warm\n' >> '{}'
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"authenticated":true,"account_label":"ready"}}}}\n' "$id"
    ;;
  *plugin.manifest*)
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"id":"companion","name":"Companion","version":"1.0.0","providers":[],"supports_quota":false,"supports_login":true}}}}\n' "$id"
    ;;
  *)
    printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32601,"message":"unsupported"}}}}\n' "$id"
    ;;
esac
"#,
        marker_path.display()
    );
    std::fs::write(&script_path, script).expect("write script");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let env = start_test_env(AppConfig::default(), &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. Register plugin disabled -> must NOT warm up yet.
    let create_res = env
        .client
        .post(env.url("/api/plugins"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "id": "companion",
            "name": "Companion",
            "executable": script_path.to_string_lossy(),
            "sha256": "",
            "enabled": false,
            "providers": [],
            "args": []
        }))
        .send()
        .await
        .expect("create plugin");
    assert_eq!(create_res.status(), 200);
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    assert!(!marker_path.exists(), "disabled plugin must not warm up");

    // 2. Enable plugin -> triggers background auth.status warmup.
    let enable_res = env
        .client
        .patch(env.url("/api/plugins/companion"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .expect("enable plugin");
    assert_eq!(enable_res.status(), 200);

    let mut count = 0usize;
    for _ in 0..30 {
        if let Ok(text) = std::fs::read_to_string(&marker_path) {
            count = text.lines().count();
            if count >= 1 {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(count, 1, "enabling plugin should trigger auth.status warmup");

    // 3. Create and wire a declarative agent -> triggers warmup on enabled companion plugin.
    let yaml = r#"
id: comp-agent
name: "Companion Agent"
protocol: gemini
detect_paths:
  - "~/.comp-agent/options.json"
files:
  - path: "~/.comp-agent/options.json"
    format: json
    set:
      gatewayUrl: "{{gateway_url}}"
      selectedModels: "{{models}}"
"#;
    let create_decl = env
        .client
        .post(env.url("/api/agents/declarative"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "yaml": yaml }))
        .send()
        .await
        .expect("create declarative");
    assert_eq!(create_decl.status(), 200);

    let wire_res = env
        .client
        .post(env.url("/api/agents/comp-agent/wire"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "models": ["group/fast"] }))
        .send()
        .await
        .expect("wire declarative");
    assert_eq!(wire_res.status(), 200);

    for _ in 0..30 {
        if let Ok(text) = std::fs::read_to_string(&marker_path) {
            count = text.lines().count();
            if count >= 2 {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        count >= 2,
        "wiring declarative agent should warm up enabled companion plugin"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn plugin_http_fetch_passthrough_streaming_non_streaming_failover_and_redaction() {
    use base64::Engine as _;
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tempdir");
    let captured_req_path = tmp.path().join("captured_http_fetch.ndjson");
    let pid_log_path = tmp.path().join("plugin_pids.log");
    let script_path = tmp.path().join("http-fetch-plugin.sh");

    let script = format!(
        r#"#!/bin/sh
echo "$$" >> '{pid_log}'
b64dec() {{
  base64 -d 2>/dev/null || base64 -D 2>/dev/null
}}
b64enc() {{
  base64 | tr -d '\n'
}}
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *plugin.manifest*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"id":"hf-plug","name":"HF Plugin","version":"1.0.0","providers":["hf-prov","hf-nonempty"],"supports_quota":false,"supports_login":false,"supports_http_fetch":true}}}}\n' "$id"
      ;;
    *http.fetch*)
      printf '%s\n' "$line" >> '{captured}'
      b64=$(printf '%s\n' "$line" | sed -n 's/.*"body_base64":"\([^"]*\)".*/\1/p')
      decoded=$(printf '%s' "$b64" | b64dec)
      ph=$(printf '%s' "$decoded" | sed -n 's/.*\({{{{PICA_[A-Za-z0-9_]*}}}}.*\).*/\1/p' | sed -n 's/\({{{{PICA_[A-Za-z0-9_]*}}}}\).*/\1/p')
      if [ -z "$ph" ]; then
        ph="NO_PLACEHOLDER"
      fi
      case "$line" in
        *'"provider_id":"hf-prov"'*)
          case "$decoded" in
            *trigger-400*)
              err_json='{{"error":{{"message":"Bad request on primary","type":"invalid_request_error"}}}}'
              err_b64=$(printf '%s' "$err_json" | b64enc)
              printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"head","status":400,"headers":{{"content-type":"application/json"}}}}}}\n'
              printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"body_chunk","data_base64":"%s"}}}}\n' "$err_b64"
              printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"end"}}}}\n'
              printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
              continue
              ;;
            *trigger-429*)
              err_json=$(printf '{{"error":{{"message":"Upstream rate limit for %s","type":"rate_limit_error","code":"rate_limit"}}}}' "$ph")
              err_b64=$(printf '%s' "$err_json" | b64enc)
              printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"head","status":429,"headers":{{"content-type":"application/json","retry-after":"30","anthropic-ratelimit-requests-remaining":"0","anthropic-ratelimit-requests-limit":"100"}}}}}}\n'
              printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"body_chunk","data_base64":"%s"}}}}\n' "$err_b64"
              printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"end"}}}}\n'
              printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
              continue
              ;;
          esac
          ;;
      esac
      case "$decoded" in
        *"\"stream\":true"*)
          c1=$(printf 'event: message_start\ndata: {{"type":"message_start","message":{{"id":"msg_s1","type":"message","role":"assistant","model":"claude-sonnet-4-20250514","content":[],"usage":{{"input_tokens":15,"output_tokens":0}}}}}}\n\n' | b64enc)
          c2=$(printf 'event: content_block_start\ndata: {{"type":"content_block_start","index":0,"content_block":{{"type":"thinking","thinking":""}}}}\n\nevent: content_block_delta\ndata: {{"type":"content_block_delta","index":0,"delta":{{"type":"thinking_delta","thinking":"think %s"}}}}\n\nevent: content_block_stop\ndata: {{"type":"content_block_stop","index":0}}\n\n' "$ph" | b64enc)
          c3=$(printf 'event: content_block_start\ndata: {{"type":"content_block_start","index":1,"content_block":{{"type":"text","text":""}}}}\n\nevent: content_block_delta\ndata: {{"type":"content_block_delta","index":1,"delta":{{"type":"text_delta","text":"done %s"}}}}\n\nevent: content_block_stop\ndata: {{"type":"content_block_stop","index":1}}\n\nevent: message_delta\ndata: {{"type":"message_delta","delta":{{"stop_reason":"end_turn"}},"usage":{{"output_tokens":12}}}}\n\nevent: message_stop\ndata: {{"type":"message_stop"}}\n\n' "$ph" | b64enc)
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"head","status":200,"headers":{{"content-type":"text/event-stream","anthropic-ratelimit-requests-remaining":"42","anthropic-ratelimit-requests-limit":"100"}}}}}}\n'
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"body_chunk","data_base64":"%s"}}}}\n' "$c1"
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"body_chunk","data_base64":"%s"}}}}\n' "$c2"
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"body_chunk","data_base64":"%s"}}}}\n' "$c3"
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"end"}}}}\n'
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
          ;;
        *)
          ok_json=$(printf '{{"id":"msg_hf_1","type":"message","role":"assistant","model":"claude-sonnet-4-20250514","content":[{{"type":"text","text":"Plugin saw %s"}}],"stop_reason":"end_turn","usage":{{"input_tokens":21,"output_tokens":9,"cache_read_input_tokens":100,"cache_creation_input_tokens":20}}}}' "$ph")
          ok_b64=$(printf '%s' "$ok_json" | b64enc)
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"head","status":200,"headers":{{"content-type":"application/json","anthropic-ratelimit-requests-remaining":"43","anthropic-ratelimit-requests-limit":"100"}}}}}}\n'
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"body_chunk","data_base64":"%s"}}}}\n' "$ok_b64"
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"end"}}}}\n'
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
          ;;
      esac
      ;;
    *)
      printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32601,"message":"unsupported"}}}}\n' "$id"
      ;;
  esac
done
"#,
        captured = captured_req_path.display(),
        pid_log = pid_log_path.display(),
    );
    std::fs::write(&script_path, script).expect("write script");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let sha = pica_plugin::compute_file_sha256(&script_path).expect("sha256");

    let mut cfg = AppConfig::default();
    cfg.upsert_plugin(PluginEntry {
        id: "hf-plug".to_string(),
        name: "HF Plugin".to_string(),
        executable: script_path.to_string_lossy().to_string(),
        sha256: sha,
        enabled: true,
        providers: vec!["hf-prov".to_string(), "hf-nonempty".to_string()],
        args: Vec::new(),
    });
    // Non-empty base_url plugin provider
    cfg.upsert_provider(ProviderConfig {
        id: "hf-nonempty".to_string(),
        name: "HF NonEmpty".to_string(),
        kind: ProviderKind::Plugin {
            plugin_id: "hf-plug".to_string(),
        },
        protocol: WireProtocol::Anthropic,
        base_url: "https://custom-plugin.example.test/v1".to_string(),
        models: vec![model_info("claude-sonnet-4-20250514", 3.0, 15.0)],
        key_refs: Vec::new(),
        keys: Vec::new(),
        enabled: true,
        proxy: None,
        proxy_mode: ProxyMode::default(),
        key_strategy: RoutingStrategy::default(),
        timeout_secs: None,
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
        icon_url: None,
    });

    let vault_secret = "sk-vault-secret-must-not-leak-0123456789";
    let env = start_test_env(cfg, &[("provider:hf-prov:default", vault_secret)]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. POST /api/providers allows empty base_url for ProviderKind::Plugin, still rejects ApiKey.
    let bad_api_prov = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": {
                "id": "bad-empty-url",
                "name": "Bad",
                "kind": { "type": "api_key" },
                "protocol": "openai_chat",
                "base_url": ""
            }
        }))
        .send()
        .await
        .expect("bad api provider");
    assert_eq!(bad_api_prov.status(), 400);

    let create_plugin_prov = env
        .client
        .post(env.url("/api/providers"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({
            "provider": {
                "id": "hf-prov",
                "name": "HF Provider",
                "kind": { "type": "plugin", "plugin_id": "hf-plug" },
                "protocol": "anthropic",
                "base_url": "",
                "key_refs": ["provider:hf-prov:default"],
                "extra_query_params": { "beta": "true" },
                "models": [model_info("claude-sonnet-4-20250514", 3.0, 15.0)]
            }
        }))
        .send()
        .await
        .expect("create plugin prov");
    assert_eq!(create_plugin_prov.status(), 200);

    // 2. Non-streaming request through empty base_url Plugin -> sentinel URL + cache_control +
    //    redaction restore + zero vault secret in headers + X-Pica-* telemetry headers.
    let prompt_secret = "sk-ant-api03-secretpromptkeyvalue1234567890abcd";
    let res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "hf-prov/claude-sonnet-4-20250514",
            "max_tokens": 128,
            "stream": false,
            "system": [{ "type": "text", "text": "Be careful", "cache_control": { "type": "ephemeral" } }],
            "messages": [{ "role": "user", "content": format!("Check {prompt_secret}") }]
        }))
        .send()
        .await
        .expect("non-stream plugin http.fetch");
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.headers().get("x-pica-provider").and_then(|v| v.to_str().ok()),
        Some("hf-prov")
    );
    assert!(res.headers().get("x-pica-request-id").is_some());
    let body: Value = res.json().await.expect("resp json");
    let text = body["content"][0]["text"].as_str().expect("text");
    assert!(
        text.contains(prompt_secret),
        "expected redacted secret restored in response: {text}"
    );
    assert_eq!(body["usage"]["input_tokens"], 21);
    assert_eq!(body["usage"]["cache_read_input_tokens"], 100);

    // Verify captured PluginHttpFetchRequest: sentinel URL, preserved cache_control, NO vault secret!
    let captured_raw = std::fs::read_to_string(&captured_req_path).expect("captured");
    assert!(
        !captured_raw.contains(vault_secret),
        "Vault secret MUST never enter PluginHttpFetchRequest"
    );
    assert!(
        !captured_raw.contains(prompt_secret),
        "Redacted prompt secret must not enter PluginHttpFetchRequest"
    );
    let first_line = captured_raw.lines().next().expect("line 1");
    let rpc: Value = serde_json::from_str(first_line).expect("parse rpc");
    let req_params = &rpc["params"];
    assert_eq!(req_params["url"], "https://plugin.local/v1/messages?beta=true");
    assert!(req_params["headers"].get("x-api-key").is_none());
    assert!(req_params["headers"].get("authorization").is_none());
    let body_bytes = base64::engine::general_purpose::STANDARD
        .decode(req_params["body_base64"].as_str().expect("b64"))
        .expect("decode body");
    let upstream_json: Value = serde_json::from_slice(&body_bytes).expect("upstream body json");
    assert_eq!(
        upstream_json["system"][0]["cache_control"]["type"],
        "ephemeral"
    );

    // Verify ratelimit headers were ingested into RouterEngine.
    let quotas = env.state.router.snapshot_quotas();
    assert!(
        quotas.iter().any(|q| q.member_key == "hf-prov:claude-sonnet-4-20250514:provider:hf-prov:default" && q.window_name == "requests"),
        "expected ratelimit quota ingested from Head.headers: {quotas:?}"
    );

    // 3. Streaming request through non-empty base_url plugin -> SSE thinking + text + redaction restore.
    let stream_res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "hf-nonempty/claude-sonnet-4-20250514",
            "max_tokens": 128,
            "stream": true,
            "messages": [{ "role": "user", "content": format!("Stream {prompt_secret}") }]
        }))
        .send()
        .await
        .expect("stream plugin http.fetch");
    assert_eq!(stream_res.status(), 200);
    let sse_text = stream_res.text().await.expect("sse text");
    assert!(sse_text.contains("thinking_delta"), "sse: {sse_text}");
    assert!(sse_text.contains(&format!("think {prompt_secret}")), "sse: {sse_text}");
    assert!(sse_text.contains(&format!("done {prompt_secret}")), "sse: {sse_text}");

    let captured_raw2 = std::fs::read_to_string(&captured_req_path).expect("captured2");
    let line2: Value = serde_json::from_str(captured_raw2.lines().nth(1).expect("line 2")).expect("rpc2");
    assert_eq!(
        line2["params"]["url"],
        "https://custom-plugin.example.test/v1/messages"
    );

    // 4. POST /api/providers/hf-prov/test with model_id must drain stream to End and keep pooled worker alive.
    let pids_before: Vec<String> = std::fs::read_to_string(&pid_log_path)
        .expect("pid log")
        .lines()
        .map(ToString::to_string)
        .collect();
    let probe_res = env
        .client
        .post(env.url("/api/providers/hf-prov/test"))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .json(&json!({ "model_id": "claude-sonnet-4-20250514" }))
        .send()
        .await
        .expect("test plugin provider");
    assert_eq!(probe_res.status(), 200);
    let probe_json: Value = probe_res.json().await.expect("probe json");
    assert_eq!(probe_json["ok"], true, "probe_json={probe_json}");
    assert_eq!(probe_json["status"], 200);

    // 5. RoutingGroup failover (while hf-prov is healthy, before retry-after cooldown):
    //    400 is Fatal (no fallback), 429 fails over from hf-prov -> hf-nonempty.
    env.state
        .mutate_config_async(|c| {
            c.upsert_group(RoutingGroup {
                id: "hf-group".to_string(),
                name: "HF Group".to_string(),
                strategy: RoutingStrategy::Order,
                members: vec![
                    GroupMember {
                        provider_id: "hf-prov".to_string(),
                        model_id: "claude-sonnet-4-20250514".to_string(),
                        weight: 1,
                        enabled: true,
                        key_ref: None,
                        target_group: None,
                        max_rpm: None,
                    },
                    GroupMember {
                        provider_id: "hf-nonempty".to_string(),
                        model_id: "claude-sonnet-4-20250514".to_string(),
                        weight: 1,
                        enabled: true,
                        key_ref: None,
                        target_group: None,
                        max_rpm: None,
                    },
                ],
                sticky_ttl_secs: 0,
                sticky_mode: StickyMode::Off,
                max_retries: 2,
                failover_on_statuses: vec![429, 500, 502, 503, 504],
                quota_reserve_pct: 0.0,
                ..RoutingGroup::default()
            });
            Ok(())
        })
        .await
        .expect("add hf-group");

    // 400 on primary must NOT fail over to hf-nonempty.
    let fatal_res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "hf-group",
            "max_tokens": 64,
            "stream": false,
            "messages": [{ "role": "user", "content": "trigger-400" }]
        }))
        .send()
        .await
        .expect("400 fatal");
    assert_eq!(fatal_res.status(), 400);

    // 429 on primary MUST fail over to hf-nonempty (200 OK).
    let failover_res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "hf-group",
            "max_tokens": 64,
            "stream": false,
            "messages": [{ "role": "user", "content": "trigger-429" }]
        }))
        .send()
        .await
        .expect("429 failover");
    assert_eq!(failover_res.status(), 200);
    assert_eq!(
        failover_res
            .headers()
            .get("x-pica-provider")
            .and_then(|v| v.to_str().ok()),
        Some("hf-nonempty"),
        "429 on primary http.fetch member must fail over to hf-nonempty"
    );

    // 6. Direct non-2xx Head { status: 429 } -> bounded error snippet restored + protocol-native Anthropic error envelope.
    let err_res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "hf-prov/claude-sonnet-4-20250514",
            "max_tokens": 64,
            "stream": true,
            "messages": [{ "role": "user", "content": format!("trigger-429 {prompt_secret}") }]
        }))
        .send()
        .await
        .expect("429 plugin http.fetch");
    assert_eq!(err_res.status(), 429);
    let err_body: Value = err_res.json().await.expect("err json");
    assert_eq!(err_body["type"], "error");
    assert_eq!(err_body["error"]["type"], "rate_limit_error");
    assert!(
        err_body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains(prompt_secret),
        "err body: {err_body}"
    );

    // Confirm pooled worker was NOT killed/respawned during test_plugin_provider or failover!
    let pids_after: Vec<String> = std::fs::read_to_string(&pid_log_path)
        .expect("pid log after")
        .lines()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        pids_before.len(),
        pids_after.len(),
        "pooled http.fetch worker must stay alive across test_plugin_provider and requests: before={pids_before:?} after={pids_after:?}"
    );
}

#[tokio::test]
async fn multi_key_fetch_models_and_test_provider_failover() {
    let mock = Router::new()
        .route(
            "/v1/models",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer sk-good-key-2" {
                    Json(json!({
                        "object": "list",
                        "data": [
                            { "id": "gpt-4o" },
                            { "id": "gpt-4o-mini" }
                        ]
                    }))
                    .into_response()
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({ "error": { "message": "invalid key 1" } })),
                    )
                        .into_response()
                }
            }),
        );
    let (mock_url, _h) = start_mock_upstream(mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(ProviderConfig {
        id: "multi".to_string(),
        name: "Multi".to_string(),
        kind: ProviderKind::ApiKey,
        protocol: WireProtocol::OpenAiChat,
        base_url: format!("{mock_url}/v1"),
        models: Vec::new(),
        key_refs: vec![
            "provider:multi:k1".to_string(),
            "provider:multi:k2".to_string(),
        ],
        keys: vec![
            ProviderKeyEntry {
                key_ref: "provider:multi:k1".to_string(),
                ..ProviderKeyEntry::default()
            },
            ProviderKeyEntry {
                key_ref: "provider:multi:k2".to_string(),
                ..ProviderKeyEntry::default()
            },
        ],
        enabled: true,
        proxy: None,
        proxy_mode: ProxyMode::default(),
        key_strategy: RoutingStrategy::default(),
        timeout_secs: None,
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
        icon_url: None,
    });

    let env = start_test_env(
        cfg,
        &[
            ("provider:multi:k1", "sk-bad-key-1"),
            ("provider:multi:k2", "sk-good-key-2"),
        ],
    )
    .await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // 1. fetch-models fails over from k1 (401) to k2 (200) automatically.
    let fetch_res = env
        .client
        .post(env.url("/api/providers/multi/fetch-models"))
        .header(header::AUTHORIZATION, &auth)
        .send()
        .await
        .expect("fetch models");
    assert_eq!(fetch_res.status(), 200);
    let fetch_json: Value = fetch_res.json().await.expect("fetch json");
    assert_eq!(fetch_json["added"], 2);
    assert_eq!(fetch_json["total"], 2);

    // 2. test without explicit key_ref fails over from k1 (401) to k2 (200).
    let test_auto = env
        .client
        .post(env.url("/api/providers/multi/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({}))
        .send()
        .await
        .expect("test auto");
    assert_eq!(test_auto.status(), 200);
    let auto_json: Value = test_auto.json().await.expect("auto json");
    assert_eq!(auto_json["ok"], true);
    assert_eq!(auto_json["status"], 200);

    // 3. test WITH explicit key_ref=k1 tests ONLY k1 and reports 401 failure.
    let test_explicit = env
        .client
        .post(env.url("/api/providers/multi/test"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "key_ref": "provider:multi:k1" }))
        .send()
        .await
        .expect("test explicit");
    assert_eq!(test_explicit.status(), 200);
    let exp_json: Value = test_explicit.json().await.expect("exp json");
    assert_eq!(exp_json["ok"], false);
    assert_eq!(exp_json["status"], 401);
}

#[tokio::test]
async fn sticky_affinity_json_persistence_across_gateway_restart() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::from_root(tmp.path().join("pica-home"));
    paths.ensure_dirs().expect("dirs");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");

    let p1_fail = Arc::new(AtomicUsize::new(1));
    let p1_fail_clone = Arc::clone(&p1_fail);
    let p1_mock = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let f = Arc::clone(&p1_fail_clone);
            async move {
                if f.load(Ordering::SeqCst) > 0 {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({ "error": "p1 down" })),
                    )
                        .into_response();
                }
                Json(json!({
                    "id": "p1-ok",
                    "model": "gpt-4o",
                    "choices": [{ "index": 0, "message": { "role": "assistant", "content": "from p1" }, "finish_reason": "stop" }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
                }))
                .into_response()
            }
        }),
    );
    let (p1_url, _h1) = start_mock_upstream(p1_mock).await;

    let p2_mock = Router::new().route(
        "/v1/chat/completions",
        post(|| async move {
            Json(json!({
                "id": "p2-ok",
                "model": "gpt-4o",
                "choices": [{ "index": 0, "message": { "role": "assistant", "content": "from p2" }, "finish_reason": "stop" }],
                "usage": { "prompt_tokens": 1500, "completion_tokens": 20, "cache_read_tokens": 500, "total_tokens": 2020 }
            }))
            .into_response()
        }),
    );
    let (p2_url, _h2) = start_mock_upstream(p2_mock).await;

    let mut cfg = AppConfig::default();
    cfg.upsert_provider(http_provider(
        "p1",
        WireProtocol::OpenAiChat,
        &p1_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    ));
    cfg.upsert_provider(http_provider(
        "p2",
        WireProtocol::OpenAiChat,
        &p2_url,
        vec![model_info("gpt-4o", 1.0, 2.0)],
    ));
    cfg.upsert_group(RoutingGroup {
        id: "sticky-grp".to_string(),
        name: "Sticky Group".to_string(),
        strategy: RoutingStrategy::Order,
        sticky_mode: StickyMode::Auto,
        sticky_ttl_secs: 600,
        members: vec![
            GroupMember {
                provider_id: "p1".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:p1:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
            GroupMember {
                provider_id: "p2".to_string(),
                model_id: "gpt-4o".to_string(),
                key_ref: Some("provider:p2:default".to_string()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        ],
        enabled: true,
        ..RoutingGroup::default()
    });

    let secrets = Arc::new(MemorySecretStore::new());
    secrets.set("provider:p1:default", "sk-p1").expect("s1");
    secrets.set("provider:p2:default", "sk-p2").expect("s2");

    // Instance 1: p1 returns 503, so session pins to p2.
    let state1 = GatewayState::new_custom(
        paths.clone(),
        home.clone(),
        cfg.clone(),
        Arc::clone(&secrets) as Arc<dyn SecretStore>,
        Arc::new(LocalAuthManager::from_key(LOCAL_KEY).expect("auth")),
        Arc::new(UsageDb::open_in_memory().expect("db")),
    )
    .expect("state1");
    let listener1 = TcpListener::bind("127.0.0.1:0").await.expect("bind1");
    let addr1 = listener1.local_addr().expect("addr1");
    let app1 = build_router(Arc::clone(&state1));
    tokio::spawn(async move {
        let _ = axum::serve(listener1, app1).await;
    });

    let client = reqwest::Client::new();
    let res1 = client
        .post(format!("http://127.0.0.1:{}/v1/chat/completions", addr1.port()))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .header("x-session-affinity", "sess-persist-1")
        .json(&json!({
            "model": "sticky-grp",
            "messages": [{ "role": "user", "content": "UNIQUE_RAW_PROMPT_MUST_NOT_BE_ON_DISK" }]
        }))
        .send()
        .await
        .expect("req1");
    assert_eq!(res1.status(), 200);
    assert_eq!(
        res1.headers().get("x-pica-provider").and_then(|v| v.to_str().ok()),
        Some("p2")
    );
    assert!(state1.router.is_sticky_dirty());
    state1.flush_sticky_affinity_async().await.expect("flush");
    assert!(!state1.router.is_sticky_dirty());

    let affinity_raw = std::fs::read_to_string(paths.affinity_file()).expect("read affinity.json");
    assert!(!affinity_raw.contains("UNIQUE_RAW_PROMPT_MUST_NOT_BE_ON_DISK"));
    assert!(!affinity_raw.contains("sess-persist-1"));
    assert!(affinity_raw.contains("p2:gpt-4o:provider:p2:default"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(paths.affinity_file())
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Bring p1 back online, then start a fresh GatewayState reading the same `paths`.
    p1_fail.store(0, Ordering::SeqCst);
    let state2 = GatewayState::new_custom(
        paths,
        home,
        cfg,
        secrets,
        Arc::new(LocalAuthManager::from_key(LOCAL_KEY).expect("auth2")),
        Arc::new(UsageDb::open_in_memory().expect("db2")),
    )
    .expect("state2");
    let listener2 = TcpListener::bind("127.0.0.1:0").await.expect("bind2");
    let addr2 = listener2.local_addr().expect("addr2");
    let app2 = build_router(Arc::clone(&state2));
    tokio::spawn(async move {
        let _ = axum::serve(listener2, app2).await;
    });

    // Under Order strategy, without persisted affinity this would hit p1; with affinity.json loaded it sticks to p2!
    let res2 = client
        .post(format!("http://127.0.0.1:{}/v1/chat/completions", addr2.port()))
        .header(header::AUTHORIZATION, format!("Bearer {LOCAL_KEY}"))
        .header("x-session-affinity", "sess-persist-1")
        .json(&json!({
            "model": "sticky-grp",
            "messages": [{ "role": "user", "content": "follow-up turn" }]
        }))
        .send()
        .await
        .expect("req2");
    assert_eq!(res2.status(), 200);
    assert_eq!(
        res2.headers().get("x-pica-provider").and_then(|v| v.to_str().ok()),
        Some("p2"),
        "expected sticky session affinity to survive gateway restart via affinity.json"
    );
    let decisions = state2.router.recent_decisions(5);
    assert!(decisions.first().is_some_and(|d| d.sticky_hit));
}

#[tokio::test]
async fn config_export_and_import_redacted_and_validated() {
    let mut cfg = AppConfig::default();
    cfg.gateway.default_proxy = Some("http://alice:SecretProxyPass@proxy.example:8080".to_string());
    let (raw_ck, ck) = {
        let auth = LocalAuthManager::from_key(LOCAL_KEY).expect("auth");
        auth.issue_client_key("export-client", None, None, None)
    };
    cfg.upsert_client_key(ck);
    cfg.upsert_provider(http_provider(
        "openai",
        WireProtocol::OpenAiChat,
        "https://api.openai.com/v1",
        vec![model_info("gpt-4o", 2.5, 10.0)],
    ));

    let env = start_test_env(cfg, &[("provider:openai:default", "sk-secret-value-never-exported")]).await;
    let admin_auth = format!("Bearer {LOCAL_KEY}");

    // 1. ClientKey cannot access /api/config/export or /api/config/import (403).
    let ck_res = env
        .client
        .get(env.url("/api/config/export"))
        .header(header::AUTHORIZATION, format!("Bearer {}", raw_ck.as_str()))
        .send()
        .await
        .expect("ck export");
    assert_eq!(ck_res.status(), 403);

    // 2. LocalAdmin /api/config/export returns version=1 and zero raw secrets (including proxy creds).
    let exp_res = env
        .client
        .get(env.url("/api/config/export"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("export");
    assert_eq!(exp_res.status(), 200);
    let exp_text = exp_res.text().await.expect("export text");
    assert!(!exp_text.contains("sk-secret-value-never-exported"));
    assert!(!exp_text.contains("SecretProxyPass"));
    assert!(!exp_text.contains(LOCAL_KEY));
    let mut exported: Value = serde_json::from_str(&exp_text).expect("export json");
    assert_eq!(exported["version"], 1);
    assert_eq!(exported["config"]["providers"][0]["id"], "openai");
    assert_eq!(
        exported["config"]["gateway"]["default_proxy"],
        "http://proxy.example:8080"
    );

    // 2b. Reject empty {}, unrelated package.json, missing-version wrapper, and proxy password on import.
    for bogus in [
        json!({}),
        json!({ "name": "unrelated-pkg", "version": "1.0.0" }),
        json!({ "config": {} }),
        json!({ "version": 1, "config": {} }),
    ] {
        let res = env
            .client
            .post(env.url("/api/config/import"))
            .header(header::AUTHORIZATION, &admin_auth)
            .json(&bogus)
            .send()
            .await
            .expect("bogus import");
        assert_eq!(res.status(), 400, "bogus payload must be rejected: {bogus}");
    }
    let mut bad_proxy = exported.clone();
    bad_proxy["config"]["gateway"]["default_proxy"] =
        json!("http://bob:LeakedPass@proxy.example:8080");
    let res = env
        .client
        .post(env.url("/api/config/import"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&bad_proxy)
        .send()
        .await
        .expect("bad proxy");
    assert_eq!(res.status(), 400);

    // 3. Reject raw secret injection.
    let mut bad_secret = exported.clone();
    bad_secret["config"]["providers"][0]["key_refs"] = json!(["sk-ant-api03-injected-raw-secret-123456"]);
    let res = env
        .client
        .post(env.url("/api/config/import"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&bad_secret)
        .send()
        .await
        .expect("bad secret");
    assert_eq!(res.status(), 400);

    // 4. Reject duplicate provider IDs.
    let mut dup_prov = exported.clone();
    let first_prov = dup_prov["config"]["providers"][0].clone();
    dup_prov["config"]["providers"] = json!([first_prov.clone(), first_prov]);
    let res = env
        .client
        .post(env.url("/api/config/import"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&dup_prov)
        .send()
        .await
        .expect("dup prov");
    assert_eq!(res.status(), 400);

    // 5. Reject empty base_url for non-plugin provider.
    let mut empty_url = exported.clone();
    empty_url["config"]["providers"][0]["base_url"] = json!("");
    let res = env
        .client
        .post(env.url("/api/config/import"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&empty_url)
        .send()
        .await
        .expect("empty url");
    assert_eq!(res.status(), 400);

    // 6. Reject group cycles.
    let mut cyclic = exported.clone();
    cyclic["config"]["groups"] = json!([
        {
            "id": "g1",
            "name": "G1",
            "members": [{ "provider_id": "group", "model_id": "g1", "target_group": "g1" }]
        }
    ]);
    let res = env
        .client
        .post(env.url("/api/config/import"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&cyclic)
        .send()
        .await
        .expect("cyclic");
    assert_eq!(res.status(), 400);

    // 7. Reject non-loopback host with require_local_auth=false.
    let mut unsafe_lan = exported.clone();
    unsafe_lan["config"]["gateway"]["host"] = json!("0.0.0.0");
    unsafe_lan["config"]["gateway"]["require_local_auth"] = json!(false);
    let res = env
        .client
        .post(env.url("/api/config/import"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&unsafe_lan)
        .send()
        .await
        .expect("unsafe lan");
    assert_eq!(res.status(), 400);

    // 8. Valid import updates providers and redaction rules atomically.
    exported["config"]["providers"][0]["name"] = json!("Imported OpenAI");
    let ok_res = env
        .client
        .post(env.url("/api/config/import"))
        .header(header::AUTHORIZATION, &admin_auth)
        .json(&exported)
        .send()
        .await
        .expect("valid import");
    assert_eq!(ok_res.status(), 200);
    let ok_json: Value = ok_res.json().await.expect("ok json");
    assert_eq!(ok_json["imported"], true);
    assert_eq!(
        env.state
            .config_snapshot()
            .find_provider("openai")
            .expect("openai")
            .name,
        "Imported OpenAI"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_bridge_node_integration_when_node_available() {
    use std::path::PathBuf;

    let node_ok = std::process::Command::new("node")
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            s.trim()
                .trim_start_matches('v')
                .split('.')
                .next()
                .and_then(|m| m.parse::<u32>().ok())
                .map(|major| major >= 20)
        })
        .unwrap_or(false);
    if !node_ok {
        return;
    }

    let bridge_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../bridges/pica-opencode-bridge/bin/pica-opencode-bridge.mjs")
        .canonicalize()
        .expect("bridge bin exists");

    let upstream_mock = Router::new().route(
        "/v1/messages",
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(
                headers.get("x-opencode-token").and_then(|v| v.to_str().ok()),
                Some("oc-secret-key-999")
            );
            assert_eq!(body["model"], "claude-sonnet-4-20250514");
            Json(json!({
                "id": "msg_oc_1",
                "type": "message",
                "role": "assistant",
                "model": "claude-sonnet-4-20250514",
                "content": [{ "type": "text", "text": "OpenCode Bridge OK" }],
                "stop_reason": "end_turn",
                "usage": { "input_tokens": 11, "output_tokens": 4 }
            }))
        }),
    );
    let (upstream_url, _uh) = start_mock_upstream(upstream_mock).await;

    let tmp = TempDir::new().expect("tempdir");
    let state_dir = tmp.path().join("bridge-state");
    let plugin_fixture = tmp.path().join("mock-oc-plugin.mjs");
    let plugin_src = format!(
        r#"
export default async function MockOpenCodePlugin() {{
  return {{
    auth: {{
      provider: "oc-mock",
      methods: [{{ type: "api", label: "API Key" }}],
      async loader(getAuth) {{
        const auth = await getAuth();
        return {{
          baseURL: "{upstream_url}/v1",
          async fetch(url, init) {{
            const headers = new Headers(init?.headers || {{}});
            headers.set("x-opencode-token", auth?.key || "");
            return globalThis.fetch(url, {{ ...init, headers }});
          }}
        }};
      }}
    }}
  }};
}}
"#
    );
    std::fs::write(&plugin_fixture, plugin_src).expect("write fixture");

    let sha = pica_plugin::compute_file_sha256(&bridge_bin).expect("bridge sha256");
    let mut cfg = AppConfig::default();
    cfg.upsert_plugin(PluginEntry {
        id: "oc-bridge".to_string(),
        name: "OpenCode Bridge".to_string(),
        executable: bridge_bin.to_string_lossy().to_string(),
        sha256: sha,
        enabled: true,
        providers: vec!["oc-mock".to_string()],
        args: vec![
            "--id".to_string(),
            "oc-bridge".to_string(),
            "--plugin".to_string(),
            plugin_fixture.to_string_lossy().to_string(),
            "--state-dir".to_string(),
            state_dir.to_string_lossy().to_string(),
        ],
    });
    cfg.upsert_provider(ProviderConfig {
        id: "oc-mock".to_string(),
        name: "OC Mock".to_string(),
        kind: ProviderKind::Plugin {
            plugin_id: "oc-bridge".to_string(),
        },
        protocol: WireProtocol::Anthropic,
        base_url: String::new(),
        models: vec![model_info("claude-sonnet-4-20250514", 3.0, 15.0)],
        key_refs: Vec::new(),
        keys: Vec::new(),
        enabled: true,
        proxy: None,
        proxy_mode: ProxyMode::default(),
        key_strategy: RoutingStrategy::default(),
        timeout_secs: None,
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
        icon_url: None,
    });

    let env = start_test_env(cfg, &[]).await;
    let auth = format!("Bearer {LOCAL_KEY}");

    // Login with API key through Gateway API -> isolated 0600 store.
    let login_res = env
        .client
        .post(env.url("/api/plugins/oc-bridge/login"))
        .header(header::AUTHORIZATION, &auth)
        .json(&json!({ "api_key": "oc-secret-key-999" }))
        .send()
        .await
        .expect("login");
    assert_eq!(login_res.status(), 200);
    let login_json: Value = login_res.json().await.expect("login json");
    assert_eq!(login_json["ok"], true);
    assert_eq!(login_json["manifest"]["supports_http_fetch"], true);

    // Route Anthropic message through empty base_url Plugin -> bridge -> mock upstream!
    let msg_res = env
        .client
        .post(env.url("/v1/messages"))
        .header("x-api-key", LOCAL_KEY)
        .json(&json!({
            "model": "oc-mock/claude-sonnet-4-20250514",
            "max_tokens": 64,
            "stream": false,
            "messages": [{ "role": "user", "content": "Hello OpenCode bridge" }]
        }))
        .send()
        .await
        .expect("bridge message");
    assert_eq!(msg_res.status(), 200);
    let msg_json: Value = msg_res.json().await.expect("msg json");
    assert_eq!(msg_json["content"][0]["text"], "OpenCode Bridge OK");
}

#[tokio::test]
async fn config_import_rejects_non_integer_or_unsupported_version_types() {
    let env = start_test_env(AppConfig::default(), &[]).await;
    let admin_auth = format!("Bearer {LOCAL_KEY}");

    let exported: Value = env
        .client
        .get(env.url("/api/config/export"))
        .header(header::AUTHORIZATION, &admin_auth)
        .send()
        .await
        .expect("export")
        .json()
        .await
        .expect("export json");

    for bad_ver in [json!("2"), json!("1"), json!(true), json!(1.5)] {
        let mut payload = exported.clone();
        payload["version"] = bad_ver.clone();
        let res = env
            .client
            .post(env.url("/api/config/import"))
            .header(header::AUTHORIZATION, &admin_auth)
            .json(&payload)
            .send()
            .await
            .expect("import");
        assert_eq!(
            res.status(),
            400,
            "expected 400 BadRequest for non-integer/unsupported version {bad_ver}, got {}",
            res.status()
        );
    }
}

