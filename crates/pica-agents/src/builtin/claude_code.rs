use std::path::{Path, PathBuf};

use pica_types::{AppPaths, WireProtocol};
use serde_json::Value as JsonValue;

use crate::backup::{BackupRecord, BackupStore};
use crate::error::Result;
use crate::format::{
    json_get_path, json_remove_path, json_restore_path, json_set_path, read_json_object,
    remove_file_if_exists, write_json_object,
};
use crate::types::{
    is_local_gateway_url, local_gateway_drift, split_effort_level_suffix, url_matches_gateway,
    validate_model_ref, AgentAdapter, AgentSource, AgentStatus, GatewayEndpoint,
};

pub const AGENT_ID: &str = "claude-code";

/// Adapter for Claude Code (`~/.claude/settings.json`).
#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeCodeAdapter;

impl ClaudeCodeAdapter {
    pub fn settings_path(home: &Path) -> PathBuf {
        home.join(".claude").join("settings.json")
    }
}

impl AgentAdapter for ClaudeCodeAdapter {
    fn id(&self) -> &str {
        AGENT_ID
    }

    fn name(&self) -> &str {
        "Claude Code"
    }

    fn protocol(&self) -> WireProtocol {
        WireProtocol::Anthropic
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".claude").exists() || Self::settings_path(home).exists()
    }

    fn status(&self, home: &Path, _paths: &AppPaths, gateway_base: &str) -> Result<AgentStatus> {
        let path = Self::settings_path(home);
        let installed = self.detect(home);
        let map = read_json_object(&path)?;

        let base_url = json_get_path(&map, "env.ANTHROPIC_BASE_URL").and_then(JsonValue::as_str);
        let wired = base_url.is_some_and(|u| url_matches_gateway(u, gateway_base));
        let (wired_gateway_url, port_drifted) = local_gateway_drift(base_url, gateway_base);
        let current_model = map
            .get("model")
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
        let (bare_model, effort_level) = split_effort_level_suffix(model_ref);
        let path = Self::settings_path(home);
        let existed = path.exists();
        let mut map = read_json_object(&path)?;

        let backup_store = BackupStore::new(paths);
        if !backup_store.exists(AGENT_ID)? {
            let mut record = BackupRecord::new(AGENT_ID);
            record.stash_file(&path, existed);
            record.stash_bool("env_existed", map.contains_key("env"));
            record.stash_field(
                "env.ANTHROPIC_BASE_URL",
                json_get_path(&map, "env.ANTHROPIC_BASE_URL").cloned(),
            );
            record.stash_field(
                "env.ANTHROPIC_AUTH_TOKEN",
                json_get_path(&map, "env.ANTHROPIC_AUTH_TOKEN").cloned(),
            );
            record.stash_field(
                "env.CLAUDE_CODE_EFFORT_LEVEL",
                json_get_path(&map, "env.CLAUDE_CODE_EFFORT_LEVEL").cloned(),
            );
            record.stash_field("model", map.get("model").cloned());
            backup_store.save_if_absent(&record)?;
        }

        json_set_path(
            &mut map,
            "env.ANTHROPIC_BASE_URL",
            JsonValue::String(endpoint.normalized_base_url()),
        )?;
        json_set_path(
            &mut map,
            "env.ANTHROPIC_AUTH_TOKEN",
            JsonValue::String(endpoint.api_key.clone()),
        )?;
        map.insert(
            "model".to_string(),
            JsonValue::String(bare_model.to_string()),
        );

        if let Some(level) = effort_level {
            json_set_path(
                &mut map,
                "env.CLAUDE_CODE_EFFORT_LEVEL",
                JsonValue::String(level),
            )?;
        } else {
            match backup_store.load(AGENT_ID)? {
                Some(record) => {
                    let prune_env = record.field_is_false("env_existed");
                    if let Some(stashed) = record.field("env.CLAUDE_CODE_EFFORT_LEVEL") {
                        json_restore_path(
                            &mut map,
                            "env.CLAUDE_CODE_EFFORT_LEVEL",
                            stashed,
                            prune_env,
                        )?;
                    } else {
                        json_remove_path(&mut map, "env.CLAUDE_CODE_EFFORT_LEVEL", false);
                    }
                }
                None => {
                    json_remove_path(&mut map, "env.CLAUDE_CODE_EFFORT_LEVEL", false);
                }
            }
        }

        write_json_object(&path, &map)?;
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
        let path = Self::settings_path(home);
        if !path.exists() {
            return Ok(false);
        }
        let mut map = read_json_object(&path)?;
        let is_local = json_get_path(&map, "env.ANTHROPIC_BASE_URL")
            .and_then(JsonValue::as_str)
            .is_some_and(is_local_gateway_url);
        if !is_local {
            return Ok(false);
        }

        json_set_path(
            &mut map,
            "env.ANTHROPIC_BASE_URL",
            JsonValue::String(endpoint.normalized_base_url()),
        )?;
        json_set_path(
            &mut map,
            "env.ANTHROPIC_AUTH_TOKEN",
            JsonValue::String(endpoint.api_key.clone()),
        )?;
        write_json_object(&path, &map)?;
        Ok(true)
    }

    fn disconnect(&self, home: &Path, paths: &AppPaths) -> Result<()> {
        let path = Self::settings_path(home);
        let backup_store = BackupStore::new(paths);
        let Some(record) = backup_store.load(AGENT_ID)? else {
            return Ok(());
        };

        match record.file_existed(&path) {
            Some(false) => remove_file_if_exists(&path)?,
            Some(true) if path.exists() => {
                let mut map = read_json_object(&path)?;
                let prune_env = record.field_is_false("env_existed");

                for key in [
                    "env.ANTHROPIC_BASE_URL",
                    "env.ANTHROPIC_AUTH_TOKEN",
                    "env.CLAUDE_CODE_EFFORT_LEVEL",
                ] {
                    if let Some(stashed) = record.field(key) {
                        json_restore_path(&mut map, key, stashed, prune_env)?;
                    } else {
                        json_remove_path(&mut map, key, prune_env);
                    }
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
}
