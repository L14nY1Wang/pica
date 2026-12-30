use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pica_core::{
    AppConfig, AppPaths, EncryptedFileVault, QuotaSignal, SecretStore, UsageDb, UsageRecord,
};
use serde_json::Value;
use tempfile::TempDir;

struct CliSandbox {
    _tmp: TempDir,
    home: PathBuf,
    pica_home: PathBuf,
    local_sessions_home: PathBuf,
}

impl CliSandbox {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path().join("home");
        let pica_home = tmp.path().join("pica-home");
        let local_sessions_home = tmp.path().join("local-sessions-home");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&local_sessions_home).expect("local sessions home");
        Self {
            _tmp: tmp,
            home,
            pica_home,
            local_sessions_home,
        }
    }

    fn config_path(&self) -> PathBuf {
        self.pica_home.join("config.json")
    }

    fn read_config(&self) -> AppConfig {
        AppConfig::load(&pica_core::AppPaths::from_root(&self.pica_home)).expect("load config")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with_stdin(args, None, &[])
    }

    fn run_with_stdin(&self, args: &[&str], stdin_data: Option<&str>, extra_env: &[(&str, &str)]) -> Output {
        use std::io::Write as _;
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pica"));
        cmd.args(args)
            .env("PICA_HOME", &self.pica_home)
            .env("HOME", &self.home)
            .env("PICA_LOCAL_SESSIONS_HOME", &self.local_sessions_home)
            .env("PICA_VAULT_ONLY", "1")
            .env("PICA_LOG", "error")
            .env_remove("PICA_VAULT_PASSPHRASE")
            .env_remove("OPENAI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .stdin(if stdin_data.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn pica");
        if let Some(data) = stdin_data {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(data.as_bytes());
            }
        }
        child.wait_with_output().expect("wait pica")
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "command {:?} failed (code {:?})\nstdout: {}\nstderr: {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn run_ok_with_stdin(&self, args: &[&str], stdin_data: &str) -> String {
        let out = self.run_with_stdin(args, Some(stdin_data), &[]);
        assert!(
            out.status.success(),
            "command {:?} failed\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn spawn_pica(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Child {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pica"));
        cmd.args(args)
            .env("PICA_HOME", &self.pica_home)
            .env("HOME", &self.home)
            .env("PICA_LOCAL_SESSIONS_HOME", &self.local_sessions_home)
            .env("PICA_VAULT_ONLY", "1")
            .env("PICA_LOG", "error")
            .env_remove("PICA_VAULT_PASSPHRASE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.spawn().expect("spawn pica")
    }

    fn open_vault(&self) -> EncryptedFileVault {
        EncryptedFileVault::open_with_keyfile(
            self.pica_home.join("vault.enc"),
            self.pica_home.join("vault.key"),
        )
        .expect("open vault")
    }

    fn write_config(&self, mutate: impl FnOnce(&mut AppConfig)) -> AppPaths {
        let paths = AppPaths::from_root(&self.pica_home);
        paths.ensure_dirs().expect("ensure dirs");
        let mut cfg = AppConfig::load(&paths).unwrap_or_else(|_| AppConfig::default());
        mutate(&mut cfg);
        cfg.save(&paths).expect("save config");
        paths
    }
}

struct MockServer {
    url: String,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn start_http_mock(body: &'static str) -> MockServer {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().expect("mock addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        while !stop_clone.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let payload = if req.starts_with("GET /api/health ") {
                        r#"{"ok":true,"version":"0.1.0","auth_required":true}"#
                    } else {
                        body
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    MockServer {
        url: format!("http://127.0.0.1:{}", addr.port()),
        addr,
        stop,
        handle: Some(handle),
    }
}

struct RecordingMock {
    server: MockServer,
    requests: Arc<Mutex<Vec<String>>>,
}

impl RecordingMock {
    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("lock recording mock").clone()
    }
}

fn start_recording_http_mock(response: String) -> RecordingMock {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind recording mock");
    let addr = listener.local_addr().expect("recording mock addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_clone = Arc::clone(&requests);
    let handle = std::thread::spawn(move || {
        while !stop_clone.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    if let Ok(mut list) = requests_clone.lock() {
                        list.push(req);
                    }
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    RecordingMock {
        server: MockServer {
            url: format!("http://127.0.0.1:{}", addr.port()),
            addr,
            stop,
            handle: Some(handle),
        },
        requests,
    }
}

async fn probe_health(port: u16) -> bool {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(400))
        .build()
        .expect("client");
    let url = format!("http://127.0.0.1:{port}/api/health");
    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => resp
            .json::<Value>()
            .await
            .map(|v| v["ok"].as_bool() == Some(true))
            .unwrap_or(false),
        _ => false,
    }
}

async fn wait_for_health(port: u16) -> bool {
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if probe_health(port).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn reserve_free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind free port");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    port
}

fn write_executable(path: &Path, content: &str) {
    std::fs::write(path, content).expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod 755");
    }
}

fn extract_output_value(output: &str, key: &str) -> String {
    output
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix(key)
                .and_then(|rest| rest.strip_prefix(':'))
                .map(|v| v.trim().to_string())
        })
        .unwrap_or_else(|| panic!("missing '{key}:' line in output:\n{output}"))
}

fn find_line_starting_with<'a>(output: &'a str, prefix: &str) -> &'a str {
    output
        .lines()
        .find(|line| line.trim_start().starts_with(prefix))
        .unwrap_or_else(|| panic!("missing line starting with '{prefix}' in output:\n{output}"))
}

fn sandbox_with_closed_port() -> CliSandbox {
    let sandbox = CliSandbox::new();
    sandbox.write_config(|cfg| {
        cfg.gateway.host = "127.0.0.1".to_string();
        cfg.gateway.port = reserve_free_port();
    });
    sandbox
}

#[tokio::test]
async fn provider_group_and_secret_isolation_end_to_end() {
    let sandbox = CliSandbox::new();
    let mock = start_http_mock(r#"{"object":"list","data":[{"id":"gpt-4o"},{"id":"gpt-4o-mini"}]}"#);
    let mock_url = &mock.url;

    // Built-in presets list 12 providers.
    let presets_out = sandbox.run_ok(&["provider", "presets"]);
    for expected in ["openai", "anthropic", "gemini", "deepseek", "ollama", "lmstudio"] {
        assert!(presets_out.contains(expected), "presets missing {expected}: {presets_out}");
    }

    // Add preset provider with raw key: key must go ONLY to secret vault, never config.json.
    let raw_key = "{{SECRET_ay7omlac}}";
    sandbox.run_ok(&[
        "provider",
        "add",
        "openai",
        "--base-url",
        &format!("{mock_url}/v1"),
        "--key",
        raw_key,
    ]);

    let config_raw = std::fs::read_to_string(sandbox.config_path()).expect("read config");
    assert!(config_raw.contains("provider:openai:default"));
    assert!(!config_raw.contains(raw_key), "raw API key leaked into config.json");

    let vault = sandbox.open_vault();
    let stored = vault
        .get("provider:openai:default")
        .expect("vault get")
        .expect("stored secret");
    assert_eq!(stored.as_str(), raw_key);

    let ls_out = sandbox.run_ok(&["provider", "ls"]);
    assert!(ls_out.contains("openai"), "ls: {ls_out}");
    assert!(ls_out.contains("1/1 stored"), "ls: {ls_out}");
    assert!(!ls_out.contains(raw_key), "raw key must not be printed in ls");

    let test_out = sandbox.run_ok(&["provider", "test", "openai"]);
    assert!(test_out.contains("OK:"), "test: {test_out}");
    assert!(test_out.contains("200"), "test: {test_out}");
    assert!(!test_out.contains(raw_key));

    // Add Gemini preset reading key from stdin.
    let gemini_key = "{{SECRET_zx4k9qbn}}";
    sandbox.run_ok_with_stdin(
        &[
            "provider",
            "add",
            "gemini",
            "--base-url",
            &format!("{mock_url}/v1beta"),
            "--key-stdin",
        ],
        gemini_key,
    );
    let gemini_stored = sandbox
        .open_vault()
        .get("provider:gemini:default")
        .expect("get")
        .expect("gemini secret");
    assert_eq!(gemini_stored.as_str(), gemini_key);
    assert!(!std::fs::read_to_string(sandbox.config_path())
        .expect("read")
        .contains(gemini_key));

    // Add non-preset custom provider id with explicit base URL and protocol.
    sandbox.run_ok(&[
        "provider",
        "add",
        "local-custom",
        "--base-url",
        &format!("{mock_url}/v1"),
        "--protocol",
        "openai_chat",
        "--name",
        "Local Custom",
    ]);
    let cfg = sandbox.read_config();
    assert_eq!(cfg.providers.len(), 3);
    assert_eq!(cfg.find_provider("local-custom").expect("custom").protocol.as_str(), "openai_chat");

    // Missing --base-url on a non-preset id must fail cleanly.
    let bad_add = sandbox.run(&["provider", "add", "custom-only"]);
    assert!(!bad_add.status.success());

    // Group add / ls / validation / rm.
    sandbox.run_ok(&[
        "group",
        "add",
        "coding",
        "--models",
        "openai/gpt-4o,gemini/gemini-2.5-flash",
        "--strategy",
        "smart",
        "--sticky-ttl",
        "600",
        "--name",
        "Coding Group",
    ]);
    let group_ls = sandbox.run_ok(&["group", "ls"]);
    assert!(group_ls.contains("coding"));
    assert!(group_ls.contains("strategy=smart"));
    assert!(group_ls.contains("openai/gpt-4o"));
    assert!(group_ls.contains("provider:openai:default"));
    assert!(group_ls.contains("gemini/gemini-2.5-flash"));

    let bad_group = sandbox.run(&["group", "add", "bad", "--models", "nope/model"]);
    assert!(!bad_group.status.success());

    sandbox.run_ok(&["group", "rm", "coding"]);
    let group_ls2 = sandbox.run_ok(&["group", "ls"]);
    assert!(group_ls2.contains("No routing groups configured"));

    // Provider rm removes provider and deletes stored secret from vault.
    sandbox.run_ok(&["provider", "rm", "openai"]);
    assert!(sandbox.read_config().find_provider("openai").is_none());
    assert!(sandbox
        .open_vault()
        .get("provider:openai:default")
        .expect("vault get")
        .is_none());
    let rm_missing = sandbox.run(&["provider", "rm", "openai"]);
    assert!(!rm_missing.status.success());
}

#[tokio::test]
async fn key_redact_usage_and_doctor_commands() {
    let sandbox = CliSandbox::new();

    // Local key + client key lifecycle.
    let local_key = sandbox.run_ok(&["key", "local"]).trim().to_string();
    assert!(local_key.starts_with("pica-local-"), "local key: {local_key}");

    let create_out = sandbox.run_ok(&[
        "key",
        "create",
        "ci-bot",
        "--daily-usd",
        "2.5",
        "--monthly-usd",
        "50",
        "--daily-tokens",
        "100000",
    ]);
    assert!(create_out.contains("pica-ck-"), "create: {create_out}");
    let raw_ck = create_out
        .lines()
        .find_map(|line| line.trim().strip_prefix("key:").map(|s| s.trim().to_string()))
        .expect("raw key line");
    assert!(raw_ck.starts_with("pica-ck-"));

    let cfg_raw = std::fs::read_to_string(sandbox.config_path()).expect("read config");
    assert!(!cfg_raw.contains(&raw_ck), "raw client key leaked into config.json");
    assert!(cfg_raw.contains("daily_budget_usd"));

    let cfg = sandbox.read_config();
    assert_eq!(cfg.client_keys.len(), 1);
    let ck_id = cfg.client_keys[0].id.clone();
    assert_eq!(cfg.client_keys[0].daily_budget_usd, Some(2.5));
    assert_eq!(cfg.client_keys[0].monthly_budget_usd, Some(50.0));
    assert_eq!(cfg.client_keys[0].daily_token_limit, Some(100_000));

    let ls_out = sandbox.run_ok(&["key", "ls"]);
    assert!(ls_out.contains("ci-bot"));
    assert!(!ls_out.contains(&raw_ck));

    sandbox.run_ok(&["key", "disable", &ck_id]);
    assert!(!sandbox.read_config().client_keys[0].enabled);
    sandbox.run_ok(&["key", "enable", &ck_id]);
    assert!(sandbox.read_config().client_keys[0].enabled);
    sandbox.run_ok(&["key", "rm", &ck_id]);
    assert!(sandbox.read_config().client_keys.is_empty());

    // Fragment token printed by `pica web` ultimately comes from `key local`.
    // Redact commands.
    let secret_sample = "token is sk-test-abcdef1234567890";
    let status_out = sandbox.run_ok(&["redact", "status"]);
    assert!(status_out.contains("Redaction: enabled"));
    assert!(status_out.contains("mode:           redact"));

    let test_redact = sandbox.run_ok(&["redact", "test", secret_sample]);
    assert!(test_redact.contains("blocked: false"));
    assert!(test_redact.contains("{{PICA_"));
    assert!(!test_redact.contains("sk-test-abcdef1234567890"));

    sandbox.run_ok(&["redact", "on", "--mode", "block"]);
    let test_blocked = sandbox.run_ok(&["redact", "test", secret_sample]);
    assert!(test_blocked.contains("blocked: true"));
    assert!(!test_blocked.contains("sk-test-abcdef1234567890"));

    // Reject `--mode off` for `redact on`.
    let invalid_mode = sandbox.run(&["redact", "on", "--mode", "off"]);
    assert!(!invalid_mode.status.success());

    sandbox.run_ok(&["redact", "off"]);
    let off_out = sandbox.run_ok(&["redact", "status"]);
    assert!(off_out.contains("Redaction: disabled"));

    // Usage + quota with empty DB.
    let usage_out = sandbox.run_ok(&["usage", "--hours", "24"]);
    assert!(usage_out.contains("Usage summary (last 24h"));
    assert!(usage_out.contains("requests:   0"));

    let quota_out = sandbox.run_ok(&["quota"]);
    assert!(quota_out.contains("No quota snapshots recorded yet"));

    // Doctor after key operations: `key create` initialized the encrypted vault to store
    // revealable client keys (with 0600 permissions), while config.json keeps zero raw secrets.
    let doctor_out = sandbox.run_ok(&["doctor"]);
    assert!(doctor_out.contains("[PASS] PICA_HOME permissions (0700)"), "{doctor_out}");
    assert!(doctor_out.contains("[PASS] config.json permissions (0600)"), "{doctor_out}");
    assert!(doctor_out.contains("[PASS] local-key permissions (0600)"), "{doctor_out}");
    assert!(doctor_out.contains("[PASS] Config contains zero raw secrets"), "{doctor_out}");
    assert!(doctor_out.contains("[PASS] Secret store health"), "{doctor_out}");
    assert!(doctor_out.contains("[PASS] Local authentication & LAN safety"), "{doctor_out}");
    assert!(!doctor_out.contains("[FAIL]"), "{doctor_out}");

    // Doctor on a brand-new clean home (initialized without vault secrets) stays strictly
    // read-only and never creates `vault.key`.
    let clean_sandbox = CliSandbox::new();
    let _ = clean_sandbox.run_ok(&["key", "local"]);
    let clean_doctor = clean_sandbox.run_ok(&["doctor"]);
    assert!(clean_doctor.contains("[WARN] Secret store health"), "{clean_doctor}");
    assert!(clean_doctor.contains("not initialized"), "{clean_doctor}");
    assert!(!clean_doctor.contains("[FAIL]"), "{clean_doctor}");
    assert!(
        !clean_sandbox.pica_home.join("vault.key").exists(),
        "doctor must remain read-only and must not create vault.key"
    );
}

#[tokio::test]
async fn agent_profile_agy_and_exit_code_propagation() {
    let sandbox = CliSandbox::new();
    let mock = start_http_mock(r#"{"object":"list","data":[]}"#);
    let mock_url = &mock.url;

    sandbox.run_ok(&[
        "provider",
        "add",
        "openai",
        "--base-url",
        &format!("{mock_url}/v1"),
        "--key",
        "sk-cli-test-key-12345678901234567890",
    ]);
    sandbox.run_ok(&["group", "add", "coding", "--models", "openai/gpt-4o"]);

    let agents_ls = sandbox.run_ok(&["agent", "ls"]);
    assert!(agents_ls.contains("claude-code"), "{agents_ls}");
    assert!(agents_ls.contains("agy-cli"), "{agents_ls}");

    sandbox.run_ok(&["agent", "use", "claude-code", "group/coding"]);
    sandbox.run_ok(&["agent", "use", "agy-cli", "group/coding"]);

    let agents_ls2 = sandbox.run_ok(&["agent", "ls"]);
    assert!(
        agents_ls2.lines().any(|l| l.starts_with("claude-code") && l.contains("yes") && l.contains("group/coding")),
        "{agents_ls2}"
    );

    // Profile save / ls / disconnect / use / rm.
    sandbox.run_ok(&["profile", "save", "work"]);
    let profile_ls = sandbox.run_ok(&["profile", "ls"]);
    assert!(profile_ls.contains("work"));
    assert!(profile_ls.contains("claude-code"));
    assert!(profile_ls.contains("group/coding"));

    sandbox.run_ok(&["agent", "disconnect", "claude-code"]);
    sandbox.run_ok(&["profile", "use", "work"]);
    let after_use = sandbox.run_ok(&["agent", "ls"]);
    assert!(
        after_use.lines().any(|l| l.starts_with("claude-code") && l.contains("yes") && l.contains("group/coding")),
        "{after_use}"
    );

    // agy env uses isolated pica-settings.json and prints launch env exports.
    let env_out = sandbox.run_ok(&["agy", "env"]);
    assert!(env_out.contains("export GOOGLE_GEMINI_BASE_URL='http://127.0.0.1:3426'"), "{env_out}");
    assert!(
        env_out.contains("export GEMINI_API_KEY='pica-local-"),
        "env must export GEMINI_API_KEY with local key: {env_out}"
    );
    assert!(env_out.contains("pica-settings.json"), "{env_out}");

    // Stub `agy` executable verifies launch spec args/env and exact exit code propagation.
    let bin_dir = sandbox._tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("mkdir bin");
    let stub = bin_dir.join("agy");
    let marker = sandbox._tmp.path().join("agy-invoked.txt");
    let stub_script = format!(
        "#!/bin/sh\ncase \" $* \" in *\" --fail42 \"*) exit 42 ;; esac\nprintf 'ARGS=%s\\n' \"$*\" > '{}'\nprintf 'ENV_BASE=%s\\n' \"$GOOGLE_GEMINI_BASE_URL\" >> '{}'\nprintf 'HAS_KEY=%s\\n' \"$(test -n \"$GEMINI_API_KEY\" && echo yes || echo no)\" >> '{}'\n",
        marker.display(),
        marker.display(),
        marker.display()
    );
    write_executable(&stub, &stub_script);
    let path_env = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let run_out = sandbox.run_with_stdin(&["agy", "run", "--", "--hello", "world"], None, &[("PATH", &path_env)]);
    assert!(
        run_out.status.success(),
        "agy run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let captured = std::fs::read_to_string(&marker).expect("marker");
    assert!(captured.contains("--model pica/group/coding"), "{captured}");
    assert!(captured.contains("pica-settings.json"), "{captured}");
    assert!(captured.contains("--hello world"), "{captured}");
    assert!(captured.contains("ENV_BASE=http://127.0.0.1:3426"), "{captured}");
    assert!(captured.contains("HAS_KEY=yes"), "{captured}");

    let fail_run = sandbox.run_with_stdin(&["agy", "run", "--", "--fail42"], None, &[("PATH", &path_env)]);
    assert_eq!(fail_run.status.code(), Some(42), "expected child exit code 42");

    sandbox.run_ok(&["profile", "rm", "work"]);
    let profile_ls2 = sandbox.run_ok(&["profile", "ls"]);
    assert!(profile_ls2.contains("No profiles saved"));
}

#[tokio::test]
async fn plugin_commands_checksum_and_quota_persistence() {
    let sandbox = CliSandbox::new();
    sandbox.run_ok(&[
        "provider",
        "add",
        "openai",
        "--key",
        "sk-plugin-test-key-1234567890123456",
    ]);

    let script_path = sandbox._tmp.path().join("mock-plugin.sh");
    let script = r#"#!/bin/sh
IFS= read -r line
case "$line" in
  *auth.login*)
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"authenticated":true,"account_label":"mock@example.com","details":"login ok"}}'
    ;;
  *quota.fetch*)
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":[{"member_key":"mock:gpt-4o:provider:mock:default","window_name":"5h","remaining_pct":75.0,"resets_at":"2026-12-31T00:00:00Z","remaining_usd":12.5,"updated_at":"2026-12-28T00:00:00Z"}]}'
    ;;
  *)
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"unsupported"}}'
    ;;
