use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::catalog::{is_non_chat_model_id, lookup_catalog_model};
use crate::types::{
    AppConfig, ModelInfo, ProviderConfig, ProviderKind, ProxyMode, RoutingStrategy, WireProtocol,
};

/// Static starter definition for a well-known LLM provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderPreset {
    pub id: String,
    pub name: String,
    /// Preset grouping: `"official"`, `"aggregator"`, `"local"`, or `"custom"`.
    #[serde(default)]
    pub category: String,
    pub kind: ProviderKind,
    pub protocol: WireProtocol,
    pub default_base_url: String,
    pub requires_api_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var_hint: Option<String>,
    pub models: Vec<ModelInfo>,
}

fn to_levels(levels: &[&str]) -> Vec<String> {
    levels.iter().map(|s| (*s).to_string()).collect()
}

#[allow(clippy::too_many_arguments)]
fn model(
    id: &str,
    display_name: &str,
    context_window: u64,
    max_output_tokens: u64,
    input_price_per_m: f64,
    output_price_per_m: f64,
    cached_input_price_per_m: f64,
    supports_reasoning: bool,
    supports_tools: bool,
) -> ModelInfo {
    ModelInfo {
        id: id.to_string(),
        display_name: display_name.to_string(),
        context_window,
        max_output_tokens,
        input_price_per_m,
        output_price_per_m,
        cached_input_price_per_m,
        cache_write_price_per_m: 0.0,
        supports_vision: false,
        supports_reasoning,
        supports_tools,
        reasoning_levels: if supports_reasoning {
            to_levels(&["low", "medium", "high"])
        } else {
            Vec::new()
        },
        enabled: true,
        upstream_id: None,
        user_modified: false,
    }
}

fn with_vision(mut info: ModelInfo) -> ModelInfo {
    info.supports_vision = true;
    info
}

fn with_reasoning_levels(mut info: ModelInfo, levels: &[&str]) -> ModelInfo {
    info.reasoning_levels = to_levels(levels);
    info
}

fn with_anthropic_cache_write(mut info: ModelInfo) -> ModelInfo {
    info.cache_write_price_per_m = info.input_price_per_m * 1.25;
    info
}

static BUILTIN_PRESETS: OnceLock<Vec<ProviderPreset>> = OnceLock::new();

/// Returns a cached static slice of all built-in provider presets (zero network calls, zero per-call allocation).
pub fn builtin_presets_ref() -> &'static [ProviderPreset] {
    BUILTIN_PRESETS.get_or_init(build_builtin_presets).as_slice()
}

/// Returns all built-in static provider presets (zero network calls).
pub fn builtin_presets() -> Vec<ProviderPreset> {
    builtin_presets_ref().to_vec()
}

