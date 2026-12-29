use std::fs;
use std::path::Path;

use pica_agents::{
    build_agy_launch_spec, delete_declarative_manifest, list_declarative_docs, resolve_safe_path,
    save_declarative_manifest, AgentAdapter, AgentError, AgentRegistry, AgentSource,
    AgyCliAdapter, AgyDesktopAdapter, CatalogEntry, ClaudeCodeAdapter, CodexAdapter,
    DeclarativeManifest, GatewayEndpoint, GeminiCliAdapter, OmpAdapter, OpenCodeAdapter,
};
use pica_types::{AppPaths, WireProtocol};
use serde_json::Value as JsonValue;
use tempfile::TempDir;

const TEST_GW: &str = "http://127.0.0.1:3426";
const TEST_KEY: &str = "pica_test_secret_token_999";

fn sample_endpoint() -> GatewayEndpoint {
    GatewayEndpoint {
        base_url: format!("{TEST_GW}/"),
        api_key: TEST_KEY.to_string(),
        catalog_models: vec![
            CatalogEntry {
                provider_id: "anthropic".to_string(),
                model_id: "claude-sonnet-4".to_string(),
                display_name: "Claude Sonnet 4".to_string(),
                context_window: 200_000,
                max_output_tokens: 16_384,
                input_price_per_1m: 3.0,
                output_price_per_1m: 15.0,
                cache_read_price_per_1m: 0.3,
                cache_write_price_per_1m: 3.75,
                supports_vision: true,
                supports_reasoning: true,
                supports_tools: true,
                reasoning_levels: vec![
                    "low".to_string(),
                    "medium".to_string(),
                    "high".to_string(),
                    "max".to_string(),
                ],
            },
            CatalogEntry {
                provider_id: "openai".to_string(),
                model_id: "gpt-5".to_string(),
                display_name: "GPT-5".to_string(),
                context_window: 128_000,
                max_output_tokens: 16_384,
                input_price_per_1m: 1.25,
                output_price_per_1m: 10.0,
                cache_read_price_per_1m: 0.125,
                cache_write_price_per_1m: 1.25,
                supports_vision: false,
                supports_reasoning: true,
                supports_tools: true,
                reasoning_levels: Vec::new(),
            },
        ],
    }
}

fn setup_env() -> (TempDir, std::path::PathBuf, AppPaths) {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("mkdir home");
    let paths = AppPaths::from_root(tmp.path().join("pica-config"));
    paths.ensure_dirs().expect("ensure_dirs");
    (tmp, home, paths)
}

#[cfg(unix)]
fn assert_mode_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "expected 0600 on {}", path.display());
}

#[test]
fn omp_wire_rewire_and_lossless_disconnect() {
    let (_tmp, home, paths) = setup_env();
    let omp_dir = home.join(".omp").join("agent");
    fs::create_dir_all(&omp_dir).expect("mkdir omp");

    let models_path = omp_dir.join("models.yml");
    let config_path = omp_dir.join("config.yml");

    fs::write(
        &models_path,
        "providers:\n  existing:\n    baseUrl: https://example.com/v1\n    apiKey: keep-me\n",
    )
    .expect("write models");
    fs::write(
        &config_path,
        "theme: dark\nmodelRoles:\n  default: existing/orig-model\n  smol: existing/fast\n",
    )
    .expect("write config");

    let adapter = OmpAdapter;
    assert!(adapter.detect(&home));
    let before = adapter.status(&home, &paths, TEST_GW).expect("status before");
    assert!(!before.wired);
    assert_eq!(
        before.current_model.as_deref(),
        Some("existing/orig-model")
    );

    // First wire.
    let ep = sample_endpoint();
    let wired = adapter
        .wire(&home, &paths, &ep, "claude-sonnet-4")
        .expect("wire 1");
    assert!(wired.wired);
    assert_eq!(wired.current_model.as_deref(), Some("pica/claude-sonnet-4"));
    assert_eq!(wired.protocol, WireProtocol::OpenAiChat);

    #[cfg(unix)]
    {
        assert_mode_0600(&models_path);
        assert_mode_0600(&config_path);
    }

    let models_yaml: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&models_path).expect("read models"))
            .expect("parse models");
    assert_eq!(
        models_yaml["providers"]["pica"]["baseUrl"].as_str(),
        Some("http://127.0.0.1:3426/v1")
    );
    assert_eq!(
        models_yaml["providers"]["pica"]["api"].as_str(),
        Some("openai-completions")
    );
    assert_eq!(
        models_yaml["providers"]["existing"]["apiKey"].as_str(),
        Some("keep-me")
    );

    // Switch model (second wire) must NOT clobber original stashed backup.
    let switched = adapter.wire(&home, &paths, &ep, "pica/gpt-5").expect("wire 2");
    assert!(switched.wired);
    assert_eq!(switched.current_model.as_deref(), Some("pica/gpt-5"));

    // Disconnect restores original `modelRoles.default` and removes `providers.pica`,
    // while keeping `providers.existing`, `theme: dark`, and `modelRoles.smol`.
    adapter.disconnect(&home, &paths).expect("disconnect");

    let after = adapter.status(&home, &paths, TEST_GW).expect("status after");
    assert!(!after.wired);
    assert_eq!(after.current_model.as_deref(), Some("existing/orig-model"));

    let restored_models: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&models_path).expect("read"))
            .expect("parse");
    assert!(restored_models["providers"].get("pica").is_none());
    assert_eq!(
        restored_models["providers"]["existing"]["apiKey"].as_str(),
        Some("keep-me")
    );

    let restored_config: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&config_path).expect("read"))
            .expect("parse");
    assert_eq!(restored_config["theme"].as_str(), Some("dark"));
    assert_eq!(
        restored_config["modelRoles"]["default"].as_str(),
        Some("existing/orig-model")
    );
    assert_eq!(
        restored_config["modelRoles"]["smol"].as_str(),
        Some("existing/fast")
    );
}

#[test]
fn agy_cli_never_mutates_user_settings_and_builds_launch_spec() {
    let (_tmp, home, paths) = setup_env();
    let user_settings_path = AgyCliAdapter::user_settings_path(&home);
    fs::create_dir_all(user_settings_path.parent().expect("parent")).expect("mkdir");

    let original_user_settings = r#"{
  "model": "gemini-2.5-pro",
  "remoteControl": true,
  "theme": "midnight-chrome",
  "tools": { "enabled": ["read_file", "grep_search"] },
  "mcpServers": { "docs": { "command": "node" } },
  "customModelsConfig": {
    "preserveOther": true,
    "customModels": [
      {
        "model": "custom/my-local-model",
        "displayName": "My Local Model"
      }
    ]
  }
}
"#;
    fs::write(&user_settings_path, original_user_settings).expect("write user settings");

    let adapter = AgyCliAdapter;
    let ep = sample_endpoint();

    // Before wiring, launch spec fails closed with NotWired.
    let not_wired = build_agy_launch_spec(&home, &paths, &ep, &[]);
    assert!(matches!(not_wired, Err(AgentError::NotWired(_))));

    let status = adapter
        .wire(&home, &paths, &ep, "claude-sonnet-4")
        .expect("wire agy-cli");
    assert!(status.wired);
    assert_eq!(status.current_model.as_deref(), Some("pica/claude-sonnet-4"));
    assert_eq!(status.launch_hint.as_deref(), Some("pica agy run"));

    // User's settings.json MUST be byte-for-byte identical.
    assert_eq!(
        fs::read_to_string(&user_settings_path).expect("read user settings"),
        original_user_settings
    );

    // Sidecar pica-settings.json has 0600 permissions and merges user custom models + catalog.
    let sidecar_path = AgyCliAdapter::pica_settings_path(&home);
    assert!(sidecar_path.exists());
    #[cfg(unix)]
    assert_mode_0600(&sidecar_path);

    let sidecar: JsonValue =
        serde_json::from_str(&fs::read_to_string(&sidecar_path).expect("read sidecar"))
            .expect("parse sidecar");
    assert_eq!(sidecar["modelProvider"], "gemini");
    assert_eq!(sidecar["model"], "pica/claude-sonnet-4");
    assert_eq!(sidecar["remoteControl"], true);
    assert_eq!(sidecar["theme"], "midnight-chrome");
    assert_eq!(sidecar["tools"]["enabled"][0], "read_file");
    assert_eq!(sidecar["mcpServers"]["docs"]["command"], "node");
    assert_eq!(sidecar["customModelsConfig"]["preserveOther"], true);
    let custom_models = sidecar["customModelsConfig"]["customModels"]
        .as_array()
        .expect("customModels array");
    assert!(custom_models
        .iter()
        .any(|m| m["model"] == "custom/my-local-model"));
    assert!(custom_models
        .iter()
        .any(|m| m["model"] == "pica/claude-sonnet-4"));
    assert!(custom_models.iter().any(|m| m["model"] == "pica/gpt-5"));

    let claude_entry = custom_models
        .iter()
        .find(|m| m["model"] == "pica/claude-sonnet-4")
        .expect("claude catalog entry");
    assert_eq!(claude_entry["supportsImages"], true);
    assert_eq!(claude_entry["supportsThinking"], true);
    assert_eq!(
        claude_entry["reasoningLevels"],
        serde_json::json!(["low", "medium", "high", "max"])
    );
    let gpt_entry = custom_models
        .iter()
        .find(|m| m["model"] == "pica/gpt-5")
        .expect("gpt catalog entry");
    assert!(gpt_entry.get("supportsImages").is_none());
    assert_eq!(gpt_entry["supportsThinking"], true);
    assert!(gpt_entry.get("reasoningLevels").is_none());

    // Active state file must never persist the raw API key.
    let active_raw =
        fs::read_to_string(AgyCliAdapter::active_state_path(&paths)).expect("read active");
    assert!(!active_raw.contains(TEST_KEY));

    // Launch spec contains program, env, and --settings / --model / extra args.
    let extra = vec!["--prompt".to_string(), "hello".to_string()];
    let spec = build_agy_launch_spec(&home, &paths, &ep, &extra).expect("launch spec");
    assert_eq!(spec.program, "agy");
    assert_eq!(
        spec.env,
        vec![
            ("GOOGLE_GEMINI_BASE_URL".to_string(), TEST_GW.to_string()),
            ("GEMINI_API_KEY".to_string(), TEST_KEY.to_string()),
        ]
    );
    assert_eq!(
        spec.args,
        vec![
            "--settings".to_string(),
            sidecar_path.to_string_lossy().to_string(),
            "--model".to_string(),
            "pica/claude-sonnet-4".to_string(),
            "--prompt".to_string(),
            "hello".to_string(),
        ]
    );

    // Debug representations must redact secrets.
    assert!(!format!("{ep:?}").contains(TEST_KEY));
    assert!(!format!("{spec:?}").contains(TEST_KEY));

    // Disconnect removes sidecar and active state, never touches user settings.json.
    adapter.disconnect(&home, &paths).expect("disconnect");
    assert!(!sidecar_path.exists());
    assert!(!AgyCliAdapter::active_state_path(&paths).exists());
    assert_eq!(
        fs::read_to_string(&user_settings_path).expect("read user settings"),
        original_user_settings
    );
    let after = adapter.status(&home, &paths, TEST_GW).expect("status after");
    assert!(!after.wired);
    assert_eq!(after.current_model.as_deref(), Some("gemini-2.5-pro"));
}

