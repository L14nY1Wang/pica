use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use pica_types::{AppPaths, WireProtocol};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use serde_yaml::Value as YamlValue;

use crate::backup::{BackupRecord, BackupStore};
use crate::error::{AgentError, Result};
use crate::format::{
    json_get_path, json_restore_path, json_set_path, json_to_yaml, read_json_object,
    read_toml_doc, read_yaml_mapping, remove_file_if_exists, toml_get_item, toml_get_json_value,
    toml_get_string, toml_remove_path, toml_restore_path, toml_set_value, write_json_object,
    write_toml_doc, write_yaml_mapping, yaml_get_path, yaml_restore_path, yaml_set_path,
    yaml_to_json, EnvFile,
};
use crate::types::{
    is_local_gateway_url, local_gateway_drift, normalize_base_url, url_matches_gateway,
    validate_agent_id, validate_model_ref, AgentAdapter, AgentSource, AgentStatus,
    GatewayEndpoint,
};

/// Supported file formats for declarative YAML agent manifests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigFormat {
    Json,
    Yaml,
    Toml,
    Env,
}

/// One declarative file mutation rule inside a `DeclarativeManifest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeclarativeFileOp {
    pub path: String,
    pub format: ConfigFormat,
    #[serde(default)]
    pub set: BTreeMap<String, JsonValue>,
}

/// Pure declarative agent specification loaded from `<agents_dir>/*.yaml` / `*.yml`.
///
/// Contains ZERO executable commands or scripts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeclarativeManifest {
    pub id: String,
    pub name: String,
    pub protocol: WireProtocol,
    #[serde(default)]
    pub detect_paths: Vec<String>,
    #[serde(default)]
    pub files: Vec<DeclarativeFileOp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_hint: Option<String>,
}

impl DeclarativeManifest {
    /// Parses and validates a manifest from YAML text.
    pub fn from_yaml_str(raw: &str, source_label: &str) -> Result<Self> {
        let manifest: Self =
            serde_yaml::from_str(raw).map_err(|e| AgentError::InvalidManifest {
                path: source_label.to_string(),
                message: e.to_string(),
            })?;
        manifest.validate(source_label)?;
        Ok(manifest)
    }

    pub fn validate(&self, source_label: &str) -> Result<()> {
        validate_agent_id(&self.id).map_err(|_| AgentError::InvalidManifest {
            path: source_label.to_string(),
            message: format!("invalid agent id '{}'", self.id),
        })?;
        if self.name.trim().is_empty() {
            return Err(AgentError::InvalidManifest {
                path: source_label.to_string(),
                message: "manifest 'name' must not be empty".to_string(),
            });
        }
        if self.files.is_empty() {
            return Err(AgentError::InvalidManifest {
                path: source_label.to_string(),
                message: "manifest must declare at least one file operation".to_string(),
            });
        }
        for file_op in &self.files {
            validate_raw_path_syntax(&file_op.path).map_err(|e| AgentError::InvalidManifest {
                path: source_label.to_string(),
                message: e.to_string(),
            })?;
            if file_op.set.is_empty() {
                return Err(AgentError::InvalidManifest {
                    path: source_label.to_string(),
                    message: format!(
                        "file operation '{}' must specify at least one 'set' entry",
                        file_op.path
                    ),
                });
            }
            for key in file_op.set.keys() {
                if key.trim().is_empty() {
                    return Err(AgentError::InvalidManifest {
                        path: source_label.to_string(),
                        message: format!("empty key in file operation '{}'", file_op.path),
                    });
                }
            }
        }
        for detect_path in &self.detect_paths {
            validate_raw_path_syntax(detect_path).map_err(|e| AgentError::InvalidManifest {
                path: source_label.to_string(),
                message: e.to_string(),
            })?;
        }
        Ok(())
    }
}

/// Client-safe view of a stored declarative YAML manifest document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarativeManifestDoc {
    pub id: String,
    pub name: String,
    pub filename: String,
    pub yaml: String,
}

/// Adapter backed by a validated `DeclarativeManifest`.
#[derive(Debug, Clone)]
pub struct DeclarativeAgentAdapter {
    manifest: DeclarativeManifest,
}

impl DeclarativeAgentAdapter {
    pub fn new(manifest: DeclarativeManifest) -> Result<Self> {
        manifest.validate(&manifest.id)?;
        Ok(Self { manifest })
    }

    pub fn manifest(&self) -> &DeclarativeManifest {
        &self.manifest
    }