esac
"#;
    write_executable(&script_path, script);

    let add_out = sandbox.run_ok(&[
        "plugin",
        "add",
        "mock-plugin",
        script_path.to_str().expect("utf8"),
        "--providers",
        "mock,alt",
        "--name",
        "Mock Plugin",
    ]);
    assert!(add_out.contains("Registered plugin 'mock-plugin'"), "{add_out}");
    assert!(add_out.contains("sha256:"), "{add_out}");
    assert!(add_out.contains("enabled:    false"), "{add_out}");

    let cfg = sandbox.read_config();
    let entry = cfg.find_plugin("mock-plugin").expect("plugin registered");
    assert_eq!(entry.sha256.len(), 64);
    assert!(entry.sha256.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(entry.providers, vec!["mock".to_string(), "alt".to_string()]);
    assert!(!entry.enabled);
    assert!(entry.executable.ends_with("mock-plugin.sh"));

    // Disabled plugin refuses login until enabled.
    let login_disabled = sandbox.run(&["plugin", "login", "mock-plugin"]);
    assert!(!login_disabled.status.success());

    sandbox.run_ok(&["plugin", "enable", "mock-plugin"]);
    let ls_out = sandbox.run_ok(&["plugin", "ls"]);
    assert!(ls_out.contains("mock-plugin"));
    assert!(ls_out.contains("Mock Plugin"));
    assert!(ls_out.contains("mock,alt"));

    let login_out = sandbox.run_ok(&["plugin", "login", "mock-plugin"]);
    assert!(login_out.contains("authenticated: true"), "{login_out}");
    assert!(login_out.contains("mock@example.com"), "{login_out}");

    let quota_out = sandbox.run_ok(&["plugin", "quota", "mock-plugin"]);
    assert!(quota_out.contains("mock:gpt-4o:provider:mock:default"), "{quota_out}");
    assert!(quota_out.contains("75.0%"), "{quota_out}");
    assert!(quota_out.contains("$12.5000"), "{quota_out}");

    // Persisted quota snapshot appears in `pica quota`.
    let quota_ls = sandbox.run_ok(&["quota"]);
    assert!(quota_ls.contains("mock:gpt-4o:provider:mock:default"), "{quota_ls}");
    assert!(quota_ls.contains("75.0%"), "{quota_ls}");

    // Tampering with the executable after registration must fail closed on checksum mismatch.
    std::fs::write(&script_path, format!("{script}# tampered\n")).expect("tamper script");
    let tampered = sandbox.run(&["plugin", "login", "mock-plugin"]);
    assert!(!tampered.status.success(), "tampered plugin must be rejected");
    let tampered_stderr = String::from_utf8_lossy(&tampered.stderr);
    assert!(
        tampered_stderr.to_lowercase().contains("checksum") || tampered_stderr.to_lowercase().contains("mismatch"),
        "stderr: {tampered_stderr}"
    );

    sandbox.run_ok(&["plugin", "disable", "mock-plugin"]);
    assert!(!sandbox.read_config().find_plugin("mock-plugin").expect("exists").enabled);
    sandbox.run_ok(&["plugin", "rm", "mock-plugin"]);
    let ls_empty = sandbox.run_ok(&["plugin", "ls"]);
    assert!(ls_empty.contains("No plugins registered"));
}

