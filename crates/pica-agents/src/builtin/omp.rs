use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use pica_types::{AppPaths, WireProtocol};
use serde_yaml::{Mapping as YamlMapping, Value as YamlValue};

use crate::backup::{BackupRecord, BackupStore};
use crate::error::Result;
use crate::format::{
    read_yaml_mapping, remove_file_if_exists, write_yaml_mapping, yaml_get_path, yaml_key,
    yaml_remove_path, yaml_restore_path, yaml_set_path, yaml_to_json,
};
use crate::types::{
    local_gateway_drift, split_thinking_level_suffix, strip_pica_prefix, url_matches_gateway,
    validate_model_ref, AgentAdapter, AgentSource, AgentStatus, CatalogEntry, GatewayEndpoint,
};

pub const AGENT_ID: &str = "omp";

/// Adapter for `oh-my-pi` (`~/.omp/agent/models.yml` + `~/.omp/agent/config.yml`).
#[derive(Debug, Default, Clone, Copy)]
pub struct OmpAdapter;

impl OmpAdapter {
    pub fn models_path(home: &Path) -> PathBuf {
        home.join(".omp").join("agent").join("models.yml")
    }

    pub fn config_path(home: &Path) -> PathBuf {
        home.join(".omp").join("agent").join("config.yml")
    }
}

fn finite_price(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn yaml_f64(value: f64) -> YamlValue {
    YamlValue::Number(serde_yaml::Number::from(finite_price(value)))
}

/// Normalizes reasoning effort levels strictly to the enum accepted by `oh-my-pi`'s
/// `models.yml` schema (`minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `persistent`).
/// Values such as `"none"`, `"off"`, or custom vendor tokens are filtered out so `omp`
/// never rejects `models.yml` with a schema validation error.
fn normalize_omp_efforts(levels: &[String]) -> Vec<YamlValue> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in levels {
        let normalized = match raw.trim().to_ascii_lowercase().as_str() {
            "minimal" => "minimal",
            "low" => "low",
            "medium" | "med" => "medium",
            "high" => "high",
            "xhigh" => "xhigh",
            "max" => "max",
            "persistent" => "persistent",
            _ => continue,
        };
        if seen.insert(normalized) {
            out.push(YamlValue::String(normalized.to_string()));
        }
    }
    if out.is_empty() {
        return ["low", "medium", "high"]
            .into_iter()
            .map(|level| YamlValue::String(level.to_string()))
            .collect();
    }
    out
}

fn build_catalog_model_entry(entry: &CatalogEntry) -> YamlValue {
    let mut m = YamlMapping::new();
    m.insert(yaml_key("id"), YamlValue::String(entry.model_id.clone()));
    m.insert(
        yaml_key("name"),
        YamlValue::String(entry.display_name.clone()),
    );
    m.insert(
        yaml_key("contextWindow"),
        YamlValue::Number(entry.context_window.into()),
    );
    m.insert(
        yaml_key("maxTokens"),
        YamlValue::Number(entry.max_output_tokens.into()),
    );

    let mut inputs = vec![YamlValue::String("text".to_string())];
    if entry.supports_vision {
        inputs.push(YamlValue::String("image".to_string()));
    }
    m.insert(yaml_key("input"), YamlValue::Sequence(inputs));

    let mut cost = YamlMapping::new();
    cost.insert(yaml_key("input"), yaml_f64(entry.input_price_per_1m));
    cost.insert(yaml_key("output"), yaml_f64(entry.output_price_per_1m));
    cost.insert(
        yaml_key("cacheRead"),
        yaml_f64(entry.cache_read_price_per_1m),
    );
    cost.insert(
        yaml_key("cacheWrite"),
        yaml_f64(entry.cache_write_price_per_1m),
    );
    m.insert(yaml_key("cost"), YamlValue::Mapping(cost));

    if entry.supports_reasoning {
        m.insert(yaml_key("reasoning"), YamlValue::Bool(true));
        let efforts = normalize_omp_efforts(&entry.reasoning_levels);
        let mut thinking = YamlMapping::new();
        thinking.insert(yaml_key("mode"), YamlValue::String("effort".to_string()));
        thinking.insert(yaml_key("efforts"), YamlValue::Sequence(efforts));
        m.insert(yaml_key("thinking"), YamlValue::Mapping(thinking));
    }

    YamlValue::Mapping(m)
}