    fn resolve_path(&self, raw: &str, home: &Path, config_root: &Path) -> Result<PathBuf> {
        resolve_safe_path(raw, home, config_root)
    }

    fn manifest_supports_multi_model(&self) -> bool {
        self.manifest.files.iter().any(|op| {
            op.set
                .values()
                .any(|tpl| template_contains_placeholder(tpl, "{{models}}"))
        })
    }

    fn read_key_string(&self, path: &Path, format: ConfigFormat, key: &str) -> Result<Option<String>> {
        if !path.exists() {
            return Ok(None);
        }
        match format {
            ConfigFormat::Json => {
                let map = read_json_object(path)?;
                Ok(json_get_path(&map, key)
                    .and_then(JsonValue::as_str)
                    .map(ToString::to_string))
            }
            ConfigFormat::Yaml => {
                let map = read_yaml_mapping(path)?;
                Ok(yaml_get_path(&map, key)
                    .and_then(YamlValue::as_str)
                    .map(ToString::to_string))
            }
            ConfigFormat::Toml => {
                let doc = read_toml_doc(path)?;
                Ok(toml_get_string(&doc, key))
            }
            ConfigFormat::Env => {
                let env = EnvFile::load(path)?;
                Ok(env.get(key).map(ToString::to_string))
            }
        }
    }