#[tokio::test]
async fn serve_and_web_lifecycle() {
    let sandbox = CliSandbox::new();
    let port = reserve_free_port();

    // 1. `pica serve` binds to the runtime --port override without rewriting persisted config.json.
    let default_cfg = AppConfig::default();
    let mut serve_child = sandbox.spawn_pica(&["serve", "--host", "127.0.0.1", "--port", &port.to_string()], &[]);
    assert!(wait_for_health(port).await, "pica serve did not become healthy on port {port}");

    let cfg = sandbox.read_config();
    assert_eq!(cfg.gateway.host, default_cfg.gateway.host);
    assert_eq!(
        cfg.gateway.port, default_cfg.gateway.port,
        "runtime --port override must not overwrite config.json"
    );

    // Embedded UI is reachable without auth.
    let client = reqwest::Client::new();
    let ui_resp = client
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .expect("get /");
    assert_eq!(ui_resp.status(), 200);
    let html = ui_resp.text().await.expect("html");
    assert!(html.contains("<html") || html.contains("<!doctype html"));

    // Live gateway doctor API reports healthy while serve is running on the overridden port.
    let local_key = sandbox.run_ok(&["key", "local"]).trim().to_string();
    let api_doctor = client
        .get(format!("http://127.0.0.1:{port}/api/doctor"))
        .header("Authorization", format!("Bearer {local_key}"))
        .send()
        .await
        .expect("api doctor")
        .json::<Value>()
        .await
        .expect("api doctor json");
    assert_eq!(api_doctor["fail_count"], 0, "api doctor: {api_doctor}");
    assert!(
        api_doctor["checks"]
            .as_array()
            .expect("checks")
            .iter()
            .any(|c| c["title"] == "Gateway live and healthy" && c["status"] == "pass"),
        "api doctor: {api_doctor}"
    );

    // 2. `pica web --no-open` against already-healthy gateway prints fragment URL and exits immediately.
    let web_out = sandbox.run_ok(&["web", "--host", "127.0.0.1", "--port", &port.to_string(), "--no-open"]);
    assert!(
        web_out.contains(&format!("Web Console: http://127.0.0.1:{port}/#token={local_key}")),
        "web output: {web_out}"
    );
    assert!(serve_child.try_wait().expect("try_wait").is_none(), "serve should still be running");

    // Authenticated /api/overview works with printed local key.
    let overview = client
        .get(format!("http://127.0.0.1:{port}/api/overview"))
        .header("Authorization", format!("Bearer {local_key}"))
        .send()
        .await
        .expect("overview")
        .json::<Value>()
        .await
        .expect("overview json");
    assert_eq!(overview["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(overview["gateway"]["host"], "127.0.0.1");
    assert_eq!(
        overview["gateway"]["port"], default_cfg.gateway.port,
        "persisted config port must remain unchanged by runtime override"
    );
    assert_eq!(
        overview["gateway"]["runtime_port"], port,
        "gateway overview must expose active runtime listener port"
    );
    assert_eq!(overview["gateway"]["restart_required"], true);

    let _ = serve_child.kill();
    let _ = serve_child.wait();

    // 3. `pica web --no-open` starts the gateway automatically when nothing is listening.
    let web_port = reserve_free_port();
    let web_child = sandbox.spawn_pica(
        &["web", "--host", "127.0.0.1", "--port", &web_port.to_string(), "--no-open"],
        &[],
    );
    assert!(wait_for_health(web_port).await, "pica web failed to start gateway on port {web_port}");
    std::thread::sleep(Duration::from_millis(100));
    let mut web_child = web_child;
    let _ = web_child.kill();
    let web_output = web_child.wait_with_output().expect("web output");
    let web_stdout = String::from_utf8_lossy(&web_output.stdout);
    assert!(
        web_stdout.contains(&format!("http://127.0.0.1:{web_port}/#token={local_key}")),
        "web stdout: {web_stdout}"
    );
    // Runtime `pica web --port` override must also leave persisted config.json untouched.
    assert_eq!(sandbox.read_config().gateway.port, default_cfg.gateway.port);
}

#[tokio::test]
async fn provider_fetch_models_cli_merges_live_catalog() {
    let sandbox = CliSandbox::new();
    let mock = start_http_mock(
        r#"{"object":"list","data":[{"id":"gpt-4o"},{"id":"cli-discovered-model","context_length":64000,"max_output_tokens":4096}]}"#,
    );
    let base = format!("{}/v1", mock.url);

    sandbox.run_ok(&[
        "provider",
        "add",
        "cli-custom",
        "--base-url",
        &base,
        "--protocol",
        "openai_chat",
        "--key",
        "demo-cli-key-123456",
    ]);

    let out = sandbox.run_ok(&["provider", "fetch-models", "cli-custom"]);
    assert!(out.contains("Fetched 2 model(s)"), "stdout: {out}");
    assert!(
        out.contains("2 added, 2 total models configured"),
        "stdout: {out}"
    );

    let cfg = sandbox.read_config();
    let p = cfg
        .find_provider("cli-custom")
        .expect("provider configured");
    assert_eq!(p.models.len(), 2);
    let gpt4o = p
        .models
        .iter()
        .find(|m| m.id == "gpt-4o")
        .expect("gpt-4o present");
    assert_eq!(gpt4o.context_window, 128_000);
    assert!((gpt4o.input_price_per_m - 2.5).abs() < 1e-9);
    let discovered = p
        .models
        .iter()
        .find(|m| m.id == "cli-discovered-model")
        .expect("discovered model");
    assert_eq!(discovered.context_window, 64_000);
    assert_eq!(discovered.max_output_tokens, 4_096);

    // Re-fetching is idempotent: no duplicates added.
    let out2 = sandbox.run_ok(&["provider", "fetch-models", "cli-custom"]);
    assert!(
        out2.contains("0 added, 2 total models configured"),
        "stdout: {out2}"
    );
}

#[tokio::test]
async fn provider_key_proxy_group_routing_and_nested_group_cli() {
    let sandbox = CliSandbox::new();
    let mock = start_http_mock(r#"{"object":"list","data":[{"id":"gpt-4o"}]}"#);
    let base = format!("{}/v1", mock.url);

    let raw_proxy_pass = "{{PASSWORD_cl1p4x9a}}";
    let socks_pass = "{{PASSWORD_cl2s7m3b}}";
    let openai_raw_key = "{{SECRET_cl3k1v5d}}";
    let anthropic_raw_key = "{{SECRET_cl4k9t2n}}";
    let custom2_raw_key = "{{SECRET_cl5k3m8z}}";
    let custom_proxy = format!("http://user:{raw_proxy_pass}@127.0.0.1:7890");
    let socks_proxy = format!("socks5h://user:{socks_pass}@127.0.0.1:1080");

    // 1. provider add with --proxy-mode custom --proxy ... --key-strategy weighted.
    let out = sandbox.run_ok(&[
        "provider",
        "add",
        "openai",
        "--base-url",
        &base,
        "--key",
        openai_raw_key,
        "--proxy-mode",
        "custom",
        "--proxy",
        &custom_proxy,
        "--key-strategy",
        "weighted",
    ]);
    assert!(
        out.contains("proxy_mode=custom(http://***@127.0.0.1:7890)"),
        "stdout: {out}"
    );
    assert!(out.contains("key_strategy=weighted"), "stdout: {out}");
    assert!(
        !out.contains(raw_proxy_pass),
        "proxy password must not appear in stdout: {out}"
    );
    assert!(
        !out.contains(openai_raw_key),
        "raw api key must not appear in stdout: {out}"
    );

    let cfg = sandbox.read_config();
    let openai = cfg.find_provider("openai").expect("openai configured");
    assert_eq!(
        openai.proxy_mode,
        pica_core::ProxyMode::Custom {
            url: custom_proxy.clone()
        }
    );
    assert_eq!(openai.key_strategy, pica_core::RoutingStrategy::Weighted);
    assert_eq!(openai.key_refs, vec!["provider:openai:default".to_string()]);
    assert_eq!(openai.keys.len(), 1);
    assert_eq!(openai.keys[0].key_ref, "provider:openai:default");
    assert_eq!(openai.keys[0].proxy_mode, pica_core::ProxyMode::Inherit);
    assert!(openai.keys[0].enabled);
    let config_raw = std::fs::read_to_string(sandbox.config_path()).expect("read config");
    assert!(
        !config_raw.contains(openai_raw_key),
        "raw key leaked to config.json"
    );
    assert_eq!(
        sandbox
            .open_vault()
            .get("provider:openai:default")
            .expect("vault get")
            .expect("stored secret")
            .as_str(),
        openai_raw_key
    );

    // 2. Invalid proxy mode flag combinations fail closed without leaking credentials.
    let bad_custom_missing = sandbox.run(&[
        "provider",
        "add",
        "anthropic",
        "--proxy-mode",
        "custom",
    ]);
    assert!(!bad_custom_missing.status.success());

    let bad_inherit_url = sandbox.run(&[
        "provider",
        "add",
        "openai",
        "--proxy-mode",
        "inherit",
        "--proxy",
        &custom_proxy,
    ]);
    assert!(!bad_inherit_url.status.success());
    let bad_inherit_err = String::from_utf8_lossy(&bad_inherit_url.stderr);
    assert!(
        !bad_inherit_err.contains(raw_proxy_pass),
        "stderr leaked proxy credential: {bad_inherit_err}"
    );

    let bad_direct_url = sandbox.run(&[
        "provider",
        "add",
        "openai",
        "--proxy-mode",
        "direct",
        "--proxy",
        &custom_proxy,
    ]);
    assert!(!bad_direct_url.status.success());

    let bad_scheme = sandbox.run(&[
        "provider",
        "add",
        "openai",
        "--proxy-mode",
        "custom",
        "--proxy",
        &format!("ftp://user:{raw_proxy_pass}@127.0.0.1:21"),
    ]);
    assert!(!bad_scheme.status.success());
    let bad_scheme_err = String::from_utf8_lossy(&bad_scheme.stderr);
    assert!(
        !bad_scheme_err.contains(raw_proxy_pass),
        "stderr leaked proxy credential: {bad_scheme_err}"
    );

    // 3. provider add direct preset + custom provider with rotate strategy.
    sandbox.run_ok(&[
        "provider",
        "add",
        "anthropic",
        "--base-url",
        &base,
        "--proxy-mode",
        "direct",
        "--key",
        anthropic_raw_key,
    ]);
    let cfg = sandbox.read_config();
    assert_eq!(
        cfg.find_provider("anthropic")
            .expect("anthropic configured")
            .proxy_mode,
        pica_core::ProxyMode::Direct
    );

    sandbox.run_ok(&[
        "provider",
        "add",
        "custom2",
        "--base-url",
        &base,
        "--protocol",
        "openai_chat",
        "--key-strategy",
        "rotate",
        "--key",
        custom2_raw_key,
    ]);
    let cfg = sandbox.read_config();
    let custom2 = cfg.find_provider("custom2").expect("custom2 configured");
    assert_eq!(custom2.key_strategy, pica_core::RoutingStrategy::Rotate);
    assert_eq!(custom2.proxy_mode, pica_core::ProxyMode::Inherit);

    // 4. provider key-proxy updates per-key proxy mode; credentials are redacted on stdout.
    let kp_out = sandbox.run_ok(&[
        "provider",
        "key-proxy",
        "openai",
        "provider:openai:default",
        "--mode",
        "direct",
    ]);
    assert!(kp_out.contains("proxy_mode=direct"), "stdout: {kp_out}");
    let cfg = sandbox.read_config();
    assert_eq!(
        cfg.find_provider("openai")
            .expect("openai")
            .keys[0]
            .proxy_mode,
        pica_core::ProxyMode::Direct
    );

    let kp_custom = sandbox.run_ok(&[
        "provider",
        "key-proxy",
        "openai",
        "provider:openai:default",
        "--mode",
        "custom",
        "--url",
        &socks_proxy,
    ]);
    assert!(
        kp_custom.contains("proxy_mode=custom(socks5h://***@127.0.0.1:1080)"),
        "stdout: {kp_custom}"
    );
    assert!(
        !kp_custom.contains(socks_pass),
        "socks password must be redacted on stdout: {kp_custom}"
    );
    let cfg = sandbox.read_config();
    assert_eq!(
        cfg.find_provider("openai")
            .expect("openai")
            .keys[0]
            .proxy_mode,
        pica_core::ProxyMode::Custom {
            url: socks_proxy.clone()
        }
    );

    let bad_kp_missing = sandbox.run(&[
        "provider",
        "key-proxy",
        "openai",
        "provider:openai:default",
        "--mode",
        "custom",
    ]);
    assert!(!bad_kp_missing.status.success());

    let bad_kp_direct_url = sandbox.run(&[
        "provider",
        "key-proxy",
        "openai",
        "provider:openai:default",
        "--mode",
        "direct",
        "--url",
        &socks_proxy,
    ]);
    assert!(!bad_kp_direct_url.status.success());
    let err = String::from_utf8_lossy(&bad_kp_direct_url.stderr);
    assert!(!err.contains(socks_pass), "stderr leaked socks password: {err}");

    let bad_kp_scheme = sandbox.run(&[
        "provider",
        "key-proxy",
        "openai",
        "provider:openai:default",
        "--mode",
        "custom",
        "--url",
        &format!("ftp://user:{socks_pass}@127.0.0.1:21"),
    ]);
    assert!(!bad_kp_scheme.status.success());
    let err = String::from_utf8_lossy(&bad_kp_scheme.stderr);
    assert!(!err.contains(socks_pass), "stderr leaked socks password: {err}");

    let bad_kp_unknown = sandbox.run(&[
        "provider",
        "key-proxy",
        "openai",
        "provider:openai:missing",
        "--mode",
        "direct",
    ]);
    assert!(!bad_kp_unknown.status.success());

    // 5. provider key-toggle flips per-key enabled state.
    let tog_off = sandbox.run_ok(&[
        "provider",
        "key-toggle",
        "openai",
        "provider:openai:default",
        "--enabled",
        "false",
    ]);
    assert!(tog_off.contains("enabled=false"), "stdout: {tog_off}");
    assert!(!sandbox.read_config().find_provider("openai").expect("openai").keys[0].enabled);

    let tog_on = sandbox.run_ok(&[
        "provider",
        "key-toggle",
        "openai",
        "provider:openai:default",
        "--enabled",
        "true",
    ]);
    assert!(tog_on.contains("enabled=true"), "stdout: {tog_on}");
    assert!(sandbox.read_config().find_provider("openai").expect("openai").keys[0].enabled);

    let bad_tog_missing_flag = sandbox.run(&[
        "provider",
        "key-toggle",
        "openai",
        "provider:openai:default",
    ]);
    assert!(!bad_tog_missing_flag.status.success());

    let bad_tog_unknown = sandbox.run(&[
        "provider",
        "key-toggle",
        "openai",
        "provider:openai:missing",
        "--enabled",
        "false",
    ]);
    assert!(!bad_tog_unknown.status.success());

    // Reset key proxy to Direct so `provider test` uses Direct override and succeeds against mock.
    sandbox.run_ok(&[
        "provider",
        "key-proxy",
        "openai",
        "provider:openai:default",
        "--mode",
        "direct",
    ]);
    let test_out = sandbox.run_ok(&["provider", "test", "openai"]);
    assert!(test_out.contains("OK:"), "stdout: {test_out}");
    assert!(test_out.contains("proxy=direct"), "stdout: {test_out}");
    assert!(!test_out.contains(openai_raw_key));

    // 6. Group add/ls with advanced routing fields and nested group/<child> member.
    sandbox.run_ok(&["group", "add", "sub", "--models", "openai/gpt-4o"]);
    let coding_out = sandbox.run_ok(&[
        "group",
        "add",
        "coding",
        "--models",
        "openai/gpt-4o,group/sub",
        "--strategy",
        "weighted",
        "--sticky-mode",
        "off",
        "--quota-reserve-pct",
        "12.5",
        "--max-retries",
        "2",
    ]);
    assert!(coding_out.contains("strategy=weighted"), "{coding_out}");
    assert!(coding_out.contains("sticky_mode=off"), "{coding_out}");
    assert!(coding_out.contains("reserve=12.5%"), "{coding_out}");
    assert!(coding_out.contains("max_retries=2"), "{coding_out}");
    assert!(coding_out.contains("group/sub"), "{coding_out}");

    let cfg = sandbox.read_config();
    let coding = cfg.find_group("coding").expect("coding group configured");
    assert_eq!(coding.strategy, pica_core::RoutingStrategy::Weighted);
    assert_eq!(coding.sticky_mode, pica_core::StickyMode::Off);
    assert_eq!(coding.quota_reserve_pct, 12.5);
    assert_eq!(coding.max_retries, 2);
    assert_eq!(coding.members.len(), 2);
    assert_eq!(coding.members[0].provider_id, "openai");
    assert_eq!(coding.members[0].model_id, "gpt-4o");
    assert_eq!(
        coding.members[0].key_ref.as_deref(),
        Some("provider:openai:default")
    );
    assert_eq!(coding.members[1].provider_id, "group");
    assert_eq!(coding.members[1].model_id, "sub");
    assert_eq!(coding.members[1].nested_group_id(), Some("sub"));
    assert!(coding.members[1].key_ref.is_none());

    let ls_out = sandbox.run_ok(&["group", "ls"]);
    assert!(ls_out.contains("coding"), "{ls_out}");
    assert!(ls_out.contains("strategy=weighted"), "{ls_out}");
    assert!(ls_out.contains("sticky_mode=off"), "{ls_out}");
    assert!(ls_out.contains("reserve=12.5%"), "{ls_out}");
    assert!(ls_out.contains("max_retries=2"), "{ls_out}");
    assert!(ls_out.contains("group/sub"), "{ls_out}");
    assert!(ls_out.contains("sticky_mode=auto"), "{ls_out}");
    assert!(ls_out.contains("reserve=5.0%"), "{ls_out}");
    assert!(ls_out.contains("max_retries=3"), "{ls_out}");

    // 7. Group cycle and invalid nested/quota validations.
    let cycle_sub = sandbox.run(&["group", "add", "sub", "--models", "group/coding"]);
    assert!(!cycle_sub.status.success());
    let cfg = sandbox.read_config();
    let sub = cfg.find_group("sub").expect("sub group unchanged");
    assert_eq!(sub.members[0].provider_id, "openai");
    assert_eq!(sub.members[0].model_id, "gpt-4o");

    sandbox.run_ok(&["group", "add", "self", "--models", "openai/gpt-4o"]);
    let cycle_self = sandbox.run(&["group", "add", "self", "--models", "group/self"]);
    assert!(!cycle_self.status.success());

    let bad_reserve = sandbox.run(&[
        "group",
        "add",
        "too-high",
        "--models",
        "openai/gpt-4o",
        "--quota-reserve-pct",
        "120",
    ]);
    assert!(!bad_reserve.status.success());

    let bad_nested_missing = sandbox.run(&[
        "group",
        "add",
        "badnest",
        "--models",
        "group/nonexistent",
    ]);
    assert!(!bad_nested_missing.status.success());

    let bad_nested_key_ref = sandbox.run(&[
        "group",
        "add",
        "badnest2",
        "--models",
        "group/sub@provider:openai:default",
    ]);
    assert!(!bad_nested_key_ref.status.success());
}

#[tokio::test]
async fn redact_test_in_warn_and_disabled_modes_never_echoes_raw_secret() {
    let sandbox = CliSandbox::new();
    sandbox.run_ok(&["redact", "on", "--mode", "warn"]);

    let secret = format!("sk-test-{}", "a1b2c3d4e5f6g7h8i9j0k1l2");
    let sample = format!("token is {secret}");

    let warn_out = sandbox.run_ok(&["redact", "test", &sample]);
    assert!(warn_out.contains("blocked: false"), "stdout: {warn_out}");
    assert!(warn_out.contains("mode: warn (preview masked)"), "stdout: {warn_out}");
    assert!(warn_out.contains("redacted: "), "stdout: {warn_out}");
    assert!(warn_out.contains("{{PICA_"), "stdout: {warn_out}");
    assert!(warn_out.contains("matches: 1"), "stdout: {warn_out}");
    assert!(warn_out.contains("action=warn"), "stdout: {warn_out}");
    assert!(
        !warn_out.contains(&secret),
        "warn preview must never echo raw secret: {warn_out}"
    );

    sandbox.run_ok(&["redact", "off"]);
    let off_out = sandbox.run_ok(&["redact", "test", &sample]);
    assert!(off_out.contains("blocked: false"), "stdout: {off_out}");
    assert!(off_out.contains("preview masked"), "stdout: {off_out}");
    assert!(off_out.contains("{{PICA_"), "stdout: {off_out}");
    assert!(
        !off_out.contains(&secret),
        "disabled preview must never echo raw secret: {off_out}"
    );
}

#[tokio::test]
async fn doctor_is_strictly_read_only_on_missing_pica_home() {
    let sandbox = CliSandbox::new();
    assert!(!sandbox.pica_home.exists());

    let out = sandbox.run(&["doctor"]);
    assert!(!out.status.success(), "doctor must fail on missing PICA_HOME");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("[FAIL] PICA_HOME permissions (0700)"),
        "expected PICA_HOME failure: {stdout}"
    );
    assert!(
        !sandbox.pica_home.exists(),
        "doctor must not create PICA_HOME directory"
    );
    assert!(
        !sandbox.pica_home.join("vault.key").exists(),
        "doctor must not create vault.key"
    );
    assert!(
        !sandbox.pica_home.join("config.json").exists(),
        "doctor must not create config.json"
    );
}

#[tokio::test]
async fn provider_test_does_not_follow_redirects_or_leak_api_key() {
    let sandbox = CliSandbox::new();

    let target_body = r#"{"object":"list","data":[]}"#;
    let target_response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        target_body.len(),
        target_body
    );
    let target = start_recording_http_mock(target_response);

    let redirect_response = format!(
        "HTTP/1.1 302 Found\r\nLocation: {}/v1/models\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        target.server.url
    );
    let redirect = start_recording_http_mock(redirect_response);

    let raw_key = format!("unit-test-key-{}", "0123456789abcdef");
    sandbox.run_ok(&[
        "provider",
        "add",
        "anthropic",
        "--base-url",
        &format!("{}/v1", redirect.server.url),
        "--proxy-mode",
        "direct",
        "--key",
        &raw_key,
    ]);

    let out = sandbox.run(&["provider", "test", "anthropic"]);
    assert!(!out.status.success(), "302 must not be treated as success");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{stdout}\n{stderr}");
    assert!(
        combined.contains("HTTP 302"),
        "expected HTTP 302 failure report: {combined}"
    );
    assert!(
        !combined.contains(&raw_key),
        "provider test output must not leak api key: {combined}"
    );

    let initial_requests = redirect.requests();
    assert_eq!(
        initial_requests.len(),
        1,
        "probe must contact the original upstream once: {initial_requests:?}"
    );
    assert!(
        initial_requests[0].to_ascii_lowercase().contains("x-api-key"),
        "initial request should include x-api-key header: {}",
        initial_requests[0]
    );
    assert!(
        target.requests().is_empty(),
        "redirect target must never be contacted: {:?}",
        target.requests()
    );
}

#[tokio::test]
async fn usage_rejects_out_of_range_hours_without_panicking() {
    let sandbox = CliSandbox::new();
    let out = sandbox.run(&["usage", "--hours", "4294967295"]);
    assert!(!out.status.success(), "out-of-range hours must fail");
    assert_ne!(out.status.code(), Some(101), "must not panic");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--hours"),
        "expected clean --hours error message: {stderr}"
    );
}

