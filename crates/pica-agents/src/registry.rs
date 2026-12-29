use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::Utc;
use pica_types::{AppPaths, Profile};

use crate::backup::BackupStore;
use crate::builtin::builtin_adapters;
use crate::declarative::load_declarative_adapters;
use crate::error::{AgentError, Result};
use crate::types::{AgentAdapter, AgentStatus, GatewayEndpoint};

/// Unified registry combining built-in coding-agent adapters and declarative YAML manifests.
pub struct AgentRegistry {
    adapters: Vec<Box<dyn AgentAdapter>>,
}

impl AgentRegistry {
    /// Builds a registry containing all built-in adapters plus any declarative YAML
    /// manifests found in `paths.agents_dir()` (and `<root>/agents.d` if present).
    pub fn new(paths: &AppPaths) -> Result<Self> {
        let mut adapters = builtin_adapters();
        let mut ids: BTreeSet<String> = adapters.iter().map(|a| a.id().to_string()).collect();

        for decl in load_declarative_adapters(paths)? {
            if !ids.insert(decl.id().to_string()) {
                return Err(AgentError::InvalidManifest {
                    path: decl.id().to_string(),
                    message: format!(
                        "declarative agent id '{}' conflicts with an existing adapter",
                        decl.id()
                    ),
                });
            }
            adapters.push(Box::new(decl));
        }

        Ok(Self { adapters })
    }

    /// Builds a registry containing only built-in adapters.
    pub fn builtin_only() -> Self {
        Self {
            adapters: builtin_adapters(),
        }
    }

    pub fn adapters(&self) -> &[Box<dyn AgentAdapter>] {
        &self.adapters
    }

    pub fn find(&self, agent_id: &str) -> Option<&dyn AgentAdapter> {
        self.adapters
            .iter()
            .find(|a| a.id() == agent_id)
            .map(Box::as_ref)
    }

    /// Returns discovery and wiring status for all registered agents.
    pub fn list_status(
        &self,
        home: &Path,
        paths: &AppPaths,
        gateway_base: &str,
    ) -> Result<Vec<AgentStatus>> {
        self.adapters
            .iter()
            .map(|a| a.status(home, paths, gateway_base))
            .collect()
    }

    /// Returns discovery and wiring status for a single registered agent.
    pub fn agent_status(
        &self,
        agent_id: &str,
        home: &Path,
        paths: &AppPaths,
        gateway_base: &str,
    ) -> Result<AgentStatus> {
        let adapter = self
            .find(agent_id)
            .ok_or_else(|| AgentError::NotFound(agent_id.to_string()))?;
        adapter.status(home, paths, gateway_base)
    }

    /// Wires a single agent to the local `pica` gateway with `model_ref`.
    pub fn wire_agent(
        &self,
        agent_id: &str,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
        model_ref: &str,
    ) -> Result<AgentStatus> {
        let adapter = self
            .find(agent_id)
            .ok_or_else(|| AgentError::NotFound(agent_id.to_string()))?;
        let _lock = BackupStore::new(paths).lock_agent(agent_id)?;
        tracing::debug!(agent_id = %agent_id, model_ref = %model_ref, "wiring agent to pica gateway");
        adapter.wire(home, paths, endpoint, model_ref)
    }

    /// Wires a single agent with an explicit list of selected model references.
    pub fn wire_agent_models(
        &self,
        agent_id: &str,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
        models: &[String],
    ) -> Result<AgentStatus> {
        let adapter = self
            .find(agent_id)
            .ok_or_else(|| AgentError::NotFound(agent_id.to_string()))?;
        let _lock = BackupStore::new(paths).lock_agent(agent_id)?;
        tracing::debug!(agent_id = %agent_id, count = models.len(), "wiring multi-model agent to pica gateway");
        adapter.wire_models(home, paths, endpoint, models)
    }

    /// Losslessly disconnects an agent and restores its original stashed configuration.
    pub fn disconnect_agent(&self, agent_id: &str, home: &Path, paths: &AppPaths) -> Result<()> {
        let adapter = self
            .find(agent_id)
            .ok_or_else(|| AgentError::NotFound(agent_id.to_string()))?;
        let _lock = BackupStore::new(paths).lock_agent(agent_id)?;
        tracing::debug!(agent_id = %agent_id, "disconnecting agent from pica gateway");
        adapter.disconnect(home, paths)
    }

    /// Refreshes cached model catalogs and gateway credentials for all currently wired agents.
    ///
    /// Returns the IDs of adapters whose configuration was updated. Failures on individual
    /// adapters are logged as warnings so remaining wired agents still sync cleanly.
    pub fn sync_wired_catalogs(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
    ) -> Result<Vec<String>> {
        let backup_store = BackupStore::new(paths);
        let mut synced = Vec::new();
        for adapter in &self.adapters {
            let agent_id = adapter.id();
            let _lock = match backup_store.lock_agent(agent_id) {
                Ok(guard) => guard,
                Err(err) => {
                    tracing::warn!(
                        agent_id = %agent_id,
                        error = %err,
                        "failed to lock agent for catalog sync; skipping"
                    );
                    continue;
                }
            };
            match adapter.sync_catalog(home, paths, endpoint) {
                Ok(true) => synced.push(agent_id.to_string()),
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(
                        agent_id = %agent_id,
                        error = %err,
                        "failed to sync catalog for agent; continuing"
                    );
                }
            }
        }
        Ok(synced)
    }

    /// Captures all currently wired agents and their active model selections into a `Profile`.
    pub fn capture_profile(
        &self,
        name: impl Into<String>,
        home: &Path,
        paths: &AppPaths,
        gateway_base: &str,
    ) -> Result<Profile> {
        let statuses = self.list_status(home, paths, gateway_base)?;
        let mut agent_models = BTreeMap::new();
        for status in statuses {
            if status.wired {
                if let Some(model) = status.current_model {
                    agent_models.insert(status.id, model);
                }
            }
        }
        Ok(Profile {
            name: name.into(),
            agent_models,
            updated_at: Utc::now(),
        })
    }

    /// Applies a `Profile` by wiring each listed agent to its saved model reference.
    pub fn apply_profile(
        &self,
        profile: &Profile,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
    ) -> Result<Vec<AgentStatus>> {
        let mut updated = Vec::with_capacity(profile.agent_models.len());
        for (agent_id, model_ref) in &profile.agent_models {
            let status = self.wire_agent(agent_id, home, paths, endpoint, model_ref)?;
            updated.push(status);
        }
        Ok(updated)
    }
}
