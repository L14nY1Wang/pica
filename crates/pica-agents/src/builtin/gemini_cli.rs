use std::path::{Path, PathBuf};

use pica_types::{AppPaths, WireProtocol};
use serde_json::Value as JsonValue;

use crate::backup::{BackupRecord, BackupStore};
use crate::error::Result;
use crate::format::{
    json_get_path, json_remove_path, json_restore_path, json_set_path, read_json_object,
    remove_file_if_exists, write_json_object, EnvFile,
};
use crate::types::{
    is_local_gateway_url, local_gateway_drift, url_matches_gateway, validate_model_ref,
    AgentAdapter, AgentSource, AgentStatus, GatewayEndpoint,
};

pub const AGENT_ID: &str = "gemini-cli";

/// Adapter for Gemini CLI (`~/.gemini/.env` + `~/.gemini/settings.json`).
#[derive(Debug, Default, Clone, Copy)]
pub struct GeminiCliAdapter;

impl GeminiCliAdapter {
    pub fn env_path(home: &Path) -> PathBuf {
        home.join(".gemini").join(".env")
    }

    pub fn settings_path(home: &Path) -> PathBuf {
        home.join(".gemini").join("settings.json")
    }
}

impl AgentAdapter for GeminiCliAdapter {
    fn id(&self) -> &str {
        AGENT_ID
    }

    fn name(&self) -> &str {
        "Gemini CLI"
    }

    fn protocol(&self) -> WireProtocol {
        WireProtocol::Gemini
    }

    fn detect(&self, home: &Path) -> bool {
        Self::env_path(home).exists() || Self::settings_path(home).exists()
    }

    fn status(&self, home: &Path, _paths: &AppPaths, gateway_base: &str) -> Result<AgentStatus> {
        let env_path = Self::env_path(home);
        let settings_path = Self::settings_path(home);
        let installed = self.detect(home);

        let env_file = EnvFile::load(&env_path)?;
        let settings = read_json_object(&settings_path)?;

        let base_url = env_file.get("GOOGLE_GEMINI_BASE_URL");
        let wired = base_url.is_some_and(|u| url_matches_gateway(u, gateway_base));
        let (wired_gateway_url, port_drifted) = local_gateway_drift(base_url, gateway_base);
        let current_model = json_get_path(&settings, "model.name")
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
            config_paths: vec![env_path, settings_path],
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
        let env_path = Self::env_path(home);
        let settings_path = Self::settings_path(home);

        let env_existed = env_path.exists();
        let settings_existed = settings_path.exists();

        let mut env_file = EnvFile::load(&env_path)?;
        let mut settings = read_json_object(&settings_path)?;

        let backup_store = BackupStore::new(paths);
        if !backup_store.exists(AGENT_ID)? {
            let mut record = BackupRecord::new(AGENT_ID);
            record.stash_file(&env_path, env_existed);
            record.stash_file(&settings_path, settings_existed);
            record.stash_field(
                "env.GOOGLE_GEMINI_BASE_URL",
                env_file
                    .get("GOOGLE_GEMINI_BASE_URL")
                    .map(|s| JsonValue::String(s.to_string())),
            );
            record.stash_field(
                "env.GEMINI_API_KEY",
                env_file
                    .get("GEMINI_API_KEY")
                    .map(|s| JsonValue::String(s.to_string())),
            );
            record.stash_bool("settings.model_existed", settings.contains_key("model"));
            record.stash_field(
                "settings.model.name",
                json_get_path(&settings, "model.name").cloned(),
            );
            backup_store.save_if_absent(&record)?;
        }

        env_file.set("GOOGLE_GEMINI_BASE_URL", &endpoint.normalized_base_url())?;
        env_file.set("GEMINI_API_KEY", &endpoint.api_key)?;
        env_file.save(&env_path)?;

        json_set_path(
            &mut settings,
            "model.name",
            JsonValue::String(model_ref.to_string()),
        )?;
        write_json_object(&settings_path, &settings)?;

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
        let env_path = Self::env_path(home);
        if !env_path.exists() {
            return Ok(false);
        }
        let mut env_file = EnvFile::load(&env_path)?;
        let is_local = env_file
            .get("GOOGLE_GEMINI_BASE_URL")
            .is_some_and(is_local_gateway_url);
        if !is_local {
            return Ok(false);
        }

        env_file.set("GOOGLE_GEMINI_BASE_URL", &endpoint.normalized_base_url())?;
        env_file.set("GEMINI_API_KEY", &endpoint.api_key)?;
        env_file.save(&env_path)?;
        Ok(true)
    }

    fn disconnect(&self, home: &Path, paths: &AppPaths) -> Result<()> {
        let env_path = Self::env_path(home);
        let settings_path = Self::settings_path(home);
        let backup_store = BackupStore::new(paths);
        let Some(record) = backup_store.load(AGENT_ID)? else {
            return Ok(());
        };

        match record.file_existed(&env_path) {
            Some(false) => remove_file_if_exists(&env_path)?,
            Some(true) if env_path.exists() => {
                let mut env_file = EnvFile::load(&env_path)?;
                for (field_key, env_key) in [
                    ("env.GOOGLE_GEMINI_BASE_URL", "GOOGLE_GEMINI_BASE_URL"),
                    ("env.GEMINI_API_KEY", "GEMINI_API_KEY"),
                ] {
                    if let Some(stashed) = record.field(field_key) {
                        env_file.restore(env_key, stashed)?;
                    } else {
                        env_file.remove(env_key);
                    }
                }
                env_file.save(&env_path)?;
            }
            _ => {}
        }

        match record.file_existed(&settings_path) {
            Some(false) => remove_file_if_exists(&settings_path)?,
            Some(true) if settings_path.exists() => {
                let mut settings = read_json_object(&settings_path)?;
                let prune_model = record.field_is_false("settings.model_existed");
                if let Some(stashed) = record.field("settings.model.name") {
                    json_restore_path(&mut settings, "model.name", stashed, prune_model)?;
                } else {
                    json_remove_path(&mut settings, "model.name", prune_model);
                }
                write_json_object(&settings_path, &settings)?;
            }
            _ => {}
        }

        backup_store.remove(AGENT_ID)?;
        Ok(())
    }
}