#[tokio::test]
async fn status_reload_and_auto_reload_notification_with_live_daemon() {
    let sandbox = CliSandbox::new();
    let port = reserve_free_port();
    sandbox.write_config(|cfg| {
        cfg.gateway.host = "127.0.0.1".to_string();
        cfg.gateway.port = port;
    });

    let mut serve_child = sandbox.spawn_pica(&["serve"], &[]);
    assert!(
        wait_for_health(port).await,
        "pica serve did not become healthy on port {port}"
    );

    // `pica status` reports healthy listener, LAN exposure, counts, and 24h usage.
    let status = sandbox.run_ok(&["status"]);
    assert!(
        status.contains(&format!("listener:           healthy at http://127.0.0.1:{port}")),
        "status: {status}"
    );
    assert!(status.contains("LAN exposure:       disabled"), "status: {status}");
    assert!(status.contains("LAN IPv4 addresses:"), "status: {status}");
    assert!(status.contains("providers:          0"), "status: {status}");
    assert!(status.contains("groups:             0"), "status: {status}");
    assert!(status.contains("client keys:        0 (0 enabled)"), "status: {status}");
    assert!(
        status.contains("coding agents:      0 wired / 0 installed (0 drifted)"),
        "status: {status}"
    );
    assert!(
        status.contains("24h usage:          0 requests (0 errors)"),
        "status: {status}"
    );
    assert!(status.contains("secret backend:"), "status: {status}");
    assert!(status.contains("redaction:"), "status: {status}");

    let local_key = sandbox.run_ok(&["key", "local"]).trim().to_string();
    assert!(!local_key.is_empty());

    // Explicit reload on an unchanged config reports reloaded=false.
    let reload_noop = sandbox.run_ok(&["reload"]);
    assert!(reload_noop.contains("reloaded=false"), "reload_noop: {reload_noop}");

    // CLI mutations auto-notify the running daemon so config changes are live immediately.
    sandbox.run_ok(&["provider", "add", "openai", "--base-url", "http://127.0.0.1:1/v1"]);
    sandbox.run_ok(&["group", "add", "g1", "--models", "openai/gpt-4o"]);

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let overview = client
        .get(format!("http://127.0.0.1:{port}/api/overview"))
        .header("Authorization", format!("Bearer {local_key}"))
        .send()
        .await
        .expect("overview")
        .json::<Value>()
        .await
        .expect("overview json");
    assert_eq!(overview["providers_count"], 1, "overview: {overview}");
    assert_eq!(overview["groups_count"], 1, "overview: {overview}");

    // Explicit reload picks up an externally saved on-disk config change.
    let cfg_before = sandbox.read_config();
    let flipped_redaction = !cfg_before.redaction.enabled;
    sandbox.write_config(|cfg| {
        cfg.redaction.enabled = flipped_redaction;
    });
    let reload_out = sandbox.run_ok(&["reload"]);
    assert!(
        reload_out.contains("Configuration reloaded from disk")
            || reload_out.contains("reloaded=false"),
        "reload_out: {reload_out}"
    );
    let overview_after = client
        .get(format!("http://127.0.0.1:{port}/api/overview"))
        .header("Authorization", format!("Bearer {local_key}"))
        .send()
        .await
        .expect("overview after reload")
        .json::<Value>()
        .await
        .expect("overview after reload json");
    assert_eq!(
        overview_after["redact_enabled"], flipped_redaction,
        "overview_after: {overview_after}"
    );

    // `pica key rotate-local` rotates via the running daemon and invalidates the old key.
    let rotate_out = sandbox.run_ok(&["key", "rotate-local"]);
    assert!(rotate_out.contains("via running daemon"), "rotate_out: {rotate_out}");
    let new_local_key = extract_output_value(&rotate_out, "key");
    assert!(!new_local_key.is_empty());
    assert_ne!(new_local_key, local_key);
    assert!(
        !rotate_out.contains(&local_key),
        "rotate-local output must not echo old local key"
    );
    assert_eq!(sandbox.run_ok(&["key", "local"]).trim(), new_local_key);

    let old_resp = client
        .get(format!("http://127.0.0.1:{port}/api/overview"))
        .header("Authorization", format!("Bearer {local_key}"))
        .send()
        .await
        .expect("old key overview");
    assert_eq!(
        old_resp.status().as_u16(),
        401,
        "old local key must be rejected after rotation"
    );
    let new_resp = client
        .get(format!("http://127.0.0.1:{port}/api/overview"))
        .header("Authorization", format!("Bearer {new_local_key}"))
        .send()
        .await
        .expect("new key overview");
    assert_eq!(new_resp.status().as_u16(), 200);

    let _ = serve_child.kill();
    let _ = serve_child.wait();

    // Offline status & reload diagnostics.
    let offline_status = sandbox.run_ok(&["status"]);
    assert!(
        offline_status.contains(&format!(
            "listener:           unreachable at http://127.0.0.1:{port}"
        )),
        "offline_status: {offline_status}"
    );
    let offline_reload = sandbox.run(&["reload"]);
    assert!(!offline_reload.status.success());
    let offline_reload_err = String::from_utf8_lossy(&offline_reload.stderr);
    assert!(
        offline_reload_err.contains("failed to reach running daemon"),
        "stderr: {offline_reload_err}"
    );

    // Explicit reload success path against a mock daemon records auth + endpoint.
    let reload_body = r#"{"reloaded":true}"#;
    let reload_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        reload_body.len(),
        reload_body
    );
    let mock = start_recording_http_mock(reload_resp);
    let mock_port = mock.server.addr.port();
    let mock_sandbox = CliSandbox::new();
    mock_sandbox.write_config(|cfg| {
        cfg.gateway.host = "127.0.0.1".to_string();
        cfg.gateway.port = mock_port;
    });
    let mock_local_key = mock_sandbox.run_ok(&["key", "local"]).trim().to_string();
    let mock_reload = mock_sandbox.run_ok(&["reload"]);
    assert!(
        mock_reload.contains("Configuration reloaded from disk"),
        "mock_reload: {mock_reload}"
    );
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1, "requests: {reqs:?}");
    assert!(
        reqs[0].starts_with("POST /api/reload HTTP/1.1\r\n"),
        "request: {}",
        reqs[0]
    );
    assert!(
        reqs[0].contains(&format!("Authorization: Bearer {mock_local_key}"))
            || reqs[0].to_ascii_lowercase().contains(&format!(
                "authorization: bearer {}",
                mock_local_key.to_ascii_lowercase()
            )),
        "request: {}",
        reqs[0]
    );

    // LAN exposure reporting on non-loopback configured host (strictly read-only).
    let lan_sandbox = CliSandbox::new();
    lan_sandbox.write_config(|cfg| {
        cfg.gateway.host = "0.0.0.0".to_string();
        cfg.gateway.port = reserve_free_port();
    });
    let lan_status = lan_sandbox.run_ok(&["status"]);
    assert!(
        lan_status.contains("LAN exposure:       enabled (host=0.0.0.0"),
        "lan_status: {lan_status}"
    );
    assert!(lan_status.contains("LAN IPv4 addresses:"), "lan_status: {lan_status}");
    assert!(
        !lan_sandbox.pica_home.join("local-key").exists(),
        "status must not create local-key"
    );
}

#[tokio::test]
async fn key_scoped_create_edit_rotate_and_rotate_local_cli() {
    let sandbox = sandbox_with_closed_port();
    let old_local_key = sandbox.run_ok(&["key", "local"]).trim().to_string();

    let create_out = sandbox.run_ok(&[
        "key",
        "create",
        "ci-bot",
        "--daily-usd",
        "3.5",
        "--monthly-usd",
        "40",
        "--daily-tokens",
        "50000",
        "--monthly-tokens",
        "500000",
        "--rpm",
        "20",
        "--allowed-models",
        "TokenCake/*,group/daily",
        "--allowed-providers",
        "openai,anthropic",
        "--expires-days",
        "7",
        "--notes",
        "ci bot scope",
    ]);
    assert!(create_out.contains("Created scoped client key 'ci-bot'"), "{create_out}");
    assert!(create_out.contains("daily_usd=$3.50"), "{create_out}");
    assert!(create_out.contains("monthly_usd=$40.00"), "{create_out}");
    assert!(create_out.contains("daily_tokens=50000"), "{create_out}");
    assert!(create_out.contains("monthly_tokens=500000"), "{create_out}");
    assert!(create_out.contains("rpm=20"), "{create_out}");
    assert!(
        create_out.contains("scopes: models=[TokenCake/*,group/daily] providers=[openai,anthropic]"),
        "{create_out}"
    );
    assert!(create_out.contains("notes:  ci bot scope"), "{create_out}");
    assert!(create_out.contains("expires: "), "{create_out}");
    let ck_id = extract_output_value(&create_out, "id");
    let raw_ck = extract_output_value(&create_out, "key");
    let prefix = extract_output_value(&create_out, "prefix");
    assert!(raw_ck.starts_with(&prefix), "raw key should start with stored prefix");
    let cfg_raw = std::fs::read_to_string(sandbox.config_path()).expect("cfg raw");
    assert!(!cfg_raw.contains(&raw_ck), "raw client key leaked into config.json");

    let cfg = sandbox.read_config();
    let ck = cfg.client_keys.iter().find(|k| k.id == ck_id).expect("client key");
    assert_eq!(ck.name, "ci-bot");
    assert_eq!(ck.daily_budget_usd, Some(3.5));
    assert_eq!(ck.monthly_budget_usd, Some(40.0));
    assert_eq!(ck.daily_token_limit, Some(50_000));
    assert_eq!(ck.monthly_token_limit, Some(500_000));
    assert_eq!(ck.rpm_limit, Some(20));
    assert_eq!(ck.allowed_models, vec!["TokenCake/*".to_string(), "group/daily".to_string()]);
    assert_eq!(ck.allowed_providers, vec!["openai".to_string(), "anthropic".to_string()]);
    assert_eq!(ck.notes.as_deref(), Some("ci bot scope"));
    let expires_at = ck.expires_at.expect("expires_at set");
    let delta = expires_at.signed_duration_since(chrono::Utc::now());
    assert!(
        delta >= chrono::Duration::days(6) && delta <= chrono::Duration::days(8),
        "expiry delta: {delta:?}"
    );

    let ls_out = sandbox.run_ok(&["key", "ls"]);
    assert!(ls_out.contains(&ck_id), "{ls_out}");
    assert!(ls_out.contains("ci-bot"), "{ls_out}");
    assert!(ls_out.contains("$3.50"), "{ls_out}");
    assert!(ls_out.contains("$40.00"), "{ls_out}");
    assert!(ls_out.contains("50000"), "{ls_out}");
    assert!(ls_out.contains("500000"), "{ls_out}");
    assert!(ls_out.contains("20"), "{ls_out}");
    assert!(ls_out.contains("models=[TokenCake/*,group/daily]"), "{ls_out}");
    assert!(ls_out.contains("providers=[openai,anthropic]"), "{ls_out}");
    assert!(ls_out.contains(&expires_at.format("%Y-%m-%d").to_string()), "{ls_out}");
    assert!(!ls_out.contains(&raw_ck), "raw client key must never appear in key ls");

    let edit_out = sandbox.run_ok(&[
        "key",
        "edit",
        &ck_id,
        "--name",
        "renamed-bot",
        "--daily-usd",
        "1.25",
        "--rpm",
        "7",
        "--allowed-models",
        "openai/gpt-4o",
        "--notes",
        "updated note",
    ]);
    assert!(
        edit_out.contains(&format!("Updated client key '{ck_id}' (renamed-bot)")),
        "{edit_out}"
    );
    assert!(edit_out.contains("daily_usd=$1.25"), "{edit_out}");
    assert!(edit_out.contains("rpm=7"), "{edit_out}");
    assert!(
        edit_out.contains("scopes: models=[openai/gpt-4o] providers=[openai,anthropic]"),
        "{edit_out}"
    );
    assert!(!edit_out.contains(&raw_ck), "edit output must not echo raw key");
    let cfg2 = sandbox.read_config();
    let ck2 = cfg2.client_keys.iter().find(|k| k.id == ck_id).expect("ck2");
    assert_eq!(ck2.name, "renamed-bot");
    assert_eq!(ck2.daily_budget_usd, Some(1.25));
    assert_eq!(ck2.monthly_budget_usd, Some(40.0));
    assert_eq!(ck2.daily_token_limit, Some(50_000));
    assert_eq!(ck2.monthly_token_limit, Some(500_000));
    assert_eq!(ck2.rpm_limit, Some(7));
    assert_eq!(ck2.allowed_models, vec!["openai/gpt-4o".to_string()]);
    assert_eq!(ck2.allowed_providers, vec!["openai".to_string(), "anthropic".to_string()]);
    assert_eq!(ck2.notes.as_deref(), Some("updated note"));
    assert_eq!(ck2.key_hash, ck.key_hash, "editing limits must preserve key hash");
    let exp2 = ck2.expires_at.expect("expiry preserved on unrelated edit");
    assert!(
        exp2.signed_duration_since(expires_at).num_milliseconds().abs() <= 1000,
        "expiry should be preserved on unrelated edit"
    );

    let clear_out = sandbox.run_ok(&[
        "key",
        "edit",
        &ck_id,
        "--clear-budgets",
        "--clear-scopes",
        "--clear-expiry",
    ]);
    assert!(
        clear_out.contains("daily_usd=-, monthly_usd=-, daily_tokens=-, monthly_tokens=-, rpm=7"),
        "{clear_out}"
    );
    assert!(clear_out.contains("scopes: all"), "{clear_out}");
    let cfg3 = sandbox.read_config();
    let ck3 = cfg3.client_keys.iter().find(|k| k.id == ck_id).expect("ck3");
    assert!(ck3.daily_budget_usd.is_none());
    assert!(ck3.monthly_budget_usd.is_none());
    assert!(ck3.daily_token_limit.is_none());
    assert!(ck3.monthly_token_limit.is_none());
    assert!(ck3.allowed_models.is_empty());
    assert!(ck3.allowed_providers.is_empty());
    assert!(ck3.expires_at.is_none());
    assert_eq!(ck3.rpm_limit, Some(7));
    assert_eq!(ck3.notes.as_deref(), Some("updated note"));
    assert_eq!(ck3.key_hash, ck.key_hash, "clearing budgets/scopes must not rotate key");

    let no_flags = sandbox.run(&["key", "edit", &ck_id]);
    assert!(!no_flags.status.success());
    let no_flags_err = String::from_utf8_lossy(&no_flags.stderr);
    assert!(no_flags_err.contains("no changes specified"), "stderr: {no_flags_err}");

    let bad_budget = sandbox.run(&["key", "edit", &ck_id, "--daily-usd", "-1"]);
    assert!(!bad_budget.status.success(), "negative budget must fail");

    // Rotate rotates the hash and prefix and prints the new raw key exactly once.
    let old_hash = ck3.key_hash.clone();
    let old_prefix = ck3.prefix.clone();
    let rotate_out = sandbox.run_ok(&["key", "rotate", &ck_id]);
    assert!(
        rotate_out.contains("Rotated scoped client key 'renamed-bot'"),
        "{rotate_out}"
    );
    let new_ck_raw = extract_output_value(&rotate_out, "key");
    let new_prefix = extract_output_value(&rotate_out, "prefix");
    assert_ne!(new_ck_raw, raw_ck);
    assert_eq!(new_prefix, new_ck_raw.chars().take(16).collect::<String>());
    assert!(!rotate_out.contains(&raw_ck), "rotate must not echo old raw key");
    assert!(
        !std::fs::read_to_string(sandbox.config_path())
            .expect("cfg raw")
            .contains(&new_ck_raw),
        "rotated raw key must not leak into config.json"
    );
    let cfg4 = sandbox.read_config();
    let ck4 = cfg4.client_keys.iter().find(|k| k.id == ck_id).expect("ck4");
    assert_ne!(ck4.key_hash, old_hash);
    assert_ne!(ck4.prefix, old_prefix);
    assert_eq!(ck4.prefix, new_prefix);
    assert_eq!(ck4.rpm_limit, Some(7));
    assert_eq!(ck4.notes.as_deref(), Some("updated note"));

    // Rotate local admin key on disk (no daemon running) and verify old key is replaced.
    let rotate_local_out = sandbox.run_ok(&["key", "rotate-local"]);
    assert!(
        rotate_local_out.contains("Rotated local admin key (local-key)"),
        "{rotate_local_out}"
    );
    let new_local_key = extract_output_value(&rotate_local_out, "key");
    assert!(!new_local_key.is_empty());
    assert_ne!(new_local_key, old_local_key);
    assert!(
        !rotate_local_out.contains(&old_local_key),
        "rotate-local must not echo old local key"
    );
    assert_eq!(sandbox.run_ok(&["key", "local"]).trim(), new_local_key);
}

