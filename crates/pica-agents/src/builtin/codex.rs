use std::path::{Path, PathBuf};

use pica_types::{AppPaths, WireProtocol};
use serde_json::Value as JsonValue;
use toml_edit::{DocumentMut, Item as TomlItem, Table as TomlTable};

use crate::backup::{BackupRecord, BackupStore};
use crate::error::Result;
use crate::format::{
    read_toml_doc, remove_file_if_exists, toml_ensure_table, toml_get_item, toml_get_string,
    toml_remove_path, toml_restore_path, toml_set_value, write_toml_doc,
};
use crate::types::{
    is_local_gateway_url, local_gateway_drift, split_effort_level_suffix, url_matches_gateway,
    validate_model_ref, AgentAdapter, AgentSource, AgentStatus, GatewayEndpoint,
};

pub const AGENT_ID: &str = "codex";

/// Adapter for Codex CLI (`~/.codex/config.toml`) using `toml_edit` to preserve
/// user comments, whitespace, and unrelated sections.
#[derive(Debug, Default, Clone, Copy)]
pub struct CodexAdapter;

impl CodexAdapter {
    pub fn config_path(home: &Path) -> PathBuf {
        home.join(".codex").join("config.toml")
    }
}

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> &str {
        AGENT_ID
    }

    fn name(&self) -> &str {
        "Codex CLI"
    }

    fn protocol(&self) -> WireProtocol {
        WireProtocol::OpenAiResponses
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".codex").exists() || Self::config_path(home).exists()
    }

    fn status(&self, home: &Path, _paths: &AppPaths, gateway_base: &str) -> Result<AgentStatus> {
        let path = Self::config_path(home);
        let installed = self.detect(home);
        let doc = read_toml_doc(&path)?;

        let provider = toml_get_string(&doc, "model_provider");
        let pica_base_url = toml_get_string(&doc, "model_providers.pica.base_url");
        let current_model = toml_get_string(&doc, "model");

        let wired = provider.as_deref() == Some("pica")
            && pica_base_url
                .as_deref()
                .is_some_and(|u| url_matches_gateway(u, gateway_base));

        let (wired_gateway_url, port_drifted) =
            local_gateway_drift(pica_base_url.as_deref(), gateway_base);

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
        let path = Self::config_path(home);
        let existed = path.exists();
        let mut doc = read_toml_doc(&path)?;

        let backup_store = BackupStore::new(paths);
        if !backup_store.exists(AGENT_ID)? {
            let mut record = BackupRecord::new(AGENT_ID);
            record.stash_file(&path, existed);
            record.stash_field(
                "model_provider",
                toml_get_string(&doc, "model_provider").map(JsonValue::String),
            );
            record.stash_field(
                "model",
                toml_get_string(&doc, "model").map(JsonValue::String),
            );
            record.stash_field(
                "model_reasoning_effort",
                toml_get_string(&doc, "model_reasoning_effort").map(JsonValue::String),
            );
            record.stash_bool("model_providers_existed", doc.contains_key("model_providers"));
            let orig_pica_table = toml_get_item(&doc, "model_providers.pica")
                .and_then(TomlItem::as_table)
                .map(|t| JsonValue::String(t.to_string()));
            record.stash_field("model_providers.pica_toml", orig_pica_table);
            backup_store.save_if_absent(&record)?;
        }

        toml_set_value(&mut doc, "model_provider", &JsonValue::String("pica".to_string()))?;
        toml_set_value(&mut doc, "model", &JsonValue::String(bare_model.to_string()))?;

        if let Some(level) = effort_level {
            toml_set_value(
                &mut doc,
                "model_reasoning_effort",
                &JsonValue::String(level),
            )?;
        } else {
            match backup_store.load(AGENT_ID)? {
                Some(record) => {
                    if let Some(stashed) = record.field("model_reasoning_effort") {
                        toml_restore_path(&mut doc, "model_reasoning_effort", stashed, false)?;
                    } else {
                        toml_remove_path(&mut doc, "model_reasoning_effort", false);
                    }
                }
                None => {
                    toml_remove_path(&mut doc, "model_reasoning_effort", false);
                }
            }
        }

        let mut pica_tbl = TomlTable::new();
        pica_tbl.insert("name", toml_edit::value("pica"));
        pica_tbl.insert("base_url", toml_edit::value(endpoint.openai_v1_url()));
        pica_tbl.insert("wire_api", toml_edit::value("responses"));
        pica_tbl.insert(
            "experimental_bearer_token",
            toml_edit::value(endpoint.api_key.clone()),
        );

        let providers_tbl = toml_ensure_table(doc.as_table_mut(), "model_providers")?;
        providers_tbl.insert("pica", TomlItem::Table(pica_tbl));

        write_toml_doc(&path, &doc)?;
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
        let path = Self::config_path(home);
        if !path.exists() {
            return Ok(false);
        }
        let mut doc = read_toml_doc(&path)?;
        let is_pica = toml_get_string(&doc, "model_provider").as_deref() == Some("pica");
        let is_local = toml_get_string(&doc, "model_providers.pica.base_url")
            .as_deref()
            .is_some_and(is_local_gateway_url);
        if !is_pica || !is_local {
            return Ok(false);
        }

        toml_set_value(
            &mut doc,
            "model_providers.pica.base_url",
            &JsonValue::String(endpoint.openai_v1_url()),
        )?;
        toml_set_value(
            &mut doc,
            "model_providers.pica.experimental_bearer_token",
            &JsonValue::String(endpoint.api_key.clone()),
        )?;
        write_toml_doc(&path, &doc)?;
        Ok(true)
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
                let mut doc = read_toml_doc(&path)?;

                if let Some(stashed) = record.field("model_provider") {
                    toml_restore_path(&mut doc, "model_provider", stashed, false)?;
                } else {
                    doc.remove("model_provider");
                }

                if let Some(stashed) = record.field("model") {
                    toml_restore_path(&mut doc, "model", stashed, false)?;
                } else {
                    doc.remove("model");
                }

                if let Some(stashed) = record.field("model_reasoning_effort") {
                    toml_restore_path(&mut doc, "model_reasoning_effort", stashed, false)?;
                } else {
                    toml_remove_path(&mut doc, "model_reasoning_effort", false);
                }

                let prune_providers = record.field_is_false("model_providers_existed");

                let restored_pica = record
                    .field("model_providers.pica_toml")
                    .filter(|f| f.existed)
                    .and_then(|f| f.value.as_ref())
                    .and_then(JsonValue::as_str);

                if let Some(raw_table) = restored_pica {
                    if let Ok(parsed_doc) = raw_table.parse::<DocumentMut>() {
                        let mut restored_tbl = parsed_doc.as_table().clone();
                        restored_tbl.set_implicit(false);
                        let providers_tbl =
                            toml_ensure_table(doc.as_table_mut(), "model_providers")?;
                        providers_tbl.insert("pica", TomlItem::Table(restored_tbl));
                    }
                } else {
                    toml_remove_path(&mut doc, "model_providers.pica", prune_providers);
                }

                write_toml_doc(&path, &doc)?;
            }
            _ => {}
        }

        backup_store.remove(AGENT_ID)?;
        Ok(())
    }
}
