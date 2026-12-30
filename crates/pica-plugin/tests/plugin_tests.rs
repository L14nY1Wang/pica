#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use pica_types::PluginEntry;
use pica_plugin::{
    compute_file_sha256, verify_plugin_binary, PluginChatMessage, PluginChatRequest, PluginError,
    PluginHost, PluginHttpFetchRequest, PluginHttpStreamEvent, PluginStreamEvent,
    PLUGIN_PROTOCOL_VERSION,
};
use serde_json::json;
use tempfile::TempDir;

fn write_executable_script(dir: &TempDir, name: &str, body: &str) -> PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, body).expect("write script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
    path
}

fn mock_plugin_script() -> &'static str {
    r#"#!/bin/sh
IFS= read -r line || exit 1
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
[ -z "$id" ] && id=1

case "$line" in
  *'"method":"plugin.manifest"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"mock-plugin","name":"Mock Provider Plugin","version":"0.1.0","providers":["mock-pro"],"supports_quota":true,"supports_login":true}}\n' "$id"
    ;;
  *'"method":"auth.status"'*)
    details="plugin_id=${PICA_PLUGIN_ID:-UNSET};vault=${PICA_VAULT_PASSPHRASE:-UNSET};secret=${SECRET_API_KEY:-UNSET};openai=${OPENAI_API_KEY:-UNSET}"
    printf '{"jsonrpc":"2.0","id":%s,"result":{"authenticated":true,"account_label":"alice@example.com","details":"%s"}}\n' "$id" "$details"
    ;;
  *'"method":"auth.login"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"authenticated":true,"account_label":"alice@example.com","details":"logged-in"}}\n' "$id"
    ;;
  *'"method":"models.list"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":[{"id":"mock-pro-1","display_name":"Mock Pro 1","context_window":128000,"max_output_tokens":8192}]}\n' "$id"
    ;;
  *'"method":"quota.fetch"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":[{"member_key":"mock-pro:mock-pro-1","window_name":"5h","remaining_pct":82.5,"resets_at":"2026-12-28T08:00:00Z","remaining_usd":14.25,"updated_at":"2026-12-28T03:00:00Z"}]}\n' "$id"
    ;;
  *'"method":"chat.send"'*)
    case "$line" in
      *'"model":"trigger-rpc-error"'*)
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32001,"message":"upstream rate limited"}}\n' "$id"
        ;;
      *)
        printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"thinking_delta","text":"hmm"}}\n'
        printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"text_delta","text":"Hello, "}}\n'
        printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"text_delta","text":"pica!"}}\n'
        printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"tool_call","id":"call_1","name":"lookup","arguments":{"q":"rust"}}}\n'
        printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"usage","input_tokens":12,"output_tokens":7,"cache_read_tokens":4,"reasoning_tokens":3}}\n'
        printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"done","stop_reason":"stop"}}\n'
        printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
        ;;
    esac
    ;;
  *)
    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"method not found"}}\n' "$id"
    ;;
esac
"#
}

fn make_entry(script_path: &Path) -> PluginEntry {
    let sha256 = compute_file_sha256(script_path).expect("sha256");
    PluginEntry {
        id: "mock-plugin".to_string(),
        name: "Mock Provider Plugin".to_string(),
        executable: script_path.to_string_lossy().to_string(),
        sha256,
        enabled: true,
        providers: vec!["mock-pro".to_string()],
        args: vec![],
    }
}

#[tokio::test]
async fn plugin_manifest_models_quota_and_streaming_chat() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_executable_script(&tmp, "mock-plugin.sh", mock_plugin_script());
    let entry = make_entry(&script);

    assert!(verify_plugin_binary(&entry).is_ok());

    let host = PluginHost::default();

    // 1. plugin.manifest
    let manifest = host.manifest(&entry).await.expect("manifest");
    assert_eq!(manifest.id, "mock-plugin");
    assert_eq!(manifest.name, "Mock Provider Plugin");
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!(manifest.protocol_version, PLUGIN_PROTOCOL_VERSION);
    assert_eq!(manifest.providers, vec!["mock-pro"]);
    assert!(manifest.supports_quota);
    assert!(manifest.supports_login);

    // 2. auth.login & models.list
    let login = host.auth_login(&entry).await.expect("login");
    assert!(login.authenticated);
    assert_eq!(login.account_label.as_deref(), Some("alice@example.com"));

    let models = host.list_models(&entry).await.expect("models");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "mock-pro-1");
    assert_eq!(models[0].context_window, Some(128_000));

    // 3. quota.fetch
    let quotas = host.fetch_quotas(&entry).await.expect("quotas");
    assert_eq!(quotas.len(), 1);
    assert_eq!(quotas[0].member_key, "mock-pro:mock-pro-1");
    assert_eq!(quotas[0].window_name, "5h");
    assert!((quotas[0].remaining_pct - 82.5).abs() < 1e-6);
    assert_eq!(quotas[0].remaining_usd, Some(14.25));

    // 4. Streaming chat.send via mpsc::Receiver
    let req = PluginChatRequest {
        provider_id: "mock-pro".to_string(),
        model: "mock-pro-1".to_string(),
        system: Some("Be concise.".to_string()),
        messages: vec![PluginChatMessage {
            role: "user".to_string(),
            content: json!("Say hi"),
        }],
        tools: vec![],
        stream: true,
        max_tokens: Some(128),
        temperature: Some(0.2),
        ..Default::default()
    };

    let mut rx = host
        .send_chat_stream(&entry, &req)
        .await
        .expect("chat stream");
    let mut streamed = Vec::new();
    while let Some(item) = rx.recv().await {
        streamed.push(item.expect("stream event"));
    }

    assert_eq!(
        streamed,
        vec![
            PluginStreamEvent::ThinkingDelta {
                text: "hmm".to_string(),
                signature: None,
            },
            PluginStreamEvent::TextDelta {
                text: "Hello, ".to_string(),
            },
            PluginStreamEvent::TextDelta {
                text: "pica!".to_string(),
            },
            PluginStreamEvent::ToolCall {
                id: "call_1".to_string(),
                name: "lookup".to_string(),
                arguments: json!({"q": "rust"}),
            },
            PluginStreamEvent::Usage {
                input_tokens: 12,
                output_tokens: 7,
                cache_read_tokens: 4,
                cache_write_tokens: 0,
                reasoning_tokens: 3,
            },
            PluginStreamEvent::Done {
                stop_reason: Some("stop".to_string()),
            },
        ]
    );

    // Convenience collector matches streamed output.
    let collected = host.send_chat(&entry, &req).await.expect("send_chat");
    assert_eq!(collected, streamed);

    // RPC error propagation in chat.send.
    let mut err_req = req;
    err_req.model = "trigger-rpc-error".to_string();
    let rpc_err = host.send_chat(&entry, &err_req).await;
    assert!(matches!(
        rpc_err,
        Err(PluginError::RpcError { code: -32001, .. })
    ));
}

