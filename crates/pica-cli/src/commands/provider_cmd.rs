use std::io::Read;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use pica_core::{
    builtin_presets, find_preset, open_secret_store, provider_from_preset, redact_proxy_url,
    resolve_proxy, validate_proxy_url, AppConfig, ProviderConfig, ProviderKeyEntry, ProviderKind,
    ProxyMode, RoutingStrategy, WireProtocol,
};
use pica_plugin::{PluginHost, PluginManifest};
use zeroize::Zeroizing;

use crate::cli::{
    ProviderAddArgs, ProviderKeyAddArgs, ProviderKeyProxyArgs, ProviderKeyToggleArgs, ProxyModeArg,
};
use crate::context::{validate_id, CliEnv};

pub fn cmd_provider_presets() -> Result<()> {
    let presets = builtin_presets();
    println!(
        "{:<18} {:<22} {:<16} {:<48} {:<5} MODELS",
        "ID", "NAME", "PROTOCOL", "DEFAULT BASE URL", "KEY?"
    );
    for preset in presets {
        let model_ids: Vec<&str> = preset.models.iter().map(|m| m.id.as_str()).collect();
        let models_summary = if model_ids.is_empty() {
            "(none - add custom models)".to_string()
        } else {
            model_ids.join(", ")
        };
        println!(
            "{:<18} {:<22} {:<16} {:<48} {:<5} {}",
            preset.id,
            preset.name,
            preset.protocol.as_str(),
            preset.default_base_url,
            if preset.requires_api_key { "yes" } else { "no" },
            models_summary
        );
    }
    Ok(())
}

pub fn cmd_provider_ls(env: &CliEnv) -> Result<()> {
    let cfg = env.load_config()?;
    if cfg.providers.is_empty() {
        println!("No providers configured. Run 'pica provider presets' or 'pica provider add <preset>'.");
        return Ok(());
    }

    let secrets = open_secret_store(&env.paths).ok();
    println!(
        "{:<18} {:<22} {:<16} {:<8} {:<7} {:<16} BASE URL",
        "ID", "NAME", "PROTOCOL", "ENABLED", "MODELS", "KEYS"
    );
    for p in &cfg.providers {
        let effective = p.effective_keys();
        let stored_count = secrets
            .as_ref()
            .map(|s| {
                effective
                    .iter()
                    .filter(|k| matches!(s.get(&k.key_ref), Ok(Some(v)) if !v.is_empty()))
                    .count()
            })
            .unwrap_or(0);
        let keys_desc = if effective.is_empty() {
            "none".to_string()
        } else {
            format!("{}/{} stored", stored_count, effective.len())
        };
        println!(
            "{:<18} {:<22} {:<16} {:<8} {:<7} {:<16} {}",
            p.id,
            p.name,
            p.protocol.as_str(),
            if p.enabled { "yes" } else { "no" },
            p.models.len(),
            keys_desc,
            p.base_url
        );
    }
    Ok(())
}

fn resolve_cli_proxy_mode(mode: Option<ProxyModeArg>, url: Option<&str>) -> Result<ProxyMode> {
    let trimmed_url = url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(raw) = trimmed_url.as_deref() {
        validate_proxy_url(raw)
            .map_err(|e| anyhow!("invalid proxy URL: {e}"))?;
    }
    match mode {
        None | Some(ProxyModeArg::Inherit) => {
            if trimmed_url.is_some() {
                bail!("--proxy/--url cannot be combined with proxy mode inherit");
            }
            Ok(ProxyMode::Inherit)
        }
        Some(ProxyModeArg::Direct) => {
            if trimmed_url.is_some() {
                bail!("--proxy/--url cannot be combined with proxy mode direct");
            }
            Ok(ProxyMode::Direct)
        }
        Some(ProxyModeArg::Custom) => {
            let Some(url) = trimmed_url else {
                bail!("--proxy/--url <proxy_url> is required for custom proxy mode");
            };
            Ok(ProxyMode::Custom { url })
        }
    }
}