fn build_builtin_presets() -> Vec<ProviderPreset> {
    vec![
        // ---- Official ----
        ProviderPreset {
            id: "anthropic".to_string(),
            name: "Anthropic".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::Anthropic,
            default_base_url: "https://api.anthropic.com".to_string(),
            requires_api_key: true,
            env_var_hint: Some("ANTHROPIC_API_KEY".to_string()),
            models: vec![
                with_reasoning_levels(
                    with_vision(with_anthropic_cache_write(model(
                        "claude-sonnet-4-20250514",
                        "Claude Sonnet 4",
                        200_000,
                        64_000,
                        3.0,
                        15.0,
                        0.3,
                        true,
                        true,
                    ))),
                    &["low", "medium", "high", "max"],
                ),
                with_reasoning_levels(
                    with_vision(with_anthropic_cache_write(model(
                        "claude-opus-4-20250514",
                        "Claude Opus 4",
                        200_000,
                        32_000,
                        15.0,
                        75.0,
                        1.5,
                        true,
                        true,
                    ))),
                    &["low", "medium", "high", "max"],
                ),
                with_vision(with_anthropic_cache_write(model(
                    "claude-3-5-haiku-20241022",
                    "Claude 3.5 Haiku",
                    200_000,
                    8_192,
                    0.8,
                    4.0,
                    0.08,
                    false,
                    true,
                ))),
            ],
        },
        ProviderPreset {
            id: "openai".to_string(),
            name: "OpenAI".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.openai.com/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("OPENAI_API_KEY".to_string()),
            models: vec![
                with_vision(model("gpt-4.1", "GPT-4.1", 1_047_576, 32_768, 2.0, 8.0, 0.5, false, true)),
                with_vision(model("gpt-4.1-mini", "GPT-4.1 Mini", 1_047_576, 32_768, 0.4, 1.6, 0.1, false, true)),
                with_vision(model("gpt-4o", "GPT-4o", 128_000, 16_384, 2.5, 10.0, 1.25, false, true)),
                with_vision(model("gpt-4o-mini", "GPT-4o Mini", 128_000, 16_384, 0.15, 0.6, 0.075, false, true)),
                with_reasoning_levels(
                    model("o3-mini", "o3-mini", 200_000, 100_000, 1.1, 4.4, 0.55, true, true),
                    &["low", "medium", "high", "xhigh"],
                ),
            ],
        },
        ProviderPreset {
            id: "gemini".to_string(),
            name: "Google Gemini".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::Gemini,
            default_base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            requires_api_key: true,
            env_var_hint: Some("GEMINI_API_KEY".to_string()),
            models: vec![
                with_reasoning_levels(
                    with_vision(model(
                        "gemini-2.5-pro",
                        "Gemini 2.5 Pro",
                        1_048_576,
                        65_536,
                        1.25,
                        10.0,
                        0.3125,
                        true,
                        true,
                    )),
                    &["low", "medium", "high", "xhigh"],
                ),
                with_reasoning_levels(
                    with_vision(model(
                        "gemini-2.5-flash",
                        "Gemini 2.5 Flash",
                        1_048_576,
                        65_536,
                        0.15,
                        0.6,
                        0.0375,
                        true,
                        true,
                    )),
                    &["low", "medium", "high", "xhigh"],
                ),
            ],
        },
        ProviderPreset {
            id: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.deepseek.com/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("DEEPSEEK_API_KEY".to_string()),
            models: vec![
                model("deepseek-chat", "DeepSeek Chat", 128_000, 8_192, 0.27, 1.1, 0.07, false, true),
                model("deepseek-reasoner", "DeepSeek Reasoner", 128_000, 64_000, 0.55, 2.19, 0.14, true, true),
            ],
        },
        ProviderPreset {
            id: "moonshot".to_string(),
            name: "Moonshot (Kimi)".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.moonshot.ai/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("MOONSHOT_API_KEY".to_string()),
            models: vec![
                with_vision(model("kimi-k2-0711-preview", "Kimi K2", 131_072, 16_384, 0.6, 2.5, 0.15, false, true)),
                model("moonshot-v1-128k", "Moonshot v1 128K", 128_000, 8_192, 0.84, 0.84, 0.0, false, true),
            ],
        },
        ProviderPreset {
            id: "zhipu".to_string(),
            name: "Zhipu AI (GLM)".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://open.bigmodel.cn/api/paas/v4".to_string(),
            requires_api_key: true,
            env_var_hint: Some("ZHIPU_API_KEY".to_string()),
            models: vec![
                model("glm-4.5", "GLM-4.5", 128_000, 16_384, 0.6, 2.2, 0.11, true, true),
                model("glm-4-plus", "GLM-4 Plus", 128_000, 4_096, 0.7, 0.7, 0.0, false, true),
            ],
        },
        ProviderPreset {
            id: "minimax".to_string(),
            name: "MiniMax".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.minimax.io/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("MINIMAX_API_KEY".to_string()),
            models: vec![
                model("MiniMax-M1", "MiniMax M1", 1_000_000, 40_000, 0.4, 2.2, 0.0, true, true),
                model("MiniMax-Text-01", "MiniMax Text 01", 1_000_000, 16_384, 0.2, 1.1, 0.0, false, true),
            ],
        },
        ProviderPreset {
            id: "qwen".to_string(),
            name: "Qwen (DashScope)".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("DASHSCOPE_API_KEY".to_string()),
            models: vec![
                model("qwen-max", "Qwen Max", 131_072, 8_192, 1.6, 6.4, 0.0, false, true),
                model("qwen-plus", "Qwen Plus", 131_072, 8_192, 0.4, 1.2, 0.0, false, true),
                model("qwen3-coder-plus", "Qwen3 Coder Plus", 1_048_576, 65_536, 1.0, 4.0, 0.0, false, true),
            ],
        },
        ProviderPreset {
            id: "volcengine".to_string(),
            name: "Volcengine Ark (火山方舟)".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://ark.cn-beijing.volces.com/api/v3".to_string(),
            requires_api_key: true,
            env_var_hint: Some("ARK_API_KEY".to_string()),
            models: vec![
                model("doubao-1-5-pro-32k-250115", "Doubao 1.5 Pro", 32_768, 8_192, 0.11, 0.28, 0.0, false, true),
                model("deepseek-r1-250120", "DeepSeek R1 (Ark)", 65_536, 16_384, 0.4, 1.6, 0.0, true, true),
            ],
        },
        ProviderPreset {
            id: "xai".to_string(),
            name: "xAI (Grok)".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.x.ai/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("XAI_API_KEY".to_string()),
            models: vec![
                with_vision(model("grok-3", "Grok 3", 131_072, 16_384, 3.0, 15.0, 0.75, false, true)),
                with_vision(model("grok-3-mini", "Grok 3 Mini", 131_072, 16_384, 0.3, 0.5, 0.075, true, true)),
            ],
        },
        ProviderPreset {
            id: "mistral".to_string(),
            name: "Mistral AI".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.mistral.ai/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("MISTRAL_API_KEY".to_string()),
            models: vec![
                model("mistral-large-latest", "Mistral Large", 131_072, 32_768, 2.0, 6.0, 0.0, false, true),
                model("codestral-latest", "Codestral", 262_144, 32_768, 0.3, 0.9, 0.0, false, true),
                model("mistral-small-latest", "Mistral Small", 131_072, 32_768, 0.1, 0.3, 0.0, false, true),
            ],
        },
        ProviderPreset {
            id: "groq".to_string(),
            name: "Groq".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.groq.com/openai/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("GROQ_API_KEY".to_string()),
            models: vec![
                model("llama-3.3-70b-versatile", "Llama 3.3 70B (Groq)", 131_072, 32_768, 0.59, 0.79, 0.0, false, true),
                model("deepseek-r1-distill-llama-70b", "DeepSeek R1 Distill 70B (Groq)", 131_072, 16_384, 0.75, 0.99, 0.0, true, true),
            ],
        },
        // ---- WorkBuddy plugin providers (models fetched dynamically via plugin `models.list`) ----
        ProviderPreset {
            id: "workbuddy".to_string(),
            name: "WorkBuddy".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::Plugin { plugin_id: "pica-workbuddy".to_string() },
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "http://plugin.local".to_string(),
            requires_api_key: false,
            env_var_hint: None,
            models: Vec::new(),
        },
        ProviderPreset {
            id: "workbuddy-ai".to_string(),
            name: "WorkBuddy AI".to_string(),
            category: "official".to_string(),
            kind: ProviderKind::Plugin { plugin_id: "pica-workbuddy".to_string() },
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "http://plugin.local".to_string(),
            requires_api_key: false,
            env_var_hint: None,
            models: Vec::new(),
        },
        // ---- Aggregators ----
        ProviderPreset {
            id: "tokencake".to_string(),
            name: "TokenCake".to_string(),
            category: "aggregator".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.tokenca.ke/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("TOKENCAKE_API_KEY".to_string()),
            models: Vec::new(),
        },
        ProviderPreset {
            id: "openrouter".to_string(),
            name: "OpenRouter".to_string(),
            category: "aggregator".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://openrouter.ai/api/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("OPENROUTER_API_KEY".to_string()),
            models: vec![
                with_reasoning_levels(
                    with_vision(with_anthropic_cache_write(model(
                        "anthropic/claude-sonnet-4",
                        "Claude Sonnet 4 (OR)",
                        200_000,
                        64_000,
                        3.0,
                        15.0,
                        0.3,
                        true,
                        true,
                    ))),
                    &["low", "medium", "high", "max"],
                ),
                with_vision(model("openai/gpt-4o", "GPT-4o (OR)", 128_000, 16_384, 2.5, 10.0, 1.25, false, true)),
                model("deepseek/deepseek-r1", "DeepSeek R1 (OR)", 128_000, 64_000, 0.55, 2.19, 0.14, true, true),
            ],
        },
        ProviderPreset {
            id: "siliconflow".to_string(),
            name: "SiliconFlow".to_string(),
            category: "aggregator".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.siliconflow.cn/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("SILICONFLOW_API_KEY".to_string()),
            models: vec![
                model("deepseek-ai/DeepSeek-V3", "DeepSeek V3 (SiliconFlow)", 131_072, 16_384, 0.27, 1.1, 0.0, false, true),
                model("Qwen/Qwen3-235B-A22B", "Qwen3 235B (SiliconFlow)", 131_072, 16_384, 0.2, 0.6, 0.0, true, true),
            ],
        },
        ProviderPreset {
            id: "together".to_string(),
            name: "Together AI".to_string(),
            category: "aggregator".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.together.xyz/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("TOGETHER_API_KEY".to_string()),
            models: vec![
                model("meta-llama/Llama-3.3-70B-Instruct-Turbo", "Llama 3.3 70B Turbo (Together)", 131_072, 8_192, 0.88, 0.88, 0.0, false, true),
                model("deepseek-ai/DeepSeek-R1", "DeepSeek R1 (Together)", 131_072, 65_536, 3.0, 7.0, 0.0, true, true),
            ],
        },
        ProviderPreset {
            id: "fireworks".to_string(),
            name: "Fireworks AI".to_string(),
            category: "aggregator".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "https://api.fireworks.ai/inference/v1".to_string(),
            requires_api_key: true,
            env_var_hint: Some("FIREWORKS_API_KEY".to_string()),
            models: vec![
                model("accounts/fireworks/models/deepseek-v3", "DeepSeek V3 (Fireworks)", 131_072, 16_384, 0.9, 0.9, 0.0, false, true),
                model("accounts/fireworks/models/llama-v3p3-70b-instruct", "Llama 3.3 70B (Fireworks)", 131_072, 8_192, 0.9, 0.9, 0.0, false, true),
            ],
        },
        // ---- Local ----
        ProviderPreset {
            id: "ollama".to_string(),
            name: "Ollama (Local)".to_string(),
            category: "local".to_string(),
            kind: ProviderKind::Local,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "http://127.0.0.1:11434/v1".to_string(),
            requires_api_key: false,
            env_var_hint: None,
            models: vec![
                model("llama3.2", "Llama 3.2", 131_072, 8_192, 0.0, 0.0, 0.0, false, true),
                model("qwen2.5-coder:14b", "Qwen 2.5 Coder 14B", 32_768, 8_192, 0.0, 0.0, 0.0, false, true),
            ],
        },
        ProviderPreset {
            id: "lmstudio".to_string(),
            name: "LM Studio (Local)".to_string(),
            category: "local".to_string(),
            kind: ProviderKind::Local,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "http://127.0.0.1:1234/v1".to_string(),
            requires_api_key: false,
            env_var_hint: None,
            models: vec![model(
                "local-model",
                "Local Model",
                32_768,
                8_192,
                0.0,
                0.0,
                0.0,
                false,
                true,
            )],
        },
        // ---- Custom ----
        ProviderPreset {
            id: "openai-compat".to_string(),
            name: "OpenAI-Compatible".to_string(),
            category: "custom".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::OpenAiChat,
            default_base_url: "http://127.0.0.1:8000/v1".to_string(),
            requires_api_key: true,
            env_var_hint: None,
            models: Vec::new(),
        },
        ProviderPreset {
            id: "anthropic-compat".to_string(),
            name: "Anthropic-Compatible".to_string(),
            category: "custom".to_string(),
            kind: ProviderKind::ApiKey,
            protocol: WireProtocol::Anthropic,
            default_base_url: "http://127.0.0.1:8000".to_string(),
            requires_api_key: true,
            env_var_hint: None,
            models: Vec::new(),
        },
    ]
}