#[tokio::test]
async fn provider_key_management_and_test_key_ref_cli() {
    let sandbox = sandbox_with_closed_port();
    let mock = start_http_mock(r#"{"object":"list","data":[{"id":"gpt-4o"}]}"#);
    let base = format!("{}/v1", mock.url);
    let key1 = format!("unit-key1-{}", "1111111111111111");
    let key2 = format!("unit-key2-{}", "2222222222222222");
    let key3 = format!("unit-key3-{}", "3333333333333333");

    sandbox.run_ok(&["provider", "add", "openai", "--base-url", &base, "--key", &key1]);

    let ls1 = sandbox.run_ok(&["provider", "key", "ls", "openai"]);
    assert!(ls1.contains("KEY_REF"), "{ls1}");
    let row1 = find_line_starting_with(&ls1, "provider:openai:default");
    assert!(row1.contains("inherit"), "{row1}");
    assert_eq!(row1.split_whitespace().last(), Some("yes"), "row1: {row1}");
    assert!(!ls1.contains(&key1), "key ls must not print raw secret");

    let add2 = sandbox.run_with_stdin(
        &[
            "provider",
            "key",
            "add",
            "openai",
            "--label",
            "secondary",
            "--api-key-env",
            "TEST_PICA_KEY2",
            "--weight",
            "3",
            "--max-rpm",
            "60",
            "--cooldown-secs",
            "45",
        ],
        None,
        &[("TEST_PICA_KEY2", key2.as_str())],
    );
    assert!(
        add2.status.success(),
        "add2 failed: {}",
        String::from_utf8_lossy(&add2.stderr)
    );
    let add2_out = String::from_utf8_lossy(&add2.stdout);
    let k1_ref = add2_out
        .lines()
        .find_map(|line| {
            line.strip_prefix("Added key '")
                .and_then(|rest| rest.split('\'').next())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| panic!("missing Added key line in:\n{add2_out}"));
    assert!(
        k1_ref.starts_with("provider:openai:k_"),
        "expected collision-free k_<hex> ref, got: {k1_ref}"
    );
    assert!(add2_out.contains("label:         secondary"), "{add2_out}");
    assert!(add2_out.contains("weight:        3"), "{add2_out}");
    assert!(add2_out.contains("max_rpm:       60"), "{add2_out}");
    assert!(add2_out.contains("cooldown_secs: 45"), "{add2_out}");
    assert!(add2_out.contains("stored in SecretStore"), "{add2_out}");
    assert!(!add2_out.contains(&key2), "raw key must not appear in stdout");
    assert!(
        !std::fs::read_to_string(sandbox.config_path())
            .expect("cfg")
            .contains(&key2)
    );
    let stored2 = sandbox
        .open_vault()
        .get(&k1_ref)
        .expect("vault get")
        .expect("stored k1");
    assert_eq!(stored2.as_str(), key2);

    let add3 = sandbox.run_ok(&[
        "provider",
        "key",
        "add",
        "openai",
        "--key-ref",
        "provider:openai:special",
        "--api-key",
        &key3,
        "--label",
        "special",
    ]);
    assert!(
        add3.contains("Added key 'provider:openai:special' to provider 'openai'"),
        "{add3}"
    );
    assert!(add3.contains("weight:        1"), "{add3}");
    assert!(!add3.contains(&key3), "raw key must not appear in stdout");
    assert!(
        !std::fs::read_to_string(sandbox.config_path())
            .expect("cfg")
            .contains(&key3)
    );
    assert_eq!(
        sandbox
            .open_vault()
            .get("provider:openai:special")
            .expect("get")
            .expect("stored special")
            .as_str(),
        key3
    );

    // Optional secret: adding a key entry without a secret still works and generates a distinct ref.
    let add4 = sandbox.run_ok(&["provider", "key", "add", "openai", "--label", "no-secret"]);
    let k2_ref = add4
        .lines()
        .find_map(|line| {
            line.strip_prefix("Added key '")
                .and_then(|rest| rest.split('\'').next())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| panic!("missing Added key line in:\n{add4}"));
    assert!(
        k2_ref.starts_with("provider:openai:k_") && k2_ref != k1_ref,
        "expected distinct k_<hex> ref, got k1={k1_ref} k2={k2_ref}"
    );
    assert!(add4.contains("secret:        not provided"), "{add4}");
    assert!(sandbox.open_vault().get(&k2_ref).expect("get").is_none());

    let cfg = sandbox.read_config();
    let provider = cfg.find_provider("openai").expect("openai");
    let k1 = provider.find_key_entry(&k1_ref).expect("k1 entry");
    assert_eq!(k1.label, "secondary");
    assert!(k1.enabled);
    assert_eq!(k1.weight, 3);
    assert_eq!(k1.max_rpm, Some(60));
    assert_eq!(k1.cooldown_secs, Some(45));
    let ks = provider.find_key_entry("provider:openai:special").expect("special entry");
    assert_eq!(ks.label, "special");
    assert_eq!(ks.weight, 1);
    assert_eq!(ks.max_rpm, None);
    assert_eq!(ks.cooldown_secs, None);

    let ls_all = sandbox.run_ok(&["provider", "key", "ls", "openai"]);
    let row_k1 = find_line_starting_with(&ls_all, &k1_ref);
    assert!(row_k1.contains("secondary"), "{row_k1}");
    assert!(row_k1.contains("inherit"), "{row_k1}");
    assert_eq!(row_k1.split_whitespace().last(), Some("yes"), "row_k1: {row_k1}");
    let row_sp = find_line_starting_with(&ls_all, "provider:openai:special");
    assert!(row_sp.contains("special"), "{row_sp}");
    assert_eq!(row_sp.split_whitespace().last(), Some("yes"), "row_sp: {row_sp}");
    let row_k2 = find_line_starting_with(&ls_all, &k2_ref);
    assert!(row_k2.contains("no-secret"), "{row_k2}");
    assert_eq!(row_k2.split_whitespace().last(), Some("no"), "row_k2: {row_k2}");

    // `provider test --key-ref` tests the selected logical key entry.
    let test_k1 = sandbox.run_ok(&["provider", "test", "openai", "--key-ref", &k1_ref]);
    assert!(test_k1.contains("OK:"), "{test_k1}");
    assert!(test_k1.contains(&format!("key_ref={k1_ref}")), "{test_k1}");
    assert!(
        !test_k1.contains(&key1) && !test_k1.contains(&key2) && !test_k1.contains(&key3),
        "provider test must not leak any raw key: {test_k1}"
    );
    let test_default = sandbox.run_ok(&["provider", "test", "openai"]);
    assert!(test_default.contains("OK:"), "{test_default}");
    assert!(
        test_default.contains("key_ref=provider:openai:default"),
        "{test_default}"
    );

    let test_missing = sandbox.run(&[
        "provider",
        "test",
        "openai",
        "--key-ref",
        "provider:openai:missing",
    ]);
    assert!(!test_missing.status.success());
    let missing_err = String::from_utf8_lossy(&test_missing.stderr);
    assert!(
        missing_err.contains("key_ref 'provider:openai:missing' not found"),
        "stderr: {missing_err}"
    );

    // Duplicate key_ref and unresolved env var must fail cleanly without adding entries.
    let dup = sandbox.run(&[
        "provider",
        "key",
        "add",
        "openai",
        "--key-ref",
        "provider:openai:special",
        "--label",
        "dup",
    ]);
    assert!(!dup.status.success());
    let dup_err = String::from_utf8_lossy(&dup.stderr);
    assert!(dup_err.contains("already exists"), "stderr: {dup_err}");

    let missing_env = sandbox.run(&[
        "provider",
        "key",
        "add",
        "openai",
        "--api-key-env",
        "PICA_TEST_UNSET_VAR",
    ]);
    assert!(!missing_env.status.success());
    let missing_env_err = String::from_utf8_lossy(&missing_env.stderr);
    assert!(missing_env_err.contains("PICA_TEST_UNSET_VAR"), "stderr: {missing_env_err}");
    assert_eq!(
        sandbox.read_config().find_provider("openai").expect("openai").keys.len(),
        4
    );

    let rm_out = sandbox.run_ok(&["provider", "key", "rm", "openai", &k1_ref]);
    assert!(
        rm_out.contains(&format!("Removed key '{k1_ref}' from provider 'openai'")),
        "{rm_out}"
    );
    let cfg_after = sandbox.read_config();
    let provider_after = cfg_after.find_provider("openai").expect("openai");
    assert!(provider_after.find_key_entry(&k1_ref).is_none());
    assert!(!provider_after.key_refs.contains(&k1_ref));
    assert_eq!(provider_after.keys.len(), 3);
    assert!(
        sandbox
            .open_vault()
            .get(&k1_ref)
            .expect("get")
            .is_none(),
        "key rm must delete the stored secret"
    );

    let rm_missing = sandbox.run(&["provider", "key", "rm", "openai", "provider:openai:missing"]);
    assert!(!rm_missing.status.success());
    let rm_missing_err = String::from_utf8_lossy(&rm_missing.stderr);
    assert!(
        rm_missing_err.contains("key_ref 'provider:openai:missing' not found"),
        "stderr: {rm_missing_err}"
    );
    let ls_missing = sandbox.run(&["provider", "key", "ls", "nope"]);
    assert!(!ls_missing.status.success());
    let ls_missing_err = String::from_utf8_lossy(&ls_missing.stderr);
    assert!(ls_missing_err.contains("provider not found: nope"), "stderr: {ls_missing_err}");
}

#[tokio::test]
async fn group_advanced_failover_pace_hold_and_cooldown_cli() {
    let sandbox = sandbox_with_closed_port();
    sandbox.run_ok(&["provider", "add", "openai", "--base-url", "http://127.0.0.1:1/v1"]);

    let add_out = sandbox.run_ok(&[
        "group",
        "add",
        "coding",
        "--models",
        "openai/gpt-4o",
        "--failover-statuses",
        "408, 429, 404",
        "--pace-hold",
        "--cooldown-base-secs",
        "30",
        "--cooldown-max-secs",
        "900",
    ]);
    assert!(add_out.contains("Configured group 'coding' with 1 member(s)"), "{add_out}");
    assert!(add_out.contains("pace_hold=true"), "{add_out}");
    assert!(add_out.contains("cooldown_base=30s"), "{add_out}");
    assert!(add_out.contains("cooldown_max=900s"), "{add_out}");
    assert!(add_out.contains("failover_statuses=408,429,404"), "{add_out}");

    let cfg = sandbox.read_config();
    let coding = cfg.find_group("coding").expect("coding group");
    assert!(coding.pace_hold);
    assert_eq!(coding.cooldown_base_secs, 30);
    assert_eq!(coding.cooldown_max_secs, 900);
    assert_eq!(coding.failover_on_statuses, vec![408, 429, 404]);

    let ls_out = sandbox.run_ok(&["group", "ls"]);
    let coding_line = find_line_starting_with(&ls_out, "coding ");
    assert!(coding_line.contains("pace_hold=true"), "{coding_line}");
    assert!(coding_line.contains("failover_statuses=408,429,404"), "{coding_line}");
    assert!(
        coding_line.contains("cooldown_base=30s cooldown_max=900s"),
        "{coding_line}"
    );

    // Default group hides default tuning details in `group ls`.
    sandbox.run_ok(&["group", "add", "plain", "--models", "openai/gpt-4o"]);
    let full_ls = sandbox.run_ok(&["group", "ls"]);
    let plain_line = find_line_starting_with(&full_ls, "plain ");
    assert!(!plain_line.contains("pace_hold="), "{plain_line}");
    assert!(!plain_line.contains("failover_statuses="), "{plain_line}");
    assert!(!plain_line.contains("cooldown_base="), "{plain_line}");

    // Duplicate statuses are deduplicated while preserving order.
    sandbox.run_ok(&[
        "group",
        "add",
        "dedup",
        "--models",
        "openai/gpt-4o",
        "--failover-statuses",
        "429, 429, 500",
    ]);
    let cfg2 = sandbox.read_config();
    let dedup = cfg2.find_group("dedup").expect("dedup");
    assert_eq!(dedup.failover_on_statuses, vec![429, 500]);
    assert!(!dedup.pace_hold);
    assert_eq!(dedup.cooldown_base_secs, 15);
    assert_eq!(dedup.cooldown_max_secs, 300);

    let bad_text = sandbox.run(&[
        "group",
        "add",
        "bad1",
        "--models",
        "openai/gpt-4o",
        "--failover-statuses",
        "abc",
    ]);
    assert!(!bad_text.status.success());
    assert!(
        String::from_utf8_lossy(&bad_text.stderr).contains("invalid HTTP status code 'abc'"),
        "stderr: {}",
        String::from_utf8_lossy(&bad_text.stderr)
    );
    let bad_range = sandbox.run(&[
        "group",
        "add",
        "bad2",
        "--models",
        "openai/gpt-4o",
        "--failover-statuses",
        "999",
    ]);
    assert!(!bad_range.status.success());
    assert!(
        String::from_utf8_lossy(&bad_range.stderr).contains("must be between 100 and 599"),
        "stderr: {}",
        String::from_utf8_lossy(&bad_range.stderr)
    );
    let bad_empty = sandbox.run(&[
        "group",
        "add",
        "bad3",
        "--models",
        "openai/gpt-4o",
        "--failover-statuses",
        ",",
    ]);
    assert!(!bad_empty.status.success());
    assert!(
        String::from_utf8_lossy(&bad_empty.stderr).contains("must list at least one"),
        "stderr: {}",
        String::from_utf8_lossy(&bad_empty.stderr)
    );
}

#[tokio::test]
async fn plugin_args_probe_and_models_cli() {
    let sandbox = sandbox_with_closed_port();
    let script_path = sandbox._tmp.path().join("mock-probe-plugin.sh");
    let script = r#"#!/bin/sh
IFS= read -r line
id=$(printf '%s\n' "$line" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p')
[ -n "$id" ] || id=1
case "$line" in
  *plugin.manifest*)
    if [ "$1" = "--profile" ] && [ "$2" = "work" ]; then
      printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"mock-plugin","name":"Mock Plugin","version":"1.2.3","protocol_version":1,"providers":["mock","alt"],"supports_quota":true,"supports_login":true}}\n' "$id"
    else
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32602,"message":"missing plugin args"}}\n' "$id"
    fi
    ;;
  *auth.status*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"authenticated":true,"account_label":"acct@example.com","details":"ready"}}\n' "$id"
    ;;
  *models.list*)
    printf '{"jsonrpc":"2.0","id":%s,"result":[{"id":"mock-pro","display_name":"Mock Pro","context_window":128000,"max_output_tokens":8192},{"id":"mock-lite","display_name":"Mock Lite"}]}\n' "$id"
    ;;
  *)
    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unsupported"}}\n' "$id"
    ;;