fn display_proxy_mode(mode: &ProxyMode) -> String {
    match mode {
        ProxyMode::Inherit => "inherit".to_string(),
        ProxyMode::Direct => "direct".to_string(),
        ProxyMode::Custom { url } => format!("custom({})", redact_proxy_url(url)),
    }
}

pub fn cmd_provider_add(env: &CliEnv, args: ProviderAddArgs) -> Result<()> {
    let raw_input = args.preset_or_id.trim();
    if raw_input.is_empty() {
        bail!("provider preset or id must not be empty");
    }

    let has_proxy_mode = args.proxy_mode.is_some();
    let proxy_mode = resolve_cli_proxy_mode(args.proxy_mode, args.proxy.as_deref())?;
    let key_strategy_override: Option<RoutingStrategy> =
        args.key_strategy.map(RoutingStrategy::from);

    let protocol_override = match &args.protocol {
        Some(raw) => Some(
            raw.parse::<WireProtocol>()
                .with_context(|| format!("invalid protocol '{raw}'"))?,
        ),
        None => None,
    };
    let name_override = args
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    let base_url_override = args
        .base_url
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty());

    let raw_secret: Option<Zeroizing<String>> = if let Some(k) = args.key {
        let trimmed = Zeroizing::new(k.trim().to_string());
        if trimmed.is_empty() {
            bail!("--key value must not be empty");
        }
        Some(trimmed)
    } else if args.key_stdin {
        Some(read_secret_from_stdin()?)
    } else {
        None
    };

    let preset_match = find_preset(raw_input).is_some();
    let id = if preset_match {
        raw_input.to_string()
    } else {
        validate_id("provider", raw_input)?
    };
    let key_ref = format!("provider:{id}:default");
    let has_secret = raw_secret.is_some();

    let (id, protocol, base_url, key_refs, proxy_display, key_strategy, created_new, added_key_ref) =
        env.update_config(|cfg| {
            let mut created_new = false;
            let mut added_key_ref = false;

            if let Some(existing) = cfg.find_provider_mut(&id) {
                if let Some(name) = name_override {
                    existing.name = name;
                }
                if let Some(proto) = protocol_override {
                    existing.protocol = proto;
                }
                if let Some(base_url) = base_url_override {
                    existing.base_url = base_url;
                }
                if has_proxy_mode {
                    existing.proxy_mode = proxy_mode;
                    existing.proxy = None;
                }
                if let Some(strategy) = key_strategy_override {
                    existing.key_strategy = strategy;
                }
                existing.enabled = true;
                if has_secret {
                    if let Some(entry) = existing.keys.iter_mut().find(|k| k.key_ref == key_ref) {
                        entry.enabled = true;
                    } else {
                        existing.keys.push(ProviderKeyEntry {
                            key_ref: key_ref.clone(),
                            ..ProviderKeyEntry::default()
                        });
                        added_key_ref = true;
                    }
                    if !existing.key_refs.contains(&key_ref) {
                        existing.key_refs.push(key_ref.clone());
                    }
                }
                existing.sync_key_refs();
                if existing.base_url.trim().is_empty() {
                    bail!("provider base_url must not be empty");
                }
                return Ok((
                    existing.id.clone(),
                    existing.protocol,
                    existing.base_url.clone(),
                    existing.key_refs.clone(),
                    display_proxy_mode(&existing.proxy_mode),
                    existing.key_strategy,
                    created_new,
                    added_key_ref,
                ));
            }

            created_new = true;
            let mut provider: ProviderConfig = if preset_match {
                let mut p = provider_from_preset(&id, None, base_url_override, Vec::new())
                    .ok_or_else(|| anyhow!("unknown provider preset '{id}'"))?;
                if let Some(proto) = protocol_override {
                    p.protocol = proto;
                }
                p
            } else {
                let Some(base_url) = base_url_override else {
                    bail!(
                        "provider '{id}' is not a built-in preset; specify --base-url <url> (and optionally --protocol)"
                    );
                };
                ProviderConfig {
                    id: id.clone(),
                    name: String::new(),
                    kind: ProviderKind::ApiKey,
                    protocol: protocol_override.unwrap_or(WireProtocol::OpenAiChat),
                    base_url,
                    models: Vec::new(),
                    key_refs: Vec::new(),
                    keys: Vec::new(),
                    enabled: true,
                    proxy: None,
                    proxy_mode: proxy_mode.clone(),
                    key_strategy: key_strategy_override.unwrap_or_default(),
                    timeout_secs: None,
                    icon_url: None,
                    extra_headers: Default::default(),
                    extra_query_params: Default::default(),
                    skip_redaction: None,
                }
            };

            provider.proxy_mode = proxy_mode;
            provider.key_strategy = key_strategy_override.unwrap_or_default();

            if let Some(name) = name_override {
                provider.name = name;
            }
            if provider.name.trim().is_empty() {
                provider.name = provider.id.clone();
            }
            if provider.base_url.trim().is_empty() {
                bail!("provider base_url must not be empty");
            }
            if has_secret {
                provider.keys.push(ProviderKeyEntry {
                    key_ref: key_ref.clone(),
                    ..ProviderKeyEntry::default()
                });
                provider.key_refs.push(key_ref.clone());
                added_key_ref = true;
            }
            provider.sync_key_refs();

            let result = (
                provider.id.clone(),
                provider.protocol,
                provider.base_url.clone(),
                provider.key_refs.clone(),
                display_proxy_mode(&provider.proxy_mode),
                provider.key_strategy,
                created_new,
                added_key_ref,
            );
            cfg.upsert_provider(provider);
            Ok(result)
        })?;

    if let Some(secret) = raw_secret {
        let save_res = open_secret_store(&env.paths)
            .context("failed to open local secret store to save API key")
            .and_then(|secrets| {
                secrets
                    .set(&key_ref, secret.as_str())
                    .context("failed to save API key into local secret store")
            });
        if let Err(err) = save_res {
            let _ = env.update_config(|cfg| {
                if created_new {
                    cfg.remove_provider(&id);
                } else if added_key_ref {
                    if let Some(p) = cfg.find_provider_mut(&id) {
                        p.keys.retain(|k| k.key_ref != key_ref);
                        p.key_refs.retain(|r| r != &key_ref);
                        p.sync_key_refs();
                    }
                }
                Ok(())
            });
            return Err(err);
        }
    }

    println!(
        "Configured provider '{}' (protocol={}, base_url={}, proxy_mode={}, key_strategy={})",
        id,
        protocol,
        base_url,
        proxy_display,
        key_strategy.as_str()
    );
    if key_refs.is_empty() {
        println!("  Secret refs: none (no API key stored)");
    } else {
        println!(
            "  Secret refs: {} (raw key stored only in SecretStore; never in config.json)",
            key_refs.join(", ")
        );
    }
    env.sync_wired_agents_best_effort();
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_provider_key_ls(env: &CliEnv, provider_id: &str) -> Result<()> {
    let provider_id = validate_id("provider", provider_id)?;
    let cfg = env.load_config()?;
    let provider = cfg
        .find_provider(&provider_id)
        .ok_or_else(|| anyhow!("provider not found: {provider_id}"))?;

    let keys = provider.effective_keys();
    if keys.is_empty() {
        println!(
            "No keys configured for provider '{provider_id}'. Add one with 'pica provider key add {provider_id}'."
        );
        return Ok(());
    }

    let secrets = open_secret_store(&env.paths).ok();
    println!(
        "{:<32} {:<16} {:<8} {:<16} {:<6} {:<8} {:<12} SECRET",
        "KEY_REF", "LABEL", "ENABLED", "PROXY_MODE", "WEIGHT", "MAX_RPM", "COOLDOWN_S"
    );
    for k in &keys {
        let has_secret = secrets
            .as_ref()
            .and_then(|s| s.get(&k.key_ref).ok().flatten())
            .is_some_and(|v| !v.is_empty());
        let label = if k.label.trim().is_empty() {
            "-"
        } else {
            k.label.as_str()
        };
        let max_rpm = k
            .max_rpm
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        let cooldown = k
            .cooldown_secs
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string());
        println!(
            "{:<32} {:<16} {:<8} {:<16} {:<6} {:<8} {:<12} {}",
            k.key_ref,
            label,
            k.enabled,
            display_proxy_mode(&k.proxy_mode),
            k.weight,
            max_rpm,
            cooldown,
            if has_secret { "yes" } else { "no" }
        );
    }
    Ok(())
}