fn find_preset_ref(id: &str) -> Option<&'static ProviderPreset> {
    let needle = id.trim();
    builtin_presets_ref()
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(needle))
}

/// Finds a built-in preset by case-insensitive id.
pub fn find_preset(id: &str) -> Option<ProviderPreset> {
    find_preset_ref(id).cloned()
}

/// Builds a `ProviderConfig` from a built-in preset with optional id/base_url overrides.
pub fn provider_from_preset(
    preset_id: &str,
    custom_id: Option<String>,
    custom_base_url: Option<String>,
    key_refs: Vec<String>,
) -> Option<ProviderConfig> {
    let preset = find_preset(preset_id)?;
    Some(ProviderConfig {
        id: custom_id.unwrap_or(preset.id),
        name: preset.name,
        kind: preset.kind,
        protocol: preset.protocol,
        base_url: custom_base_url.unwrap_or(preset.default_base_url),
        models: preset.models,
        key_refs,
        keys: Vec::new(),
        enabled: true,
        proxy: None,
        proxy_mode: ProxyMode::Inherit,
        key_strategy: RoutingStrategy::Order,
        timeout_secs: None,
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
        icon_url: None,
    })
}

/// Estimates request cost in USD from model per-million-token pricing.
///
/// `input_tokens` is billed at `input_price_per_m`, `output_tokens` at `output_price_per_m`,
/// `cache_read_tokens` at `cached_input_price_per_m`, and `cache_write_tokens` at
/// `cache_write_price_per_m`.
pub fn estimate_cost_usd(
    model: &ModelInfo,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
) -> f64 {
    let input_cost = (input_tokens as f64 / 1_000_000.0) * model.input_price_per_m.max(0.0);
    let output_cost = (output_tokens as f64 / 1_000_000.0) * model.output_price_per_m.max(0.0);
    let cache_read_cost =
        (cache_read_tokens as f64 / 1_000_000.0) * model.cached_input_price_per_m.max(0.0);
    let cache_write_cost =
        (cache_write_tokens as f64 / 1_000_000.0) * model.cache_write_price_per_m.max(0.0);
    input_cost + output_cost + cache_read_cost + cache_write_cost
}

