use clap::{Args, Parser, Subcommand, ValueEnum};
use pica_core::{RedactMode, RoutingStrategy, StickyMode};

#[derive(Debug, Parser)]
#[command(
    name = "pica",
    version,
    about = "Local LLM gateway, privacy firewall, and coding-agent router",
    disable_help_subcommand = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Start the local HTTP/SSE gateway and management API server
    Serve(ServeArgs),
    /// Open the embedded Web Console (starts the gateway if not already healthy)
    Web(WebArgs),
    /// Inspect running daemon status, counts, LAN exposure, and 24h usage
    Status(StatusArgs),
    /// Explicitly reload configuration on the running daemon
    Reload(ReloadArgs),
    /// Manage upstream LLM providers
    Provider {
        #[command(subcommand)]
        command: ProviderCommand,
    },
    /// Manage smart routing groups
    Group {
        #[command(subcommand)]
        command: GroupCommand,
    },
    /// Discover, wire, and disconnect coding agents
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Run or inspect environment variables for Antigravity CLI (agy)
    Agy {
        #[command(subcommand)]
        command: AgyCommand,
    },
    /// Manage saved agent wiring profiles
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    /// Configure and test outbound privacy redaction
    Redact {
        #[command(subcommand)]
        command: RedactCommand,
    },
    /// Inspect local usage, token counts, and costs
    Usage(UsageArgs),
    /// Inspect recorded provider quota windows and routing cooldowns
    Quota,
    /// Inspect live quota, plan, and balance cards for configured providers
    Quotas(QuotasArgs),
    /// Manage local admin and scoped client API keys
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
    /// Manage checksum-verified out-of-process provider plugins
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
    /// Export or import redacted configuration backups
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Run local security, configuration, health, and agent diagnostics
    Doctor,
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Listener host override (default: config.json gateway.host)
    #[arg(long)]
    pub host: Option<String>,
    /// Listener port override (default: config.json gateway.port)
    #[arg(long)]
    pub port: Option<u16>,
}

#[derive(Debug, Args)]
pub struct WebArgs {
    /// Listener host override (default: config.json gateway.host)
    #[arg(long)]
    pub host: Option<String>,
    /// Listener port override (default: config.json gateway.port)
    #[arg(long)]
    pub port: Option<u16>,
    /// Do not attempt to open the URL in a browser
    #[arg(long)]
    pub no_open: bool,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Listener host override (default: config.json gateway.host)
    #[arg(long)]
    pub host: Option<String>,
    /// Listener port override (default: config.json gateway.port)
    #[arg(long)]
    pub port: Option<u16>,
}

#[derive(Debug, Args)]
pub struct ReloadArgs {
    /// Listener host override (default: config.json gateway.host)
    #[arg(long)]
    pub host: Option<String>,
    /// Listener port override (default: config.json gateway.port)
    #[arg(long)]
    pub port: Option<u16>,
}

#[derive(Debug, Subcommand)]
pub enum ProviderCommand {
    /// List built-in starter provider presets
    Presets,
    /// List configured providers
    Ls,
    /// Add or update a provider from a preset or custom id
    Add(ProviderAddArgs),
    /// Remove a configured provider and delete its stored secret refs
    Rm {
        /// Provider id
        id: String,
    },
    /// Probe upstream reachability for a configured provider
    Test {
        /// Provider id
        id: String,
        /// Optional logical key_ref to test (defaults to first enabled key)
        #[arg(long)]
        key_ref: Option<String>,
    },
    /// Fetch live models from a provider's upstream API and merge them into config.json
    FetchModels {
        /// Provider id
        id: String,
    },
    /// Manage individual API keys for a provider
    Key {
        #[command(subcommand)]
        command: ProviderKeyCommand,
    },
    /// Configure proxy mode for a specific provider key
    KeyProxy(ProviderKeyProxyArgs),
    /// Enable or disable a specific provider key
    KeyToggle(ProviderKeyToggleArgs),
}

