use std::fmt;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use pica_agents::{default_home_dir, AgentRegistry, GatewayEndpoint};
use pica_core::{AppConfig, AppPaths, CoreError, LocalAuthManager};
use pica_gateway::{build_gateway_endpoint_with_listener, gateway_base_url, normalize_local_host};
use reqwest::Client;
use serde_json::Value;
use zeroize::Zeroizing;

/// Error carrying a child process exit code so `main` can propagate it verbatim.
#[derive(Debug)]
pub struct ChildExitCode(pub i32);

impl fmt::Display for ChildExitCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "child process exited with code {}", self.0)
    }
}

impl std::error::Error for ChildExitCode {}

/// Execution environment for CLI commands (isolated in tests, resolved from env in production).
#[derive(Debug, Clone)]
pub struct CliEnv {
    pub paths: AppPaths,
    pub home_dir: PathBuf,
}

impl CliEnv {
    pub fn from_env() -> Result<Self> {
        let paths = AppPaths::resolve().context("failed to resolve PICA_HOME paths")?;
        let home_dir = default_home_dir().context("failed to resolve user home directory")?;
        Ok(Self { paths, home_dir })
    }

    #[cfg(test)]
    pub fn from_parts(paths: AppPaths, home_dir: PathBuf) -> Self {
        Self { paths, home_dir }
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        self.paths
            .ensure_dirs()
            .context("failed to create PICA_HOME directories with 0700 permissions")
    }

    pub fn load_config(&self) -> Result<AppConfig> {
        self.ensure_dirs()?;
        AppConfig::load(&self.paths).context("failed to load config.json")
    }

    /// Performs a cross-process locked read-modify-write of `config.json` so CLI mutations
    /// never race with a running `pica serve` daemon or concurrent CLI invocations.
    pub fn update_config<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut AppConfig) -> Result<R>,
    {
        self.ensure_dirs()?;
        let mut closure_err: Option<anyhow::Error> = None;
        let result = AppConfig::update(&self.paths, |cfg| {
            f(cfg).map_err(|err| {
                let msg = format!("{err:#}");
                closure_err = Some(err);
                CoreError::Config(msg)
            })
        });
        match result {
            Ok(value) => Ok(value),
            Err(err) => match closure_err {
                Some(err) => Err(err),
                None => Err(anyhow::Error::new(err).context("failed to update config.json")),
            },
        }
    }

    pub fn load_local_key(&self) -> Result<String> {
        self.ensure_dirs()?;
        let auth = LocalAuthManager::load_or_create(&self.paths)
            .context("failed to load or create local admin key")?;
        Ok(auth.local_key().to_string())
    }

    pub fn gateway_base_url(&self, cfg: &AppConfig) -> String {
        gateway_base_url(&cfg.gateway.host, cfg.gateway.port)
    }

    pub fn build_endpoint(
        &self,
        cfg: &AppConfig,
        host_override: Option<&str>,
        port_override: Option<u16>,
    ) -> Result<GatewayEndpoint> {
        let local_key = self.load_local_key()?;
        Ok(build_gateway_endpoint_with_listener(
            cfg,
            &local_key,
            host_override,
            port_override,
        ))
    }

    /// Reads `local-key` from disk if it already exists WITHOUT creating it.
    pub fn read_local_key_if_present(&self) -> Option<Zeroizing<String>> {
        let path = self.paths.local_key_file();
        if !path.is_file() {
            return None;
        }
        let raw = std::fs::read_to_string(path).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(Zeroizing::new(trimmed.to_string()))
    }

    /// Best-effort notification to a running local gateway daemon that on-disk config changed.
    ///
    /// Uses an ~800ms HTTP `POST /api/reload` with the on-disk `local-key`. Silently ignored if
    /// the daemon is not running or the key is missing; never fails a CLI mutation.
    pub fn notify_daemon_reload(&self) {
        let Ok(cfg) = AppConfig::load(&self.paths) else {
            return;
        };
        self.notify_daemon_reload_for(&cfg.gateway.host, cfg.gateway.port);
    }

    /// Best-effort `POST /api/reload` against an explicit listener host/port.
    pub fn notify_daemon_reload_for(&self, host: &str, port: u16) {
        let Some(local_key) = self.read_local_key_if_present() else {
            return;
        };
        let _ = post_api_reload_local(host, port, &local_key, Duration::from_millis(800));
    }

    /// Best-effort `POST /api/reload` using an explicit bearer token (e.g., pre-rotation key).
    pub fn notify_daemon_reload_with_key(&self, cfg: &AppConfig, local_key: &str) {
        let _ = post_api_reload_local(
            &cfg.gateway.host,
            cfg.gateway.port,
            local_key,
            Duration::from_millis(800),
        );
    }

    /// Best-effort refresh of cached model catalogs and credentials for wired coding agents.
    pub fn sync_wired_agents_best_effort(&self) {
        let Ok(cfg) = self.load_config() else {
            return;
        };
        let Ok(endpoint) = self.build_endpoint(&cfg, None, None) else {
            return;
        };
        let Ok(registry) = AgentRegistry::new(&self.paths) else {
            return;
        };
        let _ = registry.sync_wired_catalogs(&self.home_dir, &self.paths, &endpoint);
    }
}

