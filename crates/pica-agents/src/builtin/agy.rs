use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use pica_types::{AppPaths, WireProtocol};
use serde_json::{json, Value as JsonValue};

use crate::backup::{BackupRecord, BackupStore};
use crate::error::Result;
use crate::format::{
    json_get_path, json_restore_path, read_json_object, remove_file_if_exists, write_json_object,
};
use crate::types::{
    is_local_gateway_url, local_gateway_drift, url_matches_gateway, validate_model_ref,
    AgentAdapter, AgentSource, AgentStatus, GatewayEndpoint,
};

pub const AGENT_ID: &str = "agy";

/// Adapter for Antigravity Desktop App (`~/.gemini/config/config.json`, fallback
/// `~/.antigravity/settings.json` when only legacy config exists).
#[derive(Debug, Default, Clone, Copy)]
pub struct AgyDesktopAdapter;

impl AgyDesktopAdapter {
    pub fn primary_config_path(home: &Path) -> PathBuf {
        home.join(".gemini").join("config").join("config.json")
    }

    pub fn legacy_config_path(home: &Path) -> PathBuf {
        home.join(".antigravity").join("settings.json")
    }

    /// Resolves primary path unless only legacy path exists.
    pub fn resolve_config_path(home: &Path) -> PathBuf {
        let primary = Self::primary_config_path(home);
        if primary.exists() {
            return primary;
        }
        let legacy = Self::legacy_config_path(home);
        if legacy.exists() {
            return legacy;
        }
        primary
    }
}

fn build_model_list(endpoint: &GatewayEndpoint, default_model_id: Option<&str>) -> Vec<JsonValue> {
    let mut seen = BTreeSet::new();
    let mut model_list = Vec::new();
    for entry in &endpoint.catalog_models {
        if seen.insert(entry.model_id.clone()) {
            model_list.push(json!({
                "modelId": entry.model_id,
                "displayName": entry.display_name,
                "contextWindow": entry.context_window,
                "maxOutputTokens": entry.max_output_tokens,
            }));
        }
    }
    if let Some(id) = default_model_id {
        if !id.is_empty() && seen.insert(id.to_string()) {
            model_list.push(json!({ "modelId": id }));
        }
    }
    model_list
}

impl AgentAdapter for AgyDesktopAdapter {
    fn id(&self) -> &str {
        AGENT_ID
    }

    fn name(&self) -> &str {
        "Antigravity Desktop"
    }

    fn protocol(&self) -> WireProtocol {
        WireProtocol::OpenAiChat
    }

    fn detect(&self, home: &Path) -> bool {
        Self::primary_config_path(home).exists()
            || Self::legacy_config_path(home).exists()
            || home.join(".gemini").join("config").exists()
            || home.join(".antigravity").exists()
    }