#[tokio::test]
async fn plugin_host_sanitizes_child_environment() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_executable_script(&tmp, "env-plugin.sh", mock_plugin_script());
    let entry = make_entry(&script);

    // Inject sensitive secrets into parent environment.
    std::env::set_var("PICA_VAULT_PASSPHRASE", "super-secret-vault-passphrase");
    std::env::set_var("SECRET_API_KEY", "sk-live-do-not-leak-12345");
    std::env::set_var("OPENAI_API_KEY", "sk-openai-do-not-leak-67890");

    let host = PluginHost::default();
    let status = host.auth_status(&entry).await.expect("auth_status");

    let details = status.details.expect("details");
    assert!(
        details.contains("plugin_id=mock-plugin"),
        "expected PICA_PLUGIN_ID in child env, got: {details}"
    );
    assert!(
        details.contains("vault=UNSET"),
        "PICA_VAULT_PASSPHRASE leaked to child! got: {details}"
    );
    assert!(
        details.contains("secret=UNSET"),
        "SECRET_API_KEY leaked to child! got: {details}"
    );
    assert!(
        details.contains("openai=UNSET"),
        "OPENAI_API_KEY leaked to child! got: {details}"
    );
    assert!(!details.contains("super-secret-vault-passphrase"));
    assert!(!details.contains("sk-live-do-not-leak"));
    assert!(!details.contains("sk-openai-do-not-leak"));
}

#[tokio::test]
async fn plugin_host_rejects_tampered_disabled_and_missing_plugins() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_executable_script(&tmp, "tamper-plugin.sh", mock_plugin_script());
    let mut entry = make_entry(&script);
    let host = PluginHost::default();

    // Disabled plugin is refused before spawning.
    entry.enabled = false;
    assert!(matches!(
        host.manifest(&entry).await,
        Err(PluginError::Disabled(_))
    ));
    entry.enabled = true;

    // Tamper with script AFTER sha256 was recorded: spawn MUST fail closed!
    fs::write(&script, "#!/bin/sh\necho pwned\n").expect("tamper script");
    assert!(matches!(
        host.manifest(&entry).await,
        Err(PluginError::ChecksumMismatch { .. })
    ));

    // Empty sha256 fails closed.
    let clean_script = write_executable_script(&tmp, "clean.sh", mock_plugin_script());
    let mut empty_sha_entry = make_entry(&clean_script);
    empty_sha_entry.sha256.clear();
    assert!(matches!(
        host.manifest(&empty_sha_entry).await,
        Err(PluginError::ChecksumMismatch { .. })
    ));

    // Missing binary fails closed.
    let mut missing = make_entry(&clean_script);
    missing.executable = tmp.path().join("does-not-exist.sh").to_string_lossy().to_string();
    assert!(matches!(
        host.manifest(&missing).await,
        Err(PluginError::NotFound(_))
    ));
}

#[tokio::test]
async fn plugin_host_enforces_strict_request_timeout() {
    let tmp = TempDir::new().expect("tempdir");
    let slow_script = write_executable_script(
        &tmp,
        "slow-plugin.sh",
        "#!/bin/sh\nIFS= read -r _\nsleep 5\n",
    );
    let entry = make_entry(&slow_script);

    let host = PluginHost::new(Duration::from_millis(150))
        .with_stream_timeout(Duration::from_millis(150));

    let res = host.manifest(&entry).await;
    assert!(
        matches!(res, Err(PluginError::Timeout { .. })),
        "expected Timeout, got: {res:?}"
    );
}

#[tokio::test]
async fn plugin_host_terminates_child_when_stream_receiver_dropped_early() {
    let tmp = TempDir::new().expect("tempdir");
    let streaming_slow = write_executable_script(
        &tmp,
        "stream-slow.sh",
        r#"#!/bin/sh
IFS= read -r _
printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"text_delta","text":"first"}}\n'
sleep 5
"#,
    );
    let entry = make_entry(&streaming_slow);

    let host = PluginHost::new(Duration::from_secs(10)).with_stream_timeout(Duration::from_secs(10));
    let req = PluginChatRequest {
        provider_id: "mock-pro".to_string(),
        model: "mock-pro-1".to_string(),
        system: None,
        messages: vec![PluginChatMessage {
            role: "user".to_string(),
            content: json!("hi"),
        }],
        tools: vec![],
        stream: true,
        max_tokens: None,
        temperature: None,
        ..Default::default()
    };

    let start = std::time::Instant::now();
    let mut rx = host
        .send_chat_stream(&entry, &req)
        .await
        .expect("start stream");
    let first = rx
        .recv()
        .await
        .expect("some")
        .expect("first chunk");
    assert_eq!(
        first,
        PluginStreamEvent::TextDelta {
            text: "first".to_string()
        }
    );
    drop(rx);
    assert!(start.elapsed() < Duration::from_secs(2));
}

fn process_alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

async fn wait_for_pid_file(path: &Path) -> Option<u32> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                return Some(pid);
            }
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn assert_process_gone(pid: u32) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if !process_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !process_alive(pid),
        "background grandchild pid {pid} is still alive after plugin kill"
    );
}

#[tokio::test]
async fn plugin_verify_and_host_reject_symlink_executable() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("tempdir");
    let target = write_executable_script(&tmp, "real-plugin.sh", mock_plugin_script());
    let link = tmp.path().join("symlink-plugin.sh");
    symlink(&target, &link).expect("create symlink");

    assert!(matches!(
        compute_file_sha256(&link),
        Err(PluginError::ProtocolError(_))
    ));

    let entry = PluginEntry {
        id: "symlink-plugin".to_string(),
        name: "Symlink Plugin".to_string(),
        executable: link.to_string_lossy().to_string(),
        sha256: compute_file_sha256(&target).expect("sha256 target"),
        enabled: true,
        providers: vec![],
        args: vec![],
    };
    assert!(matches!(
        verify_plugin_binary(&entry),
        Err(PluginError::ProtocolError(_))
    ));

    let host = PluginHost::default();
    let res = host.manifest(&entry).await;
    assert!(
        matches!(res, Err(PluginError::ProtocolError(_))),
        "expected ProtocolError for symlink executable, got: {res:?}"
    );
}

#[tokio::test]
async fn plugin_host_kills_background_grandchild_on_timeout() {
    let tmp = TempDir::new().expect("tempdir");
    let pid_file = tmp.path().join("grandchild.pid");
    let body = format!(
        "#!/bin/sh\nsleep 30 &\necho $! > \"{}\"\nIFS= read -r _\nsleep 30\n",
        pid_file.display()
    );
    let script = write_executable_script(&tmp, "bg-timeout.sh", &body);
    let entry = make_entry(&script);

    let host = PluginHost::new(Duration::from_millis(1000));
    let res = host.manifest(&entry).await;
    assert!(
        matches!(res, Err(PluginError::Timeout { .. })),
        "expected Timeout, got: {res:?}"
    );

    let gc_pid = wait_for_pid_file(&pid_file)
        .await
        .expect("grandchild pid file should be written before kill");
    assert_process_gone(gc_pid).await;
}

