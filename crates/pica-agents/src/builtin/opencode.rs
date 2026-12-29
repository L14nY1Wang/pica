use std::path::{Path, PathBuf};

use pica_types::{AppPaths, WireProtocol};
use serde_json::{json, Map as JsonMap, Value as JsonValue};

use crate::backup::{BackupRecord, BackupStore};
use crate::error::Result;
use crate::format::{
    json_get_path, json_remove_path, json_restore_path, json_set_path, read_json_object,
    remove_file_if_exists, write_json_object,
};
use crate::types::{
    local_gateway_drift, strip_pica_prefix, url_matches_gateway, validate_model_ref, AgentAdapter,
    AgentSource, AgentStatus, GatewayEndpoint,
};

pub const AGENT_ID: &str = "opencode";

/// Adapter for OpenCode (`~/.config/opencode/opencode.json`).
#[derive(Debug, Default, Clone, Copy)]
pub struct OpenCodeAdapter;

impl OpenCodeAdapter {
    pub fn config_path(home: &Path) -> PathBuf {
        home.join(".config").join("opencode").join("opencode.json")
    }
}

fn build_pica_provider(endpoint: &GatewayEndpoint, fallback_bare_model: Option<&str>) -> JsonValue {
    let mut models_obj = JsonMap::new();
    for entry in &endpoint.catalog_models {
        models_obj.insert(
            entry.model_id.clone(),
            json!({
                "name": entry.display_name,
                "contextWindow": entry.context_window,
                "maxOutputTokens": entry.max_output_tokens,
            }),
        );
    }
    if let Some(bare) = fallback_bare_model {
        if !bare.is_empty() {
            models_obj
                .entry(bare.to_string())
                .or_insert_with(|| json!({ "name": bare }));
        }
    }
    json!({
        "name": "pica",
        "baseURL": endpoint.openai_v1_url(),
        "apiKey": endpoint.api_key,
        "models": models_obj,
    })
}

impl AgentAdapter for OpenCodeAdapter {
    fn id(&self) -> &str {
        AGENT_ID
    }

    fn name(&self) -> &str {
        "OpenCode"
    }

    fn protocol(&self) -> WireProtocol {
        WireProtocol::OpenAiChat
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".config").join("opencode").exists() || Self::config_path(home).exists()
    }

    fn status(&self, home: &Path, _paths: &AppPaths, gateway_base: &str) -> Result<AgentStatus> {
        let path = Self::config_path(home);
        let installed = self.detect(home);
        let map = read_json_object(&path)?;

        let pica_provider_present = json_get_path(&map, "providers.pica").is_some();
        let base_url = json_get_path(&map, "providers.pica.baseURL")
            .or_else(|| json_get_path(&map, "providers.pica.baseUrl"))
            .and_then(JsonValue::as_str);
        let current_model = map
            .get("model")
            .and_then(JsonValue::as_str)
            .map(ToString::to_string);

        let wired = base_url.is_some_and(|u| url_matches_gateway(u, gateway_base))
            && current_model
                .as_deref()
                .is_some_and(|m| m.starts_with("pica/"));

        let (wired_gateway_url, port_drifted) = if pica_provider_present {
            local_gateway_drift(base_url, gateway_base)
        } else {
            (None, false)
        };

        Ok(AgentStatus {
            id: self.id().to_string(),
            name: self.name().to_string(),
            installed,
            wired,
            current_model,
            supports_multi_model: false,
            current_models: Vec::new(),
            config_paths: vec![path],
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
        let bare = strip_pica_prefix(model_ref);
        let full_model = format!("pica/{bare}");

        let path = Self::config_path(home);
        let existed = path.exists();
        let mut map = read_json_object(&path)?;

        let backup_store = BackupStore::new(paths);
        if !backup_store.exists(AGENT_ID)? {
            let mut record = BackupRecord::new(AGENT_ID);
            record.stash_file(&path, existed);
            record.stash_bool("providers_existed", map.contains_key("providers"));
            record.stash_field(
                "providers.pica",
                json_get_path(&map, "providers.pica").cloned(),
            );
            record.stash_field("model", map.get("model").cloned());
            backup_store.save_if_absent(&record)?;
        }

        let provider = build_pica_provider(endpoint, Some(bare));
        json_set_path(&mut map, "providers.pica", provider)?;
        map.insert("model".to_string(), JsonValue::String(full_model));

        write_json_object(&path, &map)?;
        self.status(home, paths, &endpoint.base_url)
    }

    fn disconnect(&self, home: &Path, paths: &AppPaths) -> Result<()> {
        let path = Self::config_path(home);
        let backup_store = BackupStore::new(paths);
        let Some(record) = backup_store.load(AGENT_ID)? else {
            return Ok(());
        };

        match record.file_existed(&path) {
            Some(false) => remove_file_if_exists(&path)?,
            Some(true) if path.exists() => {
                let mut map = read_json_object(&path)?;
                let prune_providers = record.field_is_false("providers_existed");
                if let Some(stashed) = record.field("providers.pica") {
                    json_restore_path(&mut map, "providers.pica", stashed, prune_providers)?;
                } else {
                    json_remove_path(&mut map, "providers.pica", prune_providers);
                }
                if let Some(stashed_model) = record.field("model") {
                    json_restore_path(&mut map, "model", stashed_model, false)?;
                } else {
                    map.remove("model");
                }
                write_json_object(&path, &map)?;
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
        let path = Self::config_path(home);
        if !path.exists() {
            return Ok(false);
        }
        let mut map = read_json_object(&path)?;
        let pica_present = json_get_path(&map, "providers.pica").is_some();
        let backup_exists = BackupStore::new(paths).exists(AGENT_ID)?;
        if !pica_present && !backup_exists {
            return Ok(false);
        }

        let bare_fallback = map
            .get("model")
            .and_then(JsonValue::as_str)
            .filter(|m| m.starts_with("pica/"))
            .map(|m| strip_pica_prefix(m).to_string());
        let provider = build_pica_provider(endpoint, bare_fallback.as_deref());
        json_set_path(&mut map, "providers.pica", provider)?;
        write_json_object(&path, &map)?;
        Ok(true)
    }
}