#[test]
fn agy_desktop_enterprise_gateway_wire_stash_restore_and_legacy_fallback() {
    let (_tmp, home, paths) = setup_env();
    let primary = AgyDesktopAdapter::primary_config_path(&home);
    fs::create_dir_all(primary.parent().expect("parent")).expect("mkdir");
    fs::write(
        &primary,
        r#"{
  "ui": { "theme": "midnight" },
  "gateway": { "enabled": false, "url": "https://corp.internal" },
  "models": { "defaultModelId": "corp-default" }
}
"#,
    )
    .expect("write primary");

    let adapter = AgyDesktopAdapter;
    let ep = sample_endpoint();

    let wired = adapter.wire(&home, &paths, &ep, "gpt-5").expect("wire agy");
    assert!(wired.wired);
    assert_eq!(wired.current_model.as_deref(), Some("gpt-5"));

    let doc: JsonValue =
        serde_json::from_str(&fs::read_to_string(&primary).expect("read")).expect("parse");
    assert_eq!(doc["ui"]["theme"], "midnight");
    assert_eq!(doc["gateway"]["enabled"], true);
    assert_eq!(doc["gateway"]["url"], TEST_GW);
    assert_eq!(doc["gateway"]["apiKey"], TEST_KEY);
    assert_eq!(doc["gateway"]["wireProtocol"], "openai");
    assert_eq!(doc["models"]["defaultModelId"], "gpt-5");
    assert_eq!(
        doc["models"]["listSource"],
        format!("{TEST_GW}/v1/models?format=antigravity")
    );
    let list = doc["models"]["list"].as_array().expect("models.list");
    assert!(list.iter().any(|m| m["modelId"] == "gpt-5"));
    assert!(list.iter().any(|m| m["modelId"] == "claude-sonnet-4"));

    // Switch model, then disconnect: must restore original corp gateway & models blocks!
    adapter
        .wire(&home, &paths, &ep, "claude-sonnet-4")
        .expect("rewire");
    adapter.disconnect(&home, &paths).expect("disconnect");

    let restored: JsonValue =
        serde_json::from_str(&fs::read_to_string(&primary).expect("read")).expect("parse");
    assert_eq!(restored["ui"]["theme"], "midnight");
    assert_eq!(restored["gateway"]["enabled"], false);
    assert_eq!(restored["gateway"]["url"], "https://corp.internal");
    assert_eq!(restored["models"]["defaultModelId"], "corp-default");

    // Legacy fallback when primary does not exist.
    let (_tmp2, home2, paths2) = setup_env();
    let legacy = AgyDesktopAdapter::legacy_config_path(&home2);
    fs::create_dir_all(legacy.parent().expect("parent")).expect("mkdir legacy");
    fs::write(&legacy, r#"{"keep": true}"#).expect("write legacy");

    let status2 = adapter
        .wire(&home2, &paths2, &ep, "gpt-5")
        .expect("wire legacy");
    assert!(status2.wired);
    assert_eq!(status2.config_paths, vec![legacy.clone()]);
    assert!(!AgyDesktopAdapter::primary_config_path(&home2).exists());

    adapter.disconnect(&home2, &paths2).expect("disconnect legacy");
    let legacy_after: JsonValue =
        serde_json::from_str(&fs::read_to_string(&legacy).expect("read")).expect("parse");
    assert_eq!(legacy_after["keep"], true);
    assert!(legacy_after.get("gateway").is_none());
    assert!(legacy_after.get("models").is_none());
}

#[test]
fn claude_code_wire_stash_and_restore() {
    let (_tmp, home, paths) = setup_env();
    let settings_path = ClaudeCodeAdapter::settings_path(&home);
    fs::create_dir_all(settings_path.parent().expect("parent")).expect("mkdir");
    fs::write(
        &settings_path,
        r#"{
  "permissions": { "allow": ["Read"] },
  "env": { "CUSTOM_FLAG": "1" },
  "model": "claude-3-7-sonnet"
}
"#,
    )
    .expect("write settings");

    let adapter = ClaudeCodeAdapter;
    let ep = sample_endpoint();

    let wired = adapter
        .wire(&home, &paths, &ep, "claude-sonnet-4")
        .expect("wire");
    assert!(wired.wired);
    assert_eq!(wired.protocol, WireProtocol::Anthropic);
    assert_eq!(wired.current_model.as_deref(), Some("claude-sonnet-4"));

    let doc: JsonValue =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("parse");
    assert_eq!(doc["env"]["ANTHROPIC_BASE_URL"], TEST_GW);
    assert_eq!(doc["env"]["ANTHROPIC_AUTH_TOKEN"], TEST_KEY);
    assert_eq!(doc["env"]["CUSTOM_FLAG"], "1");
    assert_eq!(doc["model"], "claude-sonnet-4");

    adapter.disconnect(&home, &paths).expect("disconnect");
    let restored: JsonValue =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("parse");
    assert_eq!(restored["model"], "claude-3-7-sonnet");
    assert_eq!(restored["env"]["CUSTOM_FLAG"], "1");
    assert!(restored["env"].get("ANTHROPIC_BASE_URL").is_none());
    assert!(restored["env"].get("ANTHROPIC_AUTH_TOKEN").is_none());
    assert_eq!(restored["permissions"]["allow"][0], "Read");
}

#[test]
fn codex_preserves_toml_comments_across_wire_and_restore() {
    let (_tmp, home, paths) = setup_env();
    let config_path = CodexAdapter::config_path(&home);
    fs::create_dir_all(config_path.parent().expect("parent")).expect("mkdir");

    let initial_toml = r#"# Top-level Codex user config comment
model_provider = "openai"
model = "o3" # inline comment

# Keep this custom profile intact
[profiles.fast]
model = "o4-mini"
approval_policy = "on-request"
"#;
    fs::write(&config_path, initial_toml).expect("write codex toml");

    let adapter = CodexAdapter;
    let ep = sample_endpoint();

    let wired = adapter.wire(&home, &paths, &ep, "gpt-5").expect("wire codex");
    assert!(wired.wired);
    assert_eq!(wired.protocol, WireProtocol::OpenAiResponses);
    assert_eq!(wired.current_model.as_deref(), Some("gpt-5"));

    let after_wire = fs::read_to_string(&config_path).expect("read wired toml");
    assert!(after_wire.contains("# Top-level Codex user config comment"));
    assert!(after_wire.contains("# inline comment"));
    assert!(after_wire.contains("# Keep this custom profile intact"));
    assert!(after_wire.contains("model_provider = \"pica\""));
    assert!(after_wire.contains("[model_providers.pica]"));
    assert!(after_wire.contains("base_url = \"http://127.0.0.1:3426/v1\""));
    assert!(after_wire.contains("[profiles.fast]"));

    // Model switch preserves comments and backup.
    adapter
        .wire(&home, &paths, &ep, "claude-sonnet-4")
        .expect("rewire codex");

    // Disconnect restores original values and keeps all comments intact.
    adapter.disconnect(&home, &paths).expect("disconnect codex");
    let after_restore = fs::read_to_string(&config_path).expect("read restored toml");
    assert!(after_restore.contains("# Top-level Codex user config comment"));
    assert!(after_restore.contains("# inline comment"));
    assert!(after_restore.contains("# Keep this custom profile intact"));
    assert!(after_restore.contains("model_provider = \"openai\""));
    assert!(after_restore.contains("model = \"o3\""));
    assert!(!after_restore.contains("[model_providers.pica]"));
    assert!(after_restore.contains("approval_policy = \"on-request\""));

    let status = adapter.status(&home, &paths, TEST_GW).expect("status");
    assert!(!status.wired);
    assert_eq!(status.current_model.as_deref(), Some("o3"));
}

#[test]
fn gemini_cli_wire_stash_and_restore() {
    let (_tmp, home, paths) = setup_env();
    let env_path = GeminiCliAdapter::env_path(&home);
    let settings_path = GeminiCliAdapter::settings_path(&home);
    fs::create_dir_all(env_path.parent().expect("parent")).expect("mkdir");

    fs::write(&env_path, "# My Gemini env\nKEEP_VAR=hello\nGEMINI_API_KEY=old-key\n")
        .expect("write .env");
    fs::write(
        &settings_path,
        r#"{"theme":"ocean","model":{"name":"gemini-2.5-flash"}}"#,
    )
    .expect("write settings");

    let adapter = GeminiCliAdapter;
    let ep = sample_endpoint();

    let wired = adapter
        .wire(&home, &paths, &ep, "claude-sonnet-4")
        .expect("wire gemini");
    assert!(wired.wired);
    assert_eq!(wired.current_model.as_deref(), Some("claude-sonnet-4"));

    let env_text = fs::read_to_string(&env_path).expect("read .env");
    assert!(env_text.contains("# My Gemini env"));
    assert!(env_text.contains("KEEP_VAR=hello"));
    assert!(env_text.contains(&format!("GOOGLE_GEMINI_BASE_URL={TEST_GW}")));
    assert!(env_text.contains(&format!("GEMINI_API_KEY={TEST_KEY}")));

    adapter.disconnect(&home, &paths).expect("disconnect gemini");
    let restored_env = fs::read_to_string(&env_path).expect("read restored .env");
    assert!(restored_env.contains("# My Gemini env"));
    assert!(restored_env.contains("KEEP_VAR=hello"));
    assert!(restored_env.contains("GEMINI_API_KEY=old-key"));
    assert!(!restored_env.contains("GOOGLE_GEMINI_BASE_URL"));

    let restored_settings: JsonValue =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("parse");
    assert_eq!(restored_settings["theme"], "ocean");
    assert_eq!(restored_settings["model"]["name"], "gemini-2.5-flash");
}

#[test]
fn opencode_wire_stash_and_restore() {
    let (_tmp, home, paths) = setup_env();
    let cfg_path = OpenCodeAdapter::config_path(&home);
    fs::create_dir_all(cfg_path.parent().expect("parent")).expect("mkdir");
    fs::write(
        &cfg_path,
        r#"{
  "providers": {
    "openai": { "apiKey": "orig" }
  },
  "model": "openai/gpt-4o"
}
"#,
    )
    .expect("write opencode");

    let adapter = OpenCodeAdapter;
    let ep = sample_endpoint();

    let wired = adapter.wire(&home, &paths, &ep, "gpt-5").expect("wire");
    assert!(wired.wired);
    assert_eq!(wired.current_model.as_deref(), Some("pica/gpt-5"));

    let doc: JsonValue =
        serde_json::from_str(&fs::read_to_string(&cfg_path).expect("read")).expect("parse");
    assert_eq!(doc["providers"]["pica"]["baseURL"], format!("{TEST_GW}/v1"));
    assert_eq!(doc["providers"]["openai"]["apiKey"], "orig");

    adapter.disconnect(&home, &paths).expect("disconnect");
    let restored: JsonValue =
        serde_json::from_str(&fs::read_to_string(&cfg_path).expect("read")).expect("parse");
    assert_eq!(restored["model"], "openai/gpt-4o");
    assert!(restored["providers"].get("pica").is_none());
    assert_eq!(restored["providers"]["openai"]["apiKey"], "orig");
}