/// Performs a minimal HTTP/1.1 `POST /api/reload` over loopback TCP so it works from both
/// synchronous and async callers without spawning nested runtimes and without using proxies.
pub fn post_api_reload_local(
    host: &str,
    port: u16,
    bearer_token: &str,
    timeout: Duration,
) -> Result<bool> {
    let normalized = normalize_local_host(host);
    let connect_host = normalized
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(normalized.as_str());
    let addrs: Vec<SocketAddr> = (connect_host, port)
        .to_socket_addrs()
        .map_err(|e| anyhow!("failed to resolve {connect_host}:{port}: {e}"))?
        .collect();
    if addrs.is_empty() {
        bail!("no socket address resolved for {connect_host}:{port}");
    }

    let mut last_err: Option<anyhow::Error> = None;
    let mut stream: Option<TcpStream> = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, timeout) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(err) => last_err = Some(anyhow!(err)),
        }
    }
    let Some(mut stream) = stream else {
        return Err(last_err.unwrap_or_else(|| anyhow!("unable to connect to {connect_host}:{port}")));
    };
    let _ = stream.set_write_timeout(Some(timeout));
    let _ = stream.set_read_timeout(Some(timeout));

    let host_header = if port == 80 {
        normalized
    } else {
        format!("{normalized}:{port}")
    };
    let req = format!(
        "POST /api/reload HTTP/1.1\r\nHost: {host_header}\r\nAuthorization: Bearer {bearer_token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .context("failed to write reload request")?;
    stream.flush().context("failed to flush reload request")?;

    let mut response = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if response.len() < 8192 {
                    let take = n.min(8192 - response.len());
                    response.extend_from_slice(&buf[..take]);
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&response);
    let first_line = text.lines().next().unwrap_or("");
    let ok = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .is_some_and(|code| (200..300).contains(&code));
    Ok(ok)
}

/// Returns `true` when `GET {base_url}/api/health` responds `200 OK` with `{ ok: true }`.
pub async fn probe_gateway_health(base_url: &str, timeout: Duration) -> bool {
    let Ok(client) = Client::builder()
        .no_proxy()
        .connect_timeout(timeout.min(Duration::from_secs(2)))
        .build()
    else {
        return false;
    };
    let url = format!("{}/api/health", base_url.trim_end_matches('/'));
    let Ok(resp) = client.get(&url).timeout(timeout).send().await else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    match resp.json::<Value>().await {
        Ok(val) => val.get("ok").and_then(Value::as_bool) == Some(true),
        Err(_) => false,
    }
}

/// Validates a CLI identifier used in provider/group/plugin ids and secret keys.
pub fn validate_id(kind: &str, raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("{kind} id must not be empty");
    }
    if trimmed.len() > 128 {
        bail!("{kind} id is too long (max 128 bytes)");
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace() || c == '/') {
        return Err(anyhow!(
            "{kind} id '{trimmed}' may only contain non-whitespace characters other than '/'"
        ));
    }
    Ok(trimmed.to_string())
}

/// Shell-quotes a string safely using POSIX single quotes.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_core::{AppConfig, AppPaths};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use tempfile::TempDir;

    #[test]
    fn notify_daemon_reload_posts_reload_with_bearer_key() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();

        let mut cfg = AppConfig::default();
        cfg.gateway.host = "127.0.0.1".to_string();
        cfg.gateway.port = port;
        cfg.save(&paths).expect("save config");

        let token = format!("pica-local-{}", "a".repeat(48));
        std::fs::write(paths.local_key_file(), &token).expect("write local key");

        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0u8; 4096];
            let mut req = Vec::new();
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        req.extend_from_slice(&buf[..n]);
                        if req.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&req).to_string());
            let body = r#"{"reloaded":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        });

        let env = CliEnv::from_parts(paths, tmp.path().join("home"));
        env.notify_daemon_reload();

        let captured = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured reload request");
        handle.join().expect("server thread");
        assert!(captured.starts_with("POST /api/reload HTTP/1.1"), "{captured}");
        assert!(
            captured.contains(&format!("Authorization: Bearer {token}")),
            "{captured}"
        );
    }

    #[test]
    fn notify_daemon_reload_does_not_create_missing_local_key() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let env = CliEnv::from_parts(paths.clone(), tmp.path().join("home"));

        assert!(env.read_local_key_if_present().is_none());
        env.notify_daemon_reload();
        assert!(
            !paths.local_key_file().exists(),
            "best-effort reload notification must never create local-key"
        );
    }
}