#[tokio::test]
async fn plugin_host_kills_background_grandchild_on_receiver_drop() {
    let tmp = TempDir::new().expect("tempdir");
    let pid_file = tmp.path().join("grandchild.pid");
    let body = format!(
        "#!/bin/sh\nIFS= read -r _\nsleep 30 &\necho $! > \"{}\"\nprintf '{{\"jsonrpc\":\"2.0\",\"method\":\"stream.chunk\",\"params\":{{\"type\":\"text_delta\",\"text\":\"first\"}}}}\\n'\nsleep 30\n",
        pid_file.display()
    );
    let script = write_executable_script(&tmp, "bg-stream.sh", &body);
    let entry = make_entry(&script);

    let host = PluginHost::new(Duration::from_secs(10)).with_stream_timeout(Duration::from_secs(10));
    let req = PluginChatRequest {
        provider_id: "mock-pro".to_string(),
        model: "mock-pro-1".to_string(),
        system: None,
        messages: vec![PluginChatMessage {
            role: "user".to_string(),
            content: json!("hi"),
        }],
        tools: vec![],
        stream: true,
        max_tokens: None,
        temperature: None,
        ..Default::default()
    };

    let mut rx = host
        .send_chat_stream(&entry, &req)
        .await
        .expect("start stream");
    let first = rx
        .recv()
        .await
        .expect("some")
        .expect("first chunk");
    assert_eq!(
        first,
        PluginStreamEvent::TextDelta {
            text: "first".to_string()
        }
    );
    drop(rx);

    let gc_pid = wait_for_pid_file(&pid_file)
        .await
        .expect("grandchild pid file should be written before receiver drop");
    assert_process_gone(gc_pid).await;
}

fn manifest_script(protocol_version_field: &str) -> String {
    format!(
        r#"#!/bin/sh
IFS= read -r line || exit 1
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
[ -z "$id" ] && id=1
printf '{{"jsonrpc":"2.0","id":%s,"result":{{"id":"mock-plugin","name":"Mock","version":"0.1.0"{protocol_version_field}}}}}\n' "$id"
"#
    )
}

#[tokio::test]
async fn plugin_manifest_validates_protocol_version() {
    let tmp = TempDir::new().expect("tempdir");
    let host = PluginHost::default();

    // Legacy plugin omitting protocol_version defaults to current protocol version (1).
    let default_script = write_executable_script(&tmp, "manifest-default.sh", &manifest_script(""));
    let default_entry = make_entry(&default_script);
    let manifest = host
        .manifest(&default_entry)
        .await
        .expect("default manifest");
    assert_eq!(manifest.protocol_version, PLUGIN_PROTOCOL_VERSION);

    // Version 0 is explicitly accepted for legacy compatibility.
    let zero_script = write_executable_script(
        &tmp,
        "manifest-v0.sh",
        &manifest_script(r#","protocol_version":0"#),
    );
    let zero_entry = make_entry(&zero_script);
    let manifest_v0 = host.manifest(&zero_entry).await.expect("v0 manifest");
    assert_eq!(manifest_v0.protocol_version, 0);

    // Version 1 is compatible.
    let v1_script = write_executable_script(
        &tmp,
        "manifest-v1.sh",
        &manifest_script(r#","protocol_version":1"#),
    );
    let v1_entry = make_entry(&v1_script);
    let manifest_v1 = host.manifest(&v1_entry).await.expect("v1 manifest");
    assert_eq!(manifest_v1.protocol_version, PLUGIN_PROTOCOL_VERSION);

    // Incompatible protocol version is rejected with a clear ProtocolError.
    let v2_script = write_executable_script(
        &tmp,
        "manifest-v2.sh",
        &manifest_script(r#","protocol_version":2"#),
    );
    let v2_entry = make_entry(&v2_script);
    match host.manifest(&v2_entry).await {
        Err(PluginError::ProtocolError(msg)) => {
            assert!(msg.contains("protocol_version"), "unexpected error: {msg}");
            assert!(
                msg.contains('2') && msg.contains('1'),
                "unexpected error: {msg}"
            );
        }
        other => panic!("expected ProtocolError for protocol_version 2, got: {other:?}"),
    }
}

#[tokio::test]
async fn plugin_stream_idle_timeout_fires_on_stalled_stream() {
    let tmp = TempDir::new().expect("tempdir");
    let stalled = write_executable_script(
        &tmp,
        "stream-stalled.sh",
        r#"#!/bin/sh
IFS= read -r _
printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"text_delta","text":"first"}}\n'
sleep 5
"#,
    );
    let entry = make_entry(&stalled);
    let host = PluginHost::default();
    let req = PluginChatRequest {
        provider_id: "mock-pro".to_string(),
        model: "mock-pro-1".to_string(),
        messages: vec![PluginChatMessage {
            role: "user".to_string(),
            content: json!("hi"),
        }],
        stream: true,
        ..Default::default()
    };

    let start = std::time::Instant::now();
    let mut rx = host
        .send_chat_stream_with_timeout(&entry, &req, Duration::from_millis(600))
        .await
        .expect("start stream");

    let first = rx.recv().await.expect("first frame").expect("first chunk");
    assert_eq!(
        first,
        PluginStreamEvent::TextDelta {
            text: "first".to_string(),
        }
    );

    let stalled_err = rx.recv().await.expect("timeout error frame");
    assert!(
        matches!(stalled_err, Err(PluginError::Timeout { timeout_ms }) if timeout_ms == 600),
        "expected Timeout(600ms), got: {stalled_err:?}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "idle timeout did not fire promptly: {:?}",
        start.elapsed()
    );
    assert!(rx.recv().await.is_none());
}

#[tokio::test]
async fn plugin_stream_idle_timeout_resets_when_chunks_keep_arriving() {
    let tmp = TempDir::new().expect("tempdir");
    let trickle = write_executable_script(
        &tmp,
        "stream-trickle.sh",
        r#"#!/bin/sh
IFS= read -r line || exit 1
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
[ -z "$id" ] && id=1
i=0
while [ "$i" -lt 12 ]; do
  printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"text_delta","text":"chunk_%s"}}\n' "$i"
  sleep 0.14
  i=$((i + 1))
done
printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"done","stop_reason":"stop"}}\n'
printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
"#,
    );
    let entry = make_entry(&trickle);
    let host = PluginHost::default();
    let req = PluginChatRequest {
        provider_id: "mock-pro".to_string(),
        model: "mock-pro-1".to_string(),
        messages: vec![PluginChatMessage {
            role: "user".to_string(),
            content: json!("hi"),
        }],
        stream: true,
        ..Default::default()
    };

    // Total stream duration (~1.68s) exceeds the 1000ms idle timeout, but each chunk arrives
    // well within 1000ms so the per-chunk idle timeout resets on every frame.
    let mut rx = host
        .send_chat_stream_with_timeout(&entry, &req, Duration::from_millis(1000))
        .await
        .expect("start stream");

    let mut events = Vec::new();
    while let Some(item) = rx.recv().await {
        events.push(item.expect("stream event"));
    }

    let mut expected = Vec::new();
    for i in 0..12 {
        expected.push(PluginStreamEvent::TextDelta {
            text: format!("chunk_{i}"),
        });
    }
    expected.push(PluginStreamEvent::Done {
        stop_reason: Some("stop".to_string()),
    });
    assert_eq!(events, expected);
}