#[test]
fn declarative_yaml_manifest_wire_restore_and_path_traversal_guard() {
    let (_tmp, home, paths) = setup_env();
    let manifest_yaml = r#"
id: my-agent
name: My Custom Agent
protocol: openai_chat
detect_paths: ["~/.my-agent/config.json"]
files:
  - path: "~/.my-agent/config.json"
    format: json
    set:
      "api.baseUrl": "{{gateway_url}}/v1"
      "api.apiKey": "{{api_key}}"
      "model": "{{model}}"
  - path: "~/.my-agent/settings.toml"
    format: toml
    set:
      "endpoint.url": "{{gateway_url}}/v1"
      "default_model": "{{model}}"
"#;
    fs::write(paths.agents_dir().join("my-agent.yaml"), manifest_yaml).expect("write manifest");

    // Pre-populate existing user configs (including TOML comments).
    let agent_dir = home.join(".my-agent");
    fs::create_dir_all(&agent_dir).expect("mkdir agent");
    let json_cfg = agent_dir.join("config.json");
    let toml_cfg = agent_dir.join("settings.toml");
    fs::write(
        &json_cfg,
        r#"{"model": "orig-model", "extra": true}"#,
    )
    .expect("write json");
    fs::write(
        &toml_cfg,
        "# user comment\ndefault_model = \"orig-toml\"\n",
    )
    .expect("write toml");

    let registry = AgentRegistry::new(&paths).expect("registry");
    let status_before = registry
        .agent_status("my-agent", &home, &paths, TEST_GW)
        .expect("status");
    assert_eq!(status_before.source, AgentSource::DeclarativeYaml);
    assert!(status_before.installed);
    assert!(!status_before.wired);
    assert_eq!(status_before.current_model.as_deref(), Some("orig-model"));

    let ep = sample_endpoint();
    let wired = registry
        .wire_agent("my-agent", &home, &paths, &ep, "claude-sonnet-4")
        .expect("wire declarative");
    assert!(wired.wired);
    assert_eq!(wired.current_model.as_deref(), Some("claude-sonnet-4"));

    let json_val: JsonValue =
        serde_json::from_str(&fs::read_to_string(&json_cfg).expect("read")).expect("parse");
    assert_eq!(json_val["api"]["baseUrl"], format!("{TEST_GW}/v1"));
    assert_eq!(json_val["api"]["apiKey"], TEST_KEY);
    assert_eq!(json_val["model"], "claude-sonnet-4");
    assert_eq!(json_val["extra"], true);

    let toml_text = fs::read_to_string(&toml_cfg).expect("read toml");
    assert!(toml_text.contains("# user comment"));
    assert!(toml_text.contains("default_model = \"claude-sonnet-4\""));

    // Disconnect restores both files losslessly.
    registry
        .disconnect_agent("my-agent", &home, &paths)
        .expect("disconnect");
    let restored_json: JsonValue =
        serde_json::from_str(&fs::read_to_string(&json_cfg).expect("read")).expect("parse");
    assert_eq!(restored_json["model"], "orig-model");
    assert_eq!(restored_json["extra"], true);
    assert!(restored_json.get("api").is_none());

    let restored_toml = fs::read_to_string(&toml_cfg).expect("read toml");
    assert!(restored_toml.contains("# user comment"));
    assert!(restored_toml.contains("default_model = \"orig-toml\""));
    assert!(!restored_toml.contains("127.0.0.1:3426"));

    // Security: path traversal and out-of-root paths MUST be rejected.
    assert!(resolve_safe_path("~/../etc/passwd", &home, paths.root()).is_err());
    assert!(resolve_safe_path("../escape.json", &home, paths.root()).is_err());
    assert!(resolve_safe_path("/etc/passwd", &home, paths.root()).is_err());
    assert!(resolve_safe_path("~root/.bashrc", &home, paths.root()).is_err());

    let malicious_yaml = r#"
id: evil
name: Evil
protocol: openai_chat
files:
  - path: "~/../outside.json"
    format: json
    set:
      model: "{{model}}"
"#;
    assert!(DeclarativeManifest::from_yaml_str(malicious_yaml, "evil.yaml").is_err());
}

#[test]
fn registry_profile_capture_and_apply_roundtrip() {
    let (_tmp, home, paths) = setup_env();
    let registry = AgentRegistry::new(&paths).expect("registry");
    let ep = sample_endpoint();

    registry
        .wire_agent("claude-code", &home, &paths, &ep, "claude-sonnet-4")
        .expect("wire claude");
    registry
        .wire_agent("codex", &home, &paths, &ep, "gpt-5")
        .expect("wire codex");
    registry
        .wire_agent("omp", &home, &paths, &ep, "claude-sonnet-4")
        .expect("wire omp");

    let profile = registry
        .capture_profile("coding-day", &home, &paths, TEST_GW)
        .expect("capture");
    assert_eq!(profile.name, "coding-day");
    assert_eq!(
        profile.agent_models.get("claude-code").map(String::as_str),
        Some("claude-sonnet-4")
    );
    assert_eq!(
        profile.agent_models.get("codex").map(String::as_str),
        Some("gpt-5")
    );
    assert_eq!(
        profile.agent_models.get("omp").map(String::as_str),
        Some("pica/claude-sonnet-4")
    );
    assert!(!profile.agent_models.contains_key("gemini-cli"));

    // Disconnect everything, then re-apply captured profile.
    for id in ["claude-code", "codex", "omp"] {
        registry
            .disconnect_agent(id, &home, &paths)
            .expect("disconnect");
    }
    let applied = registry
        .apply_profile(&profile, &home, &paths, &ep)
        .expect("apply profile");
    assert_eq!(applied.len(), 3);
    assert!(applied.iter().all(|s| s.wired));

    assert_eq!(
        registry
            .agent_status("claude-code", &home, &paths, TEST_GW)
            .expect("claude")
            .current_model
            .as_deref(),
        Some("claude-sonnet-4")
    );
    assert_eq!(
        registry
            .agent_status("codex", &home, &paths, TEST_GW)
            .expect("codex")
            .current_model
            .as_deref(),
        Some("gpt-5")
    );
    assert_eq!(
        registry
            .agent_status("omp", &home, &paths, TEST_GW)
            .expect("omp")
            .current_model
            .as_deref(),
        Some("pica/claude-sonnet-4")
    );
}

#[test]
fn declarative_yaml_and_env_formats_and_symlink_escape_rejection() {
    let (tmp, home, paths) = setup_env();
    let manifest_yaml = r#"
id: yaml-env-agent
name: YAML+Env Agent
protocol: openai_chat
files:
  - path: "~/.ye-agent/config.yaml"
    format: yaml
    set:
      "llm.baseUrl": "{{gateway_url}}/v1"
      "llm.model": "{{model}}"
  - path: "~/.ye-agent/.env"
    format: env
    set:
      "API_BASE": "{{gateway_url}}/v1"
      "API_KEY": "{{api_key}}"
"#;
    fs::write(paths.agents_dir().join("ye.yml"), manifest_yaml).expect("write manifest");

    let registry = AgentRegistry::new(&paths).expect("registry");
    let ep = sample_endpoint();

    // Fresh files do not exist prior to wiring -> disconnect MUST delete them cleanly.
    let yaml_file = home.join(".ye-agent").join("config.yaml");
    let env_file = home.join(".ye-agent").join(".env");
    assert!(!yaml_file.exists());
    assert!(!env_file.exists());

    let wired = registry
        .wire_agent("yaml-env-agent", &home, &paths, &ep, "gpt-5")
        .expect("wire");
    assert!(wired.wired);
    assert_eq!(wired.current_model.as_deref(), Some("gpt-5"));
    assert!(yaml_file.exists());
    assert!(env_file.exists());

    let env_raw = fs::read_to_string(&env_file).expect("read env");
    assert!(env_raw.contains(&format!("API_BASE={TEST_GW}/v1")));
    assert!(env_raw.contains(&format!("API_KEY={TEST_KEY}")));

    registry
        .disconnect_agent("yaml-env-agent", &home, &paths)
        .expect("disconnect");
    assert!(!yaml_file.exists());
    assert!(!env_file.exists());

    // Symlink escape guard on Unix: symlink inside home pointing outside home/config_root is rejected.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tmp.path().join("outside-target");
        fs::create_dir_all(&outside).expect("mkdir outside");
        let link_path = home.join("escape-link");
        symlink(&outside, &link_path).expect("symlink");
        assert!(resolve_safe_path("~/escape-link/pwn.json", &home, paths.root()).is_err());
    }
}

#[test]
fn port_drift_detection_across_builtin_adapters() {
    let (_tmp, home, paths) = setup_env();
    let ep = sample_endpoint();
    let drifted_gw = "http://127.0.0.1:4000";

    // claude-code
    let cc = ClaudeCodeAdapter;
    cc.wire(&home, &paths, &ep, "claude-sonnet-4").expect("wire cc");
    let st_drift = cc.status(&home, &paths, drifted_gw).expect("status cc drift");
    assert!(!st_drift.wired);
    assert!(st_drift.port_drifted);
    assert_eq!(st_drift.wired_gateway_url.as_deref(), Some(TEST_GW));
    let st_ok = cc.status(&home, &paths, TEST_GW).expect("status cc ok");
    assert!(st_ok.wired);
    assert!(!st_ok.port_drifted);
    assert_eq!(st_ok.wired_gateway_url.as_deref(), Some(TEST_GW));

    // codex
    let codex = CodexAdapter;
    codex.wire(&home, &paths, &ep, "gpt-5").expect("wire codex");
    let st_codex = codex.status(&home, &paths, drifted_gw).expect("codex drift");
    assert!(!st_codex.wired);
    assert!(st_codex.port_drifted);
    assert_eq!(st_codex.wired_gateway_url.as_deref(), Some("http://127.0.0.1:3426/v1"));

    // gemini-cli
    let gem = GeminiCliAdapter;
    gem.wire(&home, &paths, &ep, "gpt-5").expect("wire gemini");
    let st_gem = gem.status(&home, &paths, drifted_gw).expect("gemini drift");
    assert!(!st_gem.wired);
    assert!(st_gem.port_drifted);
    assert_eq!(st_gem.wired_gateway_url.as_deref(), Some(TEST_GW));

    // agy-cli
    let agy_cli = AgyCliAdapter;
    agy_cli.wire(&home, &paths, &ep, "gpt-5").expect("wire agy-cli");
    let st_agy_cli = agy_cli.status(&home, &paths, drifted_gw).expect("agy-cli drift");
    assert!(!st_agy_cli.wired);
    assert!(st_agy_cli.port_drifted);
    assert_eq!(st_agy_cli.wired_gateway_url.as_deref(), Some(TEST_GW));

    // agy desktop
    let agy = AgyDesktopAdapter;
    agy.wire(&home, &paths, &ep, "gpt-5").expect("wire agy");
    let st_agy = agy.status(&home, &paths, drifted_gw).expect("agy drift");
    assert!(!st_agy.wired);
    assert!(st_agy.port_drifted);
    assert_eq!(st_agy.wired_gateway_url.as_deref(), Some(TEST_GW));

    // omp
    let omp = OmpAdapter;
    omp.wire(&home, &paths, &ep, "gpt-5").expect("wire omp");
    let st_omp = omp.status(&home, &paths, drifted_gw).expect("omp drift");
    assert!(!st_omp.wired);
    assert!(st_omp.port_drifted);
    assert_eq!(st_omp.wired_gateway_url.as_deref(), Some("http://127.0.0.1:3426/v1"));

    // opencode
    let oc = OpenCodeAdapter;
    oc.wire(&home, &paths, &ep, "gpt-5").expect("wire opencode");
    let st_oc = oc.status(&home, &paths, drifted_gw).expect("opencode drift");
    assert!(!st_oc.wired);
    assert!(st_oc.port_drifted);
    assert_eq!(st_oc.wired_gateway_url.as_deref(), Some("http://127.0.0.1:3426/v1"));
}