/// Looks up `ModelInfo` first in the configured provider, falling back to static presets
/// and then `infer_model_defaults` (which checks the offline model catalog and family defaults).
pub fn lookup_model_info(config: &AppConfig, provider_id: &str, model_id: &str) -> Option<ModelInfo> {
    if let Some(provider) = config.find_provider(provider_id) {
        if let Some(found) = provider.models.iter().find(|m| m.id == model_id) {
            return Some(found.clone());
        }
    }
    if let Some(preset) = find_preset_ref(provider_id) {
        if let Some(found) = preset.models.iter().find(|m| m.id == model_id) {
            return Some(found.clone());
        }
    }
    infer_model_defaults(model_id)
}

fn family_model(
    id: &str,
    context_window: u64,
    max_output_tokens: u64,
    supports_vision: bool,
    supports_reasoning: bool,
    supports_tools: bool,
    reasoning_levels: &[&str],
) -> ModelInfo {
    ModelInfo {
        id: id.to_string(),
        display_name: id.to_string(),
        context_window,
        max_output_tokens,
        input_price_per_m: 0.0,
        output_price_per_m: 0.0,
        cached_input_price_per_m: 0.0,
        cache_write_price_per_m: 0.0,
        supports_vision,
        supports_reasoning,
        supports_tools,
        reasoning_levels: if supports_reasoning {
            to_levels(reasoning_levels)
        } else {
            Vec::new()
        },
        enabled: true,
        upstream_id: None,
        user_modified: false,
    }
}