    fn status(&self, home: &Path, _paths: &AppPaths, gateway_base: &str) -> Result<AgentStatus> {
        let config_path = Self::resolve_config_path(home);
        let installed = self.detect(home);
        let map = read_json_object(&config_path)?;

        let gw_enabled = json_get_path(&map, "gateway.enabled")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let gw_url = json_get_path(&map, "gateway.url").and_then(JsonValue::as_str);
        let wired = gw_enabled && gw_url.is_some_and(|u| url_matches_gateway(u, gateway_base));

        let (wired_gateway_url, port_drifted) = local_gateway_drift(gw_url, gateway_base);

        let current_model = json_get_path(&map, "models.defaultModelId")
            .and_then(JsonValue::as_str)
            .map(ToString::to_string);

        Ok(AgentStatus {
            id: self.id().to_string(),
            name: self.name().to_string(),
            installed,
            wired,
            current_model,
            supports_multi_model: false,
            current_models: Vec::new(),
            config_paths: vec![config_path],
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
        let config_path = Self::resolve_config_path(home);
        let existed = config_path.exists();
        let mut map = read_json_object(&config_path)?;

        let backup_store = BackupStore::new(paths);
        if let Some(mut record) = backup_store.load(AGENT_ID)? {
            if !record.files.iter().any(|f| f.path == config_path) {
                let idx = record.files.len();
                record.stash_file(&config_path, existed);
                if idx == 0 {
                    record.stash_field("gateway", map.get("gateway").cloned());
                    record.stash_field("models", map.get("models").cloned());
                } else {
                    record.stash_field(format!("file:{idx}:gateway"), map.get("gateway").cloned());
                    record.stash_field(format!("file:{idx}:models"), map.get("models").cloned());
                }
                backup_store.save(&record)?;
            }
        } else {
            let mut record = BackupRecord::new(AGENT_ID);
            record.stash_file(&config_path, existed);
            record.stash_field("gateway", map.get("gateway").cloned());
            record.stash_field("models", map.get("models").cloned());
            backup_store.save_if_absent(&record)?;
        }

        let base = endpoint.normalized_base_url();
        let list_source = format!("{}/models?format=antigravity", endpoint.openai_v1_url());
        let model_list = build_model_list(endpoint, Some(model_ref));

        map.insert(
            "gateway".to_string(),
            json!({
                "enabled": true,
                "url": base,
                "apiKey": endpoint.api_key,
                "wireProtocol": "openai",
            }),
        );
        map.insert(
            "models".to_string(),
            json!({
                "defaultModelId": model_ref,
                "listSource": list_source,
                "list": model_list,
            }),
        );

        write_json_object(&config_path, &map)?;
        self.status(home, paths, &endpoint.base_url)
    }

    fn sync_catalog(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
    ) -> Result<bool> {
        if !BackupStore::new(paths).exists(AGENT_ID)? {
            return Ok(false);
        }
        let config_path = Self::resolve_config_path(home);
        if !config_path.exists() {
            return Ok(false);
        }
        let mut map = read_json_object(&config_path)?;
        let gw_enabled = json_get_path(&map, "gateway.enabled")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let gw_is_local = json_get_path(&map, "gateway.url")
            .and_then(JsonValue::as_str)
            .is_some_and(is_local_gateway_url);
        if !gw_enabled || !gw_is_local {
            return Ok(false);
        }

        let default_model = json_get_path(&map, "models.defaultModelId")
            .and_then(JsonValue::as_str)
            .map(ToString::to_string);
        let base = endpoint.normalized_base_url();
        let list_source = format!("{}/models?format=antigravity", endpoint.openai_v1_url());
        let model_list = build_model_list(endpoint, default_model.as_deref());

        let mut gateway_obj = map
            .get("gateway")
            .and_then(JsonValue::as_object)
            .cloned()
            .unwrap_or_default();
        gateway_obj.insert("enabled".to_string(), JsonValue::Bool(true));
        gateway_obj.insert("url".to_string(), JsonValue::String(base));
        gateway_obj.insert(
            "apiKey".to_string(),
            JsonValue::String(endpoint.api_key.clone()),
        );
        gateway_obj.insert(
            "wireProtocol".to_string(),
            JsonValue::String("openai".to_string()),
        );
        map.insert("gateway".to_string(), JsonValue::Object(gateway_obj));

        let mut models_obj = map
            .get("models")
            .and_then(JsonValue::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(id) = default_model {
            models_obj.insert("defaultModelId".to_string(), JsonValue::String(id));
        }
        models_obj.insert("listSource".to_string(), JsonValue::String(list_source));
        models_obj.insert("list".to_string(), JsonValue::Array(model_list));
        map.insert("models".to_string(), JsonValue::Object(models_obj));

        write_json_object(&config_path, &map)?;
        Ok(true)
    }

    fn disconnect(&self, _home: &Path, paths: &AppPaths) -> Result<()> {
        let backup_store = BackupStore::new(paths);
        let Some(record) = backup_store.load(AGENT_ID)? else {
            return Ok(());
        };

        for (idx, stashed_file) in record.files.iter().enumerate() {
            let path = &stashed_file.path;
            if !stashed_file.existed {
                remove_file_if_exists(path)?;
                continue;
            }
            if !path.exists() {
                continue;
            }
            let mut map = read_json_object(path)?;
            let gw_key = if idx == 0 {
                "gateway".to_string()
            } else {
                format!("file:{idx}:gateway")
            };
            let models_key = if idx == 0 {
                "models".to_string()
            } else {
                format!("file:{idx}:models")
            };
            if let Some(stashed_gw) = record.field(&gw_key) {
                json_restore_path(&mut map, "gateway", stashed_gw, false)?;
            } else {
                map.remove("gateway");
            }
            if let Some(stashed_models) = record.field(&models_key) {
                json_restore_path(&mut map, "models", stashed_models, false)?;
            } else {
                map.remove("models");
            }
            write_json_object(path, &map)?;
        }

        backup_store.remove(AGENT_ID)?;
        Ok(())
    }
}