fn build_pica_provider(
    endpoint: &GatewayEndpoint,
    fallback_bare_model: Option<&str>,
) -> YamlMapping {
    let mut seen_ids = BTreeSet::new();
    let mut model_entries = Vec::new();
    for entry in &endpoint.catalog_models {
        if seen_ids.insert(entry.model_id.clone()) {
            model_entries.push(build_catalog_model_entry(entry));
        }
    }
    if let Some(bare) = fallback_bare_model {
        if !bare.is_empty() && seen_ids.insert(bare.to_string()) {
            let mut m = YamlMapping::new();
            m.insert(yaml_key("id"), YamlValue::String(bare.to_string()));
            m.insert(yaml_key("name"), YamlValue::String(bare.to_string()));
            model_entries.push(YamlValue::Mapping(m));
        }
    }

    let mut pica_provider = YamlMapping::new();
    pica_provider.insert(
        yaml_key("baseUrl"),
        YamlValue::String(endpoint.openai_v1_url()),
    );
    pica_provider.insert(
        yaml_key("apiKey"),
        YamlValue::String(endpoint.api_key.clone()),
    );
    pica_provider.insert(
        yaml_key("api"),
        YamlValue::String("openai-completions".to_string()),
    );
    pica_provider.insert(
        yaml_key("auth"),
        YamlValue::String("apiKey".to_string()),
    );

    let mut compat = YamlMapping::new();
    compat.insert(
        yaml_key("promptCacheSessionHeader"),
        YamlValue::String("x-session-affinity".to_string()),
    );
    pica_provider.insert(yaml_key("compat"), YamlValue::Mapping(compat));
    pica_provider.insert(yaml_key("models"), YamlValue::Sequence(model_entries));
    pica_provider
}

fn is_pica_or_magpie_ref(value: &YamlValue) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.starts_with("magpie/") || s.starts_with("pica/"))
}

fn rewrite_agent_model_overrides(overrides: &YamlValue, replacement: &str) -> Option<YamlValue> {
    match overrides {
        YamlValue::Mapping(mapping) => {
            let mut changed = false;
            let mut updated = YamlMapping::new();
            for (k, v) in mapping {
                if is_pica_or_magpie_ref(v) {
                    changed = true;
                    updated.insert(k.clone(), YamlValue::String(replacement.to_string()));
                } else {
                    updated.insert(k.clone(), v.clone());
                }
            }
            changed.then(|| YamlValue::Mapping(updated))
        }
        YamlValue::Sequence(seq) => {
            let mut changed = false;
            let updated: Vec<YamlValue> = seq
                .iter()
                .map(|v| {
                    if is_pica_or_magpie_ref(v) {
                        changed = true;
                        YamlValue::String(replacement.to_string())
                    } else {
                        v.clone()
                    }
                })
                .collect();
            changed.then_some(YamlValue::Sequence(updated))
        }
        _ => None,
    }
}

impl AgentAdapter for OmpAdapter {
    fn id(&self) -> &str {
        AGENT_ID
    }

    fn name(&self) -> &str {
        "oh-my-pi"
    }