esac
"#;
    write_executable(&script_path, script);

    let add_out = sandbox.run_ok(&[
        "plugin",
        "add",
        "mock-plugin",
        script_path.to_str().expect("utf8"),
        "--providers",
        "mock,alt",
        "--arg",
        "--profile",
        "--arg",
        "work",
        "--enable",
    ]);
    assert!(add_out.contains("Registered plugin 'mock-plugin'"), "{add_out}");
    assert!(add_out.contains("enabled:    true"), "{add_out}");
    assert!(add_out.contains("providers:  mock, alt"), "{add_out}");
    assert!(add_out.contains("args:       --profile work"), "{add_out}");

    let entry = sandbox
        .read_config()
        .find_plugin("mock-plugin")
        .expect("plugin")
        .clone();
    assert_eq!(entry.args, vec!["--profile".to_string(), "work".to_string()]);
    assert!(entry.enabled);

    let probe_out = sandbox.run_ok(&["plugin", "probe", "mock-plugin"]);
    assert!(probe_out.contains("probe OK"), "{probe_out}");
    assert!(probe_out.contains("Mock Plugin v1.2.3"), "{probe_out}");
    assert!(probe_out.contains("id=mock-plugin"), "{probe_out}");
    assert!(probe_out.contains("protocol_version=1"), "{probe_out}");
    assert!(probe_out.contains("quota=true, login=true"), "{probe_out}");
    assert!(probe_out.contains("providers:    mock,alt"), "{probe_out}");
    assert!(probe_out.contains("authenticated=true"), "{probe_out}");
    assert!(probe_out.contains("acct@example.com"), "{probe_out}");
    assert!(probe_out.contains("ready"), "{probe_out}");

    let models_out = sandbox.run_ok(&["plugin", "models", "mock-plugin"]);
    assert!(models_out.contains("ID"), "{models_out}");
    let pro_row = find_line_starting_with(&models_out, "mock-pro");
    assert!(pro_row.contains("Mock Pro"), "{pro_row}");
    assert!(pro_row.contains("128000"), "{pro_row}");
    assert!(pro_row.contains("8192"), "{pro_row}");
    let lite_row = find_line_starting_with(&models_out, "mock-lite");
    assert!(lite_row.contains("Mock Lite"), "{lite_row}");
    let lite_cols: Vec<&str> = lite_row.split_whitespace().collect();
    assert_eq!(lite_cols.last().copied(), Some("-"), "{lite_row}");
    assert_eq!(
        lite_cols.get(lite_cols.len().saturating_sub(2)).copied(),
        Some("-"),
        "{lite_row}"
    );

    // Disabled or unknown plugins fail cleanly for probe/models.
    sandbox.run_ok(&["plugin", "disable", "mock-plugin"]);
    let probe_disabled = sandbox.run(&["plugin", "probe", "mock-plugin"]);
    assert!(!probe_disabled.status.success());
    assert!(String::from_utf8_lossy(&probe_disabled.stderr).contains("disabled"));
    let models_disabled = sandbox.run(&["plugin", "models", "mock-plugin"]);
    assert!(!models_disabled.status.success());
    assert!(String::from_utf8_lossy(&models_disabled.stderr).contains("disabled"));

    let probe_missing = sandbox.run(&["plugin", "probe", "missing"]);
    assert!(!probe_missing.status.success());
    assert!(String::from_utf8_lossy(&probe_missing.stderr).contains("plugin not found: missing"));
    let models_missing = sandbox.run(&["plugin", "models", "missing"]);
    assert!(!models_missing.status.success());
    assert!(String::from_utf8_lossy(&models_missing.stderr).contains("plugin not found: missing"));
}

#[tokio::test]
async fn usage_filters_export_prune_and_metrics_cli() {
    use chrono::{Duration as ChronoDuration, Utc};

    let sandbox = sandbox_with_closed_port();
    let db = UsageDb::open(&sandbox.pica_home.join("usage.db")).expect("open usage db");
    let now = Utc::now();
    let records = vec![
        UsageRecord {
            id: "req-1".to_string(),
            ts: now - ChronoDuration::minutes(5),
            client_key_id: Some("ck_1".to_string()),
            provider_id: "openai".to_string(),
            model_id: "gpt-4o".to_string(),
            group_id: Some("coding".to_string()),
            protocol: "openai_chat".to_string(),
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
            error_kind: None,
            agent_id: Some("codex".to_string()),
            source: None,
        },
        UsageRecord {
            id: "req-2".to_string(),
            ts: now - ChronoDuration::minutes(15),
            client_key_id: Some("ck_2".to_string()),
            provider_id: "anthropic".to_string(),
            model_id: "claude-sonnet-4".to_string(),
            group_id: Some("coding".to_string()),
            protocol: "anthropic".to_string(),
            status_code: 200,
            input_tokens: 200,
            output_tokens: 80,
            cache_read_tokens: 20,
            cache_write_tokens: 8,
            reasoning_tokens: 10,
            cost_usd: 0.02,
            latency_ms: 2000,
            ttft_ms: Some(240),
            redacted_count: 0,
            streamed: true,
            error_kind: None,
            agent_id: Some("claude-code".to_string()),
            source: None,
        },
        UsageRecord {
            id: "req-3".to_string(),
            ts: now - ChronoDuration::minutes(30),
            client_key_id: Some("ck_1".to_string()),
            provider_id: "openai".to_string(),
            model_id: "gpt-4o-mini".to_string(),
            group_id: Some("fast".to_string()),
            protocol: "openai_chat".to_string(),
            status_code: 500,
            input_tokens: 30,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.0,
            latency_ms: 500,
            ttft_ms: None,
            redacted_count: 1,
            streamed: false,
            error_kind: Some("upstream_500".to_string()),
            agent_id: Some("codex".to_string()),
            source: None,
        },
        UsageRecord {
            id: "req-old".to_string(),
            ts: now - ChronoDuration::days(40),
            client_key_id: Some("ck_old".to_string()),
            provider_id: "openai".to_string(),
            model_id: "gpt-4o".to_string(),
            group_id: Some("coding".to_string()),
            protocol: "openai_chat".to_string(),
            status_code: 200,
            input_tokens: 10,
            output_tokens: 5,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: 0.001,
            latency_ms: 100,
            ttft_ms: Some(50),
            redacted_count: 0,
            streamed: false,
            error_kind: None,
            agent_id: Some("codex".to_string()),
            source: None,
        },
    ];
    for rec in &records {
        db.record_request(rec).expect("record usage");
    }
    drop(db);

    // `--hours 0` means all time and prints extra latency/token metrics + by_model rows.
    let all_out = sandbox.run_ok(&["usage", "--hours", "0"]);
    assert!(all_out.contains("Usage summary (all time"), "{all_out}");
    assert!(all_out.contains("requests:   4 (errors: 1)"), "{all_out}");
    assert!(
        all_out.contains("tokens:     input=340 output=135 cache_read=30 cache_write=13 reasoning=30"),
        "{all_out}"
    );
    assert!(all_out.contains("latency:    median_ttft_ms="), "{all_out}");
    assert!(all_out.contains(" median_tps="), "{all_out}");
    assert!(all_out.contains("By model:"), "{all_out}");
    assert!(all_out.contains("CACHE_WRITE"), "{all_out}");
    assert!(all_out.contains("REASONING"), "{all_out}");
    let find_model_row = |out: &str, provider: &str, model: &str| -> String {
        out.lines()
            .find(|line| {
                let cols: Vec<&str> = line.split_whitespace().collect();
                cols.len() >= 11 && cols[0] == provider && cols[1] == model
            })
            .unwrap_or_else(|| panic!("missing by_model row {provider}/{model}:\n{out}"))
            .to_string()
    };
    let row_gpt4o = find_model_row(&all_out, "openai", "gpt-4o");
    let cols_gpt4o: Vec<&str> = row_gpt4o.split_whitespace().collect();
    assert_eq!(
        &cols_gpt4o[..9],
        &["openai", "gpt-4o", "2", "0", "110", "55", "10", "5", "20"],
        "row_gpt4o: {row_gpt4o}"
    );
    let row_mini = find_model_row(&all_out, "openai", "gpt-4o-mini");
    let cols_mini: Vec<&str> = row_mini.split_whitespace().collect();
    assert_eq!(
        &cols_mini[..9],
        &["openai", "gpt-4o-mini", "1", "1", "30", "0", "0", "0", "0"],
        "row_mini: {row_mini}"
    );
    let row_claude = find_model_row(&all_out, "anthropic", "claude-sonnet-4");
    let cols_claude: Vec<&str> = row_claude.split_whitespace().collect();
    assert_eq!(
        &cols_claude[..9],
        &["anthropic", "claude-sonnet-4", "1", "0", "200", "80", "20", "8", "10"],
        "row_claude: {row_claude}"
    );

    let filtered_out = sandbox.run_ok(&["usage", "--hours", "24", "--provider", "openai"]);
    assert!(filtered_out.contains("Usage summary (last 24h"), "{filtered_out}");
    assert!(filtered_out.contains("filters:    provider=openai"), "{filtered_out}");
    assert!(filtered_out.contains("requests:   2 (errors: 1)"), "{filtered_out}");
    assert!(
        filtered_out.contains("tokens:     input=130 output=50 cache_read=10 cache_write=5 reasoning=20"),
        "{filtered_out}"
    );
    assert!(!filtered_out.contains("claude-sonnet-4"), "filter must exclude anthropic: {filtered_out}");

    let combined_out = sandbox.run_ok(&[
        "usage",
        "--hours",
        "0",
        "--provider",
        "openai",
        "--model",
        "gpt-4o",
        "--group",
        "coding",
        "--client-key",
        "ck_1",
        "--agent",
        "codex",
    ]);
    assert!(
        combined_out
            .contains("filters:    provider=openai, model=gpt-4o, group=coding, client_key=ck_1, agent=codex"),
        "{combined_out}"
    );
    assert!(combined_out.contains("requests:   1 (errors: 0)"), "{combined_out}");
    assert!(
        combined_out.contains("tokens:     input=100 output=50 cache_read=10 cache_write=5 reasoning=20"),
        "{combined_out}"
    );

    // Export JSON / CSV on stdout.
    let json_out = sandbox.run_ok(&["usage", "--hours", "0", "--export", "json"]);
    let parsed: Vec<Value> = serde_json::from_str(&json_out).expect("usage json export");
    assert_eq!(parsed.len(), 4);
    let ids: Vec<&str> = parsed.iter().filter_map(|v| v["id"].as_str()).collect();
    assert!(
        ids.contains(&"req-1")
            && ids.contains(&"req-2")
            && ids.contains(&"req-3")
            && ids.contains(&"req-old"),
        "ids: {ids:?}"
    );
    let req1_obj = parsed.iter().find(|v| v["id"] == "req-1").expect("req-1 export");
    assert_eq!(req1_obj["cache_write_tokens"], 5);
    assert_eq!(req1_obj["reasoning_tokens"], 20);
    assert_eq!(req1_obj["agent_id"], "codex");

    let json_filtered =
        sandbox.run_ok(&["usage", "--hours", "24", "--provider", "anthropic", "--export", "json"]);
    let parsed_filtered: Vec<Value> =
        serde_json::from_str(&json_filtered).expect("filtered export");
    assert_eq!(parsed_filtered.len(), 1);
    assert_eq!(parsed_filtered[0]["id"], "req-2");

    let csv_out = sandbox.run_ok(&["usage", "--hours", "0", "--export", "csv"]);
    let csv_lines: Vec<&str> = csv_out.lines().collect();
    assert_eq!(csv_lines.len(), 5, "csv output: {csv_out}");
    assert_eq!(
        csv_lines[0],
        "id,ts,client_key_id,provider_id,model_id,group_id,agent_id,protocol,status_code,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,reasoning_tokens,cost_usd,latency_ms,ttft_ms,redacted_count,streamed,error_kind,source"
    );
    let req1_csv = csv_lines
        .iter()
        .find(|l| l.starts_with("req-1,"))
        .unwrap_or_else(|| panic!("missing req-1 csv:\n{csv_out}"));
    assert!(
        req1_csv.contains(",ck_1,openai,gpt-4o,coding,codex,openai_chat,200,100,50,10,5,20,0.012345,1200,180,2,true,,gateway"),
        "req1_csv: {req1_csv}"
    );
    let req_old_csv = csv_lines
        .iter()
        .find(|l| l.starts_with("req-old,"))
        .unwrap_or_else(|| panic!("missing req-old csv:\n{csv_out}"));
    assert!(
        req_old_csv.contains(",ck_old,openai,gpt-4o,coding,codex,openai_chat,200,10,5,0,0,0,0.001000,100,50,0,false,,gateway"),
        "req_old_csv: {req_old_csv}"
    );

    // `--prune-days` removes records older than the cutoff and reports the count.
    let prune_out = sandbox.run_ok(&["usage", "--prune-days", "30"]);
    assert!(
        prune_out.contains("Pruned 1 usage/redaction record(s) older than 30 day(s)."),
        "{prune_out}"
    );
    let json_after = sandbox.run_ok(&["usage", "--hours", "0", "--export", "json"]);
    let parsed_after: Vec<Value> = serde_json::from_str(&json_after).expect("after prune export");
    assert_eq!(parsed_after.len(), 3);
    assert!(parsed_after.iter().all(|v| v["id"] != "req-old"));
    let summary_after = sandbox.run_ok(&["usage", "--hours", "0"]);
    assert!(summary_after.contains("requests:   3 (errors: 1)"), "{summary_after}");
}