#[tokio::test]
async fn persistent_worker_reuses_same_pid_and_caches_manifest() {
    let tmp = TempDir::new().expect("tempdir");
    let manifest_log = tmp.path().join("manifest_hits.log");
    let script_body = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"method":"plugin.manifest"'*)
      printf 'hit\n' >> "{log}"
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"id":"persist-plug","name":"Persistent","version":"pid-%s","providers":["mock-pro"],"supports_quota":true,"supports_login":true}}}}\n' "$id" "$$"
      ;;
    *'"method":"auth.status"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"authenticated":true,"details":"pid=%s"}}}}\n' "$id" "$$"
      ;;
    *'"method":"models.list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":[{{"id":"m1","display_name":"pid=%s"}}]}}\n' "$id" "$$"
      ;;
    *'"method":"chat.send"'*)
      printf '{{"jsonrpc":"2.0","method":"stream.chunk","params":{{"type":"text_delta","text":"pid=%s"}}}}\n' "$$"
      printf '{{"jsonrpc":"2.0","method":"stream.chunk","params":{{"type":"done","stop_reason":"stop"}}}}\n'
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      ;;
    *)
      printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32601,"message":"not found"}}}}\n' "$id"
      ;;
  esac
done
"#,
        log = manifest_log.display()
    );
    let script = write_executable_script(&tmp, "persistent-plugin.sh", &script_body);
    let mut entry = make_entry(&script);
    entry.id = "persist-plug".to_string();

    let host = PluginHost::default();

    // First manifest call spawns worker and caches manifest.
    let m1 = host.manifest(&entry).await.expect("manifest 1");
    let pid_str = m1
        .version
        .strip_prefix("pid-")
        .expect("version starts with pid-")
        .to_string();
    assert_eq!(
        fs::read_to_string(&manifest_log)
            .expect("read log")
            .lines()
            .count(),
        1
    );

    // Second manifest call hits cache (no extra RPC, no second spawn).
    let m2 = host.manifest(&entry).await.expect("manifest 2");
    assert_eq!(m2, m1);
    assert_eq!(
        fs::read_to_string(&manifest_log)
            .expect("read log")
            .lines()
            .count(),
        1
    );

    // Concurrent + sequential calls reuse the EXACT SAME PID.
    let req = PluginChatRequest {
        provider_id: "mock-pro".to_string(),
        model: "m1".to_string(),
        messages: vec![PluginChatMessage {
            role: "user".to_string(),
            content: json!("hi"),
        }],
        stream: true,
        ..Default::default()
    };
    let (status_res, models_res, chat_res) = tokio::join!(
        host.auth_status(&entry),
        host.list_models(&entry),
        host.send_chat(&entry, &req),
    );
    let status = status_res.expect("auth_status");
    let models = models_res.expect("models");
    let chat = chat_res.expect("chat");

    let expected_pid_tag = format!("pid={pid_str}");
    assert_eq!(status.details.as_deref(), Some(expected_pid_tag.as_str()));
    assert_eq!(models[0].display_name, expected_pid_tag);
    assert_eq!(
        chat,
        vec![
            PluginStreamEvent::TextDelta {
                text: expected_pid_tag.clone(),
            },
            PluginStreamEvent::Done {
                stop_reason: Some("stop".to_string()),
            },
        ]
    );

    // clear_caches forces a fresh manifest RPC while STILL reusing the same live worker PID.
    host.clear_caches().await;
    let m3 = host.manifest(&entry).await.expect("manifest 3");
    assert_eq!(m3.version, format!("pid-{pid_str}"));
    assert_eq!(
        fs::read_to_string(&manifest_log)
            .expect("read log")
            .lines()
            .count(),
        2
    );
}

#[tokio::test]
async fn persistent_worker_idle_reaper_shuts_down_and_invalidates_manifest() {
    let tmp = TempDir::new().expect("tempdir");
    let manifest_log = tmp.path().join("idle_manifest_hits.log");
    let script_body = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  printf 'hit\n' >> "{log}"
  printf '{{"jsonrpc":"2.0","id":%s,"result":{{"id":"idle-plug","name":"Idle","version":"pid-%s","providers":[]}}}}\n' "$id" "$$"
done
"#,
        log = manifest_log.display()
    );
    let script = write_executable_script(&tmp, "idle-plugin.sh", &script_body);
    let mut entry = make_entry(&script);
    entry.id = "idle-plug".to_string();

    let host = PluginHost::default().with_idle_timeout(Duration::from_millis(150));
    let m1 = host.manifest(&entry).await.expect("manifest 1");
    let pid1: u32 = m1
        .version
        .strip_prefix("pid-")
        .expect("pid prefix")
        .parse()
        .expect("numeric pid");

    // Idle reaper shuts down the idle worker cleanly.
    assert_process_gone(pid1).await;

    // Next manifest call sees cache invalidated and spawns a fresh worker with a new PID.
    let m2 = host.manifest(&entry).await.expect("manifest 2");
    let pid2: u32 = m2
        .version
        .strip_prefix("pid-")
        .expect("pid prefix")
        .parse()
        .expect("numeric pid");
    assert_ne!(pid1, pid2, "expected fresh worker PID after idle reap");
    assert_eq!(
        fs::read_to_string(&manifest_log)
            .expect("read log")
            .lines()
            .count(),
        2
    );
}

#[tokio::test]
async fn single_shot_plugin_auto_respawns_across_multiple_calls() {
    let tmp = TempDir::new().expect("tempdir");
    let single_shot = write_executable_script(
        &tmp,
        "single-shot.sh",
        r#"#!/bin/sh
IFS= read -r line || exit 1
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
[ -z "$id" ] && id=1
case "$line" in
  *'"method":"auth.status"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"authenticated":true,"details":"pid=%s"}}\n' "$id" "$$"
    ;;
  *'"method":"chat.send"'*)
    printf '{"jsonrpc":"2.0","method":"stream.chunk","params":{"type":"text_delta","text":"one-shot-%s"}}\n' "$$"
    printf '{"jsonrpc":"2.0","id":%s,"result":{"stop_reason":"stop"}}\n' "$id"
    ;;
  *)
    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"not found"}}\n' "$id"
    ;;
esac
"#,
    );
    let entry = make_entry(&single_shot);
    let host = PluginHost::default();

    let s1 = host.auth_status(&entry).await.expect("status 1");
    let s2 = host.auth_status(&entry).await.expect("status 2");
    let s3 = host.auth_status(&entry).await.expect("status 3");
    assert_ne!(s1.details, s2.details);
    assert_ne!(s2.details, s3.details);

    let req = PluginChatRequest {
        provider_id: "mock-pro".to_string(),
        model: "m1".to_string(),
        messages: vec![PluginChatMessage {
            role: "user".to_string(),
            content: json!("hi"),
        }],
        stream: true,
        ..Default::default()
    };
    let c1 = host.send_chat(&entry, &req).await.expect("chat 1");
    let c2 = host.send_chat(&entry, &req).await.expect("chat 2");
    assert_eq!(c1.len(), 2);
    assert_eq!(c2.len(), 2);
    assert_ne!(c1[0], c2[0]);
}