#[test]
fn declarative_manifest_management_list_save_delete_and_reject_bad_inputs() {
    let (_tmp, _home, paths) = setup_env();

    let valid_yaml = r#"
id: custom-agent
name: Custom Agent
protocol: openai_chat
files:
  - path: "~/.custom-agent/config.json"
    format: json
    set:
      "api.url": "{{gateway_url}}/v1"
      "model": "{{model}}"
"#;
    let saved = save_declarative_manifest(&paths, valid_yaml).expect("save manifest");
    assert_eq!(saved.id, "custom-agent");
    assert_eq!(saved.name, "Custom Agent");
    assert_eq!(saved.filename, "custom-agent.yaml");
    assert_eq!(saved.yaml, valid_yaml);

    let saved_path = paths.agents_dir().join("custom-agent.yaml");
    assert!(saved_path.exists());
    #[cfg(unix)]
    assert_mode_0600(&saved_path);

    let listed = list_declarative_docs(&paths).expect("list docs");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "custom-agent");
    assert_eq!(listed[0].yaml, valid_yaml);

    // Invalid traversal YAML must be rejected without writing any file.
    let bad_yaml = r#"
id: bad-agent
name: Bad
protocol: openai_chat
files:
  - path: "~/../escape.json"
    format: json
    set:
      model: "{{model}}"
"#;
    assert!(save_declarative_manifest(&paths, bad_yaml).is_err());

    // Invalid id (path traversal / slashes) must be rejected.
    assert!(delete_declarative_manifest(&paths, "../evil").is_err());

    // Delete removes the stored manifest.
    assert!(delete_declarative_manifest(&paths, "custom-agent").expect("delete"));
    assert!(!delete_declarative_manifest(&paths, "custom-agent").expect("delete again"));
    assert!(list_declarative_docs(&paths).expect("list after delete").is_empty());
}

#[test]
fn unwired_disconnect_preserves_user_credentials_without_backup() {
    let (_tmp, home, paths) = setup_env();

    // claude-code: unwired disconnect must preserve real user token/base URL/model.
    let cc_path = ClaudeCodeAdapter::settings_path(&home);
    fs::create_dir_all(cc_path.parent().expect("parent")).expect("mkdir claude");
    let cc_orig = r#"{
  "env": {
    "ANTHROPIC_AUTH_TOKEN": "user-real-anthropic-token",
    "ANTHROPIC_BASE_URL": "https://api.anthropic.com"
  },
  "model": "claude-opus-4"
}
"#;
    fs::write(&cc_path, cc_orig).expect("write claude settings");
    ClaudeCodeAdapter
        .disconnect(&home, &paths)
        .expect("disconnect unwired claude-code");
    assert_eq!(fs::read_to_string(&cc_path).expect("read claude"), cc_orig);

    // gemini-cli: unwired disconnect must preserve GEMINI_API_KEY, base URL, and model.
    let gem_env = GeminiCliAdapter::env_path(&home);
    let gem_settings = GeminiCliAdapter::settings_path(&home);
    fs::create_dir_all(gem_env.parent().expect("parent")).expect("mkdir gemini");
    let env_orig =
        "GEMINI_API_KEY=user-real-gemini-key\nGOOGLE_GEMINI_BASE_URL=https://gemini.example.com\n";
    let settings_orig = r#"{"theme":"ocean","model":{"name":"gemini-2.5-pro"}}"#;
    fs::write(&gem_env, env_orig).expect("write gemini env");
    fs::write(&gem_settings, settings_orig).expect("write gemini settings");
    GeminiCliAdapter
        .disconnect(&home, &paths)
        .expect("disconnect unwired gemini-cli");
    assert_eq!(fs::read_to_string(&gem_env).expect("read gemini env"), env_orig);
    assert_eq!(
        fs::read_to_string(&gem_settings).expect("read gemini settings"),
        settings_orig
    );

    // agy desktop: unwired disconnect must preserve user gateway/models config.
    let agy_primary = AgyDesktopAdapter::primary_config_path(&home);
    fs::create_dir_all(agy_primary.parent().expect("parent")).expect("mkdir agy");
    let agy_orig = r#"{
  "ui": { "theme": "midnight" },
  "gateway": { "enabled": false, "url": "https://corp.internal", "apiKey": "real-corp-key" },
  "models": { "defaultModelId": "corp-default" }
}
"#;
    fs::write(&agy_primary, agy_orig).expect("write agy primary");
    AgyDesktopAdapter
        .disconnect(&home, &paths)
        .expect("disconnect unwired agy");
    assert_eq!(fs::read_to_string(&agy_primary).expect("read agy"), agy_orig);

    // codex, opencode, omp: unwired disconnect must also be a safe no-op.
    let codex_path = CodexAdapter::config_path(&home);
    fs::create_dir_all(codex_path.parent().expect("parent")).expect("mkdir codex");
    let codex_orig = "model_provider = \"pica\"\nmodel = \"user-model\"\n\n[model_providers.pica]\nbase_url = \"https://custom.example.com/v1\"\nexperimental_bearer_token = \"user-bearer\"\n";
    fs::write(&codex_path, codex_orig).expect("write codex");
    CodexAdapter
        .disconnect(&home, &paths)
        .expect("disconnect unwired codex");
    assert_eq!(fs::read_to_string(&codex_path).expect("read codex"), codex_orig);

    let oc_path = OpenCodeAdapter::config_path(&home);
    fs::create_dir_all(oc_path.parent().expect("parent")).expect("mkdir opencode");
    let oc_orig = r#"{"providers":{"pica":{"baseURL":"https://user.example/v1","apiKey":"user-oc-key"}},"model":"pica/user-model"}"#;
    fs::write(&oc_path, oc_orig).expect("write opencode");
    OpenCodeAdapter
        .disconnect(&home, &paths)
        .expect("disconnect unwired opencode");
    assert_eq!(fs::read_to_string(&oc_path).expect("read opencode"), oc_orig);

    let omp_models = OmpAdapter::models_path(&home);
    let omp_config = OmpAdapter::config_path(&home);
    fs::create_dir_all(omp_models.parent().expect("parent")).expect("mkdir omp");
    let omp_models_orig =
        "providers:\n  pica:\n    baseUrl: https://user.example/v1\n    apiKey: user-omp-key\n";
    let omp_config_orig = "modelRoles:\n  default: pica/user-model\n";
    fs::write(&omp_models, omp_models_orig).expect("write omp models");
    fs::write(&omp_config, omp_config_orig).expect("write omp config");
    OmpAdapter
        .disconnect(&home, &paths)
        .expect("disconnect unwired omp");
    assert_eq!(
        fs::read_to_string(&omp_models).expect("read omp models"),
        omp_models_orig
    );
    assert_eq!(
        fs::read_to_string(&omp_config).expect("read omp config"),
        omp_config_orig
    );
}

#[test]
fn agy_legacy_to_primary_transition_restores_both_files() {
    let (_tmp, home, paths) = setup_env();
    let legacy = AgyDesktopAdapter::legacy_config_path(&home);
    let primary = AgyDesktopAdapter::primary_config_path(&home);
    fs::create_dir_all(legacy.parent().expect("parent")).expect("mkdir legacy");
    let legacy_orig = r#"{
  "keepLegacy": true,
  "gateway": { "enabled": false, "url": "https://legacy-corp" },
  "models": { "defaultModelId": "legacy-model" }
}
"#;
    fs::write(&legacy, legacy_orig).expect("write legacy");
    assert!(!primary.exists());

    let adapter = AgyDesktopAdapter;
    let ep = sample_endpoint();

    // First wire targets legacy fallback because primary does not exist yet.
    let wired_legacy = adapter
        .wire(&home, &paths, &ep, "gpt-5")
        .expect("wire agy on legacy");
    assert_eq!(wired_legacy.config_paths, vec![legacy.clone()]);
    assert!(fs::read_to_string(&legacy)
        .expect("read legacy")
        .contains(TEST_KEY));

    // Primary config appears (app upgrade / migration), then re-wire must target primary.
    fs::create_dir_all(primary.parent().expect("parent")).expect("mkdir primary");
    let primary_orig = r#"{
  "ui": { "theme": "midnight" },
  "gateway": { "enabled": false, "url": "https://primary-corp" },
  "models": { "defaultModelId": "primary-model" }
}
"#;
    fs::write(&primary, primary_orig).expect("write primary");

    let wired_primary = adapter
        .wire(&home, &paths, &ep, "claude-sonnet-4")
        .expect("rewire agy on primary");
    assert!(wired_primary.wired);
    assert_eq!(wired_primary.config_paths, vec![primary.clone()]);
    assert_eq!(wired_primary.current_model.as_deref(), Some("claude-sonnet-4"));
    assert!(fs::read_to_string(&primary)
        .expect("read primary")
        .contains(TEST_KEY));

    // Disconnect must restore BOTH legacy and primary files with neither left wired.
    adapter.disconnect(&home, &paths).expect("disconnect agy");

    let legacy_after_raw = fs::read_to_string(&legacy).expect("read legacy after");
    let primary_after_raw = fs::read_to_string(&primary).expect("read primary after");
    assert!(!legacy_after_raw.contains(TEST_KEY));
    assert!(!primary_after_raw.contains(TEST_KEY));

    let legacy_after: JsonValue =
        serde_json::from_str(&legacy_after_raw).expect("parse legacy after");
    assert_eq!(legacy_after["keepLegacy"], true);
    assert_eq!(legacy_after["gateway"]["enabled"], false);
    assert_eq!(legacy_after["gateway"]["url"], "https://legacy-corp");
    assert_eq!(legacy_after["models"]["defaultModelId"], "legacy-model");

    let primary_after: JsonValue =
        serde_json::from_str(&primary_after_raw).expect("parse primary after");
    assert_eq!(primary_after["ui"]["theme"], "midnight");
    assert_eq!(primary_after["gateway"]["enabled"], false);
    assert_eq!(primary_after["gateway"]["url"], "https://primary-corp");
    assert_eq!(primary_after["models"]["defaultModelId"], "primary-model");

    let after = adapter.status(&home, &paths, TEST_GW).expect("status after");
    assert!(!after.wired);
    assert_eq!(after.current_model.as_deref(), Some("primary-model"));
}

