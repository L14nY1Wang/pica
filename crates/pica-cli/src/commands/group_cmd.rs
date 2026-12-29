use anyhow::{anyhow, bail, Context, Result};
use pica_core::{
    default_failover_on_statuses, validate_group_cycles, GroupMember, RoutingGroup, StickyMode,
};

use crate::cli::GroupAddArgs;
use crate::context::{validate_id, CliEnv};

pub fn cmd_group_ls(env: &CliEnv) -> Result<()> {
    let cfg = env.load_config()?;
    if cfg.groups.is_empty() {
        println!("No routing groups configured. Run 'pica group add <id> --models <p/m,...>'.");
        return Ok(());
    }

    let default_statuses = default_failover_on_statuses();
    for group in &cfg.groups {
        let default_tag = if cfg.default_group.as_deref() == Some(group.id.as_str()) {
            " [default]"
        } else {
            ""
        };
        let mut extra = String::new();
        if group.pace_hold {
            extra.push_str(" pace_hold=true");
        }
        if group.failover_on_statuses != default_statuses {
            let statuses = if group.failover_on_statuses.is_empty() {
                "none".to_string()
            } else {
                group
                    .failover_on_statuses
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            };
            extra.push_str(&format!(" failover_statuses={statuses}"));
        }
        if group.cooldown_base_secs != 15 || group.cooldown_max_secs != 300 {
            extra.push_str(&format!(
                " cooldown_base={}s cooldown_max={}s",
                group.cooldown_base_secs, group.cooldown_max_secs
            ));
        }
        println!(
            "{:<16} {:<22} strategy={:<8} sticky_mode={:<4} sticky_ttl={}s reserve={:.1}% max_retries={} enabled={}{} members={}{}",
            group.id,
            group.name,
            group.strategy.as_str(),
            group.sticky_mode.as_str(),
            group.sticky_ttl_secs,
            group.clamped_quota_reserve_pct(),
            group.max_retries,
            group.enabled,
            default_tag,
            group.members.len(),
            extra
        );
        for member in &group.members {
            if let Some(child) = member.nested_group_id() {
                println!(
                    "    - group/{} (weight={}, enabled={})",
                    child, member.weight, member.enabled
                );
                continue;
            }
            let key_ref = member.key_ref.as_deref().unwrap_or("<none>");
            let rpm = member
                .max_rpm
                .map(|r| format!(", max_rpm={r}"))
                .unwrap_or_default();
            println!(
                "    - {}/{} (key_ref={}, weight={}, enabled={}{})",
                member.provider_id, member.model_id, key_ref, member.weight, member.enabled, rpm
            );
        }
    }
    Ok(())
}