#[tokio::test]
async fn sha256sums_full_tree_verification_passes_and_fails_closed() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("tempdir");
    let lib_dir = tmp.path().join("lib");
    fs::create_dir_all(&lib_dir).expect("mkdir lib");

    let index_path = write_executable_script(&tmp, "index.mjs", mock_plugin_script());
    let helper_path = lib_dir.join("helper.mjs");
    fs::write(&helper_path, "export const v = 1;\n").expect("write helper");

    let index_sha = compute_file_sha256(&index_path).expect("sha index");
    let helper_sha = compute_file_sha256(&helper_path).expect("sha helper");

    let sums_path = tmp.path().join("SHA256SUMS");
    let valid_sums = format!(
        "# plugin tree checksums\n\n{index_sha}  index.mjs\n{helper_sha}  lib/helper.mjs\n"
    );
    fs::write(&sums_path, &valid_sums).expect("write SHA256SUMS");

    let entry = PluginEntry {
        id: "tree-plugin".to_string(),
        name: "Tree Plugin".to_string(),
        executable: index_path.to_string_lossy().to_string(),
        sha256: index_sha.clone(),
        enabled: true,
        providers: vec!["mock-pro".to_string()],
        args: vec![],
    };

    // 1. All files match SHA256SUMS -> passes both verify_plugin_binary and PluginHost.
    assert!(verify_plugin_binary(&entry).is_ok());
    let host = PluginHost::default();
    let manifest = host.manifest(&entry).await.expect("manifest with SHA256SUMS");
    assert_eq!(manifest.id, "mock-plugin");

    // 2. Tamper sibling lib/helper.mjs while index.mjs STILL matches entry.sha256 -> FAILS CLOSED!
    fs::write(&helper_path, "export const v = 999; // tampered\n").expect("tamper helper");
    assert!(
        matches!(
            verify_plugin_binary(&entry),
            Err(PluginError::ChecksumMismatch { .. })
        ),
        "expected ChecksumMismatch when lib/helper.mjs is tampered"
    );
    let fresh_host = PluginHost::default();
    assert!(
        matches!(
            fresh_host.manifest(&entry).await,
            Err(PluginError::ChecksumMismatch { .. })
        ),
        "PluginHost must fail closed when sibling file is tampered"
    );

    // Restore helper.mjs for path traversal / symlink checks.
    fs::write(&helper_path, "export const v = 1;\n").expect("restore helper");
    assert!(verify_plugin_binary(&entry).is_ok());

    // 3. Reject `../` traversal in SHA256SUMS.
    let outside = tmp.path().parent().expect("parent").join("outside.txt");
    let _ = outside; // path never needs to exist; traversal must be rejected before I/O.
    fs::write(
        &sums_path,
        format!("{index_sha}  index.mjs\n{helper_sha}  ../outside.txt\n"),
    )
    .expect("write traversal sums");
    assert!(matches!(
        verify_plugin_binary(&entry),
        Err(PluginError::ProtocolError(_))
    ));

    // 4. Reject absolute paths and backslashes in SHA256SUMS.
    fs::write(
        &sums_path,
        format!("{index_sha}  index.mjs\n{helper_sha}  /etc/hosts\n"),
    )
    .expect("write abs sums");
    assert!(matches!(
        verify_plugin_binary(&entry),
        Err(PluginError::ProtocolError(_))
    ));

    fs::write(
        &sums_path,
        format!("{index_sha}  index.mjs\n{helper_sha}  lib\\helper.mjs\n"),
    )
    .expect("write backslash sums");
    assert!(matches!(
        verify_plugin_binary(&entry),
        Err(PluginError::ProtocolError(_))
    ));

    // 5. Reject SHA256SUMS that omits the executable filename.
    fs::write(&sums_path, format!("{helper_sha}  lib/helper.mjs\n"))
        .expect("write missing exe sums");
    assert!(matches!(
        verify_plugin_binary(&entry),
        Err(PluginError::ChecksumMismatch { .. })
    ));

    // 6. Reject symlinked target listed in SHA256SUMS.
    fs::write(&sums_path, &valid_sums).expect("restore sums");
    let real_other = tmp.path().join("other.mjs");
    fs::write(&real_other, "export const v = 1;\n").expect("write other");
    fs::remove_file(&helper_path).expect("rm helper");
    symlink(&real_other, &helper_path).expect("symlink helper");
    assert!(matches!(
        verify_plugin_binary(&entry),
        Err(PluginError::ProtocolError(_))
    ));
}

#[tokio::test]
async fn plugin_host_forwards_pica_home_env_var() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_executable_script(
        &tmp,
        "pica-home-plugin.sh",
        r#"#!/bin/sh
IFS= read -r line || exit 1
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
[ -z "$id" ] && id=1
printf '{"jsonrpc":"2.0","id":%s,"result":{"authenticated":true,"details":"pica_home=%s;vault=%s"}}\n' "$id" "${PICA_HOME:-UNSET}" "${PICA_VAULT_PASSPHRASE:-UNSET}"
"#,
    );
    let entry = make_entry(&script);

    let custom_home = tmp.path().join("custom-pica-home");
    std::env::set_var("PICA_HOME", &custom_home);
    std::env::set_var("PICA_VAULT_PASSPHRASE", "never-forward-this");

    let host = PluginHost::default();
    let status = host.auth_status(&entry).await.expect("auth_status");
    let details = status.details.expect("details");

    assert!(
        details.contains(&format!("pica_home={}", custom_home.display())),
        "expected PICA_HOME to be forwarded to child, got: {details}"
    );
    assert!(
        details.contains("vault=UNSET"),
        "expected PICA_VAULT_PASSPHRASE to remain stripped, got: {details}"
    );
}

#[tokio::test]
async fn chat_send_malformed_result_events_returns_protocol_error() {
    let tmp = TempDir::new().expect("tempdir");
    let bad_events_script = write_executable_script(
        &tmp,
        "bad-events.sh",
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"model":"not-array"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"events":"not-an-array"}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"events":[{"type":"bogus_event"}]}}\n' "$id"
      ;;
  esac
done
"#,
    );
    let entry = make_entry(&bad_events_script);
    let host = PluginHost::default();

    let req1 = PluginChatRequest {
        provider_id: "mock-pro".to_string(),
        model: "not-array".to_string(),
        messages: vec![PluginChatMessage {
            role: "user".to_string(),
            content: json!("hi"),
        }],
        stream: true,
        ..Default::default()
    };
    match host.send_chat(&entry, &req1).await {
        Err(PluginError::ProtocolError(msg)) => {
            assert!(
                msg.contains("invalid chat.send result.events"),
                "unexpected error message: {msg}"
            );
        }
        other => panic!("expected ProtocolError for non-array result.events, got: {other:?}"),
    }

    let req2 = PluginChatRequest {
        provider_id: "mock-pro".to_string(),
        model: "bad-element".to_string(),
        messages: vec![PluginChatMessage {
            role: "user".to_string(),
            content: json!("hi"),
        }],
        stream: true,
        ..Default::default()
    };
    match host.send_chat(&entry, &req2).await {
        Err(PluginError::ProtocolError(msg)) => {
            assert!(
                msg.contains("invalid chat.send result.events"),
                "unexpected error message: {msg}"
            );
        }
        other => panic!("expected ProtocolError for malformed event item, got: {other:?}"),
    }
}