pub fn cmd_provider_key_add(env: &CliEnv, args: ProviderKeyAddArgs) -> Result<()> {
    let provider_id = validate_id("provider", &args.provider_id)?;
    let explicit_key_ref = match args
        .key_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(validate_id("key_ref", raw)?),
        None => None,
    };

    let raw_secret: Option<Zeroizing<String>> = if let Some(k) = args.api_key {
        let trimmed = Zeroizing::new(k.trim().to_string());
        if trimmed.is_empty() {
            bail!("--api-key value must not be empty");
        }
        Some(trimmed)
    } else if let Some(raw_env) = args.api_key_env.as_deref() {
        let var_name = raw_env.trim();
        if var_name.is_empty() {
            bail!("--api-key-env must not be empty");
        }
        let val = std::env::var(var_name)
            .with_context(|| format!("environment variable '{var_name}' is not set"))?;
        let trimmed = Zeroizing::new(val.trim().to_string());
        if trimmed.is_empty() {
            bail!("environment variable '{var_name}' is empty");
        }
        Some(trimmed)
    } else {
        None
    };

    let label = args
        .label
        .map(|l| l.trim().to_string())
        .unwrap_or_default();
    let weight = args.weight.unwrap_or(1);
    let max_rpm = args.max_rpm;
    let cooldown_secs = args.cooldown_secs;

    let provider_id_for_cfg = provider_id.clone();
    let label_for_cfg = label.clone();
    let key_ref = env.update_config(move |cfg| {
        let provider = cfg
            .find_provider_mut(&provider_id_for_cfg)
            .ok_or_else(|| anyhow!("provider not found: {provider_id_for_cfg}"))?;
        provider.sync_key_refs();
        let chosen_ref = match explicit_key_ref {
            Some(kr) => kr,
            None => generate_next_key_ref(&provider_id_for_cfg, &provider.keys),
        };
        if provider.keys.iter().any(|k| k.key_ref == chosen_ref) {
            bail!(
                "key_ref '{}' already exists for provider '{}'",
                chosen_ref,
                provider_id_for_cfg
            );
        }
        provider.keys.push(ProviderKeyEntry {
            key_ref: chosen_ref.clone(),
            label: label_for_cfg,
            enabled: true,
            proxy_mode: ProxyMode::Inherit,
            weight,
            max_rpm,
            cooldown_secs,
        });
        provider.sync_key_refs();
        Ok(chosen_ref)
    })?;

    let saved_secret = raw_secret.is_some();
    if let Some(secret) = raw_secret.as_deref() {
        let save_res = open_secret_store(&env.paths)
            .context("failed to open local secret store to save API key")
            .and_then(|secrets| {
                secrets
                    .set(&key_ref, secret.as_str())
                    .context("failed to save API key into local secret store")
            });
        if let Err(err) = save_res {
            let _ = env.update_config(|cfg| {
                if let Some(provider) = cfg.find_provider_mut(&provider_id) {
                    provider.keys.retain(|k| k.key_ref != key_ref);
                    provider.sync_key_refs();
                }
                Ok(())
            });
            return Err(err);
        }
    }

    println!("Added key '{key_ref}' to provider '{provider_id}':");
    println!("  label:         {}", if label.is_empty() { "-" } else { &label });
    println!("  weight:        {weight}");
    println!(
        "  max_rpm:       {}",
        max_rpm
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string())
    );
    println!(
        "  cooldown_secs: {}",
        cooldown_secs
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string())
    );
    println!(
        "  secret:        {}",
        if saved_secret {
            "stored in SecretStore (never written to config.json)"
        } else {
            "not provided"
        }
    );
    env.sync_wired_agents_best_effort();
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_provider_key_rm(env: &CliEnv, provider_id: &str, key_ref: &str) -> Result<()> {
    let provider_id = validate_id("provider", provider_id)?;
    let key_ref = validate_id("key_ref", key_ref)?;
    env.update_config(|cfg| {
        let provider = cfg
            .find_provider_mut(&provider_id)
            .ok_or_else(|| anyhow!("provider not found: {provider_id}"))?;
        provider.sync_key_refs();
        let Some(idx) = provider.keys.iter().position(|k| k.key_ref == key_ref) else {
            bail!("key_ref '{key_ref}' not found for provider '{provider_id}'");
        };
        provider.keys.remove(idx);
        provider.sync_key_refs();
        Ok(())
    })?;

    if let Ok(secrets) = open_secret_store(&env.paths) {
        if let Err(err) = secrets.delete(&key_ref) {
            eprintln!("warning: failed to delete secret ref '{key_ref}': {err}");
        }
    }

    println!("Removed key '{key_ref}' from provider '{provider_id}'");
    env.sync_wired_agents_best_effort();
    env.notify_daemon_reload();
    Ok(())
}