    fn protocol(&self) -> WireProtocol {
        WireProtocol::OpenAiChat
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".omp").exists()
            || Self::models_path(home).exists()
            || Self::config_path(home).exists()
    }

    fn status(&self, home: &Path, _paths: &AppPaths, gateway_base: &str) -> Result<AgentStatus> {
        let models_path = Self::models_path(home);
        let config_path = Self::config_path(home);
        let installed = self.detect(home);

        let models_map = read_yaml_mapping(&models_path)?;
        let config_map = read_yaml_mapping(&config_path)?;

        let pica_provider_present = yaml_get_path(&models_map, "providers.pica").is_some();
        let pica_base_url = yaml_get_path(&models_map, "providers.pica.baseUrl")
            .or_else(|| yaml_get_path(&models_map, "providers.pica.baseURL"))
            .and_then(YamlValue::as_str);
        let default_role = yaml_get_path(&config_map, "modelRoles.default")
            .and_then(YamlValue::as_str)
            .map(ToString::to_string);

        let wired = pica_base_url.is_some_and(|u| url_matches_gateway(u, gateway_base))
            && default_role
                .as_deref()
                .is_some_and(|m| m.starts_with("pica/"));

        let (wired_gateway_url, port_drifted) = if pica_provider_present {
            local_gateway_drift(pica_base_url, gateway_base)
        } else {
            (None, false)
        };

        Ok(AgentStatus {
            id: self.id().to_string(),
            name: self.name().to_string(),
            installed,
            wired,
            current_model: default_role,
            supports_multi_model: false,
            current_models: Vec::new(),
            config_paths: vec![models_path, config_path],
            protocol: self.protocol(),
            source: AgentSource::Builtin,
            launch_hint: None,
            wired_gateway_url,
            port_drifted,
        })
    }

    fn wire(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
        model_ref: &str,
    ) -> Result<AgentStatus> {
        let model_ref = validate_model_ref(model_ref)?;
        let stripped = strip_pica_prefix(model_ref);
        let (bare_model, thinking_level) = split_thinking_level_suffix(stripped);
        // Bare model ID registered in `models.yml` (without any `:level` suffix).
        let model_id = bare_model.to_string();
        // Role/override reference preserving optional `:level` suffix.
        let full_model = match thinking_level {
            Some(level) => format!("pica/{model_id}:{level}"),
            None => format!("pica/{model_id}"),
        };

        let models_path = Self::models_path(home);
        let config_path = Self::config_path(home);

        let models_existed = models_path.exists();
        let config_existed = config_path.exists();

        let mut models_map = read_yaml_mapping(&models_path)?;
        let mut config_map = read_yaml_mapping(&config_path)?;

        // Stash original state before first mutation.
        let backup_store = BackupStore::new(paths);
        if !backup_store.exists(AGENT_ID)? {
            let mut record = BackupRecord::new(AGENT_ID);
            record.stash_file(&models_path, models_existed);
            record.stash_file(&config_path, config_existed);

            let orig_pica = yaml_get_path(&models_map, "providers.pica")
                .map(yaml_to_json)
                .transpose()?;
            record.stash_field("models.providers.pica", orig_pica);
            record.stash_bool(
                "models.providers_existed",
                models_map.contains_key(yaml_key("providers")),
            );

            let orig_default = yaml_get_path(&config_map, "modelRoles.default")
                .map(yaml_to_json)
                .transpose()?;
            record.stash_field("config.modelRoles.default", orig_default);
            record.stash_bool(
                "config.modelRoles_existed",
                config_map.contains_key(yaml_key("modelRoles")),
            );

            let orig_task_role = yaml_get_path(&config_map, "modelRoles.task")
                .map(yaml_to_json)
                .transpose()?;
            record.stash_field("config.modelRoles.task", orig_task_role);

            let orig_overrides = yaml_get_path(&config_map, "task.agentModelOverrides")
                .map(yaml_to_json)
                .transpose()?;
            record.stash_field("config.task.agentModelOverrides", orig_overrides);
            record.stash_bool(
                "config.task_existed",
                config_map.contains_key(yaml_key("task")),
            );

            backup_store.save_if_absent(&record)?;
        }

        // Build `providers.pica` entry for `models.yml`.
        let pica_provider = build_pica_provider(endpoint, Some(&model_id));
        yaml_set_path(
            &mut models_map,
            "providers.pica",
            YamlValue::Mapping(pica_provider),
        )?;
        write_yaml_mapping(&models_path, &models_map)?;

        // Update `modelRoles.default` and `modelRoles.task` in `config.yml`, preserving all
        // other keys & roles.
        yaml_set_path(
            &mut config_map,
            "modelRoles.default",
            YamlValue::String(full_model.clone()),
        )?;
        yaml_set_path(
            &mut config_map,
            "modelRoles.task",
            YamlValue::String(full_model.clone()),
        )?;

        // Migrate stale `magpie/` or `pica/` subagent model overrides so `omp` subagents do not
        // silently route to a disconnected `magpie` provider.
        if let Some(overrides) = yaml_get_path(&config_map, "task.agentModelOverrides").cloned() {
            if let Some(updated) = rewrite_agent_model_overrides(&overrides, &full_model) {
                yaml_set_path(&mut config_map, "task.agentModelOverrides", updated)?;
            }
        }
        write_yaml_mapping(&config_path, &config_map)?;

        self.status(home, paths, &endpoint.base_url)
    }

    fn disconnect(&self, home: &Path, paths: &AppPaths) -> Result<()> {
        let models_path = Self::models_path(home);
        let config_path = Self::config_path(home);
        let backup_store = BackupStore::new(paths);
        let Some(record) = backup_store.load(AGENT_ID)? else {
            return Ok(());
        };

        match record.file_existed(&models_path) {
            Some(false) => remove_file_if_exists(&models_path)?,
            Some(true) if models_path.exists() => {
                let mut models_map = read_yaml_mapping(&models_path)?;
                let prune_providers = record.field_is_false("models.providers_existed");
                if let Some(stashed) = record.field("models.providers.pica") {
                    yaml_restore_path(&mut models_map, "providers.pica", stashed, prune_providers)?;
                } else {
                    yaml_remove_path(&mut models_map, "providers.pica", prune_providers);
                }
                write_yaml_mapping(&models_path, &models_map)?;
            }
            _ => {}
        }

        match record.file_existed(&config_path) {
            Some(false) => remove_file_if_exists(&config_path)?,
            Some(true) if config_path.exists() => {
                let mut config_map = read_yaml_mapping(&config_path)?;
                let prune_roles = record.field_is_false("config.modelRoles_existed");
                if let Some(stashed) = record.field("config.modelRoles.default") {
                    yaml_restore_path(
                        &mut config_map,
                        "modelRoles.default",
                        stashed,
                        prune_roles,
                    )?;
                } else {
                    yaml_remove_path(&mut config_map, "modelRoles.default", prune_roles);
                }

                match record.field("config.modelRoles.task") {
                    Some(stashed) => {
                        yaml_restore_path(
                            &mut config_map,
                            "modelRoles.task",
                            stashed,
                            prune_roles,
                        )?;
                    }
                    None => {
                        // Legacy backup did not stash `modelRoles.task`; only remove if it points
                        // at `pica/`.
                        let is_pica_task = yaml_get_path(&config_map, "modelRoles.task")
                            .and_then(YamlValue::as_str)
                            .is_some_and(|m| m.starts_with("pica/"));
                        if is_pica_task {
                            yaml_remove_path(&mut config_map, "modelRoles.task", prune_roles);
                        }
                    }
                }

                if let Some(stashed_overrides) = record.field("config.task.agentModelOverrides") {
                    let prune_task = record.field_is_false("config.task_existed");
                    yaml_restore_path(
                        &mut config_map,
                        "task.agentModelOverrides",
                        stashed_overrides,
                        prune_task,
                    )?;
                }
                write_yaml_mapping(&config_path, &config_map)?;
            }
            _ => {}
        }

        backup_store.remove(AGENT_ID)?;
        Ok(())
    }

    fn sync_catalog(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
    ) -> Result<bool> {
        let models_path = Self::models_path(home);
        let config_path = Self::config_path(home);
        let mut models_map = read_yaml_mapping(&models_path)?;

        let pica_present = yaml_get_path(&models_map, "providers.pica").is_some();
        let backup_exists = BackupStore::new(paths).exists(AGENT_ID)?;
        if !pica_present && !backup_exists {
            return Ok(false);
        }

        let config_map = read_yaml_mapping(&config_path)?;
        let bare_fallback = yaml_get_path(&config_map, "modelRoles.default")
            .and_then(YamlValue::as_str)
            .map(strip_pica_prefix)
            .map(|role| split_thinking_level_suffix(role).0.to_string());

        let pica_provider = build_pica_provider(endpoint, bare_fallback.as_deref());
        yaml_set_path(
            &mut models_map,
            "providers.pica",
            YamlValue::Mapping(pica_provider),
        )?;
        write_yaml_mapping(&models_path, &models_map)?;
        // Intentionally leave `config.yml` (`modelRoles.default`) untouched.
        Ok(true)
    }
}
