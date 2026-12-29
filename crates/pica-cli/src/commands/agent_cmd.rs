use std::process::Stdio;

use anyhow::{anyhow, Context, Result};
use pica_agents::{build_agy_launch_spec, AgentError, AgentRegistry, AgentStatus, AgyLaunchSpec};
use tokio::process::Command;

use crate::context::{shell_quote, ChildExitCode, CliEnv};

pub fn cmd_agent_ls(env: &CliEnv) -> Result<()> {
    let cfg = env.load_config()?;
    let gateway_base = env.gateway_base_url(&cfg);
    let registry = AgentRegistry::new(&env.paths).context("failed to load agent registry")?;
    let statuses = registry
        .list_status(&env.home_dir, &env.paths, &gateway_base)
        .context("failed to inspect agent status")?;

    if statuses.is_empty() {
        println!("No coding agents registered.");
        return Ok(());
    }

    println!(
        "{:<16} {:<24} {:<9} {:<7} {:<16} MODEL / CONFIG",
        "ID", "NAME", "INSTALLED", "WIRED", "PROTOCOL"
    );
    for status in &statuses {
        let model = status.current_model.as_deref().unwrap_or("-");
        let config_paths = status
            .config_paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "{:<16} {:<24} {:<9} {:<7} {:<16} {} | {}",
            status.id,
            status.name,
            if status.installed { "yes" } else { "no" },
            if status.wired { "yes" } else { "no" },
            status.protocol.as_str(),
            model,
            config_paths
        );
        if let Some(hint) = &status.launch_hint {
            println!("    launch hint: {hint}");
        }
    }
    Ok(())
}

pub fn cmd_agent_use(env: &CliEnv, agent_id: &str, model_ref: &str) -> Result<()> {
    let cfg = env.load_config()?;
    let endpoint = env.build_endpoint(&cfg, None, None)?;
    let registry = AgentRegistry::new(&env.paths).context("failed to load agent registry")?;
    let status = registry
        .wire_agent(agent_id, &env.home_dir, &env.paths, &endpoint, model_ref)
        .with_context(|| format!("failed to wire agent '{agent_id}'"))?;
    print_agent_wired(&status);
    Ok(())
}

pub fn cmd_agent_disconnect(env: &CliEnv, agent_id: &str) -> Result<()> {
    let cfg = env.load_config()?;
    let gateway_base = env.gateway_base_url(&cfg);
    let registry = AgentRegistry::new(&env.paths).context("failed to load agent registry")?;
    registry
        .disconnect_agent(agent_id, &env.home_dir, &env.paths)
        .with_context(|| format!("failed to disconnect agent '{agent_id}'"))?;
    let status = registry
        .agent_status(agent_id, &env.home_dir, &env.paths, &gateway_base)
        .with_context(|| format!("failed to query agent status after disconnect for '{agent_id}'"))?;
    println!(
        "Disconnected agent '{}' (wired={}, original configuration restored)",
        status.id, status.wired
    );
    Ok(())
}

fn print_agent_wired(status: &AgentStatus) {
    println!(
        "Wired agent '{}' ({}) to model '{}' via local gateway",
        status.id,
        status.name,
        status.current_model.as_deref().unwrap_or("<unknown>")
    );
}

pub fn cmd_agy_env(env: &CliEnv) -> Result<()> {
    let spec = load_agy_launch_spec(env, &[])?;
    println!("# pica agy env (model: {})", spec.model);
    for (key, value) in &spec.env {
        println!("export {}={}", key, shell_quote(value));
    }
    let quoted_args = spec
        .args
        .iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ");
    println!("# Launch with:");
    println!("# {} {}", shell_quote(&spec.program), quoted_args);
    Ok(())
}

pub async fn cmd_agy_run(env: &CliEnv, extra_args: &[String]) -> Result<()> {
    let spec = load_agy_launch_spec(env, extra_args)?;
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let status = cmd
        .status()
        .await
        .with_context(|| format!("failed to launch '{}'; ensure it is installed and on PATH", spec.program))?;

    if status.success() {
        Ok(())
    } else {
        let code = status.code().unwrap_or(1);
        Err(anyhow::Error::new(ChildExitCode(code)))
    }
}

fn load_agy_launch_spec(env: &CliEnv, extra_args: &[String]) -> Result<AgyLaunchSpec> {
    let cfg = env.load_config()?;
    let endpoint = env.build_endpoint(&cfg, None, None)?;
    build_agy_launch_spec(&env.home_dir, &env.paths, &endpoint, extra_args).map_err(|err| match err {
        AgentError::NotWired(_) => anyhow!(
            "agy-cli is not wired to pica yet; run 'pica agent use agy-cli <model_ref>' first"
        ),
        other => anyhow!("failed to build agy launch spec: {other}"),
    })
}