#[test]
fn omp_wire_aligns_with_magpie_handles_thinking_suffix_and_migrates_overrides() {
    let (_tmp, home, paths) = setup_env();
    let omp_dir = home.join(".omp").join("agent");
    fs::create_dir_all(&omp_dir).expect("mkdir omp");
    let models_path = omp_dir.join("models.yml");
    let config_path = omp_dir.join("config.yml");

    fs::write(
        &models_path,
        "providers:\n  existing:\n    baseUrl: https://example.com/v1\n    apiKey: keep-me\n",
    )
    .expect("write models");
    fs::write(
        &config_path,
        r#"theme: dark
modelRoles:
  default: existing/orig-model
  task: existing/task-model
  smol: existing/fast
task:
  agentModelOverrides:
    scout: magpie/claude-sonnet-4
    planner: pica/gpt-5
    reviewer: openai/gpt-4o
"#,
    )
    .expect("write config");

    let adapter = OmpAdapter;
    let ep = sample_endpoint();
    let wired = adapter
        .wire(&home, &paths, &ep, "claude-sonnet-4:high")
        .expect("wire omp");
    assert!(wired.wired);
    assert_eq!(
        wired.current_model.as_deref(),
        Some("pica/claude-sonnet-4:high")
    );

    let models_yaml: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&models_path).expect("read models"))
            .expect("parse models");
    let pica = &models_yaml["providers"]["pica"];
    assert_eq!(pica["api"].as_str(), Some("openai-completions"));
    assert_eq!(pica["auth"].as_str(), Some("apiKey"));
    assert_eq!(
        pica["baseUrl"].as_str(),
        Some("http://127.0.0.1:3426/v1")
    );
    assert_eq!(pica["apiKey"].as_str(), Some(TEST_KEY));
    assert_eq!(
        pica["compat"]["promptCacheSessionHeader"].as_str(),
        Some("x-session-affinity")
    );

    let models = pica["models"].as_sequence().expect("models seq");
    let claude = models
        .iter()
        .find(|m| m["id"].as_str() == Some("claude-sonnet-4"))
        .expect("claude entry");
    assert_eq!(
        claude["input"]
            .as_sequence()
            .expect("input seq")
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>(),
        vec!["text", "image"]
    );
    assert_eq!(claude["cost"]["input"].as_f64(), Some(3.0));
    assert_eq!(claude["cost"]["output"].as_f64(), Some(15.0));
    assert_eq!(claude["cost"]["cacheRead"].as_f64(), Some(0.3));
    assert_eq!(claude["cost"]["cacheWrite"].as_f64(), Some(3.75));
    assert_eq!(claude["reasoning"].as_bool(), Some(true));
    assert_eq!(claude["thinking"]["mode"].as_str(), Some("effort"));
    assert_eq!(
        claude["thinking"]["efforts"]
            .as_sequence()
            .expect("efforts seq")
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>(),
        vec!["low", "medium", "high", "max"]
    );

    let gpt = models
        .iter()
        .find(|m| m["id"].as_str() == Some("gpt-5"))
        .expect("gpt entry");
    assert_eq!(
        gpt["input"]
            .as_sequence()
            .expect("input seq")
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>(),
        vec!["text"]
    );
    assert_eq!(gpt["reasoning"].as_bool(), Some(true));
    assert_eq!(gpt["thinking"]["mode"].as_str(), Some("effort"));
    assert_eq!(
        gpt["thinking"]["efforts"]
            .as_sequence()
            .expect("efforts seq")
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>(),
        vec!["low", "medium", "high"]
    );

    let config_yaml: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&config_path).expect("read config"))
            .expect("parse config");
    assert_eq!(config_yaml["theme"].as_str(), Some("dark"));
    assert_eq!(
        config_yaml["modelRoles"]["default"].as_str(),
        Some("pica/claude-sonnet-4:high")
    );
    assert_eq!(
        config_yaml["modelRoles"]["task"].as_str(),
        Some("pica/claude-sonnet-4:high")
    );
    assert_eq!(
        config_yaml["modelRoles"]["smol"].as_str(),
        Some("existing/fast")
    );
    assert_eq!(
        config_yaml["task"]["agentModelOverrides"]["scout"].as_str(),
        Some("pica/claude-sonnet-4:high")
    );
    assert_eq!(
        config_yaml["task"]["agentModelOverrides"]["planner"].as_str(),
        Some("pica/claude-sonnet-4:high")
    );
    assert_eq!(
        config_yaml["task"]["agentModelOverrides"]["reviewer"].as_str(),
        Some("openai/gpt-4o")
    );

    adapter.disconnect(&home, &paths).expect("disconnect omp");

    let restored_models: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&models_path).expect("read"))
            .expect("parse");
    assert!(restored_models["providers"].get("pica").is_none());
    let restored_config: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&config_path).expect("read"))
            .expect("parse");
    assert_eq!(
        restored_config["modelRoles"]["default"].as_str(),
        Some("existing/orig-model")
    );
    assert_eq!(
        restored_config["modelRoles"]["task"].as_str(),
        Some("existing/task-model")
    );
    assert_eq!(
        restored_config["task"]["agentModelOverrides"]["scout"].as_str(),
        Some("magpie/claude-sonnet-4")
    );
    assert_eq!(
        restored_config["task"]["agentModelOverrides"]["planner"].as_str(),
        Some("pica/gpt-5")
    );
    assert_eq!(
        restored_config["task"]["agentModelOverrides"]["reviewer"].as_str(),
        Some("openai/gpt-4o")
    );
}

#[test]
fn registry_sync_wired_catalogs_refreshes_wired_adapters_only() {
    let (_tmp, home, paths) = setup_env();
    let registry = AgentRegistry::new(&paths).expect("registry");
    let ep = sample_endpoint();

    // Seed agy-cli user settings so sync preserves non-pica fields.
    let user_settings = AgyCliAdapter::user_settings_path(&home);
    fs::create_dir_all(user_settings.parent().expect("parent")).expect("mkdir agy-cli");
    fs::write(&user_settings, r#"{"theme":"midnight","remoteControl":true}"#).expect("write user settings");

    for (agent_id, model) in [
        ("omp", "claude-sonnet-4"),
        ("agy-cli", "claude-sonnet-4"),
        ("agy", "gpt-5"),
        ("opencode", "claude-sonnet-4"),
    ] {
        let status = registry
            .wire_agent(agent_id, &home, &paths, &ep, model)
            .expect("wire agent");
        assert!(status.wired, "{agent_id} should be wired");
    }

    let ep2 = GatewayEndpoint {
        base_url: "http://127.0.0.1:4500/".to_string(),
        api_key: "pica_updated_key_456".to_string(),
        catalog_models: vec![CatalogEntry {
            provider_id: "anthropic".to_string(),
            model_id: "claude-opus-4".to_string(),
            display_name: "Claude Opus 4".to_string(),
            context_window: 300_000,
            max_output_tokens: 32_768,
            input_price_per_1m: 5.0,
            output_price_per_1m: 25.0,
            cache_read_price_per_1m: 0.5,
            cache_write_price_per_1m: 6.25,
            supports_vision: true,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string(),
                "max".to_string(),
            ],
        }],
    };

    let synced = registry
        .sync_wired_catalogs(&home, &paths, &ep2)
        .expect("sync wired catalogs");
    let mut synced_sorted = synced.clone();
    synced_sorted.sort();
    assert_eq!(synced_sorted, vec!["agy", "agy-cli", "omp", "opencode"]);

    // OMP: providers.pica refreshed, config.yml default untouched.
    let omp_models: serde_yaml::Value = serde_yaml::from_str(
        &fs::read_to_string(OmpAdapter::models_path(&home)).expect("read omp models"),
    )
    .expect("parse omp models");
    assert_eq!(
        omp_models["providers"]["pica"]["baseUrl"].as_str(),
        Some("http://127.0.0.1:4500/v1")
    );
    assert_eq!(
        omp_models["providers"]["pica"]["apiKey"].as_str(),
        Some("pica_updated_key_456")
    );
    assert_eq!(
        omp_models["providers"]["pica"]["auth"].as_str(),
        Some("apiKey")
    );
    assert_eq!(
        omp_models["providers"]["pica"]["compat"]["promptCacheSessionHeader"].as_str(),
        Some("x-session-affinity")
    );
    let omp_model_ids: Vec<&str> = omp_models["providers"]["pica"]["models"]
        .as_sequence()
        .expect("omp models")
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(omp_model_ids.contains(&"claude-opus-4"));
    assert!(omp_model_ids.contains(&"claude-sonnet-4"));
    let omp_config: serde_yaml::Value = serde_yaml::from_str(
        &fs::read_to_string(OmpAdapter::config_path(&home)).expect("read omp config"),
    )
    .expect("parse omp config");
    assert_eq!(
        omp_config["modelRoles"]["default"].as_str(),
        Some("pica/claude-sonnet-4")
    );

    // OpenCode: providers.pica refreshed, model untouched.
    let oc_doc: JsonValue = serde_json::from_str(
        &fs::read_to_string(OpenCodeAdapter::config_path(&home)).expect("read opencode"),
    )
    .expect("parse opencode");
    assert_eq!(
        oc_doc["providers"]["pica"]["baseURL"],
        "http://127.0.0.1:4500/v1"
    );
    assert_eq!(oc_doc["providers"]["pica"]["apiKey"], "pica_updated_key_456");
    assert!(oc_doc["providers"]["pica"]["models"]
        .get("claude-opus-4")
        .is_some());
    assert!(oc_doc["providers"]["pica"]["models"]
        .get("claude-sonnet-4")
        .is_some());
    assert_eq!(oc_doc["model"], "pica/claude-sonnet-4");

    // Agy desktop: gateway + models.list refreshed, defaultModelId untouched.
    let agy_doc: JsonValue = serde_json::from_str(
        &fs::read_to_string(AgyDesktopAdapter::primary_config_path(&home)).expect("read agy"),
    )
    .expect("parse agy");
    assert_eq!(agy_doc["gateway"]["enabled"], true);
    assert_eq!(agy_doc["gateway"]["url"], "http://127.0.0.1:4500");
    assert_eq!(agy_doc["gateway"]["apiKey"], "pica_updated_key_456");
    assert_eq!(
        agy_doc["models"]["listSource"],
        "http://127.0.0.1:4500/v1/models?format=antigravity"
    );
    let agy_ids: Vec<&str> = agy_doc["models"]["list"]
        .as_array()
        .expect("agy list")
        .iter()
        .filter_map(|m| m["modelId"].as_str())
        .collect();
    assert!(agy_ids.contains(&"claude-opus-4"));
    assert!(agy_ids.contains(&"gpt-5"));
    assert_eq!(agy_doc["models"]["defaultModelId"], "gpt-5");

    // Agy CLI: sidecar refreshed (preserving user settings fields), active base_url updated.
    let agy_cli_doc: JsonValue = serde_json::from_str(
        &fs::read_to_string(AgyCliAdapter::pica_settings_path(&home)).expect("read sidecar"),
    )
    .expect("parse sidecar");
    assert_eq!(agy_cli_doc["theme"], "midnight");
    assert_eq!(agy_cli_doc["remoteControl"], true);
    assert_eq!(agy_cli_doc["modelProvider"], "gemini");
    assert_eq!(agy_cli_doc["model"], "pica/claude-sonnet-4");
    let agy_cli_models = agy_cli_doc["customModelsConfig"]["customModels"]
        .as_array()
        .expect("custom models");
    assert!(agy_cli_models
        .iter()
        .any(|m| m["model"] == "pica/claude-opus-4"));
    assert!(agy_cli_models
        .iter()
        .any(|m| m["model"] == "pica/claude-sonnet-4"));
    let active_raw =
        fs::read_to_string(AgyCliAdapter::active_state_path(&paths)).expect("read active");
    let active: JsonValue = serde_json::from_str(&active_raw).expect("parse active");
    assert_eq!(active["base_url"], "http://127.0.0.1:4500");
    assert_eq!(active["model"], "pica/claude-sonnet-4");
    assert!(!active_raw.contains("pica_updated_key_456"));

    // After disconnect, nothing is wired so sync returns empty.
    for id in ["omp", "agy-cli", "agy", "opencode"] {
        registry
            .disconnect_agent(id, &home, &paths)
            .expect("disconnect");
    }
    let synced_after = registry
        .sync_wired_catalogs(&home, &paths, &ep2)
        .expect("sync after disconnect");
    assert!(synced_after.is_empty());
}

