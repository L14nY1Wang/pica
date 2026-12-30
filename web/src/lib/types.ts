export type WireProtocol = 'openai_chat' | 'openai_responses' | 'anthropic' | 'gemini';

export type ProxyMode =
  | { mode: 'inherit' }
  | { mode: 'direct' }
  | { mode: 'custom'; url: string };

export interface ProviderKeyEntry {
  key_ref: string;
  label: string;
  enabled: boolean;
  proxy_mode: ProxyMode;
  weight: number;
  max_rpm?: number | null;
  cooldown_secs?: number | null;
}

export type ProviderKind =
  | { type: 'api_key' }
  | { type: 'local' }
  | { type: 'plugin'; plugin_id: string };

export type ProviderPresetCategory = 'official' | 'aggregator' | 'local' | 'custom';

export type RoutingStrategy = 'order' | 'rotate' | 'weighted' | 'usage' | 'smart' | 'pace';

export type StickyMode = 'auto' | 'on' | 'off';

export type RedactMode = 'off' | 'redact' | 'warn' | 'block';

export interface ModelInfo {
  id: string;
  display_name: string;
  upstream_id?: string | null;
  user_modified?: boolean;
  context_window: number;
  max_output_tokens: number;
  input_price_per_m: number;
  output_price_per_m: number;
  cached_input_price_per_m: number;
  cache_write_price_per_m?: number;
  supports_vision?: boolean;
  supports_reasoning: boolean;
  supports_tools: boolean;
  reasoning_levels?: string[];
  enabled?: boolean;
}

export interface ProviderConfig {
  id: string;
  name: string;
  kind: ProviderKind;
  protocol: WireProtocol;
  base_url: string;
  icon_url?: string | null;
  models: ModelInfo[];
  key_refs: string[];
  keys?: ProviderKeyEntry[];
  enabled: boolean;
  proxy?: string | null;
  proxy_mode?: ProxyMode;
  key_strategy?: RoutingStrategy;
  timeout_secs?: number | null;
  extra_headers: Record<string, string>;
  extra_query_params?: Record<string, string>;
  skip_redaction?: boolean | null;
}

export interface ProviderKeyStatus {
  key_ref: string;
  label: string;
  enabled: boolean;
  has_secret: boolean;
  cooldown_remaining_secs?: number | null;
  proxy_mode: ProxyMode;
  weight: number;
  max_rpm?: number | null;
}

export interface ProviderWithStatus extends ProviderConfig {
  has_keys: boolean;
  key_count: number;
  key_statuses?: ProviderKeyStatus[];
}

export interface ProviderPreset {
  id: string;
  name: string;
  category?: ProviderPresetCategory;
  kind: ProviderKind;
  protocol: WireProtocol;
  base_url?: string;
  default_base_url?: string;
  requires_api_key?: boolean;
  env_var_hint?: string | null;
  models: ModelInfo[];
}

export interface UpdateProviderRequest {
  provider: ProviderConfig;
  add_api_key?: string;
  add_key_label?: string;
  add_key_proxy_mode?: ProxyMode;
  remove_key_ref?: string;
}

export interface FetchModelsResponse {
  added: number;
  updated_count?: number;
  updated?: number;
  total: number;
  provider: ProviderWithStatus;
}

export interface GroupMember {
  provider_id: string;
  model_id: string;
  key_ref?: string | null;
  weight: number;
  enabled: boolean;
  max_rpm?: number | null;
  target_group?: string | null;
}

export interface RoutingGroup {
  id: string;
  name: string;
  strategy: RoutingStrategy;
  sticky_ttl_secs: number;
  sticky_mode?: StickyMode;
  quota_reserve_pct?: number;
  pace_hold?: boolean;
  max_retries?: number;
  cooldown_base_secs?: number;
  cooldown_max_secs?: number;
  failover_on_statuses?: number[];
  members: GroupMember[];
  enabled: boolean;
}

export interface RoutingLiveResponse {
  recent_decisions: RoutingDecisionRecord[];
  quotas: QuotaSignal[];
  usage_recent: UsageRecord[];
}

export interface QuotaSignal {
  member_key: string;
  window_name: string;
  remaining_pct: number;
  resets_at?: string | null;
  remaining_usd?: number | null;
  updated_at: string;
}

export interface MemberHealthSnapshot {
  member_key: string;
  consecutive_failures: number;
  total_requests: number;
  total_failures: number;
  total_tokens: number;
  cooldown_until?: string | null;
  last_status_code?: number | null;
  last_success_at?: string | null;
  last_failure_at?: string | null;
}