    fn read_key_string_list(
        &self,
        path: &Path,
        format: ConfigFormat,
        key: &str,
    ) -> Result<Vec<String>> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let raw_items: Vec<String> = match format {
            ConfigFormat::Json => {
                let map = read_json_object(path)?;
                json_get_path(&map, key)
                    .and_then(JsonValue::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(JsonValue::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            }
            ConfigFormat::Yaml => {
                let map = read_yaml_mapping(path)?;
                yaml_get_path(&map, key)
                    .and_then(YamlValue::as_sequence)
                    .map(|seq| {
                        seq.iter()
                            .filter_map(YamlValue::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            }
            ConfigFormat::Toml => {
                let doc = read_toml_doc(path)?;
                toml_get_json_value(&doc, key)
                    .and_then(|v| v.as_array().cloned())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(JsonValue::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            }
            ConfigFormat::Env => {
                let env = EnvFile::load(path)?;
                env.get(key)
                    .map(|raw| raw.split(',').map(ToString::to_string).collect())
                    .unwrap_or_default()
            }
        };
        Ok(dedup_nonempty_strings(raw_items))
    }

    fn wire_with_models(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
        primary_model: Option<&str>,
        models: &[String],
    ) -> Result<AgentStatus> {
        let multi = self.manifest_supports_multi_model();
        let mut clean_models = Vec::new();
        let mut seen = BTreeSet::new();
        for raw in models {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let valid = validate_model_ref(trimmed)?;
            if seen.insert(valid.to_string()) {
                clean_models.push(valid.to_string());
            }
        }

        let effective_primary = if let Some(m) = primary_model.map(str::trim).filter(|s| !s.is_empty()) {
            validate_model_ref(m)?.to_string()
        } else if let Some(first) = clean_models.first() {
            first.clone()
        } else if multi {
            String::new()
        } else {
            validate_model_ref("")?;
            unreachable!()
        };

        let config_root = paths.root();

        // Fail-closed: resolve and validate every path before touching disk.
        let mut resolved_ops: Vec<(PathBuf, &DeclarativeFileOp)> =
            Vec::with_capacity(self.manifest.files.len());
        for file_op in &self.manifest.files {
            let path = self.resolve_path(&file_op.path, home, config_root)?;
            resolved_ops.push((path, file_op));
        }

        // Stash original file existence and field values before first mutation.
        let backup_store = BackupStore::new(paths);
        if !backup_store.exists(&self.manifest.id)? {
            let mut record = BackupRecord::new(&self.manifest.id);
            for (path, file_op) in &resolved_ops {
                let existed = path.exists();
                record.stash_file(path, existed);
                stash_file_fields(&mut record, path, file_op)?;
            }
            backup_store.save_if_absent(&record)?;
        }

        // Apply templated mutations per file.
        for (path, file_op) in &resolved_ops {
            apply_file_op(path, file_op, endpoint, &effective_primary, &clean_models)?;
        }

        self.status(home, paths, &endpoint.base_url)
    }
}

impl AgentAdapter for DeclarativeAgentAdapter {
    fn id(&self) -> &str {
        &self.manifest.id
    }

    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn protocol(&self) -> WireProtocol {
        self.manifest.protocol
    }

    fn source(&self) -> AgentSource {
        AgentSource::DeclarativeYaml
    }

    fn detect(&self, home: &Path) -> bool {
        let candidates: Vec<&str> = if self.manifest.detect_paths.is_empty() {
            self.manifest
                .files
                .iter()
                .map(|f| f.path.as_str())
                .collect()
        } else {
            self.manifest
                .detect_paths
                .iter()
                .map(String::as_str)
                .collect()
        };

        candidates.into_iter().any(|raw| {
            resolve_safe_path(raw, home, home)
                .map(|p| p.exists())
                .unwrap_or(false)
        })
    }

    fn status(&self, home: &Path, paths: &AppPaths, gateway_base: &str) -> Result<AgentStatus> {
        let config_root = paths.root();
        let installed = self.detect(home);
        let mut config_paths = Vec::with_capacity(self.manifest.files.len());

        let mut gateway_checks = 0usize;
        let mut gateway_matches = 0usize;
        let mut mismatch_url: Option<String> = None;
        let mut current_model = None;
        let supports_multi_model = self.manifest_supports_multi_model();
        let mut current_models: Option<Vec<String>> = None;

        for file_op in &self.manifest.files {
            let resolved = self.resolve_path(&file_op.path, home, config_root)?;
            config_paths.push(resolved.clone());

            for (key, template) in &file_op.set {
                if let Some(tpl) = template.as_str() {
                    if tpl.contains("{{gateway_url}}") {
                        gateway_checks += 1;
                        if let Some(actual) = self.read_key_string(&resolved, file_op.format, key)?
                        {
                            let expected =
                                tpl.replace("{{gateway_url}}", &normalize_base_url(gateway_base));
                            if normalize_base_url(&actual) == normalize_base_url(&expected)
                                || url_matches_gateway(&actual, gateway_base)
                            {
                                gateway_matches += 1;
                            } else if mismatch_url.is_none() {
                                mismatch_url = Some(actual);
                            }
                        }
                    }
                    if current_model.is_none() && tpl.contains("{{model}}") {
                        current_model = self
                            .read_key_string(&resolved, file_op.format, key)?
                            .filter(|s| !s.trim().is_empty());
                    }
                    if current_models.is_none() && tpl.trim() == "{{models}}" {
                        current_models =
                            Some(self.read_key_string_list(&resolved, file_op.format, key)?);
                    }
                }
            }
        }

        let wired = if gateway_checks > 0 {
            gateway_matches == gateway_checks
        } else {
            BackupStore::new(paths).exists(&self.manifest.id)?
        };

        let (wired_gateway_url, port_drifted) =
            local_gateway_drift(mismatch_url.as_deref(), gateway_base);

        let current_models = current_models.unwrap_or_default();
        if current_model.is_none() && !current_models.is_empty() {
            current_model = current_models.first().cloned();
        }

        Ok(AgentStatus {
            id: self.manifest.id.clone(),
            name: self.manifest.name.clone(),
            installed,
            wired,
            current_model,
            supports_multi_model,
            current_models,
            config_paths,
            protocol: self.manifest.protocol,
            source: AgentSource::DeclarativeYaml,
            launch_hint: self.manifest.launch_hint.clone(),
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
        let single = vec![model_ref.to_string()];
        self.wire_with_models(home, paths, endpoint, Some(model_ref), &single)
    }

    fn wire_models(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
        models: &[String],
    ) -> Result<AgentStatus> {
        self.wire_with_models(home, paths, endpoint, None, models)
    }

    fn sync_catalog(
        &self,
        home: &Path,
        paths: &AppPaths,
        endpoint: &GatewayEndpoint,
    ) -> Result<bool> {
        if !BackupStore::new(paths).exists(&self.manifest.id)? {
            return Ok(false);
        }
        let config_root = paths.root();

        // Fail-closed: resolve and validate every path before reading or mutating files.
        let mut resolved_ops: Vec<(PathBuf, &DeclarativeFileOp)> =
            Vec::with_capacity(self.manifest.files.len());
        for file_op in &self.manifest.files {
            let path = self.resolve_path(&file_op.path, home, config_root)?;
            resolved_ops.push((path, file_op));
        }

        let mut gateway_checks = 0usize;
        let mut gateway_local = 0usize;
        let mut current_model: Option<String> = None;
        let mut current_models: Vec<String> = Vec::new();
        for (path, file_op) in &resolved_ops {
            for (key, tpl) in &file_op.set {
                if let Some(s) = tpl.as_str() {
                    if s.contains("{{gateway_url}}") {
                        gateway_checks += 1;
                        if let Some(actual) = self.read_key_string(path, file_op.format, key)? {
                            if is_local_gateway_url(&actual) {
                                gateway_local += 1;
                            }
                        }
                    }
                    if current_model.is_none() && s.contains("{{model}}") {
                        current_model = self.read_key_string(path, file_op.format, key)?;
                    }
                    if current_models.is_empty() && s.trim() == "{{models}}" {
                        current_models = self.read_key_string_list(path, file_op.format, key)?;
                    }
                }
            }
        }

        if gateway_checks > 0 && gateway_local != gateway_checks {
            return Ok(false);
        }

        let mut updated_any = false;
        for (path, file_op) in &resolved_ops {
            if !path.exists() {
                continue;
            }
            if apply_file_op_sync(
                path,
                file_op,
                endpoint,
                current_model.as_deref(),
                &current_models,
            )? {
                updated_any = true;
            }
        }

        Ok(updated_any)
    }

    fn disconnect(&self, home: &Path, paths: &AppPaths) -> Result<()> {
        let config_root = paths.root();
        let backup_store = BackupStore::new(paths);

        let Some(record) = backup_store.load(&self.manifest.id)? else {
            return Ok(());
        };

        for (idx, file_op) in self.manifest.files.iter().enumerate() {
            let path = self.resolve_path(&file_op.path, home, config_root)?;
            match record.file_existed(&path) {
                Some(false) => remove_file_if_exists(&path)?,
                Some(true) if path.exists() => restore_file_fields(&record, idx, &path, file_op)?,
                _ => {}
            }
        }
        backup_store.remove(&self.manifest.id)?;
        Ok(())
    }
}

/// Returns sorted declarative manifest files (`*.yaml` / `*.yml`) from
/// `paths.agents_dir()` and `<root>/agents.d` (if present).
fn scan_declarative_files(paths: &AppPaths) -> Result<Vec<PathBuf>> {
    let mut dirs_to_scan = vec![paths.agents_dir()];
    let alt_dir = paths.root().join("agents.d");
    if alt_dir != paths.agents_dir() && alt_dir.is_dir() {
        dirs_to_scan.push(alt_dir);
    }

    let mut files = Vec::new();
    for dir in dirs_to_scan {
        if !dir.is_dir() {
            continue;
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml")
                        })
            })
            .collect();
        entries.sort();
        files.extend(entries);
    }
    Ok(files)
}

/// Loads all declarative `*.yaml` / `*.yml` agent adapters from `paths.agents_dir()`
/// (and `<root>/agents.d` if present).
pub fn load_declarative_adapters(paths: &AppPaths) -> Result<Vec<DeclarativeAgentAdapter>> {
    let mut adapters = Vec::new();
    let mut seen_ids = BTreeSet::new();

    for path in scan_declarative_files(paths)? {
        let raw = fs::read_to_string(&path)?;
        let label = path.display().to_string();
        let manifest = DeclarativeManifest::from_yaml_str(&raw, &label)?;
        if !seen_ids.insert(manifest.id.clone()) {
            return Err(AgentError::InvalidManifest {
                path: label,
                message: format!("duplicate declarative agent id '{}'", manifest.id),
            });
        }
        adapters.push(DeclarativeAgentAdapter::new(manifest)?);
    }

    Ok(adapters)
}

/// Lists all declarative YAML manifest documents from `paths.agents_dir()`
/// (and `<root>/agents.d` if present).
pub fn list_declarative_docs(paths: &AppPaths) -> Result<Vec<DeclarativeManifestDoc>> {
    let mut docs = Vec::new();
    let mut seen_ids = BTreeSet::new();

    for path in scan_declarative_files(paths)? {
        let yaml = fs::read_to_string(&path)?;
        let label = path.display().to_string();
        let manifest = DeclarativeManifest::from_yaml_str(&yaml, &label)?;
        if !seen_ids.insert(manifest.id.clone()) {
            return Err(AgentError::InvalidManifest {
                path: label,
                message: format!("duplicate declarative agent id '{}'", manifest.id),
            });
        }
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("manifest.yaml")
            .to_string();
        docs.push(DeclarativeManifestDoc {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            filename,
            yaml,
        });
    }

    docs.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(docs)
}

/// Validates, parses, and atomically writes a declarative YAML manifest (`0600`) to
/// `paths.agents_dir().join(format!("{id}.yaml"))`.
pub fn save_declarative_manifest(
    paths: &AppPaths,
    yaml_content: &str,
) -> Result<DeclarativeManifestDoc> {
    if yaml_content.trim().is_empty() {
        return Err(AgentError::InvalidManifest {
            path: "<inline>".to_string(),
            message: "manifest YAML must not be empty".to_string(),
        });
    }

    let manifest = DeclarativeManifest::from_yaml_str(yaml_content, "<inline>")?;
    validate_agent_id(&manifest.id)?;

    paths.ensure_dirs()?;
    let filename = format!("{}.yaml", manifest.id);
    let target_path = paths.agents_dir().join(&filename);
    pica_types::write_atomic_secure(&target_path, yaml_content.as_bytes())?;

    Ok(DeclarativeManifestDoc {
        id: manifest.id.clone(),
        name: manifest.name.clone(),
        filename,
        yaml: yaml_content.to_string(),
    })
}

/// Deletes a stored declarative manifest file matching `id` from `paths.agents_dir()`
/// (or `<root>/agents.d`). Returns `true` if a file was removed.
pub fn delete_declarative_manifest(paths: &AppPaths, id: &str) -> Result<bool> {
    validate_agent_id(id)?;

    let mut removed_any = false;
    for path in scan_declarative_files(paths)? {
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if let Ok(manifest) = DeclarativeManifest::from_yaml_str(&raw, "<scan>") {
            if manifest.id == id {
                remove_file_if_exists(&path)?;
                removed_any = true;
            }
        }
    }

    Ok(removed_any)
}

/// Validates syntax of a raw path string before resolution, rejecting NUL bytes,
/// `..` traversal components, and `~otheruser` home references.
fn validate_raw_path_syntax(raw: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(AgentError::InvalidPath(raw.to_string()));
    }
    if trimmed.starts_with('~') && trimmed != "~" && !trimmed.starts_with("~/") {
        return Err(AgentError::InvalidPath(format!(
            "unsupported tilde expansion (only '~/' is allowed): {raw}"
        )));
    }
    let check_path = trimmed.strip_prefix("~/").unwrap_or(trimmed);
    for comp in Path::new(check_path).components() {
        if matches!(comp, Component::ParentDir) {
            return Err(AgentError::InvalidPath(format!(
                "path traversal '..' is forbidden: {raw}"
            )));
        }
    }
    Ok(())
}

/// Safely resolves a manifest path within `home` or `config_root`, rejecting any
/// `..` traversal, out-of-root absolute paths, or symlinks escaping outside `home`/`config_root`.
pub fn resolve_safe_path(raw: &str, home: &Path, config_root: &Path) -> Result<PathBuf> {
    validate_raw_path_syntax(raw)?;
    let trimmed = raw.trim();

    let resolved = if trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        let rel = Path::new(rest);
        if rel.is_absolute() {
            return Err(AgentError::InvalidPath(raw.to_string()));
        }
        home.join(rel)
    } else {
        let p = Path::new(trimmed);
        if p.is_absolute() {
            if !p.starts_with(home) && !p.starts_with(config_root) {
                return Err(AgentError::InvalidPath(format!(
                    "absolute path escapes home/config root: {raw}"
                )));
            }
            p.to_path_buf()
        } else {
            home.join(p)
        }
    };

    // Guard against symlink escapes via existing ancestors AND via `resolved` itself
    // (including dangling symlinks).
    let allowed_roots: Vec<PathBuf> = [home, config_root]
        .into_iter()
        .filter_map(|r| fs::canonicalize(r).ok())
        .collect();
    if !allowed_roots.is_empty() {
        let resolved_projection = canonicalize_loose(&resolved, 0).ok_or_else(|| {
            AgentError::InvalidPath(format!(
                "unable to resolve symlink target within home/config root: {raw}"
            ))
        })?;
        if !allowed_roots
            .iter()
            .any(|root| resolved_projection.starts_with(root))
        {
            return Err(AgentError::InvalidPath(format!(
                "symlink target escapes home/config root: {raw}"
            )));
        }
    }

    Ok(resolved)
}

/// Lexically folds `.` and `..` components without touching the filesystem.
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolves `path` to a canonical projection even when the final target (or an ancestor) is a
/// dangling symlink or does not exist yet.
fn canonicalize_loose(path: &Path, depth: usize) -> Option<PathBuf> {
    if depth > 16 {
        return None;
    }
    let normalized = normalize_lexically(path);
    if let Ok(canon) = fs::canonicalize(&normalized) {
        return Some(canon);
    }

    // If `normalized` itself is a (possibly dangling) symlink, follow its link target relative
    // to its parent directory and verify containment of the resolved target.
    if let Ok(meta) = fs::symlink_metadata(&normalized) {
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&normalized).ok()?;
            let target_path = if target.is_absolute() {
                target
            } else if let Some(parent) = normalized.parent() {
                parent.join(&target)
            } else {
                target
            };
            return canonicalize_loose(&target_path, depth + 1);
        }
    }