#[test]
fn claude_code_effort_suffix_wire_rewire_and_restore() {
    let (_tmp, home, paths) = setup_env();
    let settings_path = ClaudeCodeAdapter::settings_path(&home);
    fs::create_dir_all(settings_path.parent().expect("parent")).expect("mkdir");
    fs::write(
        &settings_path,
        r#"{
  "env": { "CLAUDE_CODE_EFFORT_LEVEL": "low", "CUSTOM_FLAG": "1" },
  "model": "claude-3-7-sonnet"
}
"#,
    )
    .expect("write");

    let adapter = ClaudeCodeAdapter;
    let ep = sample_endpoint();
    let wired = adapter
        .wire(&home, &paths, &ep, "claude-sonnet-4:high")
        .expect("wire");
    assert!(wired.wired);
    assert_eq!(wired.current_model.as_deref(), Some("claude-sonnet-4"));
    let doc: JsonValue =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("parse");
    assert_eq!(doc["model"], "claude-sonnet-4");
    assert_eq!(doc["env"]["CLAUDE_CODE_EFFORT_LEVEL"], "high");

    // Rewiring without suffix restores the user's original effort setting.
    adapter.wire(&home, &paths, &ep, "gpt-5").expect("rewire");
    let doc2: JsonValue =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("parse");
    assert_eq!(doc2["model"], "gpt-5");
    assert_eq!(doc2["env"]["CLAUDE_CODE_EFFORT_LEVEL"], "low");

    adapter.disconnect(&home, &paths).expect("disconnect");
    let restored: JsonValue =
        serde_json::from_str(&fs::read_to_string(&settings_path).expect("read")).expect("parse");
    assert_eq!(restored["model"], "claude-3-7-sonnet");
    assert_eq!(restored["env"]["CLAUDE_CODE_EFFORT_LEVEL"], "low");
    assert_eq!(restored["env"]["CUSTOM_FLAG"], "1");
    assert!(restored["env"].get("ANTHROPIC_BASE_URL").is_none());

    // Fresh settings file: effort is set, cleared on suffixless rewire, file removed on disconnect.
    let (_tmp2, home2, paths2) = setup_env();
    adapter
        .wire(&home2, &paths2, &ep, "claude-sonnet-4:xhigh")
        .expect("wire fresh");
    let fresh_doc: JsonValue = serde_json::from_str(
        &fs::read_to_string(ClaudeCodeAdapter::settings_path(&home2)).expect("read"),
    )
    .expect("parse");
    assert_eq!(fresh_doc["model"], "claude-sonnet-4");
    assert_eq!(fresh_doc["env"]["CLAUDE_CODE_EFFORT_LEVEL"], "xhigh");
    adapter
        .wire(&home2, &paths2, &ep, "claude-sonnet-4")
        .expect("rewire no effort");
    let cleared_doc: JsonValue = serde_json::from_str(
        &fs::read_to_string(ClaudeCodeAdapter::settings_path(&home2)).expect("read"),
    )
    .expect("parse");
    assert!(cleared_doc["env"].get("CLAUDE_CODE_EFFORT_LEVEL").is_none());
    adapter.disconnect(&home2, &paths2).expect("disconnect fresh");
    assert!(!ClaudeCodeAdapter::settings_path(&home2).exists());
}

#[test]
fn codex_effort_suffix_and_disconnect_recreates_model_providers() {
    let (_tmp, home, paths) = setup_env();
    let config_path = CodexAdapter::config_path(&home);
    fs::create_dir_all(config_path.parent().expect("parent")).expect("mkdir");

    let initial_toml = r#"# user comment
model_provider = "openai"
model = "o3"
model_reasoning_effort = "medium"

[model_providers.pica]
base_url = "https://old-pica.example/v1"
experimental_bearer_token = "old-pica-token"
"#;
    fs::write(&config_path, initial_toml).expect("write");

    let adapter = CodexAdapter;
    let ep = sample_endpoint();
    let wired = adapter
        .wire(&home, &paths, &ep, "gpt-5:high")
        .expect("wire codex");
    assert!(wired.wired);
    assert_eq!(wired.current_model.as_deref(), Some("gpt-5"));

    let wired_toml = fs::read_to_string(&config_path).expect("read wired");
    assert!(wired_toml.contains("model = \"gpt-5\""));
    assert!(wired_toml.contains("model_reasoning_effort = \"high\""));
    assert!(wired_toml.contains("http://127.0.0.1:3426/v1"));

    // Simulate the `[model_providers]` table being removed while wired; backup still holds
    // `model_providers.pica_toml` from before wiring.
    fs::write(
        &config_path,
        "model_provider = \"pica\"\nmodel = \"gpt-5\"\nmodel_reasoning_effort = \"high\"\n",
    )
    .expect("write without providers");

    adapter.disconnect(&home, &paths).expect("disconnect");

    let restored_toml = fs::read_to_string(&config_path).expect("read restored");
    assert!(restored_toml.contains("model_provider = \"openai\""));
    assert!(restored_toml.contains("model = \"o3\""));
    assert!(restored_toml.contains("model_reasoning_effort = \"medium\""));
    assert!(restored_toml.contains("[model_providers.pica]"));
    assert!(restored_toml.contains("base_url = \"https://old-pica.example/v1\""));
    assert!(restored_toml.contains("experimental_bearer_token = \"old-pica-token\""));
    assert!(!restored_toml.contains("pica.model_providers"));

    // Fresh codex config: effort added, cleared on suffixless rewire, file removed on disconnect.
    let (_tmp2, home2, paths2) = setup_env();
    adapter
        .wire(&home2, &paths2, &ep, "gpt-5:xhigh")
        .expect("wire fresh");
    let doc = fs::read_to_string(CodexAdapter::config_path(&home2)).expect("read");
    assert!(doc.contains("model_reasoning_effort = \"xhigh\""));
    adapter
        .wire(&home2, &paths2, &ep, "gpt-5")
        .expect("rewire no effort");
    let doc2 = fs::read_to_string(CodexAdapter::config_path(&home2)).expect("read");
    assert!(!doc2.contains("model_reasoning_effort"));
    adapter.disconnect(&home2, &paths2).expect("disconnect fresh");
    assert!(!CodexAdapter::config_path(&home2).exists());
}

#[test]
#[cfg(unix)]
fn declarative_dangling_symlink_escape_is_rejected() {
    use std::os::unix::fs::symlink;
    let (tmp, home, paths) = setup_env();
    let agent_dir = home.join(".dangling-agent");
    fs::create_dir_all(&agent_dir).expect("mkdir");
    let link_path = agent_dir.join("config.json");
    let outside_target = tmp.path().join("outside-dangling-target.json");
    symlink(&outside_target, &link_path).expect("symlink outside");
    assert!(resolve_safe_path("~/.dangling-agent/config.json", &home, paths.root()).is_err());

    // Replace with a dangling symlink whose target stays inside home -> allowed.
    fs::remove_file(&link_path).expect("remove link");
    let inside_target = home.join("inside-new-target.json");
    symlink(&inside_target, &link_path).expect("symlink inside");
    assert!(resolve_safe_path("~/.dangling-agent/config.json", &home, paths.root()).is_ok());
}

#[test]
fn declarative_backup_uses_path_keys_and_falls_back_to_legacy_file_keys() {
    let (_tmp, home, paths) = setup_env();
    let manifest_yaml = r#"
id: path-key-agent
name: Path Key Agent
protocol: openai_chat
files:
  - path: "~/.path-key-agent/config.json"
    format: json
    set:
      "api.baseUrl": "{{gateway_url}}/v1"
      "model": "{{model}}"
"#;
    fs::write(paths.agents_dir().join("path-key-agent.yaml"), manifest_yaml)
        .expect("write manifest");
    let agent_dir = home.join(".path-key-agent");
    fs::create_dir_all(&agent_dir).expect("mkdir");
    let cfg = agent_dir.join("config.json");
    fs::write(&cfg, r#"{"model": "orig", "api": {"existing": 1}}"#).expect("write cfg");

    let registry = AgentRegistry::new(&paths).expect("registry");
    let ep = sample_endpoint();
    registry
        .wire_agent("path-key-agent", &home, &paths, &ep, "gpt-5")
        .expect("wire");

    let backup_path = paths.backups_dir().join("path-key-agent.json");
    let backup_raw = fs::read_to_string(&backup_path).expect("read backup");
    let normalized = cfg.to_string_lossy().replace('\\', "/");
    let expected_model_key = format!("path:{normalized}:key:model");
    let expected_base_key = format!("path:{normalized}:key:api.baseUrl");
    let expected_root_key = format!("path:{normalized}:root:api");
    assert!(
        backup_raw.contains(&expected_model_key),
        "expected path-keyed backup field in {backup_raw}"
    );
    assert!(!backup_raw.contains("file:0:key:model"));

    // Rewrite backup keys to legacy `file:<idx>:key:<key>` format and verify disconnect fallback.
    let mut backup: JsonValue = serde_json::from_str(&backup_raw).expect("parse backup");
    let fields = backup["fields"].as_object_mut().expect("fields obj");
    let model_val = fields.remove(&expected_model_key).expect("model stash");
    let base_val = fields.remove(&expected_base_key).expect("base stash");
    let root_val = fields.remove(&expected_root_key).expect("root stash");
    fields.insert("file:0:key:model".to_string(), model_val);
    fields.insert("file:0:key:api.baseUrl".to_string(), base_val);
    fields.insert("file:0:root:api".to_string(), root_val);
    fs::write(
        &backup_path,
        serde_json::to_string_pretty(&backup).expect("serialize backup"),
    )
    .expect("write backup");

    registry
        .disconnect_agent("path-key-agent", &home, &paths)
        .expect("disconnect");

    let restored: JsonValue =
        serde_json::from_str(&fs::read_to_string(&cfg).expect("read")).expect("parse");
    assert_eq!(restored["model"], "orig");
    assert_eq!(restored["api"]["existing"], 1);
    assert!(restored["api"].get("baseUrl").is_none());
}

#[test]
fn declarative_env_duplicate_keys_get_updated_last_occurrence() {
    let (_tmp, home, paths) = setup_env();
    let manifest_yaml = r#"
id: dup-env-agent
name: Dup Env Agent
protocol: openai_chat
files:
  - path: "~/.dup-env-agent/.env"
    format: env
    set:
      "API_BASE": "{{gateway_url}}/v1"
      "API_KEY": "{{api_key}}"
"#;
    fs::write(paths.agents_dir().join("dup-env-agent.yaml"), manifest_yaml)
        .expect("write manifest");
    let dir = home.join(".dup-env-agent");
    fs::create_dir_all(&dir).expect("mkdir");
    let env_path = dir.join(".env");
    fs::write(
        &env_path,
        "API_KEY=old-first\nKEEP=yes\nAPI_KEY=old-second\n",
    )
    .expect("write env");

    let registry = AgentRegistry::new(&paths).expect("registry");
    let ep = sample_endpoint();
    registry
        .wire_agent("dup-env-agent", &home, &paths, &ep, "gpt-5")
        .expect("wire");

    let wired_raw = fs::read_to_string(&env_path).expect("read wired env");
    assert_eq!(wired_raw.matches("API_KEY=").count(), 1);
    assert!(wired_raw.contains(&format!("API_KEY={TEST_KEY}")));
    assert!(wired_raw.contains("KEEP=yes"));

    registry
        .disconnect_agent("dup-env-agent", &home, &paths)
        .expect("disconnect");
    let restored_raw = fs::read_to_string(&env_path).expect("read restored env");
    assert_eq!(restored_raw.matches("API_KEY=").count(), 1);
    assert!(restored_raw.contains("API_KEY=old-second"));
    assert!(restored_raw.contains("KEEP=yes"));
    assert!(!restored_raw.contains("API_BASE"));
}

#[test]
fn agy_desktop_sync_catalog_leaves_unwired_enterprise_gateway_untouched() {
    let (_tmp, home, paths) = setup_env();
    let config_path = AgyDesktopAdapter::primary_config_path(&home);
    fs::create_dir_all(config_path.parent().expect("parent")).expect("mkdir");

    let corp_json = r#"{
  "gateway": {
    "enabled": true,
    "url": "https://corp-ai-gateway.internal.example",
    "apiKey": "corp-secret-do-not-touch"
  },
  "models": {
    "defaultModelId": "corp-model"
  }
}
"#;
    fs::write(&config_path, corp_json).expect("write corp config");

    let ep = sample_endpoint();
    let adapter = AgyDesktopAdapter;

    // Case 1: no backup exists AND corporate URL -> must return Ok(false) and leave file byte-identical.
    assert!(!adapter
        .sync_catalog(&home, &paths, &ep)
        .expect("sync unwired corp"));
    assert_eq!(fs::read_to_string(&config_path).expect("read"), corp_json);

    // Case 2: even with a local gateway URL, no backup means unwired -> must NOT mutate.
    let local_unwired_json = r#"{
  "gateway": {
    "enabled": true,
    "url": "http://127.0.0.1:9999",
    "apiKey": "other-local-tool"
  },
  "models": {
    "defaultModelId": "other-model"
  }
}
"#;
    fs::write(&config_path, local_unwired_json).expect("write local unwired");
    assert!(!adapter
        .sync_catalog(&home, &paths, &ep)
        .expect("sync unwired local"));
    assert_eq!(
        fs::read_to_string(&config_path).expect("read"),
        local_unwired_json
    );

    // Case 3: wire via pica, then user manually changes gateway.url to corporate URL -> sync must skip.
    adapter
        .wire(&home, &paths, &ep, "gpt-5")
        .expect("wire agy");
    fs::write(&config_path, corp_json).expect("overwrite with corp");
    assert!(!adapter
        .sync_catalog(&home, &paths, &ep)
        .expect("sync backed-up corp"));
    assert_eq!(fs::read_to_string(&config_path).expect("read"), corp_json);
}