fn sample_http_fetch_req(model: &str) -> PluginHttpFetchRequest {
    PluginHttpFetchRequest {
        provider_id: "opencode-bridge".to_string(),
        model: model.to_string(),
        method: "POST".to_string(),
        url: "https://plugin.local/v1/messages".to_string(),
        headers: BTreeMap::from([("content-type".to_string(), "application/json".to_string())]),
        body_base64: base64::engine::general_purpose::STANDARD.encode(br#"{"hello":"world"}"#),
        stream: true,
        timeout_ms: Some(5_000),
    }
}

#[tokio::test]
async fn http_fetch_manifest_flag_and_streaming_roundtrip_with_idle_reset() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_executable_script(
        &tmp,
        "http-fetch-stream.sh",
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"method":"plugin.manifest"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"http-plug","name":"HTTP Plugin","version":"0.1.0","providers":["opencode-bridge"],"supports_quota":false,"supports_login":true,"supports_http_fetch":true}}\n' "$id"
      ;;
    *'"method":"http.fetch"'*)
      printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":200,"headers":{"content-type":"text/event-stream","x-ratelimit-remaining-requests":"42"}}}\n'
      i=0
      while [ "$i" -lt 8 ]; do
        b64=$(printf 'chunk_%s\n' "$i" | base64 | tr -d '\n')
        printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"body_chunk","data_base64":"%s"}}\n' "$b64"
        sleep 0.14
        i=$((i + 1))
      done
      printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"end"}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"not found"}}\n' "$id"
      ;;
  esac
done
"#,
    );
    let mut entry = make_entry(&script);
    entry.id = "http-plug".to_string();

    let host = PluginHost::default();
    let manifest = host.manifest(&entry).await.expect("manifest");
    assert!(manifest.supports_http_fetch);

    // Total stream (~1.12s) exceeds 750ms idle timeout, but each chunk arrives well within 750ms.
    let mut rx = host
        .http_fetch_stream_with_timeout(
            &entry,
            &sample_http_fetch_req("claude-sonnet"),
            Duration::from_millis(750),
        )
        .await
        .expect("start http.fetch");

    let mut events = Vec::new();
    while let Some(item) = rx.recv().await {
        events.push(item.expect("http stream event"));
    }

    assert_eq!(events.len(), 10);
    assert_eq!(
        events[0],
        PluginHttpStreamEvent::Head {
            status: 200,
            headers: BTreeMap::from([
                ("content-type".to_string(), "text/event-stream".to_string()),
                (
                    "x-ratelimit-remaining-requests".to_string(),
                    "42".to_string()
                ),
            ]),
        }
    );
    for (idx, ev) in events[1..9].iter().enumerate() {
        let PluginHttpStreamEvent::BodyChunk { data_base64 } = ev else {
            panic!("expected BodyChunk at index {idx}, got: {ev:?}");
        };
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(data_base64)
            .expect("valid base64");
        assert_eq!(String::from_utf8(decoded).unwrap(), format!("chunk_{idx}\n"));
    }
    assert_eq!(events[9], PluginHttpStreamEvent::End);
}

#[tokio::test]
async fn http_fetch_concurrent_streams_isolate_workers_and_drop_kills_grandchild() {
    let tmp = TempDir::new().expect("tempdir");
    let pid_file = tmp.path().join("http_gc.pid");
    let body = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"model":"hang-and-drop"'*)
      sleep 30 &
      echo $! > "{pid}"
      printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"head","status":200,"headers":{{}}}}}}\n'
      sleep 30
      ;;
    *)
      b64=$(printf 'pid=%s' "$$" | base64 | tr -d '\n')
      printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"head","status":200,"headers":{{"x-worker-pid":"%s"}}}}}}\n' "$$"
      sleep 0.2
      printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"body_chunk","data_base64":"%s"}}}}\n' "$b64"
      printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"end"}}}}\n'
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      ;;
  esac
done
"#,
        pid = pid_file.display()
    );
    let script = write_executable_script(&tmp, "http-concurrent.sh", &body);
    let mut entry = make_entry(&script);
    entry.id = "http-concurrent".to_string();

    let host = PluginHost::new(Duration::from_secs(10)).with_stream_timeout(Duration::from_secs(10));

    // Launch two overlapping http.fetch streams; they must isolate onto distinct worker PIDs
    // without interleaving `http.chunk` frames.
    let mut rx1 = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("m1"))
        .await
        .expect("stream 1");
    let mut rx2 = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("m2"))
        .await
        .expect("stream 2");

    let head1 = rx1.recv().await.unwrap().unwrap();
    let head2 = rx2.recv().await.unwrap().unwrap();
    let pid1 = match head1 {
        PluginHttpStreamEvent::Head { headers, .. } => headers["x-worker-pid"].clone(),
        other => panic!("expected Head, got {other:?}"),
    };
    let pid2 = match head2 {
        PluginHttpStreamEvent::Head { headers, .. } => headers["x-worker-pid"].clone(),
        other => panic!("expected Head, got {other:?}"),
    };
    assert_ne!(pid1, pid2, "overlapping http.fetch streams must use isolated workers");

    let body1 = rx1.recv().await.unwrap().unwrap();
    let body2 = rx2.recv().await.unwrap().unwrap();
    assert_eq!(
        body1,
        PluginHttpStreamEvent::BodyChunk {
            data_base64: base64::engine::general_purpose::STANDARD.encode(format!("pid={pid1}")),
        }
    );
    assert_eq!(
        body2,
        PluginHttpStreamEvent::BodyChunk {
            data_base64: base64::engine::general_purpose::STANDARD.encode(format!("pid={pid2}")),
        }
    );
    assert_eq!(rx1.recv().await.unwrap().unwrap(), PluginHttpStreamEvent::End);
    assert_eq!(rx2.recv().await.unwrap().unwrap(), PluginHttpStreamEvent::End);

    // Early receiver drop terminates the worker and its background grandchild process group.
    let mut rx_drop = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("hang-and-drop"))
        .await
        .expect("hang stream");
    let first = rx_drop.recv().await.unwrap().unwrap();
    assert!(matches!(first, PluginHttpStreamEvent::Head { status: 200, .. }));
    drop(rx_drop);

    let gc_pid = wait_for_pid_file(&pid_file)
        .await
        .expect("grandchild pid should be recorded");
    assert_process_gone(gc_pid).await;
}

#[tokio::test]
async fn http_fetch_unary_fallback_and_error_events() {
    let tmp = TempDir::new().expect("tempdir");
    let body_b64 = base64::engine::general_purpose::STANDARD.encode(br#"{"id":"msg_1"}"#);
    let script_body = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"model":"unary-body"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"status":201,"headers":{{"content-type":"application/json"}},"body_base64":"{body_b64}"}}}}\n' "$id"
      ;;
    *'"model":"unary-empty"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"status":204,"headers":{{}}}}}}\n' "$id"
      ;;
    *'"model":"early-error"'*)
      printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"error","message":"ssrf blocked","status_code":400}}}}\n'
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":false}}}}\n' "$id"
      ;;
    *)
      printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32601,"message":"not found"}}}}\n' "$id"
      ;;
  esac
