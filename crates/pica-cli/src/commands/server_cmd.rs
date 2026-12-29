use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, Result};
use pica_core::AppConfig;
use pica_gateway::{gateway_base_url, GatewayState, ServeExit};
use tokio::time::sleep;

use crate::context::{probe_gateway_health, CliEnv};

/// Subcommand and effective override arguments to use when restarting `pica` in-place.
#[derive(Debug, Clone)]
pub struct RestartPlan {
    pub mode: RestartMode,
    pub host_override: Option<String>,
    pub port_override: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartMode {
    Serve,
    Web,
}

impl RestartPlan {
    /// Builds CLI arguments for re-execing the `pica` binary cleanly without opening a new tab.
    pub fn to_args(&self) -> Vec<String> {
        let mut args = match self.mode {
            RestartMode::Serve => vec!["serve".to_string()],
            RestartMode::Web => vec!["web".to_string(), "--no-open".to_string()],
        };
        if let Some(ref host) = self.host_override {
            args.push("--host".to_string());
            args.push(host.clone());
        }
        if let Some(port) = self.port_override {
            args.push("--port".to_string());
            args.push(port.to_string());
        }
        args
    }
}

fn build_restart_plan(
    env: &CliEnv,
    mode: RestartMode,
    runtime_host: &str,
    runtime_port: u16,
    host_override: Option<String>,
    port_override: Option<u16>,
) -> RestartPlan {
    let latest_cfg = AppConfig::load(&env.paths).ok();
    let keep_host = latest_cfg
        .as_ref()
        .is_none_or(|c| c.gateway.host.trim().is_empty() || c.gateway.host == runtime_host);
    let keep_port = latest_cfg
        .as_ref()
        .is_none_or(|c| c.gateway.port == 0 || c.gateway.port == runtime_port);
    RestartPlan {
        mode,
        host_override: if keep_host { host_override } else { None },
        port_override: if keep_port { port_override } else { None },
    }
}

pub async fn cmd_serve(
    env: &CliEnv,
    host_override: Option<String>,
    port_override: Option<u16>,
) -> Result<Option<RestartPlan>> {
    env.ensure_dirs()?;
    let cfg = AppConfig::load(&env.paths)?;
    let host = host_override
        .clone()
        .unwrap_or_else(|| cfg.gateway.host.clone());
    let port = port_override.unwrap_or(cfg.gateway.port);

    let state = GatewayState::from_paths(env.paths.clone(), env.home_dir.clone())?;
    if host != cfg.gateway.host || port != cfg.gateway.port {
        // Runtime-only override: do NOT rewrite persisted config.json on disk.
        state.set_runtime_listener(&host, port);
    }

    println!(
        "pica gateway v{} listening on http://{}:{} (secret backend: {})",
        state.version,
        host,
        port,
        state.secrets.backend_name()
    );

    let exit = pica_gateway::serve(state, &host, port).await?;
    if exit == ServeExit::Restart {
        Ok(Some(build_restart_plan(
            env,
            RestartMode::Serve,
            &host,
            port,
            host_override,
            port_override,
        )))
    } else {
        Ok(None)
    }
}

pub async fn cmd_web(
    env: &CliEnv,
    host_override: Option<String>,
    port_override: Option<u16>,
    no_open: bool,
) -> Result<Option<RestartPlan>> {
    env.ensure_dirs()?;
    let cfg = AppConfig::load(&env.paths)?;
    let host = host_override
        .clone()
        .unwrap_or_else(|| cfg.gateway.host.clone());
    let port = port_override.unwrap_or(cfg.gateway.port);
    let base_url = gateway_base_url(&host, port);
    let local_key = env.load_local_key()?;
    let launch_url = format!("{base_url}/#token={local_key}");

    let restarted_env = std::env::var_os("PICA_RESTARTED").is_some();
    let already_healthy = probe_gateway_health(&base_url, Duration::from_millis(800)).await;

    let server_handle = if already_healthy {
        None
    } else {
        let state = GatewayState::from_paths(env.paths.clone(), env.home_dir.clone())?;
        if host != cfg.gateway.host || port != cfg.gateway.port {
            // Runtime-only override: do NOT rewrite persisted config.json on disk.
            state.set_runtime_listener(&host, port);
        }
        let bind_host = host.clone();
        let handle = tokio::spawn(async move { pica_gateway::serve(state, &bind_host, port).await });

        let mut ready = false;
        for _ in 0..40 {
            if probe_gateway_health(&base_url, Duration::from_millis(400)).await {
                ready = true;
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        if !ready {
            handle.abort();
            return Err(anyhow!(
                "gateway failed to become healthy at {base_url}; check whether port {port} is already in use"
            ));
        }
        Some(handle)
    };

    println!("Web Console: {launch_url}");
    println!("(Local admin token is passed in the URL fragment `#token=...` and never sent in HTTP requests.)");

    if !no_open && !restarted_env {
        if let Err(err) = open_in_browser(&launch_url) {
            eprintln!("warning: unable to open browser automatically ({err}); open the URL manually above.");
        }
    }

    if let Some(handle) = server_handle {
        match handle.await {
            Ok(Ok(ServeExit::Restart)) => Ok(Some(build_restart_plan(
                env,
                RestartMode::Web,
                &host,
                port,
                host_override,
                port_override,
            ))),
            Ok(Ok(ServeExit::Shutdown)) => Ok(None),
            Ok(Err(err)) => Err(anyhow!("gateway server error: {err}")),
            Err(join_err) => Err(anyhow!("gateway server task failed: {join_err}")),
        }
    } else {
        Ok(None)
    }
}

fn open_in_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };

    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|err| anyhow!("failed to spawn browser launcher: {err}"))?;
    // Reap quickly in background so we do not leave zombies or block the CLI.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pica_core::AppPaths;

    fn temp_cli_env() -> (tempfile::TempDir, CliEnv) {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let paths = AppPaths::from_root(tmp.path().join("pica-home"));
        paths.ensure_dirs().expect("dirs");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        (tmp, CliEnv { paths, home_dir: home })
    }

    #[test]
    fn build_restart_plan_applies_saved_config_over_cli_override_and_formats_args() {
        let (_tmp, env) = temp_cli_env();
        let mut saved = AppConfig::default();
        saved.gateway.host = "0.0.0.0".to_string();
        saved.gateway.port = 3426;
        saved.save(&env.paths).expect("save config");

        // Started with CLI `--port 3425` while config.json has `3426` -> restart drops `--port`
        // so the saved port actually takes effect and clears `restart_required`.
        let plan = build_restart_plan(
            &env,
            RestartMode::Web,
            "127.0.0.1",
            3425,
            Some("127.0.0.1".to_string()),
            Some(3425),
        );
        assert_eq!(plan.host_override, None);
        assert_eq!(plan.port_override, None);
        assert_eq!(plan.to_args(), vec!["web", "--no-open"]);

        // When config.json matches the running listener, CLI overrides are preserved cleanly.
        let matching = build_restart_plan(
            &env,
            RestartMode::Serve,
            "0.0.0.0",
            3426,
            Some("0.0.0.0".to_string()),
            Some(3426),
        );
        assert_eq!(matching.host_override.as_deref(), Some("0.0.0.0"));
        assert_eq!(matching.port_override, Some(3426));
        assert_eq!(
            matching.to_args(),
            vec!["serve", "--host", "0.0.0.0", "--port", "3426"]
        );
    }
}