#[test]
fn codex_and_declarative_toml_preserve_inline_tables() {
    // 1. Codex: inline table `model_providers = { anthropic = { ... } }`
    let (_tmp, home, paths) = setup_env();
    let config_path = CodexAdapter::config_path(&home);
    fs::create_dir_all(config_path.parent().expect("parent")).expect("mkdir");
    let initial_codex = r#"model_provider = "anthropic"
model = "claude-3-7-sonnet"
model_providers = { anthropic = { name = "anthropic", base_url = "https://api.anthropic.com" } }
"#;
    fs::write(&config_path, initial_codex).expect("write codex");

    let adapter = CodexAdapter;
    let ep = sample_endpoint();
    adapter
        .wire(&home, &paths, &ep, "gpt-5")
        .expect("wire codex");

    let wired_raw = fs::read_to_string(&config_path).expect("read wired codex");
    assert!(
        wired_raw.contains("https://api.anthropic.com"),
        "expected existing inline anthropic provider to survive:\n{wired_raw}"
    );
    assert!(
        wired_raw.contains("http://127.0.0.1:3426/v1"),
        "expected pica base_url:\n{wired_raw}"
    );
    let parsed: toml::Table = wired_raw.parse().expect("valid TOML after wire");
    assert_eq!(
        parsed["model_providers"]["anthropic"]["base_url"].as_str(),
        Some("https://api.anthropic.com")
    );
    assert_eq!(
        parsed["model_providers"]["pica"]["base_url"].as_str(),
        Some("http://127.0.0.1:3426/v1")
    );

    adapter.disconnect(&home, &paths).expect("disconnect codex");
    let restored: toml::Table = fs::read_to_string(&config_path)
        .expect("read restored codex")
        .parse()
        .expect("valid TOML after disconnect");
    assert_eq!(
        restored["model_providers"]["anthropic"]["base_url"].as_str(),
        Some("https://api.anthropic.com")
    );
    assert!(restored["model_providers"].get("pica").is_none());

    // 2. Declarative TOML: inline table parent preserved on nested set.
    let (_tmp2, home2, paths2) = setup_env();
    let manifest_yaml = r#"
id: inline-toml-agent
name: Inline TOML Agent
protocol: openai_chat
files:
  - path: "~/.inline-toml/config.toml"
    format: toml
    set:
      "model_providers.pica.base_url": "{{gateway_url}}/v1"
      "model_providers.pica.api_key": "{{api_key}}"
"#;
    fs::write(paths2.agents_dir().join("inline-toml.yaml"), manifest_yaml)
        .expect("write manifest");
    let cfg_dir = home2.join(".inline-toml");
    fs::create_dir_all(&cfg_dir).expect("mkdir");
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(
        &cfg_path,
        "model_providers = { anthropic = { base_url = \"https://api.anthropic.com\" } }\n",
    )
    .expect("write config.toml");

    let registry = AgentRegistry::new(&paths2).expect("registry");
    registry
        .wire_agent("inline-toml-agent", &home2, &paths2, &ep, "gpt-5")
        .expect("wire inline toml");

    let wired_decl: toml::Table = fs::read_to_string(&cfg_path)
        .expect("read wired decl")
        .parse()
        .expect("valid TOML");
    assert_eq!(
        wired_decl["model_providers"]["anthropic"]["base_url"].as_str(),
        Some("https://api.anthropic.com")
    );
    assert_eq!(
        wired_decl["model_providers"]["pica"]["base_url"].as_str(),
        Some("http://127.0.0.1:3426/v1")
    );

    registry
        .disconnect_agent("inline-toml-agent", &home2, &paths2)
        .expect("disconnect inline toml");
    let restored_decl: toml::Table = fs::read_to_string(&cfg_path)
        .expect("read restored decl")
        .parse()
        .expect("valid TOML");
    assert_eq!(
        restored_decl["model_providers"]["anthropic"]["base_url"].as_str(),
        Some("https://api.anthropic.com")
    );
    assert!(restored_decl["model_providers"].get("pica").is_none());
}

#[test]
fn declarative_toml_restores_overwritten_table_object_on_disconnect() {
    let (_tmp, home, paths) = setup_env();
    let manifest_yaml = r#"
id: table-restore-agent
name: Table Restore Agent
protocol: openai_chat
files:
  - path: "~/.table-restore/config.toml"
    format: toml
    set:
      "endpoint": "{{gateway_url}}/v1"
"#;
    fs::write(paths.agents_dir().join("table-restore.yaml"), manifest_yaml)
        .expect("write manifest");

    let dir = home.join(".table-restore");
    fs::create_dir_all(&dir).expect("mkdir");
    let cfg_path = dir.join("config.toml");
    fs::write(
        &cfg_path,
        r#"keep = "yes"

[endpoint]
url = "https://original.example/v1"
timeout_ms = 5000
retries = 2
"#,
    )
    .expect("write config");

    let registry = AgentRegistry::new(&paths).expect("registry");
    let ep = sample_endpoint();
    registry
        .wire_agent("table-restore-agent", &home, &paths, &ep, "gpt-5")
        .expect("wire");

    let wired: toml::Table = fs::read_to_string(&cfg_path)
        .expect("read wired")
        .parse()
        .expect("valid wired TOML");
    assert_eq!(wired["endpoint"].as_str(), Some("http://127.0.0.1:3426/v1"));
    assert_eq!(wired["keep"].as_str(), Some("yes"));

    registry
        .disconnect_agent("table-restore-agent", &home, &paths)
        .expect("disconnect");

    let restored: toml::Table = fs::read_to_string(&cfg_path)
        .expect("read restored")
        .parse()
        .expect("valid restored TOML");
    assert_eq!(restored["keep"].as_str(), Some("yes"));
    assert_eq!(
        restored["endpoint"]["url"].as_str(),
        Some("https://original.example/v1")
    );
    assert_eq!(restored["endpoint"]["timeout_ms"].as_integer(), Some(5000));
    assert_eq!(restored["endpoint"]["retries"].as_integer(), Some(2));
}

#[test]
fn env_file_preserves_untouched_raw_lines_through_declarative_wire_and_disconnect() {
    let (_tmp, home, paths) = setup_env();
    let manifest_yaml = r#"
id: lossless-env-agent
name: Lossless Env Agent
protocol: openai_chat
files:
  - path: "~/.lossless-env/.env"
    format: env
    set:
      "API_BASE": "{{gateway_url}}/v1"
      "API_KEY": "{{api_key}}"
"#;
    fs::write(paths.agents_dir().join("lossless-env.yaml"), manifest_yaml)
        .expect("write manifest");
    let dir = home.join(".lossless-env");
    fs::create_dir_all(&dir).expect("mkdir");
    let env_path = dir.join(".env");
    fs::write(
        &env_path,
        concat!(
            "# Header comment\n",
            "SINGLE_SECRET='pa$$word $HOME # keep literal'\n",
            "ESCAPED=\"hello \\\"world\\\" \\\\ path\"\n",
            "INLINE_COMMENT=alpha # trailing comment\n",
            "API_KEY=old-key\n",
        ),
    )
    .expect("write env");

    let registry = AgentRegistry::new(&paths).expect("registry");
    let ep = sample_endpoint();
    registry
        .wire_agent("lossless-env-agent", &home, &paths, &ep, "gpt-5")
        .expect("wire");

    let wired_raw = fs::read_to_string(&env_path).expect("read wired env");
    assert!(wired_raw.contains("SINGLE_SECRET='pa$$word $HOME # keep literal'\n"));
    assert!(wired_raw.contains("ESCAPED=\"hello \\\"world\\\" \\\\ path\"\n"));
    assert!(wired_raw.contains("INLINE_COMMENT=alpha # trailing comment\n"));
    assert!(wired_raw.contains(&format!("API_KEY={TEST_KEY}\n")));
    assert!(wired_raw.contains(&format!("API_BASE={TEST_GW}/v1\n")));

    registry
        .disconnect_agent("lossless-env-agent", &home, &paths)
        .expect("disconnect");
    let restored_raw = fs::read_to_string(&env_path).expect("read restored env");
    assert!(restored_raw.contains("SINGLE_SECRET='pa$$word $HOME # keep literal'\n"));
    assert!(restored_raw.contains("ESCAPED=\"hello \\\"world\\\" \\\\ path\"\n"));
    assert!(restored_raw.contains("INLINE_COMMENT=alpha # trailing comment\n"));
    assert!(restored_raw.contains("API_KEY=old-key\n"));
    assert!(!restored_raw.contains("API_BASE"));
}