pub fn cmd_group_add(env: &CliEnv, args: GroupAddArgs) -> Result<()> {
    let id = validate_id("group", &args.id)?;
    if !args.quota_reserve_pct.is_finite() {
        bail!("--quota-reserve-pct must be a finite number");
    }
    if !(0.0..=95.0).contains(&args.quota_reserve_pct) {
        bail!("--quota-reserve-pct must be between 0 and 95");
    }
    let entries: Vec<&str> = args
        .models
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if entries.is_empty() {
        bail!("--models must list at least one provider/model or group/<child> entry");
    }

    let name = args
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| id.clone());

    let strategy: pica_core::RoutingStrategy = args.strategy.into();
    let sticky_mode: StickyMode = args.sticky_mode.into();
    let sticky_ttl = args.sticky_ttl;
    let quota_reserve_pct = args.quota_reserve_pct;
    let max_retries = args.max_retries;
    let pace_hold = args.pace_hold;
    let cooldown_base_secs = args.cooldown_base_secs.unwrap_or(15);
    let cooldown_max_secs = args.cooldown_max_secs.unwrap_or(300);
    let failover_on_statuses: Vec<u16> = match args.failover_statuses.as_deref() {
        Some(raw) => {
            let mut out = Vec::new();
            for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let code: u16 = token.parse().with_context(|| {
                    format!("invalid HTTP status code '{token}' in --failover-statuses")
                })?;
                if !(100..=599).contains(&code) {
                    bail!("--failover-statuses code {code} must be between 100 and 599");
                }
                if !out.contains(&code) {
                    out.push(code);
                }
            }
            if out.is_empty() {
                bail!("--failover-statuses must list at least one HTTP status code");
            }
            out
        }
        None => default_failover_on_statuses(),
    };
    let failover_on_statuses_for_cfg = failover_on_statuses.clone();

    let members = env.update_config(|cfg| {
        let mut members = Vec::new();
        for item in entries {
            // Support `provider/model`, optional `provider/model@key_ref`, and `group/<child>`.
            let (target_part, explicit_key_ref) = match item.split_once('@') {
                Some((t, kr)) if !kr.trim().is_empty() => (t.trim(), Some(kr.trim().to_string())),
                Some(_) => bail!("invalid empty key_ref in models entry: {item}"),
                None => (item, None),
            };
            let Some((provider_id, model_id)) = target_part.split_once('/') else {
                bail!(
                    "invalid group member '{item}': expected <provider_id>/<model_id> or group/<child>"
                );
            };
            let provider_id = provider_id.trim().to_string();
            let model_id = model_id.trim().to_string();
            if provider_id.is_empty() || model_id.is_empty() {
                bail!("invalid group member '{item}': provider and model must be non-empty");
            }

            if provider_id == "group" {
                if explicit_key_ref.is_some() {
                    bail!("nested group member '{item}' does not accept @key_ref");
                }
                if cfg.find_group(&model_id).is_none() {
                    bail!(
                        "routing group '{model_id}' is not configured for nested member '{item}'; add it first with 'pica group add'"
                    );
                }
                members.push(GroupMember {
                    provider_id: "group".to_string(),
                    model_id: model_id.clone(),
                    key_ref: None,
                    weight: 1,
                    enabled: true,
                    max_rpm: None,
                    target_group: Some(model_id),
                });
                continue;
            }

            let provider = cfg.find_provider(&provider_id).ok_or_else(|| {
                anyhow!(
                    "provider '{provider_id}' is not configured for member '{item}'; add it first with 'pica provider add'"
                )
            })?;

            let key_ref = explicit_key_ref.or_else(|| {
                provider
                    .effective_keys()
                    .into_iter()
                    .find(|k| k.enabled)
                    .map(|k| k.key_ref)
            });
            members.push(GroupMember {
                provider_id,
                model_id,
                key_ref,
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            });
        }

        let group = RoutingGroup {
            id: id.clone(),
            name,
            strategy,
            sticky_ttl_secs: sticky_ttl,
            members: members.clone(),
            enabled: true,
            sticky_mode,
            quota_reserve_pct,
            max_retries,
            cooldown_base_secs,
            cooldown_max_secs,
            failover_on_statuses: failover_on_statuses_for_cfg,
            pace_hold,
        };

        validate_group_cycles(&cfg.groups, &group).map_err(|e| anyhow!("{e}"))?;
        cfg.upsert_group(group);
        Ok(members)
    })?;

    let failover_summary = failover_on_statuses
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    println!(
        "Configured group '{}' with {} member(s), strategy={}, sticky_mode={}, sticky_ttl={}s, reserve={:.1}%, max_retries={}, pace_hold={}, cooldown_base={}s, cooldown_max={}s, failover_statuses={}",
        id,
        members.len(),
        strategy.as_str(),
        sticky_mode.as_str(),
        sticky_ttl,
        quota_reserve_pct,
        max_retries,
        pace_hold,
        cooldown_base_secs,
        cooldown_max_secs,
        failover_summary
    );
    for m in &members {
        if let Some(child) = m.nested_group_id() {
            println!("  - group/{}", child);
        } else {
            println!(
                "  - {}/{} (key_ref={})",
                m.provider_id,
                m.model_id,
                m.key_ref.as_deref().unwrap_or("<none>")
            );
        }
    }
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_group_rm(env: &CliEnv, id: &str) -> Result<()> {
    let id = id.trim();
    if id.is_empty() {
        bail!("group id must not be empty");
    }
    env.update_config(|cfg| {
        if !cfg.remove_group(id) {
            bail!("group not found: {id}");
        }
        Ok(())
    })?;
    println!("Removed group '{id}'");
    env.notify_daemon_reload();
    Ok(())
}