#[derive(Debug, Subcommand)]
pub enum ProviderKeyCommand {
    /// List configured key entries for a provider
    Ls {
        /// Provider id
        provider_id: String,
    },
    /// Add a key entry and optionally store its API key secret
    Add(ProviderKeyAddArgs),
    /// Remove a key entry and delete its stored secret
    Rm {
        /// Provider id
        provider_id: String,
        /// Logical key_ref (e.g. provider:openai:default or provider:openai:k2)
        key_ref: String,
    },
}

#[derive(Debug, Args)]
pub struct ProviderKeyAddArgs {
    /// Provider id
    pub provider_id: String,
    /// Logical key_ref (defaults to provider:<id>:k_<id>)
    #[arg(long)]
    pub key_ref: Option<String>,
    /// Raw API key (stored only in SecretStore, never written to config.json)
    #[arg(long, conflicts_with = "api_key_env")]
    pub api_key: Option<String>,
    /// Read raw API key from the named environment variable
    #[arg(long, conflicts_with = "api_key")]
    pub api_key_env: Option<String>,
    /// Display label for this key
    #[arg(long)]
    pub label: Option<String>,
    /// Routing weight for this key (default: 1)
    #[arg(long)]
    pub weight: Option<u32>,
    /// Optional per-key max requests-per-minute limit
    #[arg(long)]
    pub max_rpm: Option<u32>,
    /// Optional per-key cooldown duration in seconds
    #[arg(long)]
    pub cooldown_secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProxyModeArg {
    Inherit,
    Direct,
    Custom,
}

#[derive(Debug, Args)]
pub struct ProviderAddArgs {
    /// Built-in preset id (e.g. openai, anthropic, gemini, ollama) or custom provider id
    pub preset_or_id: String,
    /// Raw API key (stored only in SecretStore, never written to config.json)
    #[arg(long, conflicts_with = "key_stdin")]
    pub key: Option<String>,
    /// Read the raw API key from stdin
    #[arg(long, conflicts_with = "key")]
    pub key_stdin: bool,
    /// Override upstream base URL
    #[arg(long)]
    pub base_url: Option<String>,
    /// Override wire protocol (openai_chat, openai_responses, anthropic, gemini)
    #[arg(long)]
    pub protocol: Option<String>,
    /// Override display name
    #[arg(long)]
    pub name: Option<String>,
    /// Outbound proxy mode for this provider (inherit, direct, custom)
    #[arg(long, value_enum)]
    pub proxy_mode: Option<ProxyModeArg>,
    /// Custom proxy URL (http://, https://, socks5://, socks5h://) when --proxy-mode custom
    #[arg(long)]
    pub proxy: Option<String>,
    /// Multi-key selection strategy (order, rotate, weighted, usage, smart, pace)
    #[arg(long, value_enum)]
    pub key_strategy: Option<StrategyArg>,
}

#[derive(Debug, Args)]
pub struct ProviderKeyProxyArgs {
    /// Provider id
    pub provider_id: String,
    /// Logical key_ref (e.g. provider:openai:default or provider:openai:k1)
    pub key_ref: String,
    /// Proxy mode for this key (inherit, direct, custom)
    #[arg(long, value_enum)]
    pub mode: ProxyModeArg,
    /// Custom proxy URL when --mode custom
    #[arg(long)]
    pub url: Option<String>,
}

#[derive(Debug, Args)]
pub struct ProviderKeyToggleArgs {
    /// Provider id
    pub provider_id: String,
    /// Logical key_ref (e.g. provider:openai:default or provider:openai:k1)
    pub key_ref: String,
    /// Whether the key is enabled (true or false)
    #[arg(long, action = clap::ArgAction::Set)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum StrategyArg {
    Order,
    Rotate,
    Weighted,
    Usage,
    Smart,
    Pace,
}

impl From<StrategyArg> for RoutingStrategy {
    fn from(value: StrategyArg) -> Self {
        match value {
            StrategyArg::Order => RoutingStrategy::Order,
            StrategyArg::Rotate => RoutingStrategy::Rotate,
            StrategyArg::Weighted => RoutingStrategy::Weighted,
            StrategyArg::Usage => RoutingStrategy::Usage,
            StrategyArg::Smart => RoutingStrategy::Smart,
            StrategyArg::Pace => RoutingStrategy::Pace,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum GroupCommand {
    /// List configured routing groups
    Ls,
    /// Add or update a routing group
    Add(GroupAddArgs),
    /// Remove a routing group
    Rm {
        /// Group id
        id: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum StickyModeArg {
    Auto,
    On,
    Off,
}

impl From<StickyModeArg> for StickyMode {
    fn from(value: StickyModeArg) -> Self {
        match value {
            StickyModeArg::Auto => StickyMode::Auto,
            StickyModeArg::On => StickyMode::On,
            StickyModeArg::Off => StickyMode::Off,
        }
    }
}

#[derive(Debug, Args)]
pub struct GroupAddArgs {
    /// Unique group id (exposed as group/<id>)
    pub id: String,
    /// Comma-separated provider/model or group/<child> targets (e.g. openai/gpt-4o,anthropic/claude-sonnet-4-20250514)
    #[arg(long)]
    pub models: String,
    /// Member selection strategy
    #[arg(long, value_enum, default_value_t = StrategyArg::Order)]
    pub strategy: StrategyArg,
    /// Sticky session TTL in seconds
    #[arg(long, default_value_t = 300)]
    pub sticky_ttl: u64,
    /// Sticky session affinity mode (auto, on, off)
    #[arg(long, value_enum, default_value_t = StickyModeArg::Auto)]
    pub sticky_mode: StickyModeArg,
    /// Minimum remaining quota percentage before a member enters reserve tier (0..=95)
    #[arg(long, default_value_t = 5.0)]
    pub quota_reserve_pct: f64,
    /// Maximum failover retries after initial attempt (0 = unlimited / try all candidates)
    #[arg(long, default_value_t = 3)]
    pub max_retries: u32,
    /// Comma-separated HTTP status codes that trigger failover (default: 408,429,500,502,503,504)
    #[arg(long)]
    pub failover_statuses: Option<String>,
    /// Enable pace-hold throttling when quota window burn rate is over-paced
    #[arg(long)]
    pub pace_hold: bool,
    /// Base cooldown duration in seconds after transient failures (default: 15)
    #[arg(long)]
    pub cooldown_base_secs: Option<u64>,
    /// Maximum cooldown duration in seconds (default: 300)
    #[arg(long)]
    pub cooldown_max_secs: Option<u64>,
    /// Display name (defaults to group id)
    #[arg(long)]
    pub name: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    /// List discovered coding agents and their wiring status
    Ls,
    /// Wire a coding agent to a model/group through the local pica gateway
    Use {
        /// Agent identifier (e.g. claude-code, codex, agy-cli)
        agent_id: String,
        /// Target model or group reference (e.g. group/coding, openai/gpt-4o)
        model_ref: String,
    },
    /// Losslessly disconnect a coding agent and restore its original config
    Disconnect {
        /// Agent identifier
        agent_id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgyCommand {
    /// Launch `agy` routed through the local pica gateway using pica's isolated settings
    Run {
        /// Extra arguments passed through to `agy`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Print shell exports and launch command for running `agy` through pica
    Env,
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// List saved profiles
    Ls,
    /// Capture currently wired agents into a named profile
    Save {
        /// Profile name
        name: String,
    },
    /// Apply a saved profile by wiring all listed agents
    Use {
        /// Profile name
        name: String,
    },
    /// Remove a saved profile
    Rm {
        /// Profile name
        name: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RedactModeArg {
    Redact,
    Warn,
    Block,
}

impl From<RedactModeArg> for RedactMode {
    fn from(value: RedactModeArg) -> Self {
        match value {
            RedactModeArg::Redact => RedactMode::Redact,
            RedactModeArg::Warn => RedactMode::Warn,
            RedactModeArg::Block => RedactMode::Block,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum RedactCommand {
    /// Show current redaction settings
    Status,
    /// Enable outbound privacy redaction
    On {
        /// Enforcement mode (defaults to current mode, or redact if currently off)
        #[arg(long, value_enum)]
        mode: Option<RedactModeArg>,
    },
    /// Disable outbound privacy redaction
    Off,
    /// Test redaction behavior on sample text
    Test {
        /// Sample text to inspect
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UsageExportFormat {
    Csv,
    Json,
}

#[derive(Debug, Args)]
pub struct UsageArgs {
    /// Time window in hours (0 = all time, default: 168 = 7 days)
    #[arg(long, default_value_t = 168)]
    pub hours: u32,
    /// Filter by provider id
    #[arg(long)]
    pub provider: Option<String>,
    /// Filter by model id
    #[arg(long)]
    pub model: Option<String>,
    /// Filter by routing group id
    #[arg(long)]
    pub group: Option<String>,
    /// Filter by client key id
    #[arg(long)]
    pub client_key: Option<String>,
    /// Filter by coding agent id
    #[arg(long)]
    pub agent: Option<String>,
    /// Export matching usage request records to stdout as csv or json
    #[arg(long, value_enum, conflicts_with_all = ["json", "prune_days"])]
    pub export: Option<UsageExportFormat>,
    /// Usage source scope: all, gateway (or through), local (or direct)
    #[arg(long, default_value = "all")]
    pub source: String,
    /// Skip scanning local coding-agent session files before querying
    #[arg(long)]
    pub no_sync: bool,
    /// Output summary and recent requests as JSON
    #[arg(long, conflicts_with_all = ["export", "prune_days"])]
    pub json: bool,
    /// Prune usage and redaction records older than N days, then exit
    #[arg(long, conflicts_with_all = ["export", "json"])]
    pub prune_days: Option<u32>,
}

#[derive(Debug, Args)]
pub struct QuotasArgs {
    /// Force a live refresh via POST /api/quotas/cards/refresh
    #[arg(long)]
    pub refresh: bool,
    /// Output raw JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct KeyCreateArgs {
    /// Human-readable client key name
    pub name: String,
    /// Daily USD spending budget
    #[arg(long)]
    pub daily_usd: Option<f64>,
    /// Monthly (30-day) USD spending budget
    #[arg(long)]
    pub monthly_usd: Option<f64>,
    /// Daily total token limit (input + output + cache_read + cache_write)
    #[arg(long)]
    pub daily_tokens: Option<u64>,
    /// Monthly (30-day) total token limit (input + output + cache_read + cache_write)
    #[arg(long)]
    pub monthly_tokens: Option<u64>,
    /// Requests-per-minute rate limit
    #[arg(long)]
    pub rpm: Option<u32>,
    /// Comma-separated allowed model patterns (e.g. TokenCake/*,group/daily)
    #[arg(long)]
    pub allowed_models: Option<String>,
    /// Comma-separated allowed provider ids
    #[arg(long)]
    pub allowed_providers: Option<String>,
    /// Expiration in days from now (Utc::now() + days)
    #[arg(long)]
    pub expires_days: Option<u32>,
    /// Administrative notes
    #[arg(long)]
    pub notes: Option<String>,
}

#[derive(Debug, Args)]
pub struct KeyEditArgs {
    /// Client key id
    pub id: String,
    /// New human-readable client key name
    #[arg(long)]
    pub name: Option<String>,
    /// Daily USD spending budget
    #[arg(long, conflicts_with = "clear_budgets")]
    pub daily_usd: Option<f64>,
    /// Monthly (30-day) USD spending budget
    #[arg(long, conflicts_with = "clear_budgets")]
    pub monthly_usd: Option<f64>,
    /// Daily total token limit (input + output + cache_read + cache_write)
    #[arg(long, conflicts_with = "clear_budgets")]
    pub daily_tokens: Option<u64>,
    /// Monthly (30-day) total token limit (input + output + cache_read + cache_write)
    #[arg(long, conflicts_with = "clear_budgets")]
    pub monthly_tokens: Option<u64>,
    /// Requests-per-minute rate limit
    #[arg(long)]
    pub rpm: Option<u32>,
    /// Comma-separated allowed model patterns (e.g. TokenCake/*,group/daily)
    #[arg(long, conflicts_with = "clear_scopes")]
    pub allowed_models: Option<String>,
    /// Comma-separated allowed provider ids
    #[arg(long, conflicts_with = "clear_scopes")]
    pub allowed_providers: Option<String>,
    /// Expiration in days from now (Utc::now() + days)
    #[arg(long, conflicts_with = "clear_expiry")]
    pub expires_days: Option<u32>,
    /// Administrative notes
    #[arg(long)]
    pub notes: Option<String>,
    /// Clear all USD and token budgets
    #[arg(long, conflicts_with_all = ["daily_usd", "monthly_usd", "daily_tokens", "monthly_tokens"])]
    pub clear_budgets: bool,
    /// Clear allowed models and allowed providers scopes
    #[arg(long, conflicts_with_all = ["allowed_models", "allowed_providers"])]
    pub clear_scopes: bool,
    /// Clear expiration timestamp
    #[arg(long, conflicts_with = "expires_days")]
    pub clear_expiry: bool,
}

#[derive(Debug, Subcommand)]
pub enum KeyCommand {
    /// Print the local admin key (`local-key`)
    Local,
    /// Rotate the local admin key (`local-key`) and print the new key once
    RotateLocal,
    /// List scoped client keys (metadata and scope summary only)
    Ls,
    /// Issue a new scoped client key (prints raw key once)
    Create(KeyCreateArgs),
    /// Edit limits, scopes, expiry, or notes of an existing client key
    Edit(KeyEditArgs),
    /// Rotate an existing client key's secret and print the new raw key once
    Rotate {
        /// Client key id
        id: String,
    },
    /// Enable a scoped client key
    Enable {
        /// Client key id
        id: String,
    },
    /// Disable a scoped client key
    Disable {
        /// Client key id
        id: String,
    },
    /// Remove a scoped client key
    Rm {
        /// Client key id
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    /// List registered plugins
    Ls,
    /// Register a plugin executable (computes SHA-256 automatically)
    Add(PluginAddArgs),
    /// Enable a registered plugin
    Enable {
        /// Plugin id
        id: String,
    },
    /// Disable a registered plugin
    Disable {
        /// Plugin id
        id: String,
    },
    /// Remove a registered plugin
    Rm {
        /// Plugin id
        id: String,
    },
    /// Trigger authentication login for a registered plugin
    Login {
        /// Plugin id
        id: String,
        /// Optional API key passed to auth.login params
        #[arg(long)]
        api_key: Option<String>,
        /// Optional OAuth authorization code passed to auth.login params
        #[arg(long)]
        code: Option<String>,
        /// Optional auth method index passed to auth.login params
        #[arg(long)]
        method_index: Option<usize>,
        /// Optional site identifier passed to auth.login params
        #[arg(long)]
        site: Option<String>,
    },
    /// Probe plugin manifest and authentication status
    Probe {
        /// Plugin id
        id: String,
    },
    /// Fetch and display models advertised by a registered plugin
    Models {
        /// Plugin id
        id: String,
    },
    /// Fetch and display (and persist) quota windows from a plugin
    Quota {
        /// Plugin id
        id: String,
    },
}

#[derive(Debug, Args)]
pub struct PluginAddArgs {
    /// Unique plugin identifier
    pub id: String,
    /// Path to plugin executable
    pub executable: String,
    /// Comma-separated provider ids exposed by this plugin
    #[arg(long)]
    pub providers: Option<String>,
    /// Argument passed to the plugin executable (repeatable)
    #[arg(long = "arg", value_name = "STRING", allow_hyphen_values = true)]
    pub args: Vec<String>,
    /// Display name (defaults to plugin id)
    #[arg(long)]
    pub name: Option<String>,
    /// Enable the plugin immediately upon registration
    #[arg(long)]
    pub enable: bool,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Export redacted configuration backup JSON (zero raw secrets)
    Export(ConfigExportArgs),
    /// Import and validate a redacted configuration backup JSON
    Import(ConfigImportArgs),
}

#[derive(Debug, Args)]
pub struct ConfigExportArgs {
    /// Write exported JSON to file path (defaults to stdout)
    #[arg(long, short = 'o')]
    pub output: Option<String>,
}

#[derive(Debug, Args)]
pub struct ConfigImportArgs {
    /// Path to exported configuration JSON file
    pub path: String,
}
