use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use pica_types::{ensure_dir_0700, write_atomic_secure, AppPaths, WireProtocol};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{AgentError, Result};
use crate::format::{read_json_object, remove_file_if_exists, write_json_object};
use crate::types::{
    local_gateway_drift, strip_pica_prefix, url_matches_gateway, validate_model_ref, AgentAdapter,
    AgentSource, AgentStatus, AgyLaunchSpec, GatewayEndpoint,
};

pub const AGENT_ID: &str = "agy-cli";
const ACTIVE_STATE_FILE: &str = "agy-cli-active.json";
const LAUNCH_HINT: &str = "pica agy run";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AgyCliActiveState {
    model: String,
    base_url: String,
    settings_path: PathBuf,
    updated_at: DateTime<Utc>,
}

/// Adapter for Antigravity CLI (`agy`).
///
/// Security & isolation guarantee: NEVER modifies the user's
/// `<home>/.gemini/antigravity-cli/settings.json`. Instead, it writes an isolated sidecar
/// `<home>/.gemini/antigravity-cli/pica-settings.json` (`0600`) seeded from the user's
/// `settings.json` fields (preserving theme, tools, MCP, preferences, etc.) and builds a launch
/// spec (`build_agy_launch_spec`) so `pica agy run` routes through the local gateway without
/// affecting normal `agy` or `agy remote-control`.
#[derive(Debug, Default, Clone, Copy)]
pub struct AgyCliAdapter;

impl AgyCliAdapter {
    pub fn config_dir(home: &Path) -> PathBuf {
        home.join(".gemini").join("antigravity-cli")
    }

    /// User's original `agy` settings file — STRICTLY READ-ONLY for `pica`.
    pub fn user_settings_path(home: &Path) -> PathBuf {
        Self::config_dir(home).join("settings.json")
    }

    /// Isolated `pica` sidecar settings file (`0600`).
    pub fn pica_settings_path(home: &Path) -> PathBuf {
        Self::config_dir(home).join("pica-settings.json")
    }

    /// Active selection file stored inside `paths.backups_dir()`.
    pub fn active_state_path(paths: &AppPaths) -> PathBuf {
        paths.backups_dir().join(ACTIVE_STATE_FILE)
    }

    fn load_active_state(paths: &AppPaths) -> Result<Option<AgyCliActiveState>> {
        let path = Self::active_state_path(paths);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        let state: AgyCliActiveState =
            serde_json::from_str(&raw).map_err(|e| AgentError::ParseError {
                path: path.display().to_string(),
                message: e.to_string(),
            })?;
        Ok(Some(state))
    }

    fn read_user_settings(home: &Path) -> JsonMap<String, JsonValue> {
        let user_path = Self::user_settings_path(home);
        match read_json_object(&user_path) {
            Ok(map) => map,
            Err(_) => JsonMap::new(),
        }
    }