#[tokio::test]
async fn usage_scans_local_sessions_dedups_and_filters_by_source() {
    use chrono::{Duration as ChronoDuration, Utc};

    let sandbox = sandbox_with_closed_port();
    let db = UsageDb::open(&sandbox.pica_home.join("usage.db")).expect("open usage db");
    let now = Utc::now();
    let gw_ts = now - ChronoDuration::minutes(10);
    let omp_ts = now - ChronoDuration::minutes(6);
    let agy_ts = now - ChronoDuration::minutes(3);

    db.record_request(&UsageRecord {
        id: "gw-1".to_string(),
        ts: gw_ts,
        client_key_id: Some("ck_local".to_string()),
        provider_id: "openai".to_string(),
        model_id: "gpt-4o".to_string(),
        group_id: Some("coding".to_string()),
        protocol: "openai_chat".to_string(),
        status_code: 200,
        input_tokens: 1000,
        output_tokens: 200,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        cost_usd: 0.005,
        latency_ms: 800,
        ttft_ms: Some(120),
        redacted_count: 0,
        streamed: true,
        error_kind: None,
        agent_id: Some("omp".to_string()),
        source: None,
    })
    .expect("record gw request");
    drop(db);

    // Synthetic omp session: 1 direct call + 1 via_pica call (must be excluded from local).
    let omp_file = sandbox
        .local_sessions_home
        .join(".omp/agent/sessions/workspace/sess-e2e.jsonl");
    std::fs::create_dir_all(omp_file.parent().expect("omp parent")).expect("mkdir omp");
    let omp_content = format!(
        concat!(
            "{{\"type\":\"session\",\"id\":\"omp-e2e\",\"timestamp\":\"{}\"}}\n",
            "{{\"type\":\"message\",\"id\":\"m-direct\",\"timestamp\":\"{}\",\"message\":{{\"role\":\"assistant\",\"provider\":\"anthropic\",\"model\":\"claude-sonnet-4-20250514\",\"usage\":{{\"input\":2000,\"output\":500,\"cacheRead\":100,\"cacheWrite\":50,\"cost\":{{\"total\":0.042}}}}}}}}\n",
            "{{\"type\":\"model_usage\",\"id\":\"u-pica\",\"timestamp\":\"{}\",\"provider\":\"pica\",\"model\":\"openai/gpt-4o\",\"usage\":{{\"input\":1000,\"output\":200,\"cacheRead\":0,\"cacheWrite\":0,\"cost\":{{\"total\":0.005}}}}}}\n"
        ),
        (now - ChronoDuration::minutes(20)).to_rfc3339(),
        omp_ts.to_rfc3339(),
        gw_ts.to_rfc3339(),
    );
    std::fs::write(&omp_file, omp_content).expect("write omp session");

    // Synthetic agy-cli session: 1 direct PLANNER_RESPONSE call.
    let agy_file = sandbox.local_sessions_home.join(
        ".gemini/antigravity-cli/brain/conv-cli-e2e/.system_generated/logs/transcript_full.jsonl",
    );
    std::fs::create_dir_all(agy_file.parent().expect("agy parent")).expect("mkdir agy");
    let agy_content = format!(
        "{{\"type\":\"PLANNER_RESPONSE\",\"source\":\"MODEL\",\"step_index\":1,\"created_at\":\"{}\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":1000,\"output_tokens\":250,\"cache_read_tokens\":0,\"reasoning_tokens\":50}}\n",
        agy_ts.to_rfc3339()
    );
    std::fs::write(&agy_file, agy_content).expect("write agy session");

    // `--no-sync` skips scanning local session files.
    let no_sync_out = sandbox.run_ok(&["usage", "--hours", "24", "--no-sync"]);
    assert!(no_sync_out.contains("requests:   1 (errors: 0)"), "{no_sync_out}");
    assert!(
        no_sync_out.contains("Local direct:       0 reqs | 0 tok | $0.0000  (0 files indexed)"),
        "{no_sync_out}"
    );

    // Default `--source all` scans local sessions, dedups via_pica, and prints breakdown + tags.
    let all_out = sandbox.run_ok(&["usage", "--hours", "24"]);
    assert!(all_out.contains("requests:   3 (errors: 0)"), "{all_out}");
    assert!(
        all_out.contains("Gateway (via pica): 1 reqs | 1200 tok | $0.0050"),
        "{all_out}"
    );
    assert!(all_out.contains("Local direct:       2 reqs |"), "{all_out}");
    assert!(all_out.contains("agy-cli"), "{all_out}");
    assert!(all_out.contains("omp"), "{all_out}");
    assert!(all_out.contains("2 files indexed"), "{all_out}");
    assert!(all_out.contains("[GW]"), "{all_out}");
    assert!(all_out.contains("[LOC]"), "{all_out}");

    // `pica status` offline DB fallback shows GW/Local split once local calls are indexed.
    let status_out = sandbox.run_ok(&["status"]);
    assert!(
        status_out.contains("24h usage:          3 reqs (GW: 1, Local: 2)"),
        "status_out: {status_out}"
    );

    // `--source gateway` and alias `--source through`.
    let gw_json = sandbox.run_ok(&["usage", "--hours", "24", "--source", "gateway", "--json"]);
    let gw_val: Value = serde_json::from_str(&gw_json).expect("gw json");
    assert_eq!(gw_val["summary"]["total_requests"], 1);
    assert_eq!(gw_val["summary"]["source_breakdown"]["gateway"]["requests"], 1);
    assert_eq!(gw_val["summary"]["source_breakdown"]["local"]["requests"], 2);
    let gw_recent = gw_val["recent_requests"].as_array().expect("recent array");
    assert_eq!(gw_recent.len(), 1);
    assert_eq!(gw_recent[0]["source"], "gateway");
    assert_eq!(gw_recent[0]["id"], "gw-1");

    let through_out = sandbox.run_ok(&["usage", "--hours", "24", "--source", "through"]);
    assert!(through_out.contains("requests:   1 (errors: 0)"), "{through_out}");

    // `--source local` and alias `--source direct`.
    let loc_json = sandbox.run_ok(&["usage", "--hours", "24", "--source", "local", "--json"]);
    let loc_val: Value = serde_json::from_str(&loc_json).expect("loc json");
    assert_eq!(loc_val["summary"]["total_requests"], 2);
    let loc_recent = loc_val["recent_requests"].as_array().expect("local recent");
    assert_eq!(loc_recent.len(), 2);
    assert!(loc_recent.iter().all(|r| r["source"] == "local"));

    let direct_out = sandbox.run_ok(&["usage", "--hours", "24", "--source", "direct"]);
    assert!(direct_out.contains("requests:   2 (errors: 0)"), "{direct_out}");
    assert!(direct_out.contains("[LOC]"), "{direct_out}");
    assert!(!direct_out.contains("[GW]"), "{direct_out}");

    // `--export csv` includes the `source` column for both gateway and local records.
    let csv_out = sandbox.run_ok(&["usage", "--hours", "24", "--export", "csv"]);
    let csv_lines: Vec<&str> = csv_out.lines().collect();
    assert_eq!(csv_lines.len(), 4, "csv_out: {csv_out}");
    assert!(csv_lines[0].ends_with(",source"), "csv header: {}", csv_lines[0]);
    assert!(csv_lines.iter().skip(1).any(|l| l.ends_with(",gateway")), "{csv_out}");
    assert_eq!(
        csv_lines.iter().skip(1).filter(|l| l.ends_with(",local")).count(),
        2,
        "{csv_out}"
    );

    // Invalid `--source` fails cleanly.
    let bad = sandbox.run(&["usage", "--source", "bogus"]);
    assert!(!bad.status.success());
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("invalid --source value"),
        "stderr: {}",
        String::from_utf8_lossy(&bad.stderr)
    );
}

#[tokio::test]
async fn quotas_command_live_cards_and_offline_fallback() {
    use chrono::{Duration as ChronoDuration, Utc};

    // 1. Offline fallback reads cached QuotaSignal rows from usage.db without panicking.
    let offline_sandbox = sandbox_with_closed_port();
    let db = UsageDb::open(&offline_sandbox.pica_home.join("usage.db")).expect("open usage db");
    let now = Utc::now();
    db.upsert_quota(&QuotaSignal {
        member_key: "openai:gpt-4o:provider:openai:default".to_string(),
        window_name: "rpm".to_string(),
        remaining_pct: 64.5,
        resets_at: Some(now + ChronoDuration::minutes(95)),
        remaining_usd: Some(4.25),
        updated_at: now,
    })
    .expect("upsert quota");
    drop(db);

    let offline_out = offline_sandbox.run_ok(&["quotas"]);
    assert!(
        offline_out.contains("Daemon not running; showing cached gateway quota snapshots."),
        "{offline_out}"
    );
    assert!(
        offline_out.contains("openai:gpt-4o:provider:openai:default"),
        "{offline_out}"
    );
    assert!(offline_out.contains("64.5% left"), "{offline_out}");
    assert!(offline_out.contains("$4.2500 remaining"), "{offline_out}");

    let offline_json = offline_sandbox.run_ok(&["quotas", "--json"]);
    let parsed_offline: Value = serde_json::from_str(&offline_json).expect("offline json");
    assert_eq!(parsed_offline["source"], "cache");
    assert_eq!(parsed_offline["daemon_running"], false);
    assert_eq!(parsed_offline["quotas"].as_array().expect("quotas").len(), 1);
    let offline_cards = parsed_offline["cards"].as_array().expect("cards");
    assert_eq!(offline_cards.len(), 1);
    assert_eq!(
        offline_cards[0]["name"],
        "openai:gpt-4o:provider:openai:default"
    );
    assert_eq!(offline_cards[0]["stale"], true);
    assert_eq!(offline_cards[0]["windows"][0]["label"], "rpm");

    // `--refresh` when daemon is stopped must exit non-zero instead of returning stale cache.
    let refresh_offline = offline_sandbox.run(&["quotas", "--refresh"]);
    assert!(
        !refresh_offline.status.success(),
        "expected non-zero exit for --refresh when daemon is stopped"
    );
    let refresh_offline_err = String::from_utf8_lossy(&refresh_offline.stderr);
    assert!(
        refresh_offline_err.contains("daemon is not running"),
        "stderr: {refresh_offline_err}"
    );

    // 2. Live daemon GET /api/quotas/cards and POST /api/quotas/cards/refresh.
    let resets = (now + ChronoDuration::minutes(192)).to_rfc3339();
    let body = serde_json::json!({
        "cards": [
            {
                "kind": "subscription",
                "name": "Codex",
                "plan": "Pro",
                "account": "dev@example.com",
                "windows": [
                    {
                        "label": "5h window",
                        "remaining_pct": 87.0,
                        "used_pct": 13.0,
                        "resets_at": resets,
                        "pool": "primary"
                    }
                ],
                "stale": false
            },
            {
                "kind": "balance",
                "name": "OpenRouter",
                "balance": "$18.40",
                "balance_parts": [{"label": "credits", "amount": 18.4}],
                "windows": []
            }
        ]
    })
    .to_string();
    let http_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let mock = start_recording_http_mock(http_resp);
    let live_sandbox = CliSandbox::new();
    live_sandbox.write_config(|cfg| {
        cfg.gateway.host = "127.0.0.1".to_string();
        cfg.gateway.port = mock.server.addr.port();
    });
    let local_key = live_sandbox.run_ok(&["key", "local"]).trim().to_string();

    let live_out = live_sandbox.run_ok(&["quotas"]);
    assert!(live_out.contains("Codex (subscription · plan=Pro · dev@example.com)"), "{live_out}");
    assert!(live_out.contains("87% left"), "{live_out}");
    assert!(live_out.contains("[█████████░]"), "{live_out}");
    assert!(live_out.contains("OpenRouter (balance)"), "{live_out}");
    assert!(live_out.contains("balance: $18.40"), "{live_out}");

    let refresh_json = live_sandbox.run_ok(&["quotas", "--refresh", "--json"]);
    let parsed_live: Value = serde_json::from_str(&refresh_json).expect("live json");
    assert_eq!(parsed_live["cards"].as_array().expect("cards").len(), 2);

    let reqs = mock.requests();
    assert_eq!(reqs.len(), 2, "requests: {reqs:?}");
    assert!(reqs[0].starts_with("GET /api/quotas/cards HTTP/1.1\r\n"), "{}", reqs[0]);
    assert!(
        reqs[1].starts_with("POST /api/quotas/cards/refresh HTTP/1.1\r\n"),
        "{}",
        reqs[1]
    );
    assert!(
        reqs[0].to_ascii_lowercase().contains(&format!(
            "authorization: bearer {}",
            local_key.to_ascii_lowercase()
        )),
        "{}",
        reqs[0]
    );
}

#[tokio::test]
async fn provider_add_existing_preserves_models_and_extra_headers() {
    let sandbox = sandbox_with_closed_port();
    let mock = start_http_mock(r#"{"object":"list","data":[{"id":"gpt-4o"}]}"#);
    let base = format!("{}/v1", mock.url);

    sandbox.run_ok(&[
        "provider",
        "add",
        "custom-merge",
        "--base-url",
        &base,
        "--protocol",
        "openai_chat",
        "--name",
        "Initial Name",
        "--key",
        "sk-initial-key-123456",
    ]);

    sandbox.write_config(|cfg| {
        let p = cfg.find_provider_mut("custom-merge").expect("provider exists");
        p.models.push(pica_core::ModelInfo {
            id: "my-custom-model".to_string(),
            display_name: "My Custom Model".to_string(),
            context_window: 32_768,
            max_output_tokens: 4_096,
            input_price_per_m: 1.0,
            output_price_per_m: 2.0,
            cached_input_price_per_m: 0.0,
            cache_write_price_per_m: 0.0,
            supports_vision: false,
            supports_reasoning: false,
            supports_tools: true,
            reasoning_levels: Vec::new(),
            enabled: true,
            upstream_id: None,
            user_modified: true,
        });
        p.extra_headers
            .insert("X-Custom-Header".to_string(), "keep-me".to_string());
        p.extra_query_params
            .insert("api-version".to_string(), "2026-01".to_string());
        p.timeout_secs = Some(45);
        p.skip_redaction = Some(true);
        p.icon_url = Some("https://example.com/icon.png".to_string());
        p.keys.push(pica_core::ProviderKeyEntry {
            key_ref: "provider:custom-merge:extra".to_string(),
            label: "backup".to_string(),
            enabled: true,
            proxy_mode: pica_core::ProxyMode::Inherit,
            weight: 2,
            max_rpm: None,
            cooldown_secs: None,
        });
        p.sync_key_refs();
    });

    // Update only the display name and add/re-enable default key.
    sandbox.run_ok(&[
        "provider",
        "add",
        "custom-merge",
        "--name",
        "Updated Name",
        "--key",
        "sk-updated-key-654321",
    ]);

    let cfg = sandbox.read_config();
    let p = cfg.find_provider("custom-merge").expect("provider still exists");
    assert_eq!(p.name, "Updated Name");
    assert_eq!(p.base_url, base);
    assert_eq!(p.models.len(), 1);
    assert_eq!(p.models[0].id, "my-custom-model");
    assert_eq!(
        p.extra_headers.get("X-Custom-Header").map(String::as_str),
        Some("keep-me")
    );
    assert_eq!(
        p.extra_query_params.get("api-version").map(String::as_str),
        Some("2026-01")
    );
    assert_eq!(p.timeout_secs, Some(45));
    assert_eq!(p.skip_redaction, Some(true));
    assert_eq!(p.icon_url.as_deref(), Some("https://example.com/icon.png"));
    assert!(p.find_key_entry("provider:custom-merge:extra").is_some());
    assert!(p.find_key_entry("provider:custom-merge:default").is_some());
    assert_eq!(
        sandbox
            .open_vault()
            .get("provider:custom-merge:default")
            .expect("vault get")
            .expect("updated key")
            .as_str(),
        "sk-updated-key-654321"
    );
}

#[tokio::test]
async fn usage_rejects_mutually_exclusive_export_json_prune_flags() {
    let sandbox = sandbox_with_closed_port();
    let err1 = sandbox.run(&["usage", "--export", "csv", "--json"]);
    assert!(!err1.status.success(), "--export csv --json must fail");
    let stderr1 = String::from_utf8_lossy(&err1.stderr);
    assert!(stderr1.contains("cannot be used with"), "stderr: {stderr1}");

    let err2 = sandbox.run(&["usage", "--export", "csv", "--prune-days", "30"]);
    assert!(!err2.status.success(), "--export csv --prune-days must fail");

    let err3 = sandbox.run(&["usage", "--json", "--prune-days", "30"]);
    assert!(!err3.status.success(), "--json --prune-days must fail");
}

#[tokio::test]
async fn provider_test_forwards_extra_query_params_via_shared_probe() {
    let sandbox = sandbox_with_closed_port();
    let body = r#"{"object":"list","data":[{"id":"gpt-4o"}]}"#;
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let mock = start_recording_http_mock(resp);
    let base = format!("{}/v1", mock.server.url);

    sandbox.run_ok(&[
        "provider",
        "add",
        "qp-test",
        "--base-url",
        &base,
        "--protocol",
        "openai_chat",
        "--key",
        "sk-qp-test-123456",
    ]);
    sandbox.write_config(|cfg| {
        let p = cfg.find_provider_mut("qp-test").expect("qp-test exists");
        p.extra_query_params
            .insert("api-version".to_string(), "2026-05-01".to_string());
    });

    let out = sandbox.run_ok(&["provider", "test", "qp-test"]);
    assert!(out.contains("OK:"), "stdout: {out}");

    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1, "requests: {reqs:?}");
    let first_line = reqs[0].lines().next().unwrap_or("");
    assert!(
        first_line.contains("api-version=2026-05-01"),
        "expected extra_query_params in request line, got: {first_line}"
    );
}