done
"#
    );
    let script = write_executable_script(&tmp, "http-unary.sh", &script_body);
    let entry = make_entry(&script);
    let host = PluginHost::default();

    // 1. Unary with non-empty body normalizes to Head -> BodyChunk -> End.
    let mut rx = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("unary-body"))
        .await
        .expect("unary body");
    let mut evs = Vec::new();
    while let Some(item) = rx.recv().await {
        evs.push(item.expect("event"));
    }
    assert_eq!(
        evs,
        vec![
            PluginHttpStreamEvent::Head {
                status: 201,
                headers: BTreeMap::from([("content-type".to_string(), "application/json".to_string())]),
            },
            PluginHttpStreamEvent::BodyChunk {
                data_base64: body_b64,
            },
            PluginHttpStreamEvent::End,
        ]
    );

    // 2. Unary with empty body normalizes to Head -> End (no empty BodyChunk).
    let mut rx_empty = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("unary-empty"))
        .await
        .expect("unary empty");
    let mut evs_empty = Vec::new();
    while let Some(item) = rx_empty.recv().await {
        evs_empty.push(item.expect("event"));
    }
    assert_eq!(
        evs_empty,
        vec![
            PluginHttpStreamEvent::Head {
                status: 204,
                headers: BTreeMap::new(),
            },
            PluginHttpStreamEvent::End,
        ]
    );

    // 3. Error event before Head is allowed and forwarded cleanly.
    let mut rx_err = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("early-error"))
        .await
        .expect("early error");
    let err_ev = rx_err.recv().await.unwrap().expect("error event");
    assert_eq!(
        err_ev,
        PluginHttpStreamEvent::Error {
            message: "ssrf blocked".to_string(),
            status_code: Some(400),
        }
    );
    assert!(rx_err.recv().await.is_none());
}

#[tokio::test]
async fn http_fetch_rejects_out_of_order_frames_invalid_base64_and_oversized_payloads() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_executable_script(
        &tmp,
        "http-bad-frames.sh",
        r#"#!/bin/sh
IFS= read -r line || exit 1
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
[ -z "$id" ] && id=1
case "$line" in
  *'"model":"body-before-head"'*)
    printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"body_chunk","data_base64":"aGk="}}\n'
    printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
    ;;
  *'"model":"end-before-head"'*)
    printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"end"}}\n'
    printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
    ;;
  *'"model":"duplicate-head"'*)
    printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":200,"headers":{}}}\n'
    printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":200,"headers":{}}}\n'
    printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
    ;;
  *'"model":"eof-without-head"'*)
    exit 0
    ;;
  *'"model":"ok-without-head"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
    ;;
  *'"model":"bad-b64-chunk"'*)
    printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":200,"headers":{}}}\n'
    printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"body_chunk","data_base64":"not!valid!base64"}}\n'
    printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
    ;;
  *'"model":"bad-b64-unary"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"status":200,"headers":{},"body_base64":"%%%"}}\n' "$id"
    ;;
  *'"model":"body-after-end"'*)
    printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":200,"headers":{}}}\n'
    printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"end"}}\n'
    printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"body_chunk","data_base64":"aGk="}}\n'
    printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
    ;;
esac
"#,
    );
    let entry = make_entry(&script);
    let host = PluginHost::default();

    for model in [
        "body-before-head",
        "end-before-head",
        "eof-without-head",
        "ok-without-head",
        "bad-b64-unary",
    ] {
        let mut rx = host
            .http_fetch_stream(&entry, &sample_http_fetch_req(model))
            .await
            .expect("start stream");
        let first = rx.recv().await.expect("error item");
        assert!(
            matches!(first, Err(PluginError::ProtocolError(_))),
            "expected ProtocolError for case '{model}', got: {first:?}"
        );
    }

    // duplicate-head fails on second frame after Head.
    {
        let mut rx = host
            .http_fetch_stream(&entry, &sample_http_fetch_req("duplicate-head"))
            .await
            .expect("start duplicate-head");
        assert!(matches!(
            rx.recv().await.unwrap(),
            Ok(PluginHttpStreamEvent::Head { status: 200, .. })
        ));
        assert!(matches!(
            rx.recv().await.unwrap(),
            Err(PluginError::ProtocolError(_))
        ));
    }

    // bad-b64-chunk fails on BodyChunk after Head.
    {
        let mut rx = host
            .http_fetch_stream(&entry, &sample_http_fetch_req("bad-b64-chunk"))
            .await
            .expect("start bad-b64-chunk");
        assert!(matches!(
            rx.recv().await.unwrap(),
            Ok(PluginHttpStreamEvent::Head { status: 200, .. })
        ));
        assert!(matches!(
            rx.recv().await.unwrap(),
            Err(PluginError::ProtocolError(_))
        ));
    }

    // body-after-end fails on BodyChunk after End.
    {
        let mut rx = host
            .http_fetch_stream(&entry, &sample_http_fetch_req("body-after-end"))
            .await
            .expect("start body-after-end");
        assert!(matches!(
            rx.recv().await.unwrap(),
            Ok(PluginHttpStreamEvent::Head { status: 200, .. })
        ));
        assert_eq!(rx.recv().await.unwrap().unwrap(), PluginHttpStreamEvent::End);
        assert!(matches!(
            rx.recv().await.unwrap(),
            Err(PluginError::ProtocolError(_))
        ));
    }

    // Request with invalid base64 or oversized body_base64 (> 16 MiB) is rejected before spawn.
    let mut invalid_req = sample_http_fetch_req("valid");
    invalid_req.body_base64 = "not!base64".to_string();
    assert!(matches!(
        host.http_fetch_stream(&entry, &invalid_req).await,
        Err(PluginError::ProtocolError(_))
    ));

    let mut oversized_req = sample_http_fetch_req("valid");
    oversized_req.body_base64 = "A".repeat(16 * 1024 * 1024 + 4);
    assert!(matches!(
        host.http_fetch_stream(&entry, &oversized_req).await,
        Err(PluginError::ProtocolError(_))
    ));
}

#[tokio::test]
async fn http_fetch_drop_receiver_after_end_keeps_pooled_worker_alive_and_reused() {
    let tmp = TempDir::new().expect("tempdir");
    let manifest_log = tmp.path().join("http_manifest_hits.log");
    let script_body = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"method":"plugin.manifest"'*)
      printf 'hit\n' >> "{log}"
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"id":"http-reuse-plug","name":"HTTP Reuse","version":"pid-%s","providers":["opencode-bridge"],"supports_http_fetch":true}}}}\n' "$id" "$$"
      ;;
    *'"method":"http.fetch"'*)
      case "$line" in
        *'"model":"delayed-final"'*)
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"head","status":200,"headers":{{"x-worker-pid":"%s"}}}}}}\n' "$$"
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"body_chunk","data_base64":"aGk="}}}}\n'
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"end"}}}}\n'
          sleep 0.12
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
          ;;
        *'"model":"delayed-error"'*)
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"error","message":"upstream 429","status_code":429}}}}\n'
          sleep 0.08
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":false}}}}\n' "$id"
          ;;
        *)
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"head","status":200,"headers":{{"x-worker-pid":"%s"}}}}}}\n' "$$"
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"body_chunk","data_base64":"b2s="}}}}\n'
          printf '{{"jsonrpc":"2.0","method":"http.chunk","params":{{"type":"end"}}}}\n'
          printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
          ;;
      esac
      ;;
    *)
      printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32601,"message":"not found"}}}}\n' "$id"
      ;;
  esac
