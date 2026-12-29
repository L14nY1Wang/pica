use anyhow::{anyhow, bail, Context, Result};
use pica_agents::AgentRegistry;
use pica_core::Profile;

use crate::context::CliEnv;

pub fn cmd_profile_ls(env: &CliEnv) -> Result<()> {
    let cfg = env.load_config()?;
    if cfg.profiles.is_empty() {
        println!("No profiles saved. Wire agents and capture with 'pica profile save <name>'.");
        return Ok(());
    }

    for profile in &cfg.profiles {
        println!(
            "{:<18} updated={} agents={}",
            profile.name,
            profile.updated_at.to_rfc3339(),
            profile.agent_models.len()
        );
        for (agent_id, model_ref) in &profile.agent_models {
            println!("    {agent_id:<20} -> {model_ref}");
        }
    }
    Ok(())
}

pub fn cmd_profile_save(env: &CliEnv, name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        bail!("profile name must not be empty");
    }
    if name.chars().any(|c| c.is_control()) {
        bail!("profile name must not contain control characters");
    }

    let cfg = env.load_config()?;
    let gateway_base = env.gateway_base_url(&cfg);
    let registry = AgentRegistry::new(&env.paths).context("failed to load agent registry")?;
    let profile: Profile = registry
        .capture_profile(name, &env.home_dir, &env.paths, &gateway_base)
        .context("failed to capture wired agents into profile")?;

    let count = profile.agent_models.len();
    env.update_config(|cfg| {
        cfg.upsert_profile(profile.clone());
        Ok(())
    })?;

    println!("Saved profile '{name}' with {count} wired agent(s):");
    for (agent_id, model_ref) in &profile.agent_models {
        println!("  - {agent_id} -> {model_ref}");
    }
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_profile_use(env: &CliEnv, name: &str) -> Result<()> {
    let name = name.trim();
    let cfg = env.load_config()?;
    let profile = cfg
        .find_profile(name)
        .cloned()
        .ok_or_else(|| anyhow!("profile not found: {name}"))?;
    let endpoint = env.build_endpoint(&cfg, None, None)?;
    let registry = AgentRegistry::new(&env.paths).context("failed to load agent registry")?;
    let updated = registry
        .apply_profile(&profile, &env.home_dir, &env.paths, &endpoint)
        .with_context(|| format!("failed to apply profile '{name}'"))?;

    println!("Applied profile '{name}' to {} agent(s):", updated.len());
    for status in &updated {
        println!(
            "  - {} -> {}",
            status.id,
            status.current_model.as_deref().unwrap_or("<unknown>")
        );
    }
    Ok(())
}

pub fn cmd_profile_rm(env: &CliEnv, name: &str) -> Result<()> {
    let name = name.trim();
    env.update_config(|cfg| {
        if !cfg.remove_profile(name) {
            bail!("profile not found: {name}");
        }
        Ok(())
    })?;
    println!("Removed profile '{name}'");
    env.notify_daemon_reload();
    Ok(())
}