fn generate_next_key_ref(provider_id: &str, existing: &[ProviderKeyEntry]) -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    for attempt in 0u64..16 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u32(pid);
        hasher.write_u64(attempt);
        let candidate = format!("provider:{provider_id}:k_{:08x}", hasher.finish() as u32);
        if !existing.iter().any(|k| k.key_ref == candidate) {
            return candidate;
        }
    }
    format!("provider:{provider_id}:k_{nanos:x}_{pid}")
}

pub fn cmd_provider_key_proxy(env: &CliEnv, args: ProviderKeyProxyArgs) -> Result<()> {
    let provider_id = args.provider_id.trim();
    if provider_id.is_empty() {
        bail!("provider id must not be empty");
    }
    let key_ref = args.key_ref.trim();
    if key_ref.is_empty() {
        bail!("key_ref must not be empty");
    }
    let new_mode = resolve_cli_proxy_mode(Some(args.mode), args.url.as_deref())?;

    let display = display_proxy_mode(&new_mode);
    env.update_config(move |cfg| {
        let provider = cfg
            .find_provider_mut(provider_id)
            .ok_or_else(|| anyhow!("provider not found: {provider_id}"))?;
        provider.sync_key_refs();
        let Some(entry) = provider.keys.iter_mut().find(|k| k.key_ref == key_ref) else {
            bail!("key_ref '{key_ref}' not found for provider '{provider_id}'");
        };
        entry.proxy_mode = new_mode;
        Ok(())
    })?;
    println!(
        "Updated key '{}' on provider '{}': proxy_mode={}",
        key_ref, provider_id, display
    );
    env.notify_daemon_reload();
    Ok(())
}