done
"#,
        log = manifest_log.display()
    );
    let script = write_executable_script(&tmp, "http-reuse.sh", &script_body);
    let mut entry = make_entry(&script);
    entry.id = "http-reuse-plug".to_string();

    let host = PluginHost::new(Duration::from_secs(5)).with_stream_timeout(Duration::from_secs(5));

    // Initial manifest probe spawns the pooled worker.
    let manifest1 = host.manifest(&entry).await.expect("manifest 1");
    let pooled_pid = manifest1
        .version
        .strip_prefix("pid-")
        .expect("pid prefix")
        .to_string();
    assert_eq!(
        fs::read_to_string(&manifest_log)
            .expect("read manifest log")
            .lines()
            .count(),
        1
    );

    // 1. Stream End, then drop rx IMMEDIATELY before delayed FinalResponse arrives.
    let mut rx1 = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("delayed-final"))
        .await
        .expect("stream 1");
    match rx1.recv().await.unwrap().unwrap() {
        PluginHttpStreamEvent::Head { headers, .. } => {
            assert_eq!(headers["x-worker-pid"], pooled_pid);
        }
        other => panic!("expected Head, got {other:?}"),
    }
    assert!(matches!(
        rx1.recv().await.unwrap().unwrap(),
        PluginHttpStreamEvent::BodyChunk { .. }
    ));
    assert_eq!(
        rx1.recv().await.unwrap().unwrap(),
        PluginHttpStreamEvent::End
    );
    drop(rx1);

    // 2. Immediately issue an overlapping request while stream 1 is still draining FinalResponse:
    //    must isolate onto a separate worker without terminating stream 1's pooled worker.
    let mut rx2 = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("fast"))
        .await
        .expect("stream 2");
    let pid2 = match rx2.recv().await.unwrap().unwrap() {
        PluginHttpStreamEvent::Head { headers, .. } => headers["x-worker-pid"].clone(),
        other => panic!("expected Head on stream 2, got {other:?}"),
    };
    assert_ne!(pid2, pooled_pid);
    while let Some(item) = rx2.recv().await {
        item.expect("stream 2 event");
    }

    // Wait past stream 1's 120ms FinalResponse delay so active_stream_id is cleared.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 3. Next http.fetch MUST reuse the exact same pooled worker PID and keep manifest cached.
    let mut rx3 = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("fast"))
        .await
        .expect("stream 3");
    match rx3.recv().await.unwrap().unwrap() {
        PluginHttpStreamEvent::Head { headers, .. } => {
            assert_eq!(
                headers["x-worker-pid"], pooled_pid,
                "pooled worker should stay alive and be reused after dropping rx on End"
            );
        }
        other => panic!("expected Head on stream 3, got {other:?}"),
    }
    while let Some(item) = rx3.recv().await {
        item.expect("stream 3 event");
    }

    // 4. Same check when dropping rx immediately after PluginHttpStreamEvent::Error.
    let mut rx4 = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("delayed-error"))
        .await
        .expect("stream 4");
    assert!(matches!(
        rx4.recv().await.unwrap().unwrap(),
        PluginHttpStreamEvent::Error {
            status_code: Some(429),
            ..
        }
    ));
    drop(rx4);
    tokio::time::sleep(Duration::from_millis(160)).await;

    let mut rx5 = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("fast"))
        .await
        .expect("stream 5");
    match rx5.recv().await.unwrap().unwrap() {
        PluginHttpStreamEvent::Head { headers, .. } => {
            assert_eq!(
                headers["x-worker-pid"], pooled_pid,
                "pooled worker should stay alive and be reused after dropping rx on Error"
            );
        }
        other => panic!("expected Head on stream 5, got {other:?}"),
    }
    while let Some(item) = rx5.recv().await {
        item.expect("stream 5 event");
    }

    // Cached manifest was never invalidated or re-probed.
    let manifest2 = host.manifest(&entry).await.expect("manifest 2");
    assert_eq!(manifest2.version, manifest1.version);
    assert_eq!(
        fs::read_to_string(&manifest_log)
            .expect("read manifest log")
            .lines()
            .count(),
        1
    );
}

#[tokio::test]
async fn http_fetch_rejects_invalid_http_status_and_evicts_broken_worker() {
    let tmp = TempDir::new().expect("tempdir");
    let script = write_executable_script(
        &tmp,
        "http-bad-status.sh",
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"model":"head-status-0"'*)
      printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":0,"headers":{}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      ;;
    *'"model":"head-status-99"'*)
      printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":99,"headers":{}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      ;;
    *'"model":"head-status-600"'*)
      printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":600,"headers":{}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      ;;
    *'"model":"head-status-9999"'*)
      printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":9999,"headers":{}}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      ;;
    *'"model":"unary-status-0"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"status":0,"headers":{},"body_base64":""}}\n' "$id"
      ;;
    *'"model":"unary-status-9999"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"status":9999,"headers":{},"body_base64":""}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"head","status":200,"headers":{"x-worker-pid":"%s"}}}\n' "$$"
      printf '{"jsonrpc":"2.0","method":"http.chunk","params":{"type":"end"}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      ;;
  esac
done
"#,
    );
    let mut entry = make_entry(&script);
    entry.id = "http-bad-status".to_string();
    let host = PluginHost::default();

    // Establish a healthy pooled worker and record its PID.
    let mut ok_rx1 = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("ok"))
        .await
        .expect("initial ok stream");
    let pid1 = match ok_rx1.recv().await.unwrap().unwrap() {
        PluginHttpStreamEvent::Head { headers, .. } => headers["x-worker-pid"].clone(),
        other => panic!("expected Head, got {other:?}"),
    };
    assert_eq!(ok_rx1.recv().await.unwrap().unwrap(), PluginHttpStreamEvent::End);
    assert!(ok_rx1.recv().await.is_none());

    // Invalid unary status must return ProtocolError AND evict the broken persistent worker.
    let mut bad_unary_rx = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("unary-status-0"))
        .await
        .expect("start unary-status-0");
    match bad_unary_rx.recv().await.expect("error frame") {
        Err(PluginError::ProtocolError(msg)) => {
            assert!(msg.contains("invalid HTTP status 0"), "unexpected msg: {msg}");
        }
        other => panic!("expected ProtocolError for unary status 0, got: {other:?}"),
    }

    // Subsequent valid call must spawn a fresh worker PID because the broken one was evicted.
    let mut ok_rx2 = host
        .http_fetch_stream(&entry, &sample_http_fetch_req("ok"))
        .await
        .expect("post-eviction ok stream");
    let pid2 = match ok_rx2.recv().await.unwrap().unwrap() {
        PluginHttpStreamEvent::Head { headers, .. } => headers["x-worker-pid"].clone(),
        other => panic!("expected Head, got {other:?}"),
    };
    assert_ne!(
        pid1, pid2,
        "broken pooled worker returning invalid unary status must be evicted"
    );
    assert_eq!(ok_rx2.recv().await.unwrap().unwrap(), PluginHttpStreamEvent::End);

    // Every out-of-range streamed Head and unary status is rejected as ProtocolError.
    for model in [
        "head-status-0",
        "head-status-99",
        "head-status-600",
        "head-status-9999",
        "unary-status-9999",
    ] {
        let mut rx = host
            .http_fetch_stream(&entry, &sample_http_fetch_req(model))
            .await
            .expect("start stream");
        let frame = rx.recv().await.expect("error frame");
        assert!(
            matches!(frame, Err(PluginError::ProtocolError(ref m)) if m.contains("invalid HTTP status")),
            "expected invalid HTTP status ProtocolError for '{model}', got: {frame:?}"
        );
    }
}