    fn extract_user_custom_models(user_settings: &JsonMap<String, JsonValue>) -> Vec<JsonValue> {
        user_settings
            .get("customModelsConfig")
            .and_then(JsonValue::as_object)
            .and_then(|cfg| cfg.get("customModels"))
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|item| {
                // Exclude any previously mirrored pica entries to avoid duplicates.
                let id = item
                    .get("model")
                    .or_else(|| item.get("id"))
                    .and_then(JsonValue::as_str);
                !id.is_some_and(|s| s.starts_with("pica/"))
            })
            .collect()
    }

    fn build_custom_models(
        user_settings: &JsonMap<String, JsonValue>,
        endpoint: &GatewayEndpoint,
        current_model: &str,
    ) -> Result<Vec<JsonValue>> {
        let mut custom_models = Self::extract_user_custom_models(user_settings);
        let mut seen = BTreeSet::new();
        let bare = strip_pica_prefix(current_model);

        for entry in &endpoint.catalog_models {
            let pica_id = format!("pica/{}", strip_pica_prefix(&entry.model_id));
            if seen.insert(pica_id.clone()) {
                let mut obj = JsonMap::new();
                obj.insert("model".to_string(), JsonValue::String(pica_id));
                obj.insert(
                    "displayName".to_string(),
                    JsonValue::String(entry.display_name.clone()),
                );
                obj.insert(
                    "contextWindow".to_string(),
                    JsonValue::from(entry.context_window),
                );
                obj.insert(
                    "maxOutputTokens".to_string(),
                    JsonValue::from(entry.max_output_tokens),
                );
                if entry.supports_vision {
                    obj.insert("supportsImages".to_string(), JsonValue::Bool(true));
                }
                if entry.supports_reasoning {
                    obj.insert("supportsThinking".to_string(), JsonValue::Bool(true));
                }
                if !entry.reasoning_levels.is_empty() {
                    obj.insert(
                        "reasoningLevels".to_string(),
                        serde_json::to_value(&entry.reasoning_levels)?,
                    );
                }
                custom_models.push(JsonValue::Object(obj));
            }
        }
        if seen.insert(current_model.to_string()) {
            let mut obj = JsonMap::new();
            obj.insert(
                "model".to_string(),
                JsonValue::String(current_model.to_string()),
            );
            obj.insert(
                "displayName".to_string(),
                JsonValue::String(bare.to_string()),
            );
            custom_models.push(JsonValue::Object(obj));
        }

        Ok(custom_models)
    }

    fn write_pica_settings(
        home: &Path,
        endpoint: &GatewayEndpoint,
        current_model: &str,
    ) -> Result<PathBuf> {
        let user_settings = Self::read_user_settings(home);
        let custom_models =
            Self::build_custom_models(&user_settings, endpoint, current_model)?;

        // Seed the sidecar from the user's full `settings.json` object so theme, tools, MCP,
        // and preferences are preserved, then inject pica's provider/model selection.
        let mut sidecar = user_settings;
        sidecar.insert(
            "modelProvider".to_string(),
            JsonValue::String("gemini".to_string()),
        );
        sidecar.insert(
            "model".to_string(),
            JsonValue::String(current_model.to_string()),
        );

        let mut custom_cfg = sidecar
            .get("customModelsConfig")
            .and_then(JsonValue::as_object)
            .cloned()
            .unwrap_or_default();
        custom_cfg.insert(
            "customModels".to_string(),
            serde_json::to_value(&custom_models)?,
        );
        sidecar.insert("customModelsConfig".to_string(), JsonValue::Object(custom_cfg));

        let pica_path = Self::pica_settings_path(home);
        write_json_object(&pica_path, &sidecar)?;
        Ok(pica_path)
    }
}

/// Builds the launch specification for `pica agy run`, passing `GOOGLE_GEMINI_BASE_URL`
/// and `GEMINI_API_KEY` via environment and pointing `agy` at `pica-settings.json`.
pub fn build_agy_launch_spec(
    home: &Path,
    paths: &AppPaths,
    endpoint: &GatewayEndpoint,
    extra_args: &[String],
) -> Result<AgyLaunchSpec> {
    let active = AgyCliAdapter::load_active_state(paths)?
        .ok_or_else(|| AgentError::NotWired(AGENT_ID.to_string()))?;

    let settings_path = AgyCliAdapter::pica_settings_path(home);
    if !settings_path.exists() {
        return Err(AgentError::NotWired(AGENT_ID.to_string()));
    }

    let settings_str = settings_path
        .to_str()
        .ok_or_else(|| AgentError::InvalidPath(settings_path.display().to_string()))?
        .to_string();

    let mut args = vec![
        "--settings".to_string(),
        settings_str,
        "--model".to_string(),
        active.model.clone(),
    ];
    args.extend(extra_args.iter().cloned());

    let env = vec![
        (
            "GOOGLE_GEMINI_BASE_URL".to_string(),
            endpoint.normalized_base_url(),
        ),
        ("GEMINI_API_KEY".to_string(), endpoint.api_key.clone()),
    ];

    Ok(AgyLaunchSpec {
        program: "agy".to_string(),
        env,
        args,
        settings_path,
        model: active.model,
    })
}