/// Infers sensible default metadata (`ModelInfo`) for a model identifier using built-in presets
/// (exact or vendor-stripped match), the embedded offline model catalog, and known model-family
/// heuristics.
///
/// Returns `None` immediately for obvious non-chat models (ASR/TTS/embeddings/rerankers/image/video).
/// Strips optional vendor prefixes (e.g. `DeepSeek/DeepSeek-V4.1-Flash` -> `deepseek-v4.1-flash`,
/// `openai/gpt-4.1` -> `gpt-4.1`) before matching.
pub fn infer_model_defaults(model_id: &str) -> Option<ModelInfo> {
    let trimmed = model_id.trim();
    if trimmed.is_empty() || is_non_chat_model_id(trimmed) {
        return None;
    }

    let bare = trimmed.rsplit('/').next().unwrap_or(trimmed).trim();
    if bare.is_empty() {
        return None;
    }
    let bare_lower = bare.to_ascii_lowercase();

    // 1. Exact case-insensitive match against any built-in preset model.
    // Plugin-provider presets carry site-specific upstream aliases (for example
    // WorkBuddy's deepseek-v4.1-flash) and must not override generic catalog
    // defaults or pricing during model inference.
    let presets = builtin_presets_ref();
    for preset in presets {
        if matches!(preset.kind, ProviderKind::Plugin { .. }) {
            continue;
        }
        if let Some(found) = preset
            .models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(trimmed))
        {
            let mut matched = found.clone();
            matched.id = trimmed.to_string();
            return Some(matched);
        }
    }

    // 2. Vendor-stripped case-insensitive match against built-in preset models.
    for preset in presets {
        if matches!(preset.kind, ProviderKind::Plugin { .. }) {
            continue;
        }
        if let Some(found) = preset.models.iter().find(|m| {
            m.id.rsplit('/')
                .next()
                .unwrap_or(&m.id)
                .eq_ignore_ascii_case(&bare_lower)
        }) {
            let mut matched = found.clone();
            matched.id = trimmed.to_string();
            return Some(matched);
        }
    }

    // 3. Offline embedded model catalog lookup.
    if let Some(matched) = lookup_catalog_model(trimmed) {
        return Some(matched);
    }

    // 4. Known model-family rules.
    if bare_lower.starts_with("gemini-4")
        || bare_lower.starts_with("gemini-3")
        || bare_lower.starts_with("gemini-2.5")
        || bare_lower.starts_with("gemini-2.0")
    {
        let supports_reasoning = bare_lower.starts_with("gemini-2.5")
            || bare_lower.starts_with("gemini-3")
            || bare_lower.starts_with("gemini-4")
            || bare_lower.contains("thinking")
            || bare_lower.contains("neon")
            || bare_lower.contains("hydrogen")
            || bare_lower.contains("carbon")
            || bare_lower.contains("helium");
        return Some(family_model(
            trimmed,
            1_048_576,
            65_536,
            true,
            supports_reasoning,
            true,
            &["low", "medium", "high", "xhigh"],
        ));
    }

    if bare_lower.starts_with("claude-") {
        let context_window = if bare_lower.contains("-1m") {
            1_000_000
        } else {
            200_000
        };
        let is_3_5 = bare_lower.contains("3-5") || bare_lower.contains("3.5");
        let max_output_tokens = if is_3_5 { 8_192 } else { 64_000 };
        let supports_reasoning = !(is_3_5 || bare_lower.contains("haiku-3"));
        return Some(family_model(
            trimmed,
            context_window,
            max_output_tokens,
            true,
            supports_reasoning,
            true,
            &["low", "medium", "high", "max"],
        ));
    }

    if bare_lower.starts_with("gpt-6")
        || bare_lower.starts_with("gpt-5")
        || bare_lower.starts_with("o3")
        || bare_lower.starts_with("o4")
        || bare_lower.starts_with("codex")
    {
        let context_window = if bare_lower.starts_with("gpt-6") {
            1_050_000
        } else if bare_lower.starts_with("gpt-5") {
            400_000
        } else {
            200_000
        };
        let max_output_tokens = if bare_lower.starts_with("o3") || bare_lower.starts_with("o4") {
            100_000
        } else {
            128_000
        };
        return Some(family_model(
            trimmed,
            context_window,
            max_output_tokens,
            true,
            true,
            true,
            &["low", "medium", "high", "xhigh"],
        ));
    }

    if bare_lower.starts_with("gpt-4.1") {
        return Some(family_model(
            trimmed,
            1_047_576,
            32_768,
            true,
            false,
            true,
            &[],
        ));
    }

    if bare_lower.starts_with("gpt-4o") {
        return Some(family_model(
            trimmed,
            128_000,
            16_384,
            true,
            false,
            true,
            &[],
        ));
    }

    if bare_lower.starts_with("deepseek-") {
        let is_high_output = bare_lower.contains("r1")
            || bare_lower.contains("reasoner")
            || bare_lower.contains("v3.2")
            || bare_lower.contains("v4");
        let supports_reasoning = is_high_output || bare_lower.contains("thinking");
        let max_output_tokens = if is_high_output { 65_536 } else { 8_192 };
        return Some(family_model(
            trimmed,
            131_072,
            max_output_tokens,
            false,
            supports_reasoning,
            true,
            &["low", "medium", "high"],
        ));
    }

    if bare_lower.starts_with("qwen4")
        || bare_lower.starts_with("qwen-4")
        || bare_lower.starts_with("qwen3")
        || bare_lower.starts_with("qwen-3")
        || bare_lower.starts_with("qwq")
    {
        let is_qwen4 = bare_lower.starts_with("qwen4") || bare_lower.starts_with("qwen-4");
        let context_window = if is_qwen4
            || bare_lower.contains("qwen3-coder")
            || bare_lower.contains("qwen-3-coder")
        {
            262_144
        } else {
            131_072
        };
        let max_output_tokens = if is_qwen4 { 65_536 } else { 32_768 };
        let supports_vision = bare_lower.contains("-vl") || bare_lower.contains("omni") || is_qwen4;
        let supports_reasoning = bare_lower.starts_with("qwq")
            || bare_lower.starts_with("qwen3")
            || bare_lower.starts_with("qwen-3")
            || is_qwen4
            || bare_lower.contains("thinking");
        return Some(family_model(
            trimmed,
            context_window,
            max_output_tokens,
            supports_vision,
            supports_reasoning,
            true,
            &["low", "medium", "high"],
        ));
    }

    if bare_lower.starts_with("glm-4.5") || bare_lower.starts_with("glm-5") {
        let is_glm5 = bare_lower.starts_with("glm-5");
        let max_output_tokens = if is_glm5 { 65_536 } else { 32_768 };
        let supports_vision =
            bare_lower.ends_with('v') || bare_lower.contains("-v-") || bare_lower.contains("vision");
        return Some(family_model(
            trimmed,
            200_000,
            max_output_tokens,
            supports_vision,
            true,
            true,
            &["low", "medium", "high"],
        ));
    }

    if bare_lower.starts_with("kimi-") {
        let is_k3 = bare_lower.starts_with("kimi-k3");
        let context_window = if is_k3 { 1_048_576 } else { 256_000 };
        let max_output_tokens = if is_k3 { 131_072 } else { 32_768 };
        let supports_reasoning = is_k3
            || bare_lower.contains("thinking")
            || bare_lower.contains("k2.5")
            || bare_lower.contains("k2.6")
            || bare_lower.contains("k2.7");
        return Some(family_model(
            trimmed,
            context_window,
            max_output_tokens,
            true,
            supports_reasoning,
            true,
            &["low", "medium", "high"],
        ));
    }

    if bare_lower.starts_with("minimax-m") || bare_lower.starts_with("minimax-h") {
        let is_next_gen =
            bare_lower.starts_with("minimax-m3") || bare_lower.starts_with("minimax-h");
        let context_window = if is_next_gen { 1_000_000 } else { 200_000 };
        let max_output_tokens = if is_next_gen { 131_072 } else { 32_768 };
        return Some(family_model(
            trimmed,
            context_window,
            max_output_tokens,
            is_next_gen,
            true,
            true,
            &["low", "medium", "high"],
        ));
    }

    if bare_lower.starts_with("grok-3") || bare_lower.starts_with("grok-4") {
        let is_grok4 = bare_lower.starts_with("grok-4");
        let context_window = if is_grok4 { 256_000 } else { 200_000 };
        let max_output_tokens = if is_grok4 { 65_536 } else { 32_768 };
        let supports_reasoning = is_grok4
            || bare_lower.contains("mini")
            || bare_lower.contains("reasoning")
            || bare_lower.contains("thinking");
        return Some(family_model(
            trimmed,
            context_window,
            max_output_tokens,
            true,
            supports_reasoning,
            true,
            &["low", "medium", "high"],
        ));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtin_presets_with_categories_present() {
        let presets = builtin_presets();
        let expected = [
            ("anthropic", "official"),
            ("openai", "official"),
            ("gemini", "official"),
            ("deepseek", "official"),
            ("moonshot", "official"),
            ("zhipu", "official"),
            ("minimax", "official"),
            ("qwen", "official"),
            ("volcengine", "official"),
            ("xai", "official"),
            ("mistral", "official"),
            ("groq", "official"),
            ("workbuddy", "official"),
            ("workbuddy-ai", "official"),
            ("openrouter", "aggregator"),
            ("tokencake", "aggregator"),
            ("siliconflow", "aggregator"),
            ("together", "aggregator"),
            ("fireworks", "aggregator"),
            ("ollama", "local"),
            ("lmstudio", "local"),
            ("openai-compat", "custom"),
            ("anthropic-compat", "custom"),
        ];
        for (id, category) in expected {
            let preset = find_preset(id)
                .unwrap_or_else(|| panic!("expected built-in preset '{id}' to exist"));
            assert_eq!(preset.category, category, "wrong category for '{id}'");
        }
        assert_eq!(presets.len(), expected.len());

        let workbuddy = find_preset("workbuddy").expect("workbuddy preset");
        assert_eq!(
            workbuddy.kind,
            ProviderKind::Plugin { plugin_id: "pica-workbuddy".to_string() }
        );
        assert!(workbuddy.models.is_empty());
        let workbuddy_ai = find_preset("workbuddy-ai").expect("workbuddy-ai preset");
        assert_eq!(
            workbuddy_ai.kind,
            ProviderKind::Plugin { plugin_id: "pica-workbuddy".to_string() }
        );
        assert!(workbuddy_ai.models.is_empty());
    }

    #[test]
    fn builtin_presets_ref_is_cached_in_once_lock() {
        let first = builtin_presets_ref();
        let second = builtin_presets_ref();
        assert!(std::ptr::eq(first.as_ptr(), second.as_ptr()));
        assert_eq!(first.len(), second.len());
        assert_eq!(builtin_presets().len(), first.len());
    }

    #[test]
    fn cost_estimation_accuracy() {
        let anthropic = find_preset("anthropic").expect("anthropic preset");
        let sonnet = anthropic
            .models
            .iter()
            .find(|m| m.id == "claude-sonnet-4-20250514")
            .expect("sonnet");

        // 1M input ($3) + 500k output ($7.5) + 1M cached input ($0.3) + 0 cache write = $10.80
        let cost = estimate_cost_usd(sonnet, 1_000_000, 500_000, 1_000_000, 0);
        assert!((cost - 10.80).abs() < 1e-9);

        // Local models have zero cost.
        let ollama = find_preset("ollama").expect("ollama");
        let llama = &ollama.models[0];
        assert_eq!(estimate_cost_usd(llama, 100_000, 50_000, 0, 50_000), 0.0);
    }

    #[test]
    fn anthropic_cache_write_cost_estimation() {
        let anthropic = find_preset("anthropic").expect("anthropic preset");
        let sonnet = anthropic
            .models
            .iter()
            .find(|m| m.id == "claude-sonnet-4-20250514")
            .expect("sonnet");
        let opus = anthropic
            .models
            .iter()
            .find(|m| m.id == "claude-opus-4-20250514")
            .expect("opus");
        let haiku = anthropic
            .models
            .iter()
            .find(|m| m.id == "claude-3-5-haiku-20241022")
            .expect("haiku");

        assert!((sonnet.cache_write_price_per_m - 3.75).abs() < 1e-9);
        assert!((opus.cache_write_price_per_m - 18.75).abs() < 1e-9);
        assert!((haiku.cache_write_price_per_m - 1.0).abs() < 1e-9);

        // 1M input ($3.00) + 500k output ($7.50) + 1M cache read ($0.30) + 2M cache write ($7.50) = $18.30
        let sonnet_cost = estimate_cost_usd(sonnet, 1_000_000, 500_000, 1_000_000, 2_000_000);
        assert!((sonnet_cost - 18.30).abs() < 1e-9);

        // 1M cache write alone on Opus 4 = $18.75.
        let opus_cw = estimate_cost_usd(opus, 0, 0, 0, 1_000_000);
        assert!((opus_cw - 18.75).abs() < 1e-9);

        // Non-Anthropic presets default cache_write_price_per_m to 0.0.
        let openai = find_preset("openai").expect("openai");
        let gpt4o = openai
            .models
            .iter()
            .find(|m| m.id == "gpt-4o")
            .expect("gpt-4o");
        assert_eq!(gpt4o.cache_write_price_per_m, 0.0);
        assert_eq!(estimate_cost_usd(gpt4o, 0, 0, 0, 1_000_000), 0.0);
    }

    #[test]
    fn provider_from_preset_builds_clean_config() {
        let cfg = provider_from_preset(
            "openai",
            Some("openai-work".into()),
            None,
            vec!["provider:openai-work:default".into()],
        )
        .expect("preset");
        assert_eq!(cfg.id, "openai-work");
        assert_eq!(cfg.protocol, WireProtocol::OpenAiChat);
        assert_eq!(cfg.base_url, "https://api.openai.com/v1");
        assert_eq!(cfg.key_refs, vec!["provider:openai-work:default"]);
    }

    #[test]
    fn lookup_model_info_prefers_config_over_preset() {
        let mut cfg = AppConfig::default();
        // Preset fallback works even before provider is added.
        let fallback = lookup_model_info(&cfg, "openai", "gpt-4o").expect("preset fallback");
        assert!((fallback.input_price_per_m - 2.5).abs() < 1e-9);

        // Configured provider pricing takes precedence.
        let mut prov = provider_from_preset("openai", None, None, vec![]).expect("preset");
        prov.models[0].input_price_per_m = 99.0;
        let custom_model_id = prov.models[0].id.clone();
        cfg.upsert_provider(prov);

        let found = lookup_model_info(&cfg, "openai", &custom_model_id).expect("custom");
        assert!((found.input_price_per_m - 99.0).abs() < 1e-9);
    }

    #[test]
    fn infer_model_defaults_handles_known_families_and_vendor_prefixes() {
        let ds = infer_model_defaults("DeepSeek/DeepSeek-V4.1-Flash").expect("deepseek v4");
        assert_eq!(ds.id, "DeepSeek/DeepSeek-V4.1-Flash");
        assert_eq!(ds.context_window, 1_000_000);
        assert_eq!(ds.max_output_tokens, 384_000);
        assert!(ds.input_price_per_m > 0.0 && ds.output_price_per_m > 0.0);
        assert!(ds.supports_vision);
        assert!(ds.supports_reasoning);
        assert!(ds.supports_tools);
        assert_eq!(ds.reasoning_levels, vec!["low", "high", "max"]);

        let gem = infer_model_defaults("Google/Gemini-4-Neon").expect("gemini 4 neon");
        assert_eq!(gem.id, "Google/Gemini-4-Neon");
        assert_eq!(gem.context_window, 1_048_576);
        assert_eq!(gem.max_output_tokens, 65_536);
        assert!(gem.input_price_per_m > 0.0 && gem.output_price_per_m > 0.0);
        assert!(gem.supports_vision);
        assert!(gem.supports_reasoning);
        assert!(gem.supports_tools);
        assert_eq!(gem.reasoning_levels, vec!["low", "medium", "high", "xhigh"]);

        let claude = infer_model_defaults("Anthropic/Claude-Fable-5.2").expect("claude fable 5.2");
        assert_eq!(claude.id, "Anthropic/Claude-Fable-5.2");
        assert_eq!(claude.context_window, 1_000_000);
        assert_eq!(claude.max_output_tokens, 128_000);
        assert!(claude.input_price_per_m > 0.0 && claude.output_price_per_m > 0.0);
        assert!(claude.supports_vision);
        assert!(claude.supports_reasoning);
        assert!(claude.supports_tools);
        assert_eq!(
            claude.reasoning_levels,
            vec!["low", "medium", "high", "xhigh", "max"]
        );

        let kimi = infer_model_defaults("moonshotai/kimi-k3.1-pro").expect("kimi k3.1 pro");
        assert_eq!(kimi.context_window, 1_048_576);
        assert!(kimi.input_price_per_m > 0.0 && kimi.output_price_per_m > 0.0);
        assert!(kimi.supports_vision);
        assert!(kimi.supports_reasoning);

        let glm = infer_model_defaults("z-ai/glm-5.3").expect("glm 5.3");
        assert_eq!(glm.context_window, 1_000_000);
        assert_eq!(glm.max_output_tokens, 131_072);
        assert!(glm.input_price_per_m > 0.0 && glm.output_price_per_m > 0.0);
        assert!(!glm.supports_vision);
        assert!(glm.supports_reasoning);

        let gpt6 = infer_model_defaults("OpenAI/GPT-6-Astra").expect("gpt 6 astra");
        assert_eq!(gpt6.context_window, 1_050_000);
        assert_eq!(gpt6.max_output_tokens, 128_000);
        assert!(gpt6.input_price_per_m > 0.0 && gpt6.output_price_per_m > 0.0);
        assert!(gpt6.supports_vision);
        assert!(gpt6.supports_reasoning);
        assert_eq!(
            gpt6.reasoning_levels,
            vec!["low", "medium", "high", "xhigh", "max"]
        );

        let qwen38 = infer_model_defaults("Qwen/Qwen3.8-Max").expect("qwen3.8 max");
        assert_eq!(qwen38.context_window, 1_000_000);
        assert_eq!(qwen38.max_output_tokens, 131_072);
        assert!(qwen38.input_price_per_m > 0.0 && qwen38.output_price_per_m > 0.0);
        assert!(qwen38.supports_vision);
        assert!(qwen38.supports_reasoning);

        let claude_1m = infer_model_defaults("anthropic/claude-sonnet-4-5-1m").expect("claude 1m");
        assert_eq!(claude_1m.context_window, 1_000_000);
        assert_eq!(claude_1m.max_output_tokens, 64_000);
        assert!(claude_1m.supports_vision);
        assert!(claude_1m.supports_reasoning);

        let qwen = infer_model_defaults("Qwen/Qwen4-35B-A3B").expect("qwen4");
        assert_eq!(qwen.id, "Qwen/Qwen4-35B-A3B");
        assert_eq!(qwen.context_window, 262_144);
        assert_eq!(qwen.max_output_tokens, 65_536);
        assert!(qwen.supports_vision);
        assert!(qwen.supports_reasoning);
        assert!(qwen.supports_tools);
        assert_eq!(qwen.reasoning_levels, vec!["low", "medium", "high"]);

        // Non-chat models must NOT be misclassified as reasoning/chat models.
        assert!(infer_model_defaults("qwen3-asr-flash").is_none());
        assert!(infer_model_defaults("Qwen/Qwen3-VL-Embedding-8B").is_none());

        // Family fallback for future non-catalog models (`gpt-6*`, `kimi-k3*`, `minimax-h*`).
        let gpt6_custom = infer_model_defaults("openai/gpt-6-future-preview").expect("gpt-6 family");
        assert_eq!(gpt6_custom.context_window, 1_050_000);
        assert!(gpt6_custom.supports_reasoning);

        let kimi_custom = infer_model_defaults("moonshotai/kimi-k3-ultra-custom").expect("kimi-k3 family");
        assert_eq!(kimi_custom.context_window, 1_048_576);
        assert!(kimi_custom.supports_reasoning);

        let minimax_h = infer_model_defaults("minimax/MiniMax-H1").expect("minimax-h family");
        assert_eq!(minimax_h.context_window, 1_000_000);
        assert!(minimax_h.supports_vision);
        assert!(minimax_h.supports_reasoning);

        // Vendor-stripped preset match inherits full pricing and metadata.
        let gpt41 = infer_model_defaults("openai/gpt-4.1").expect("openai/gpt-4.1");
        assert_eq!(gpt41.id, "openai/gpt-4.1");
        assert_eq!(gpt41.context_window, 1_047_576);
        assert_eq!(gpt41.max_output_tokens, 32_768);
        assert!(gpt41.supports_vision);
        assert!(!gpt41.supports_reasoning);
        assert!(gpt41.supports_tools);
        assert!((gpt41.input_price_per_m - 2.0).abs() < 1e-9);
        assert!((gpt41.output_price_per_m - 8.0).abs() < 1e-9);

        let ds_reasoner =
            infer_model_defaults("deepseek/deepseek-reasoner").expect("deepseek reasoner preset");
        assert!(ds_reasoner.supports_reasoning);
        assert!((ds_reasoner.input_price_per_m - 0.55).abs() < 1e-9);

        let gem_pro = infer_model_defaults("google/gemini-2.5-pro").expect("gemini 2.5 pro preset");
        assert_eq!(gem_pro.context_window, 1_048_576);
        assert!(gem_pro.supports_vision);
        assert!(gem_pro.supports_reasoning);
        assert!((gem_pro.input_price_per_m - 1.25).abs() < 1e-9);

        // Additional family checks.
        let gpt5 = infer_model_defaults("openai/gpt-5").expect("gpt-5");
        assert_eq!(gpt5.context_window, 400_000);
        assert_eq!(gpt5.max_output_tokens, 128_000);
        assert!(gpt5.supports_vision);
        assert!(gpt5.supports_reasoning);

        let grok4 = infer_model_defaults("x-ai/grok-4").expect("grok-4");
        assert_eq!(grok4.context_window, 256_000);
        assert_eq!(grok4.max_output_tokens, 65_536);
        assert!(grok4.supports_vision);
        assert!(grok4.supports_reasoning);

        // lookup_model_info falls back to offline catalog pricing for unconfigured models.
        let empty_cfg = AppConfig::default();
        let catalog_fallback =
            lookup_model_info(&empty_cfg, "custom-relay", "deepseek/deepseek-v4.1-flash")
                .expect("catalog fallback via lookup_model_info");
        assert!(catalog_fallback.input_price_per_m > 0.0);
        assert_eq!(catalog_fallback.context_window, 1_000_000);

        assert!(infer_model_defaults("totally-unknown-custom-model").is_none());
        assert!(infer_model_defaults("   ").is_none());
    }
}