pub fn cmd_provider_key_toggle(env: &CliEnv, args: ProviderKeyToggleArgs) -> Result<()> {
    let provider_id = args.provider_id.trim();
    if provider_id.is_empty() {
        bail!("provider id must not be empty");
    }
    let key_ref = args.key_ref.trim();
    if key_ref.is_empty() {
        bail!("key_ref must not be empty");
    }

    let enabled = args.enabled;
    env.update_config(|cfg| {
        let provider = cfg
            .find_provider_mut(provider_id)
            .ok_or_else(|| anyhow!("provider not found: {provider_id}"))?;
        provider.sync_key_refs();
        let Some(entry) = provider.keys.iter_mut().find(|k| k.key_ref == key_ref) else {
            bail!("key_ref '{key_ref}' not found for provider '{provider_id}'");
        };
        entry.enabled = enabled;
        Ok(())
    })?;
    println!(
        "Key '{}' on provider '{}' enabled={}",
        key_ref, provider_id, enabled
    );
    env.notify_daemon_reload();
    Ok(())
}

fn read_secret_from_stdin() -> Result<Zeroizing<String>> {
    let mut buf = Zeroizing::new(String::new());
    std::io::stdin()
        .read_to_string(&mut buf)
        .context("failed to read API key from stdin")?;
    let trimmed = Zeroizing::new(buf.trim().to_string());
    if trimmed.is_empty() {
        bail!("no API key provided on stdin");
    }
    Ok(trimmed)
}