    // Walk up to the deepest existing entry (including dangling symlink entries).
    let mut probe = normalized.as_path();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while fs::symlink_metadata(probe).is_err() {
        let parent = probe.parent()?;
        let name = probe.file_name()?;
        suffix.push(name.to_os_string());
        probe = parent;
    }

    let is_dangling_symlink = fs::symlink_metadata(probe)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    let mut canon_base = if is_dangling_symlink {
        let target = fs::read_link(probe).ok()?;
        let target_path = if target.is_absolute() {
            target
        } else if let Some(parent) = probe.parent() {
            parent.join(&target)
        } else {
            target
        };
        canonicalize_loose(&target_path, depth + 1)?
    } else {
        fs::canonicalize(probe).ok()?
    };
    for part in suffix.into_iter().rev() {
        canon_base.push(part);
    }
    Some(canon_base)
}

fn dedup_nonempty_strings(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn expand_template_value(
    value: &JsonValue,
    endpoint: &GatewayEndpoint,
    model_ref: &str,
    models: &[String],
) -> JsonValue {
    match value {
        JsonValue::String(s) if s.trim() == "{{models}}" => JsonValue::Array(
            models
                .iter()
                .map(|m| JsonValue::String(m.clone()))
                .collect(),
        ),
        JsonValue::String(s) => JsonValue::String(
            s.replace("{{gateway_url}}", &endpoint.normalized_base_url())
                .replace("{{api_key}}", &endpoint.api_key)
                .replace("{{model}}", model_ref)
                .replace("{{models}}", &models.join(",")),
        ),
        JsonValue::Array(arr) => JsonValue::Array(
            arr.iter()
                .map(|v| expand_template_value(v, endpoint, model_ref, models))
                .collect(),
        ),
        JsonValue::Object(obj) => JsonValue::Object(
            obj.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        expand_template_value(v, endpoint, model_ref, models),
                    )
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn normalized_path_string(path: &Path) -> String {
    normalize_lexically(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn field_backup_key(path: &Path, key: &str) -> String {
    format!("path:{}:key:{key}", normalized_path_string(path))
}

fn root_backup_key(path: &Path, root_segment: &str) -> String {
    format!("path:{}:root:{root_segment}", normalized_path_string(path))
}

fn table_backup_key(path: &Path, prefix: &str) -> String {
    format!("path:{}:table:{prefix}", normalized_path_string(path))
}

fn legacy_field_backup_key(file_idx: usize, key: &str) -> String {
    format!("file:{file_idx}:key:{key}")
}

fn legacy_root_backup_key(file_idx: usize, root_segment: &str) -> String {
    format!("file:{file_idx}:root:{root_segment}")
}

fn stash_file_fields(
    record: &mut BackupRecord,
    path: &Path,
    file_op: &DeclarativeFileOp,
) -> Result<()> {
    match file_op.format {
        ConfigFormat::Json => {
            let map = read_json_object(path)?;
            for key in file_op.set.keys() {
                record.stash_field(field_backup_key(path, key), json_get_path(&map, key).cloned());
                if let Some(root) = key.split('.').next() {
                    if key.contains('.') {
                        record.stash_field(
                            root_backup_key(path, root),
                            Some(JsonValue::Bool(map.contains_key(root))),
                        );
                    }
                }
            }
        }
        ConfigFormat::Yaml => {
            let map = read_yaml_mapping(path)?;
            for key in file_op.set.keys() {
                let orig = yaml_get_path(&map, key).map(yaml_to_json).transpose()?;
                record.stash_field(field_backup_key(path, key), orig);
                if let Some(root) = key.split('.').next() {
                    if key.contains('.') {
                        record.stash_field(
                            root_backup_key(path, root),
                            Some(JsonValue::Bool(
                                map.contains_key(YamlValue::String(root.to_string())),
                            )),
                        );
                    }
                }
            }
        }
        ConfigFormat::Toml => {
            let doc = read_toml_doc(path)?;
            for key in file_op.set.keys() {
                record.stash_field(
                    field_backup_key(path, key),
                    toml_get_json_value(&doc, key),
                );
                if let Some(root) = key.split('.').next() {
                    if key.contains('.') {
                        record.stash_field(
                            root_backup_key(path, root),
                            Some(JsonValue::Bool(doc.contains_key(root))),
                        );
                    }
                }
                let parts: Vec<&str> = key.split('.').filter(|s| !s.is_empty()).collect();
                for len in 2..parts.len() {
                    let prefix = parts[..len].join(".");
                    record.stash_field(
                        table_backup_key(path, &prefix),
                        Some(JsonValue::Bool(toml_get_item(&doc, &prefix).is_some())),
                    );
                }
            }
        }
        ConfigFormat::Env => {
            let env = EnvFile::load(path)?;
            for key in file_op.set.keys() {
                record.stash_field(
                    field_backup_key(path, key),
                    env.get(key).map(|s| JsonValue::String(s.to_string())),
                );
            }
        }
    }
    Ok(())
}

fn env_value_string(key: &str, expanded: JsonValue) -> Result<String> {
    match expanded {
        JsonValue::String(s) => Ok(s),
        JsonValue::Number(n) => Ok(n.to_string()),
        JsonValue::Bool(b) => Ok(b.to_string()),
        JsonValue::Array(arr) if arr.iter().all(JsonValue::is_string) => Ok(arr
            .into_iter()
            .filter_map(|v| v.as_str().map(ToString::to_string))
            .collect::<Vec<_>>()
            .join(",")),
        _ => Err(AgentError::InvalidValue(format!(
            "env key '{key}' requires a scalar value"
        ))),
    }
}

fn apply_file_op(
    path: &Path,
    file_op: &DeclarativeFileOp,
    endpoint: &GatewayEndpoint,
    model_ref: &str,
    models: &[String],
) -> Result<()> {
    match file_op.format {
        ConfigFormat::Json => {
            let mut map = read_json_object(path)?;
            for (key, tpl) in &file_op.set {
                let expanded = expand_template_value(tpl, endpoint, model_ref, models);
                json_set_path(&mut map, key, expanded)?;
            }
            write_json_object(path, &map)?;
        }
        ConfigFormat::Yaml => {
            let mut map = read_yaml_mapping(path)?;
            for (key, tpl) in &file_op.set {
                let expanded = expand_template_value(tpl, endpoint, model_ref, models);
                yaml_set_path(&mut map, key, json_to_yaml(&expanded)?)?;
            }
            write_yaml_mapping(path, &map)?;
        }
        ConfigFormat::Toml => {
            let mut doc = read_toml_doc(path)?;
            for (key, tpl) in &file_op.set {
                let expanded = expand_template_value(tpl, endpoint, model_ref, models);
                toml_set_value(&mut doc, key, &expanded)?;
            }
            write_toml_doc(path, &doc)?;
        }
        ConfigFormat::Env => {
            let mut env = EnvFile::load(path)?;
            for (key, tpl) in &file_op.set {
                let expanded = expand_template_value(tpl, endpoint, model_ref, models);
                let val_str = env_value_string(key, expanded)?;
                env.set(key, &val_str)?;
            }
            env.save(path)?;
        }
    }
    Ok(())
}

fn template_contains_placeholder(value: &JsonValue, placeholder: &str) -> bool {
    match value {
        JsonValue::String(s) => s.contains(placeholder),
        JsonValue::Array(arr) => arr
            .iter()
            .any(|v| template_contains_placeholder(v, placeholder)),
        JsonValue::Object(obj) => obj
            .values()
            .any(|v| template_contains_placeholder(v, placeholder)),
        _ => false,
    }
}

/// Applies only `{{gateway_url}}` and `{{api_key}}` entries during `sync_catalog`,
/// leaving pure `{{model}}` and `{{models}}` entries untouched so the user's selected
/// models are preserved.
fn apply_file_op_sync(
    path: &Path,
    file_op: &DeclarativeFileOp,
    endpoint: &GatewayEndpoint,
    current_model: Option<&str>,
    current_models: &[String],
) -> Result<bool> {
    let entries: Vec<(&String, &JsonValue)> = file_op
        .set
        .iter()
        .filter(|(_, tpl)| {
            let has_endpoint_var = template_contains_placeholder(tpl, "{{gateway_url}}")
                || template_contains_placeholder(tpl, "{{api_key}}");
            if !has_endpoint_var {
                return false;
            }
            !template_contains_placeholder(tpl, "{{model}}") || current_model.is_some()
        })
        .collect();
    if entries.is_empty() {
        return Ok(false);
    }

    let model_ref = current_model.unwrap_or("");
    match file_op.format {
        ConfigFormat::Json => {
            let mut map = read_json_object(path)?;
            for (key, tpl) in entries {
                let expanded = expand_template_value(tpl, endpoint, model_ref, current_models);
                json_set_path(&mut map, key, expanded)?;
            }
            write_json_object(path, &map)?;
        }
        ConfigFormat::Yaml => {
            let mut map = read_yaml_mapping(path)?;
            for (key, tpl) in entries {
                let expanded = expand_template_value(tpl, endpoint, model_ref, current_models);
                yaml_set_path(&mut map, key, json_to_yaml(&expanded)?)?;
            }
            write_yaml_mapping(path, &map)?;
        }
        ConfigFormat::Toml => {
            let mut doc = read_toml_doc(path)?;
            for (key, tpl) in entries {
                let expanded = expand_template_value(tpl, endpoint, model_ref, current_models);
                toml_set_value(&mut doc, key, &expanded)?;
            }
            write_toml_doc(path, &doc)?;
        }
        ConfigFormat::Env => {
            let mut env = EnvFile::load(path)?;
            for (key, tpl) in entries {
                let expanded = expand_template_value(tpl, endpoint, model_ref, current_models);
                let val_str = env_value_string(key, expanded)?;
                env.set(key, &val_str)?;
            }
            env.save(path)?;
        }
    }
    Ok(true)
}

fn should_prune_root(
    record: &BackupRecord,
    file_idx: usize,
    path: &Path,
    key: &str,
) -> bool {
    if let Some(root) = key.split('.').next() {
        if key.contains('.') {
            let stashed = record
                .field(&root_backup_key(path, root))
                .or_else(|| record.field(&legacy_root_backup_key(file_idx, root)));
            return stashed
                .and_then(|f| f.value.as_ref())
                .and_then(JsonValue::as_bool)
                == Some(false);
        }
    }
    false
}

fn find_field_stash<'a>(
    record: &'a BackupRecord,
    file_idx: usize,
    path: &Path,
    key: &str,
) -> Option<&'a crate::backup::StashedField> {
    record
        .field(&field_backup_key(path, key))
        .or_else(|| record.field(&legacy_field_backup_key(file_idx, key)))
}

fn restore_file_fields(
    record: &BackupRecord,
    file_idx: usize,
    path: &Path,
    file_op: &DeclarativeFileOp,
) -> Result<()> {
    match file_op.format {
        ConfigFormat::Json => {
            let mut map = read_json_object(path)?;
            for key in file_op.set.keys() {
                if let Some(stashed) = find_field_stash(record, file_idx, path, key) {
                    let prune = should_prune_root(record, file_idx, path, key);
                    json_restore_path(&mut map, key, stashed, prune)?;
                }
            }
            write_json_object(path, &map)?;
        }
        ConfigFormat::Yaml => {
            let mut map = read_yaml_mapping(path)?;
            for key in file_op.set.keys() {
                if let Some(stashed) = find_field_stash(record, file_idx, path, key) {
                    let prune = should_prune_root(record, file_idx, path, key);
                    yaml_restore_path(&mut map, key, stashed, prune)?;
                }
            }
            write_yaml_mapping(path, &map)?;
        }
        ConfigFormat::Toml => {
            let mut doc = read_toml_doc(path)?;
            for key in file_op.set.keys() {
                if let Some(stashed) = find_field_stash(record, file_idx, path, key) {
                    let prune = should_prune_root(record, file_idx, path, key);
                    toml_restore_path(&mut doc, key, stashed, prune)?;
                }
            }
            // Prune any intermediate TOML subtables created during wiring that are now empty,
            // while preserving pre-existing parent tables (e.g. `model_providers`).
            for key in file_op.set.keys() {
                let parts: Vec<&str> = key.split('.').filter(|s| !s.is_empty()).collect();
                for len in (2..parts.len()).rev() {
                    let prefix = parts[..len].join(".");
                    let was_absent = record
                        .field(&table_backup_key(path, &prefix))
                        .and_then(|f| f.value.as_ref())
                        .and_then(JsonValue::as_bool)
                        == Some(false);
                    if was_absent
                        && toml_get_item(&doc, &prefix)
                            .and_then(toml_edit::Item::as_table_like)
                            .is_some_and(|t| t.is_empty())
                    {
                        toml_remove_path(&mut doc, &prefix, false);
                    }
                }
            }
            write_toml_doc(path, &doc)?;
        }
        ConfigFormat::Env => {
            let mut env = EnvFile::load(path)?;
            for key in file_op.set.keys() {
                if let Some(stashed) = find_field_stash(record, file_idx, path, key) {
                    env.restore(key, stashed)?;
                }
            }
            env.save(path)?;
        }
    }
    Ok(())
}