#[test]
fn sync_catalog_rotates_key_across_claude_codex_gemini_and_declarative_preserving_models() {
    let (_tmp, home, paths) = setup_env();
    let manifest_yaml = r#"
id: decl-sync-agent
name: Declarative Sync Agent
protocol: openai_chat
files:
  - path: "~/.decl-sync/config.json"
    format: json
    set:
      "api.baseUrl": "{{gateway_url}}/v1"
      "api.apiKey": "{{api_key}}"
      "model": "{{model}}"
"#;
    fs::write(paths.agents_dir().join("decl-sync.yaml"), manifest_yaml)
        .expect("write manifest");

    // Seed Gemini CLI .env with an untouched single-quoted secret and GEMINI_MODEL.
    let gemini_env = GeminiCliAdapter::env_path(&home);
    fs::create_dir_all(gemini_env.parent().expect("parent")).expect("mkdir");
    fs::write(
        &gemini_env,
        "GEMINI_MODEL=gemini-custom\nRAW_SECRET='s3cr3t $VAR # note'\n",
    )
    .expect("write gemini env");

    let registry = AgentRegistry::new(&paths).expect("registry");
    let ep1 = sample_endpoint();

    registry
        .wire_agent("claude-code", &home, &paths, &ep1, "claude-sonnet-4")
        .expect("wire claude");
    registry
        .wire_agent("codex", &home, &paths, &ep1, "gpt-5")
        .expect("wire codex");
    registry
        .wire_agent("gemini-cli", &home, &paths, &ep1, "gemini-2.5-pro")
        .expect("wire gemini");
    registry
        .wire_agent("decl-sync-agent", &home, &paths, &ep1, "claude-sonnet-4")
        .expect("wire decl");

    let ep2 = GatewayEndpoint {
        base_url: "http://127.0.0.1:4888".to_string(),
        api_key: "pica_rotated_key_xyz".to_string(),
        catalog_models: ep1.catalog_models.clone(),
    };

    let synced = registry
        .sync_wired_catalogs(&home, &paths, &ep2)
        .expect("sync_wired_catalogs");
    for id in ["claude-code", "codex", "gemini-cli", "decl-sync-agent"] {
        assert!(
            synced.contains(&id.to_string()),
            "expected {id} in synced={synced:?}"
        );
    }

    // Claude Code: rotated URL & key, model preserved.
    let cc_doc: JsonValue = serde_json::from_str(
        &fs::read_to_string(ClaudeCodeAdapter::settings_path(&home)).expect("read cc"),
    )
    .expect("parse cc");
    assert_eq!(cc_doc["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:4888");
    assert_eq!(cc_doc["env"]["ANTHROPIC_AUTH_TOKEN"], "pica_rotated_key_xyz");
    assert_eq!(cc_doc["model"], "claude-sonnet-4");

    // Codex: rotated URL & bearer token, model preserved.
    let codex_doc: toml::Table = fs::read_to_string(CodexAdapter::config_path(&home))
        .expect("read codex")
        .parse()
        .expect("parse codex");
    assert_eq!(
        codex_doc["model_providers"]["pica"]["base_url"].as_str(),
        Some("http://127.0.0.1:4888/v1")
    );
    assert_eq!(
        codex_doc["model_providers"]["pica"]["experimental_bearer_token"].as_str(),
        Some("pica_rotated_key_xyz")
    );
    assert_eq!(codex_doc["model"].as_str(), Some("gpt-5"));

    // Gemini CLI: rotated URL & key, GEMINI_MODEL and untouched raw line preserved verbatim.
    let gemini_raw = fs::read_to_string(&gemini_env).expect("read gemini env");
    assert!(gemini_raw.contains("GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:4888\n"));
    assert!(gemini_raw.contains("GEMINI_API_KEY=pica_rotated_key_xyz\n"));
    assert!(gemini_raw.contains("GEMINI_MODEL=gemini-custom\n"));
    assert!(gemini_raw.contains("RAW_SECRET='s3cr3t $VAR # note'\n"));

    // Declarative agent: rotated URL & key, model preserved.
    let decl_doc: JsonValue = serde_json::from_str(
        &fs::read_to_string(home.join(".decl-sync").join("config.json")).expect("read decl"),
    )
    .expect("parse decl");
    assert_eq!(decl_doc["api"]["baseUrl"], "http://127.0.0.1:4888/v1");
    assert_eq!(decl_doc["api"]["apiKey"], "pica_rotated_key_xyz");
    assert_eq!(decl_doc["model"], "claude-sonnet-4");
}

#[test]
fn sync_wired_catalogs_continues_past_malformed_config() {
    let (_tmp, home, paths) = setup_env();
    let registry = AgentRegistry::new(&paths).expect("registry");
    let ep1 = sample_endpoint();

    registry
        .wire_agent("claude-code", &home, &paths, &ep1, "claude-sonnet-4")
        .expect("wire claude");
    registry
        .wire_agent("codex", &home, &paths, &ep1, "gpt-5")
        .expect("wire codex");

    // Corrupt Claude Code's settings.json so its sync_catalog returns a parse error.
    fs::write(ClaudeCodeAdapter::settings_path(&home), "{ not valid json")
        .expect("corrupt claude settings");

    let ep2 = GatewayEndpoint {
        base_url: "http://127.0.0.1:4999".to_string(),
        api_key: "pica_survives_error_key".to_string(),
        catalog_models: ep1.catalog_models.clone(),
    };

    let synced = registry
        .sync_wired_catalogs(&home, &paths, &ep2)
        .expect("sync should not abort on one malformed file");
    assert!(!synced.contains(&"claude-code".to_string()));
    assert!(synced.contains(&"codex".to_string()));

    let codex_doc: toml::Table = fs::read_to_string(CodexAdapter::config_path(&home))
        .expect("read codex")
        .parse()
        .expect("parse codex");
    assert_eq!(
        codex_doc["model_providers"]["pica"]["base_url"].as_str(),
        Some("http://127.0.0.1:4999/v1")
    );
    assert_eq!(
        codex_doc["model_providers"]["pica"]["experimental_bearer_token"].as_str(),
        Some("pica_survives_error_key")
    );

    // Per-agent lockfiles created under backups dir with 0600 permissions.
    #[cfg(unix)]
    assert_mode_0600(&paths.backups_dir().join("codex.lock"));
}

#[test]
fn declarative_multi_model_wire_empty_sync_and_lossless_disconnect() {
    let (_tmp, home, paths) = setup_env();
    let cfg_path = home.join(".multi-agent").join("options.json");
    fs::create_dir_all(cfg_path.parent().unwrap()).expect("mkdir");
    fs::write(
        &cfg_path,
        r#"{"port": 47391, "selectedModels": ["legacy/model"]}"#,
    )
    .expect("seed options");

    let yaml = r#"
id: multi-agent
name: "Multi Model Agent"
protocol: gemini
detect_paths:
  - "~/.multi-agent/options.json"
files:
  - path: "~/.multi-agent/options.json"
    format: json
    set:
      gatewayUrl: "{{gateway_url}}"
      selectedModel: "{{model}}"
      selectedModels: "{{models}}"
"#;
    save_declarative_manifest(&paths, yaml).expect("save manifest");

    let reg = AgentRegistry::new(&paths).expect("registry");
    let ep1 = sample_endpoint();

    let st0 = reg
        .agent_status("multi-agent", &home, &paths, &ep1.base_url)
        .expect("status before wire");
    assert!(st0.supports_multi_model);
    assert_eq!(st0.current_models, vec!["legacy/model"]);
    assert!(!st0.wired);

    // Wire with multiple models (with duplicate that should be deduplicated).
    let st1 = reg
        .wire_agent_models(
            "multi-agent",
            &home,
            &paths,
            &ep1,
            &[
                "group/fast".to_string(),
                "workbuddy-ai/gpt-6.3-astra".to_string(),
                "group/fast".to_string(),
            ],
        )
        .expect("wire multi");
    assert!(st1.wired);
    assert!(st1.supports_multi_model);
    assert_eq!(
        st1.current_models,
        vec!["group/fast", "workbuddy-ai/gpt-6.3-astra"]
    );
    assert_eq!(st1.current_model.as_deref(), Some("group/fast"));

    // sync_catalog updates gatewayUrl while preserving selectedModels.
    let ep2 = GatewayEndpoint {
        base_url: "http://127.0.0.1:4999".to_string(),
        api_key: "pica_rotated".to_string(),
        catalog_models: ep1.catalog_models.clone(),
    };
    let synced = reg
        .sync_wired_catalogs(&home, &paths, &ep2)
        .expect("sync");
    assert!(synced.contains(&"multi-agent".to_string()));
    let after_sync: JsonValue =
        serde_json::from_str(&fs::read_to_string(&cfg_path).expect("read")).expect("json");
    assert_eq!(after_sync["gatewayUrl"], "http://127.0.0.1:4999");
    assert_eq!(
        after_sync["selectedModels"],
        serde_json::json!(["group/fast", "workbuddy-ai/gpt-6.3-astra"])
    );
    assert_eq!(after_sync["port"], 47391);

    // Wiring with empty list clears selectedModels cleanly while staying wired.
    let st_empty = reg
        .wire_agent_models("multi-agent", &home, &paths, &ep2, &[])
        .expect("wire empty");
    assert!(st_empty.wired);
    assert!(st_empty.current_models.is_empty());
    assert_eq!(st_empty.current_model, None);
    let empty_doc: JsonValue =
        serde_json::from_str(&fs::read_to_string(&cfg_path).expect("read")).expect("json");
    assert_eq!(empty_doc["selectedModels"], serde_json::json!([]));

    // Disconnect restores original stashed selectedModels and removes added gatewayUrl.
    reg.disconnect_agent("multi-agent", &home, &paths)
        .expect("disconnect");
    let restored: JsonValue =
        serde_json::from_str(&fs::read_to_string(&cfg_path).expect("read")).expect("json");
    assert_eq!(restored["port"], 47391);
    assert_eq!(
        restored["selectedModels"],
        serde_json::json!(["legacy/model"])
    );
    assert!(restored.get("gatewayUrl").is_none());
}

#[test]
fn omp_wire_filters_invalid_thinking_efforts_for_schema_compatibility() {
    let (_tmp, home, paths) = setup_env();
    let omp_dir = home.join(".omp").join("agent");
    fs::create_dir_all(&omp_dir).expect("mkdir omp");

    let mut ep = sample_endpoint();
    ep.catalog_models = vec![
        CatalogEntry {
            provider_id: "openai".to_string(),
            model_id: "openai/gpt-5.4".to_string(),
            display_name: "GPT-5.4".to_string(),
            context_window: 400_000,
            max_output_tokens: 128_000,
            input_price_per_1m: 2.5,
            output_price_per_1m: 15.0,
            cache_read_price_per_1m: 0.25,
            cache_write_price_per_1m: 0.0,
            supports_vision: true,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: vec![
                "none".into(),
                "low".into(),
                "med".into(),
                "HIGH".into(),
                "xhigh".into(),
                "ultra".into(),
                "low".into(),
            ],
        },
        CatalogEntry {
            provider_id: "custom".to_string(),
            model_id: "custom/only-none".to_string(),
            display_name: "Only None".to_string(),
            context_window: 128_000,
            max_output_tokens: 16_384,
            input_price_per_1m: 0.0,
            output_price_per_1m: 0.0,
            cache_read_price_per_1m: 0.0,
            cache_write_price_per_1m: 0.0,
            supports_vision: false,
            supports_reasoning: true,
            supports_tools: true,
            reasoning_levels: vec!["none".into(), "off".into()],
        },
    ];

    let adapter = OmpAdapter;
    adapter
        .wire(&home, &paths, &ep, "openai/gpt-5.4:high")
        .expect("wire omp");

    let models_yaml: serde_yaml::Value = serde_yaml::from_str(
        &fs::read_to_string(OmpAdapter::models_path(&home)).expect("read models"),
    )
    .expect("parse models");
    let models = models_yaml["providers"]["pica"]["models"]
        .as_sequence()
        .expect("models seq");

    let gpt = models
        .iter()
        .find(|m| m["id"].as_str() == Some("openai/gpt-5.4"))
        .expect("gpt entry");
    let gpt_efforts: Vec<&str> = gpt["thinking"]["efforts"]
        .as_sequence()
        .expect("efforts")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(gpt_efforts, vec!["low", "medium", "high", "xhigh"]);

    let fallback = models
        .iter()
        .find(|m| m["id"].as_str() == Some("custom/only-none"))
        .expect("fallback entry");
    let fallback_efforts: Vec<&str> = fallback["thinking"]["efforts"]
        .as_sequence()
        .expect("fallback efforts")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(fallback_efforts, vec!["low", "medium", "high"]);
}