#[tokio::test]
async fn provider_fetch_models_and_test_multi_key_failover() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);

    let handle = std::thread::spawn(move || {
        while !stop_clone.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                    let resp = if req.contains("authorization: bearer sk-good-cli-2") {
                        let body = r#"{"object":"list","data":[{"id":"gpt-4o"},{"id":"gpt-4o-mini"}]}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        let body = r#"{"error":{"message":"invalid api key"}}"#;
                        format!(
                            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    };
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let sandbox = sandbox_with_closed_port();
    let base = format!("http://127.0.0.1:{}/v1", addr.port());

    sandbox.run_ok(&[
        "provider",
        "add",
        "multi-cli",
        "--base-url",
        &base,
        "--protocol",
        "openai_chat",
        "--key",
        "sk-bad-cli-1",
    ]);
    sandbox.run_ok(&[
        "provider",
        "key",
        "add",
        "multi-cli",
        "--key-ref",
        "provider:multi-cli:k2",
        "--api-key",
        "sk-good-cli-2",
    ]);

    let fetch_out = sandbox.run_ok(&["provider", "fetch-models", "multi-cli"]);
    assert!(fetch_out.contains("Fetched 2 model(s)"), "{fetch_out}");

    let test_out = sandbox.run_ok(&["provider", "test", "multi-cli"]);
    assert!(test_out.contains("OK:"), "{test_out}");
    assert!(test_out.contains("key_ref=provider:multi-cli:k2"), "{test_out}");

    let explicit_fail = sandbox.run(&[
        "provider",
        "test",
        "multi-cli",
        "--key-ref",
        "provider:multi-cli:default",
    ]);
    assert!(
        !explicit_fail.status.success(),
        "explicit --key-ref to bad key must still fail"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = std::net::TcpStream::connect(addr);
    let _ = handle.join();
}

#[tokio::test]
async fn config_export_and_import_cli_redacted_and_validated() {
    let sandbox = sandbox_with_closed_port();
    let raw_secret = "sk-cli-config-secret-1234567890abcdef";
    sandbox.run_ok(&[
        "provider",
        "add",
        "openai",
        "--base-url",
        "https://api.openai.com/v1",
        "--key",
        raw_secret,
    ]);

    let export_path = sandbox._tmp.path().join("backup.json");
    let export_out = sandbox.run_ok(&[
        "config",
        "export",
        "-o",
        export_path.to_str().expect("utf8"),
    ]);
    assert!(export_out.contains("Exported redacted configuration"), "{export_out}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&export_path)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let exported_raw = std::fs::read_to_string(&export_path).expect("read export");
    assert!(!exported_raw.contains(raw_secret));
    let mut exported_json: Value = serde_json::from_str(&exported_raw).expect("parse export");
    assert_eq!(exported_json["version"], 1);

    // Tampered import containing non-integer or unsupported version must be rejected.
    for bad_ver in [
        serde_json::json!("2"),
        serde_json::json!("1"),
        serde_json::json!(true),
        serde_json::json!(1.5),
        serde_json::Value::Null,
    ] {
        let bad_ver_path = sandbox._tmp.path().join("bad-ver-backup.json");
        let mut bad_ver_json = exported_json.clone();
        bad_ver_json["version"] = bad_ver.clone();
        std::fs::write(
            &bad_ver_path,
            serde_json::to_string_pretty(&bad_ver_json).unwrap(),
        )
        .expect("write bad ver");
        let bad_ver_import = sandbox.run(&["config", "import", bad_ver_path.to_str().expect("utf8")]);
        assert!(
            !bad_ver_import.status.success(),
            "non-integer/unsupported version {bad_ver} import must fail"
        );
    }

    // Tampered import containing raw secret must be rejected.
    let bad_path = sandbox._tmp.path().join("bad-backup.json");
    let mut bad_json = exported_json.clone();
    bad_json["config"]["providers"][0]["key_refs"] =
        serde_json::json!(["sk-ant-api03-raw-injected-secret-123456"]);
    std::fs::write(&bad_path, serde_json::to_string_pretty(&bad_json).unwrap()).expect("write bad");
    let bad_import = sandbox.run(&["config", "import", bad_path.to_str().expect("utf8")]);
    assert!(!bad_import.status.success(), "raw secret import must fail");

    // Valid modified import updates config cleanly.
    exported_json["config"]["providers"][0]["name"] = serde_json::json!("Restored OpenAI");
    let good_path = sandbox._tmp.path().join("good-backup.json");
    std::fs::write(&good_path, serde_json::to_string_pretty(&exported_json).unwrap())
        .expect("write good");
    let import_out = sandbox.run_ok(&["config", "import", good_path.to_str().expect("utf8")]);
    assert!(import_out.contains("Imported configuration"), "{import_out}");
    assert_eq!(
        sandbox
            .read_config()
            .find_provider("openai")
            .expect("openai")
            .name,
        "Restored OpenAI"
    );

    // Reject empty `{}`, unrelated `package.json`, malformed envelopes, and `schema_version != 1`.
    for (label, payload) in [
        ("empty-obj", serde_json::json!({})),
        (
            "package-json",
            serde_json::json!({"name": "app", "version": "2.0.0"}),
        ),
        ("missing-version", serde_json::json!({"config": {}})),
        ("empty-config-inner", serde_json::json!({"version": 1, "config": {}})),
        ("bad-schema-version", {
            let mut v2 = exported_json.clone();
            v2["config"]["schema_version"] = serde_json::json!(2);
            v2
        }),
    ] {
        let p = sandbox._tmp.path().join(format!("reject-{label}.json"));
        std::fs::write(&p, serde_json::to_string_pretty(&payload).unwrap()).expect("write bad");
        let res = sandbox.run(&["config", "import", p.to_str().expect("utf8")]);
        assert!(
            !res.status.success(),
            "config import must reject {label}: stdout={} stderr={}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        );
    }

    // Proxy credentials are stripped on export, re-import cleanly, and raw proxy passwords are rejected on import.
    sandbox.write_config(|cfg| {
        cfg.gateway.default_proxy = Some("http://gwuser:GwProxyPass99@127.0.0.1:7890".to_string());
        if let Some(p) = cfg.find_provider_mut("openai") {
            p.proxy = Some("http://leguser:LegProxyPass88@127.0.0.1:7891".to_string());
            p.proxy_mode = pica_core::ProxyMode::Custom {
                url: "http://provuser:ProvProxyPass77@127.0.0.1:7892".to_string(),
            };
            if let Some(k) = p.keys.first_mut() {
                k.proxy_mode = pica_core::ProxyMode::Custom {
                    url: "socks5h://keyuser:KeyProxyPass66@127.0.0.1:1080".to_string(),
                };
            }
        }
    });

    let proxy_export_path = sandbox._tmp.path().join("proxy-backup.json");
    sandbox.run_ok(&[
        "config",
        "export",
        "-o",
        proxy_export_path.to_str().expect("utf8"),
    ]);
    let proxy_export_raw = std::fs::read_to_string(&proxy_export_path).expect("read proxy export");
    for secret in [
        "GwProxyPass99",
        "LegProxyPass88",
        "ProvProxyPass77",
        "KeyProxyPass66",
    ] {
        assert!(
            !proxy_export_raw.contains(secret),
            "exported config must strip proxy password '{secret}'"
        );
    }
    assert!(proxy_export_raw.contains("http://127.0.0.1:7890"));
    assert!(proxy_export_raw.contains("socks5h://127.0.0.1:1080"));

    // Stripped export re-imports cleanly.
    sandbox.run_ok(&[
        "config",
        "import",
        proxy_export_path.to_str().expect("utf8"),
    ]);
    assert_eq!(
        sandbox.read_config().gateway.default_proxy.as_deref(),
        Some("http://127.0.0.1:7890")
    );

    // Import containing an embedded proxy password must be rejected.
    let mut bad_proxy_json: Value = serde_json::from_str(&proxy_export_raw).expect("parse");
    bad_proxy_json["config"]["gateway"]["default_proxy"] =
        serde_json::json!("http://alice:InjectedProxyPass123@127.0.0.1:7890");
    let bad_proxy_path = sandbox._tmp.path().join("bad-proxy-import.json");
    std::fs::write(
        &bad_proxy_path,
        serde_json::to_string_pretty(&bad_proxy_json).unwrap(),
    )
    .expect("write bad proxy");
    let bad_proxy_res = sandbox.run(&["config", "import", bad_proxy_path.to_str().expect("utf8")]);
    assert!(
        !bad_proxy_res.status.success(),
        "config import must reject URL with embedded proxy password"
    );
}

#[tokio::test]
async fn plugin_login_forwards_optional_auth_params() {
    let sandbox = sandbox_with_closed_port();
    let captured_path = sandbox._tmp.path().join("login-rpc.ndjson");
    let script_path = sandbox._tmp.path().join("login-params-plugin.sh");
    let script = format!(
        r#"#!/bin/sh
IFS= read -r line
printf '%s\n' "$line" >> '{}'
id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
printf '{{"jsonrpc":"2.0","id":%s,"result":{{"authenticated":true,"account_label":"ok-user","details":"logged in"}}}}\n' "$id"
"#,
        captured_path.display()
    );
    write_executable(&script_path, &script);

    sandbox.run_ok(&[
        "plugin",
        "add",
        "login-plug",
        script_path.to_str().expect("utf8"),
        "--enable",
    ]);

    sandbox.run_ok(&[
        "plugin",
        "login",
        "login-plug",
        "--api-key",
        "oc-key-123",
        "--code",
        "oauth-code-456",
        "--method-index",
        "1",
        "--site",
        "us-west",
    ]);

    sandbox.run_ok(&["plugin", "login", "login-plug"]);

    let captured = std::fs::read_to_string(&captured_path).expect("captured");
    let mut lines = captured.lines();
    let rpc1: Value = serde_json::from_str(lines.next().expect("line 1")).expect("rpc1");
    assert_eq!(rpc1["method"], "auth.login");
    assert_eq!(rpc1["params"]["api_key"], "oc-key-123");
    assert_eq!(rpc1["params"]["code"], "oauth-code-456");
    assert_eq!(rpc1["params"]["method_index"], 1);
    assert_eq!(rpc1["params"]["site"], "us-west");

    let rpc2: Value = serde_json::from_str(lines.next().expect("line 2")).expect("rpc2");
    assert_eq!(rpc2["method"], "auth.login");
    assert!(rpc2.get("params").is_none() || rpc2["params"].is_null());
}

#[tokio::test]
async fn plugin_login_preserves_two_step_pkce_state_via_running_daemon() {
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

    let sandbox = CliSandbox::new();
    let port = reserve_free_port();
    sandbox.write_config(|cfg| {
        cfg.gateway.host = "127.0.0.1".to_string();
        cfg.gateway.port = port;
    });

    let pkce_plugin = sandbox._tmp.path().join("pkce-cli-plugin.mjs");
    std::fs::write(
        &pkce_plugin,
        r#"import crypto from 'node:crypto';
export default async function PkceCliPlugin() {
  return {
    auth: {
      provider: 'pkce-cli',
      methods: [{
        type: 'oauth',
        label: 'PKCE Check',
        async authorize() {
          const verifier = crypto.randomBytes(12).toString('hex');
          return {
            url: 'https://auth.example/authorize?state=' + verifier,
            instructions: 'Submit verifier as code',
            method: 'code',
            async callback(code) {
              if (code === verifier) {
                return {
                  type: 'success',
                  access: 'tok_' + verifier,
                  refresh: 'ref_' + verifier,
                  expires: Date.now() + 3600000,
                };
              }
              return { type: 'failed', error: 'PKCE verifier mismatch' };
            },
          };
        },
      }],
      async loader() { return {}; },
    },
  };
}
"#,
    )
    .expect("write pkce plugin");

    let mut serve_child = sandbox.spawn_pica(&["serve"], &[]);
    assert!(
        wait_for_health(port).await,
        "pica serve did not become healthy on port {port}"
    );

    // Ensure local-key exists and register plugin (notifies running daemon to reload).
    let _ = sandbox.run_ok(&["key", "local"]);
    sandbox.run_ok(&[
        "plugin",
        "add",
        "pkce-cli",
        bridge_bin.to_str().expect("utf8"),
        "--arg",
        "--plugin",
        "--arg",
        pkce_plugin.to_str().expect("utf8"),
        "--providers",
        "pkce-cli",
        "--enable",
    ]);

    let probe_out = sandbox.run_ok(&["plugin", "probe", "pkce-cli"]);
    assert!(
        probe_out.contains("quota=false, login=true, http_fetch=true"),
        "{probe_out}"
    );
    assert!(probe_out.contains("[0] PKCE Check (oauth)"), "{probe_out}");

    // Step 1: start OAuth code flow via CLI (routed to running daemon's pooled subprocess).
    let step1_out = sandbox.run_ok(&["plugin", "login", "pkce-cli"]);
    assert!(step1_out.contains("authenticated: false"), "{step1_out}");
    let verifier = step1_out
        .split("state=")
        .nth(1)
        .and_then(|s| s.split(|c: char| !c.is_ascii_hexdigit()).next())
        .filter(|s| !s.is_empty())
        .expect("extract state verifier from step1 output")
        .to_string();

    // Step 2: submit code via a separate CLI invocation -> must match the live PKCE verifier!
    let step2_out = sandbox.run_ok(&["plugin", "login", "pkce-cli", "--code", &verifier]);
    assert!(step2_out.contains("authenticated: true"), "{step2_out}");

    let _ = serve_child.kill();
    let _ = serve_child.wait();
}