export interface RoutingDecisionRecord {
  ts: string;
  target: string;
  chosen_member: string;
  strategy: string;
  reason: string;
  sticky_hit: boolean;
  attempts: number;
}

export interface ProviderUsageStat {
  provider_id: string;
  request_count: number;
  error_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cost_usd: number;
  avg_latency_ms: number;
}

export interface ModelUsageStat {
  provider_id: string;
  model_id: string;
  request_count: number;
  error_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  cost_usd: number;
  avg_latency_ms: number;
}

export interface GroupUsageStat {
  group_id: string;
  request_count: number;
  error_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  cost_usd: number;
  avg_latency_ms: number;
}

export interface ClientKeyUsageStat {
  client_key_id: string;
  request_count: number;
  error_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  cost_usd: number;
  avg_latency_ms: number;
}

export interface AgentUsageStat {
  agent_id: string;
  request_count: number;
  error_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  cost_usd: number;
  avg_latency_ms: number;
}

export type UsageScope = 'all' | 'gateway' | 'local';

export interface SourceTotals {
  requests: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  cost_usd: number;
}

export interface UsageSourceBreakdown {
  gateway: SourceTotals;
  local: SourceTotals;
  scanned_files: number;
  last_scan_at?: string | null;
  agents_detected: string[];
}

export interface LocalSessionSyncReport {
  discovered_files: number;
  scanned_files: number;
  skipped_unchanged: number;
  deleted_files: number;
  calls_upserted: number;
  duration_ms: number;
}

export interface SyncLocalUsageResponse {
  report: LocalSessionSyncReport;
  scanned_files: number;
  last_scan_at?: string | null;
  agents_detected: string[];
}

export interface UsageFilterParams {
  provider?: string;
  model?: string;
  group?: string;
  client_key?: string;
  agent?: string;
}

export interface UsageSummary {
  since: string;
  total_requests: number;
  error_requests: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cache_read_tokens: number;
  total_cache_write_tokens?: number;
  total_reasoning_tokens?: number;
  total_cost_usd: number;
  total_redactions: number;
  avg_ttft_ms?: number;
  median_ttft_ms?: number;
  median_tps?: number;
  by_provider: ProviderUsageStat[];
  by_model?: ModelUsageStat[];
  by_group?: GroupUsageStat[];
  by_client_key?: ClientKeyUsageStat[];
  by_agent?: AgentUsageStat[];
  source_breakdown?: UsageSourceBreakdown;
}

export interface UsageSeriesPoint {
  label: string;
  start_ts: string;
  requests: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  reasoning_tokens: number;
  cost_usd: number;
}

export interface UsageRecord {
  id: string;
  ts: string;
  source?: 'gateway' | 'local' | string;
  client_key_id?: string | null;
  provider_id: string;
  model_id: string;
  group_id?: string | null;
  agent_id?: string | null;
  protocol: string;
  status_code: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  cost_usd: number;
  latency_ms: number;
  ttft_ms?: number | null;
  redacted_count: number;
  streamed: boolean;
  error_kind?: string | null;
}

export interface GatewayInfo {
  host: string;
  port: number;
  runtime_host?: string;
  runtime_port?: number;
  restart_required?: boolean;
  lan_enabled?: boolean;
  lan_addresses?: string[];
  require_local_auth: boolean;
  allow_lan_admin?: boolean;
  allowed_origins: string[];
  request_timeout_secs?: number;
  default_proxy?: string | null;
  usage_retention_days?: number | null;
}

export interface GatewayUpdateRequest {
  host?: string;
  port?: number;
  allowed_origins?: string[];
  request_timeout_secs?: number;
  require_local_auth?: boolean;
  allow_lan_admin?: boolean;
  default_proxy?: string;
  usage_retention_days?: number | null;
}

export interface OverviewResponse {
  version: string;
  gateway: GatewayInfo;
  secret_backend: string;
  providers_count: number;
  groups_count: number;
  wired_agents_count: number;
  drifted_agents_count?: number;
  redact_enabled: boolean;
  redact_mode: RedactMode;
  usage_24h: UsageSummary;
  quotas: QuotaSignal[];
  health: MemberHealthSnapshot[];
  recent_decisions: RoutingDecisionRecord[];
}

export interface HealthResponse {
  ok: boolean;
  version: string;
  auth_required: boolean;
  instance_id?: string;
}

export interface RestartResponse {
  restarting: boolean;
  instance_id: string;
  host: string;
  port: number;
  runtime_host: string;
  runtime_port: number;
}