pub fn cmd_provider_rm(env: &CliEnv, id: &str) -> Result<()> {
    let id = id.trim();
    if id.is_empty() {
        bail!("provider id must not be empty");
    }
    let key_refs = env.update_config(|cfg| {
        let key_refs: Vec<String> = cfg
            .find_provider(id)
            .map(|p| {
                p.effective_keys()
                    .into_iter()
                    .map(|k| k.key_ref)
                    .collect()
            })
            .unwrap_or_default();
        if !cfg.remove_provider(id) {
            bail!("provider not found: {id}");
        }
        Ok(key_refs)
    })?;

    if !key_refs.is_empty() {
        if let Ok(secrets) = open_secret_store(&env.paths) {
            let prefix = format!("provider:{id}:");
            for kr in &key_refs {
                if kr.starts_with(&prefix) {
                    if let Err(err) = secrets.delete(kr) {
                        eprintln!("warning: failed to delete secret ref '{kr}': {err}");
                    }
                }
            }
        }
    }

    println!("Removed provider '{id}'");
    env.sync_wired_agents_best_effort();
    env.notify_daemon_reload();
    Ok(())
}

pub async fn cmd_provider_fetch_models(env: &CliEnv, id: &str) -> Result<()> {
    let id = id.trim();
    if id.is_empty() {
        bail!("provider id must not be empty");
    }

    let cfg = env.load_config()?;
    let provider = cfg
        .find_provider(id)
        .cloned()
        .ok_or_else(|| anyhow!("provider not found: {id}"))?;

    if let ProviderKind::Plugin { plugin_id } = &provider.kind {
        bail!(
            "provider '{id}' is backed by plugin '{plugin_id}' and does not support HTTP model discovery"
        );
    }

    let enabled_keys: Vec<ProviderKeyEntry> = provider
        .effective_keys()
        .into_iter()
        .filter(|k| k.enabled && !k.key_ref.is_empty())
        .collect();
    let mut candidates: Vec<(Option<String>, Option<Zeroizing<String>>)> = Vec::new();
    if !enabled_keys.is_empty() {
        let secrets = open_secret_store(&env.paths)
            .context("failed to open local secret store to read provider API key")?;
        for entry in &enabled_keys {
            match secrets
                .get(&entry.key_ref)
                .with_context(|| format!("failed to read secret ref '{}'", entry.key_ref))?
            {
                Some(val) if !val.is_empty() => {
                    candidates.push((Some(entry.key_ref.clone()), Some(val)));
                }
                _ => {}
            }
        }
        if candidates.is_empty() {
            candidates.push((Some(enabled_keys[0].key_ref.clone()), None));
        }
    } else {
        candidates.push((None, None));
    }

    let global_default_proxy = cfg.gateway.default_proxy.clone();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .context("failed to build HTTP client")?;

    let mut fetched_opt = None;
    let mut errors: Vec<String> = Vec::new();
    for (selected_key_ref, api_key) in &candidates {
        match pica_gateway::fetch_upstream_models_with_global_proxy(
            &client,
            &provider,
            api_key.as_deref().map(String::as_str),
            selected_key_ref.as_deref(),
            global_default_proxy.as_deref(),
        )
        .await
        {
            Ok(models) => {
                fetched_opt = Some(models);
                break;
            }
            Err(err) => {
                let label = selected_key_ref.as_deref().unwrap_or("keyless");
                errors.push(format!("{label}: {err}"));
            }
        }
    }
    let fetched = match fetched_opt {
        Some(models) => models,
        None => {
            if errors.len() > 1 {
                bail!(
                    "model discovery failed for provider '{id}' across {} keys: {}",
                    errors.len(),
                    errors.join("; ")
                );
            }
            bail!(
                "model discovery failed for provider '{id}': {}",
                errors.into_iter().next().unwrap_or_else(|| "unknown error".to_string())
            );
        }
    };
    let fetched_count = fetched.len();
    let id_for_update = id.to_string();
    let (added, updated_count, total) = env.update_config(move |cfg| {
        let live = cfg
            .find_provider(&id_for_update)
            .cloned()
            .ok_or_else(|| anyhow!("provider '{id_for_update}' was removed while fetching models"))?;
        let (updated, added, updated_count) = pica_gateway::merge_fetched_models(&live, &fetched);
        let total = updated.models.len();
        cfg.upsert_provider(updated);
        Ok((added, updated_count, total))
    })?;

    if updated_count > 0 {
        println!(
            "Fetched {} model(s) from provider '{}': {} added, {} updated, {} total models configured",
            fetched_count, id, added, updated_count, total
        );
    } else {
        println!(
            "Fetched {} model(s) from provider '{}': {} added, {} total models configured",
            fetched_count, id, added, total
        );
    }
    env.sync_wired_agents_best_effort();
    env.notify_daemon_reload();
    Ok(())
}