impl AgentAdapter for AgyCliAdapter {
    fn id(&self) -> &str {
        AGENT_ID
    }

    fn name(&self) -> &str {
        "Antigravity CLI (agy)"
    }

    fn protocol(&self) -> WireProtocol {
        WireProtocol::Gemini
    }

    fn detect(&self, home: &Path) -> bool {
        Self::config_dir(home).exists() || Self::user_settings_path(home).exists()
    }

    fn status(&self, home: &Path, paths: &AppPaths, gateway_base: &str) -> Result<AgentStatus> {
        let user_path = Self::user_settings_path(home);
        let pica_path = Self::pica_settings_path(home);
        let installed = self.detect(home);

        let active = Self::load_active_state(paths)?;
        let wired = pica_path.exists()
            && active
                .as_ref()
                .is_some_and(|s| url_matches_gateway(&s.base_url, gateway_base));

        let (wired_gateway_url, port_drifted) = if pica_path.exists() {
            local_gateway_drift(active.as_ref().map(|s| s.base_url.as_str()), gateway_base)
        } else {
            (None, false)
        };

        let current_model = if pica_path.exists() {
            active
                .as_ref()
                .map(|s| s.model.clone())
                .or_else(|| {
                    read_json_object(&user_path)
                        .ok()
                        .and_then(|m| {
                            m.get("model")
                                .and_then(JsonValue::as_str)
                                .map(ToString::to_string)
                        })
                })
        } else {
            read_json_object(&user_path)
                .ok()
                .and_then(|m| {
                    m.get("model")
                        .and_then(JsonValue::as_str)
                        .map(ToString::to_string)
                })
        };

        Ok(AgentStatus {
            id: self.id().to_string(),
            name: self.name().to_string(),
            installed,
            wired,
            current_model,
            supports_multi_model: false,
            current_models: Vec::new(),
            config_paths: vec![pica_path, user_path],
            protocol: self.protocol(),
            source: AgentSource::Builtin,
            launch_hint: Some(LAUNCH_HINT.to_string()),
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

        let pica_path = Self::write_pica_settings(home, endpoint, &full_model)?;

        // Persist active selection without storing any API key.
        ensure_dir_0700(&paths.backups_dir())?;
        let state = AgyCliActiveState {
            model: full_model,
            base_url: endpoint.normalized_base_url(),
            settings_path: pica_path,
            updated_at: Utc::now(),
        };
        let state_bytes = serde_json::to_vec_pretty(&state)?;
        write_atomic_secure(&Self::active_state_path(paths), &state_bytes)?;

        self.status(home, paths, &endpoint.base_url)
    }

    fn disconnect(&self, home: &Path, paths: &AppPaths) -> Result<()> {
        remove_file_if_exists(&Self::pica_settings_path(home))?;
        remove_file_if_exists(&Self::active_state_path(paths))?;
        Ok(())
    }

    fn sync_catalog(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
    ) -> Result<bool> {
        let pica_path = Self::pica_settings_path(home);
        let Some(mut active) = Self::load_active_state(paths)? else {
            return Ok(false);
        };
        if !pica_path.exists() {
            return Ok(false);
        }

        Self::write_pica_settings(home, endpoint, &active.model)?;
        active.base_url = endpoint.normalized_base_url();
        active.settings_path = pica_path;
        active.updated_at = Utc::now();
        ensure_dir_0700(&paths.backups_dir())?;
        let state_bytes = serde_json::to_vec_pretty(&active)?;
        write_atomic_secure(&Self::active_state_path(paths), &state_bytes)?;
        Ok(true)
    }
}