export interface ProviderTestResult {
  ok: boolean;
  status: number;
  latency_ms: number;
  message: string;
  resolved_proxy?: 'direct' | 'custom' | 'system';
  model_id?: string | null;
}

export interface ProviderTestRequest {
  key_ref?: string;
  model_id?: string;
  upstream_id?: string;
}

export interface ProviderIconResponse {
  found: boolean;
  data_url?: string | null;
  source_url?: string | null;
  cached: boolean;
  message?: string | null;
}

export interface AgentStatus {
  id: string;
  name: string;
  installed: boolean;
  wired: boolean;
  current_model?: string | null;
  supports_multi_model?: boolean;
  current_models?: string[];
  config_paths: string[];
  protocol: WireProtocol;
  source: string;
  launch_hint?: string | null;
  wired_gateway_url?: string | null;
  port_drifted?: boolean;
}

export interface DeclarativeAgentManifest {
  id: string;
  name: string;
  filename: string;
  yaml: string;
}

export interface Profile {
  name: string;
  agent_models: Record<string, string>;
  updated_at: string;
}

export interface CustomRule {
  name: string;
  pattern: string;
  prefix?: string | null;
  kind: string;
  enabled: boolean;
}

export interface RedactConfig {
  enabled: boolean;
  mode: RedactMode;
  detect_secrets: boolean;
  detect_pii: boolean;
  detect_private_ips?: boolean;
  detect_file_paths?: boolean;
  custom_terms: string[];
  custom_regexes: CustomRule[];
  never_redact: string[];
  session_ttl_secs: number;
}

export interface RedactionEventRecord {
  id?: number | null;
  ts: string;
  request_id: string;
  kind: string;
  action: string;
  value_len: number;
  prefix_hint: string;
}

export interface RedactDailyCount {
  label: string;
  count: number;
}

export interface RedactSummary {
  since: string;
  total_events: number;
  unique_requests: number;
  by_kind: Record<string, number>;
  daily_counts: RedactDailyCount[];
}

export interface RedactResponse {
  config: RedactConfig;
  summary?: RedactSummary;
  recent_events: RedactionEventRecord[];
}

export interface RedactMatchMeta {
  kind: string;
  action: string;
  value_len: number;
  prefix_hint: string;
}

export interface RedactTestResponse {
  redacted: string;
  restored: string;
  blocked: boolean;
  matches: RedactMatchMeta[];
}

export interface UsageResponse {
  summary: UsageSummary;
  series?: UsageSeriesPoint[];
  recent_requests: UsageRecord[];
}

export interface ClientKeyUsageSnapshot {
  today_cost_usd: number;
  today_tokens: number;
  today_requests: number;
  month_cost_usd: number;
  month_tokens: number;
  last_used_at?: string | null;
}

export interface ClientKeyConfig {
  id: string;
  name: string;
  key_hash: string;
  prefix: string;
  enabled: boolean;
  daily_budget_usd?: number | null;
  monthly_budget_usd?: number | null;
  daily_token_limit?: number | null;
  monthly_token_limit?: number | null;
  rpm_limit?: number | null;
  allowed_models?: string[];
  allowed_providers?: string[];
  expires_at?: string | null;
  notes?: string | null;
  created_at: string;
}

export interface ClientKeyWithUsage extends ClientKeyConfig {
  usage?: ClientKeyUsageSnapshot;
  can_reveal?: boolean;
}

export interface ClientKeyCreateRequest {
  name: string;
  daily_budget_usd?: number | null;
  monthly_budget_usd?: number | null;
  daily_token_limit?: number | null;
  monthly_token_limit?: number | null;
  rpm_limit?: number | null;
  allowed_models?: string[];
  allowed_providers?: string[];
  expires_at?: string | null;
  notes?: string | null;
}

export interface ClientKeyUpdateRequest {
  name?: string;
  enabled?: boolean;
  daily_budget_usd?: number | null;
  monthly_budget_usd?: number | null;
  daily_token_limit?: number | null;
  monthly_token_limit?: number | null;
  rpm_limit?: number | null;
  allowed_models?: string[];
  allowed_providers?: string[];
  expires_at?: string | null;
  notes?: string | null;
}

export interface ClientKeyCreated {
  raw_key: string;
  config: ClientKeyConfig;
}

export interface PluginUpdateRequest {
  name?: string;
  executable?: string;
  args?: string[];
  providers?: string[];
  sha256?: string;
  enabled?: boolean;
}