pub async fn cmd_provider_test(env: &CliEnv, id: &str, key_ref: Option<&str>) -> Result<()> {
    let id = id.trim();
    let cfg: AppConfig = env.load_config()?;
    let provider = cfg
        .find_provider(id)
        .cloned()
        .ok_or_else(|| anyhow!("provider not found: {id}"))?;

    match &provider.kind {
        ProviderKind::Plugin { plugin_id } => {
            if key_ref.is_some() {
                bail!("--key-ref is not supported for plugin-backed provider '{id}'");
            }
            let entry = cfg
                .find_plugin(plugin_id)
                .cloned()
                .ok_or_else(|| anyhow!("plugin '{plugin_id}' referenced by provider '{id}' is not registered"))?;
            if !entry.enabled {
                bail!("plugin '{plugin_id}' is disabled; enable it with 'pica plugin enable {plugin_id}'");
            }
            let started = Instant::now();
            let host = PluginHost::default();
            let manifest: PluginManifest = host
                .manifest(&entry)
                .await
                .with_context(|| format!("plugin '{plugin_id}' manifest check failed"))?;
            let elapsed = started.elapsed().as_millis() as u64;
            println!(
                "OK: plugin '{}' v{} verified via manifest (latency={}ms)",
                manifest.id, manifest.version, elapsed
            );
            Ok(())
        }
        ProviderKind::ApiKey | ProviderKind::Local => {
            let secrets = open_secret_store(&env.paths)
                .context("failed to open local secret store")?;
            let effective = provider.effective_keys();
            let global_default_proxy = cfg.gateway.default_proxy.clone();

            let candidates: Vec<(Option<ProviderKeyEntry>, Option<Zeroizing<String>>)> = match key_ref {
                Some(target) => {
                    let target = target.trim();
                    if target.is_empty() {
                        bail!("--key-ref must not be empty");
                    }
                    let entry = effective
                        .into_iter()
                        .find(|k| k.key_ref == target)
                        .ok_or_else(|| {
                            anyhow!("key_ref '{target}' not found for provider '{id}'")
                        })?;
                    let api_key = match secrets.get(&entry.key_ref) {
                        Ok(Some(val)) if !val.is_empty() => Some(val),
                        Ok(_) => None,
                        Err(err) => {
                            let resolved_proxy = resolve_proxy(
                                &entry.proxy_mode,
                                &provider.proxy_mode,
                                provider.proxy.as_deref(),
                                global_default_proxy.as_deref(),
                            );
                            bail!(
                                "provider '{}' test failed: secret store error: {} (status=0, latency=0ms, proxy={}, key_ref={})",
                                provider.id,
                                err,
                                resolved_proxy.as_str(),
                                entry.key_ref
                            );
                        }
                    };
                    vec![(Some(entry), api_key)]
                }
                None => {
                    let enabled: Vec<ProviderKeyEntry> = effective
                        .into_iter()
                        .filter(|k| k.enabled)
                        .collect();
                    let mut with_secrets = Vec::new();
                    for entry in &enabled {
                        if entry.key_ref.is_empty() {
                            continue;
                        }
                        if let Ok(Some(val)) = secrets.get(&entry.key_ref) {
                            if !val.is_empty() {
                                with_secrets.push((Some(entry.clone()), Some(val)));
                            }
                        }
                    }
                    if with_secrets.is_empty() {
                        vec![(enabled.into_iter().next(), None)]
                    } else {
                        with_secrets
                    }
                }
            };

            let mut failures: Vec<String> = Vec::new();
            for (entry, api_key) in &candidates {
                let tested_key_ref = entry.as_ref().map(|k| k.key_ref.clone());
                let key_ref_note = tested_key_ref
                    .as_deref()
                    .map(|r| format!(", key_ref={r}"))
                    .unwrap_or_default();
                let key_mode = entry
                    .as_ref()
                    .map(|k| k.proxy_mode.clone())
                    .unwrap_or_default();
                let resolved_proxy = resolve_proxy(
                    &key_mode,
                    &provider.proxy_mode,
                    provider.proxy.as_deref(),
                    global_default_proxy.as_deref(),
                );
                let resolved_proxy_label = resolved_proxy.as_str().to_string();
                let proxy_hint = resolved_proxy.custom_url().map(str::to_string);

                let timeout_secs = provider.timeout_secs.unwrap_or(10).max(1);
                let http = match pica_gateway::build_no_redirect_http_client(&resolved_proxy, timeout_secs) {
                    Ok(client) => client,
                    Err(err) => {
                        let msg = pica_gateway::sanitize_proxy_text(
                            &err.to_string(),
                            proxy_hint.as_deref(),
                        );
                        failures.push(format!(
                            "{} (status=0, latency=0ms, proxy={}{})",
                            msg, resolved_proxy_label, key_ref_note
                        ));
                        continue;
                    }
                };

                let result = pica_gateway::probe_http_provider(
                    &http,
                    &provider,
                    api_key.as_deref().map(String::as_str),
                    None,
                    None,
                    proxy_hint.as_deref(),
                )
                .await;
                let status_code = result.status.unwrap_or(0);
                if result.ok {
                    println!(
                        "OK: {} (status={}, latency={}ms, proxy={}{})",
                        result.message,
                        status_code,
                        result.latency_ms,
                        resolved_proxy_label,
                        key_ref_note
                    );
                    return Ok(());
                }
                failures.push(format!(
                    "{} (status={}, latency={}ms, proxy={}{})",
                    result.message, status_code, result.latency_ms, resolved_proxy_label, key_ref_note
                ));
            }

            if failures.len() > 1 {
                bail!(
                    "provider '{}' test failed across {} keys: {}",
                    provider.id,
                    failures.len(),
                    failures.join("; ")
                );
            }
            bail!(
                "provider '{}' test failed: {}",
                provider.id,
                failures.into_iter().next().unwrap_or_else(|| "unknown error".to_string())
            );
        }
    }
}