export interface PluginEntry {
  id: string;
  name: string;
  executable: string;
  sha256: string;
  enabled: boolean;
  providers: string[];
  args: string[];
  version?: string | null;
  description?: string | null;
}

export interface PluginAccountQuota {
  window_name?: string;
  remaining_pct?: number;
  used?: number;
  limit?: number;
  remaining?: number;
  display?: string;
  resets_at?: string;
  updated_at?: string;
  plan?: string;
}

export interface PluginAccountCheckin {
  day?: string;
  today?: boolean;
  at?: string;
  outcome?: string;
  credit?: number;
  streak?: number;
  message?: string;
  until?: string;
}

export interface PluginAccountSummary {
  id: string;
  site_id?: string | null;
  site_name?: string | null;
  label?: string | null;
  authenticated: boolean;
  active: boolean;
  source?: string | null;
  plan?: string | null;
  details?: string | null;
  quota?: PluginAccountQuota | null;
  checkin?: PluginAccountCheckin | null;
}

export interface PluginAuthStatus {
  authenticated: boolean;
  account_label?: string | null;
  details?: string | null;
  count?: number | null;
  accounts?: PluginAccountSummary[] | null;
}

export interface PluginManifest {
  id: string;
  name: string;
  version: string;
  protocol_version: number;
  providers: string[];
  supports_quota: boolean;
  supports_login: boolean;
  supports_http_fetch?: boolean;
}

export interface PluginLoginRequest {
  mode?: 'add' | 'default';
  action?: 'add' | 'use' | 'remove' | 'checkin';
  site?: string;
  account_id?: string;
  force?: boolean;
  force_new?: boolean;
  make_active?: boolean;
  api_key?: string;
  code?: string;
  method_index?: number;
}

export interface PluginProbeResponse {
  manifest: PluginManifest;
  auth_status: PluginAuthStatus | string;
}

export interface PluginLoginResponse {
  ok: boolean;
  manifest: PluginManifest;
  auth_status: PluginAuthStatus;
  latency_ms: number;
}

export interface PluginQuotasResponse {
  updated: number;
  quotas: QuotaSignal[];
}

export interface PluginModel {
  id: string;
  display_name: string;
  context_window?: number;
  max_output_tokens?: number;
  supports_vision?: boolean;
  supports_reasoning?: boolean;
  reasoning_levels?: string[];
}

export interface PluginModelsResponse {
  models: PluginModel[];
}

export interface ConfigExportBundle {
  version: number;
  exported_at: string;
  config: Record<string, unknown>;
}

export interface ConfigImportRequest {
  version?: number;
  exported_at?: string;
  config: Record<string, unknown>;
}

export interface ConfigImportResponse {
  ok?: boolean;
  imported?: boolean;
  providers_count?: number;
  groups_count?: number;
  plugins_count?: number;
}

export interface DoctorCheck {
  status: 'pass' | 'warn' | 'fail';
  title: string;
  detail: string;
}

export interface DoctorResponse {
  pass_count: number;
  warn_count: number;
  fail_count: number;
  checks: DoctorCheck[];
}

export type QuotaCardKind = 'subscription' | 'plugin' | 'plan' | 'balance' | 'gateway';

export interface QuotaWindowApiValue {
  full_window_usd: number;
  remaining_usd: number;
  observed_used_usd: number;
  sample_requests: number;
  basis: 'observed' | 'plugin_peer' | string;
  basis_provider?: string | null;
  top_model?: string | null;
}

export interface QuotaWindowCard {
  name: string;
  label: string;
  used_pct: number;
  remaining_pct: number;
  resets_at?: string | null;
  window_secs?: number | null;
  amount_used?: number | null;
  amount_limit?: number | null;
  unit?: string | null;
  pool?: string | null;
  display?: string | null;
  aside?: boolean;
  api_value?: QuotaWindowApiValue | null;
}

export interface QuotaBalancePart {
  label: string;
  amount: string;
}

export interface QuotaCard {
  id: string;
  kind: QuotaCardKind | string;
  source: string;
  provider_id: string;
  name: string;
  plan?: string | null;
  account?: string | null;
  windows: QuotaWindowCard[];
  balance?: string | null;
  balance_parts?: QuotaBalancePart[];
  subscription_until?: string | null;
  updated_at?: string | null;
  error?: string | null;
  stale?: boolean;
}

export interface QuotaCardsResponse {
  cards: QuotaCard[];
  refreshed_at?: string | null;
  cached: boolean;
  refreshing: boolean;
}
