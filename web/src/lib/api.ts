import type {
  AgentStatus,
  ClientKeyConfig,
  ClientKeyCreateRequest,
  ClientKeyCreated,
  ClientKeyUpdateRequest,
  ClientKeyWithUsage,
  ConfigExportBundle,
  ConfigImportRequest,
  ConfigImportResponse,
  DeclarativeAgentManifest,
  DoctorResponse,
  FetchModelsResponse,
  GatewayInfo,
  GatewayUpdateRequest,
  HealthResponse,
  ModelInfo,
  OverviewResponse,
  PluginEntry,
  PluginLoginRequest,
  PluginLoginResponse,
  PluginModelsResponse,
  PluginProbeResponse,
  PluginQuotasResponse,
  PluginUpdateRequest,
  Profile,
  ProviderConfig,
  ProviderIconResponse,
  ProviderPreset,
  ProviderTestRequest,
  ProviderTestResult,
  ProviderWithStatus,
  QuotaCardsResponse,
  QuotaSignal,
  RedactConfig,
  RedactResponse,
  RedactTestResponse,
  RedactionEventRecord,
  RestartResponse,
  RoutingGroup,
  RoutingLiveResponse,
  SyncLocalUsageResponse,
  UpdateProviderRequest,
  UsageFilterParams,
  UsageResponse,
  UsageScope,
} from './types';
import { parseHashTokenAndRest } from './utils/index.ts';

const TOKEN_KEY = 'pica_token';

let memoryToken: string | null = null;
let onUnauthorized: (() => void) | null = null;

export function setUnauthorizedHandler(handler: (() => void) | null): void {
  onUnauthorized = handler;
}

/**
 * Extracts `token=<key>` from the URL hash while preserving route fragments
 * such as `#/usage` or `#/quotas`, stores it in `sessionStorage`, and strips
 * ONLY the `token=...` parameter via `history.replaceState`.
 */
export function bootstrapTokenFromHash(): string | null {
  const hash = window.location.hash;
  if (hash) {
    const { token, remainingHash } = parseHashTokenAndRest(hash);
    if (token) {
      memoryToken = token;
      try {
        sessionStorage.setItem(TOKEN_KEY, token);
      } catch {
        // sessionStorage unavailable: keep in memory only
      }
    }
    if (remainingHash !== hash) {
      window.history.replaceState(
        null,
        '',
        window.location.pathname + window.location.search + remainingHash
      );
    }
    if (token) return token;
  }
  return getStoredToken();
}

export function getStoredToken(): string | null {
  if (memoryToken) return memoryToken;
  try {
    const saved = sessionStorage.getItem(TOKEN_KEY);
    if (saved) {
      memoryToken = saved;
      return saved;
    }
  } catch {
    // ignore storage restrictions
  }
  return null;
}

export function setStoredToken(token: string | null): void {
  memoryToken = token;
  try {
    if (token) {
      sessionStorage.setItem(TOKEN_KEY, token);
    } else {
      sessionStorage.removeItem(TOKEN_KEY);
    }
  } catch {
    // ignore
  }
}

export class ApiError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
  }
}

export function isAbortError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  return (err as { name?: unknown }).name === 'AbortError';
}

interface RequestOptions {
  method?: string;
  body?: unknown;
  auth?: boolean;
  signal?: AbortSignal;
  accept?: string;
}

function extractErrorMessage(
  status: number,
  text: string,
  parsed: unknown,
  fallbackPrefix = '请求失败'
): string {
  let msg = `${fallbackPrefix} (HTTP ${status})`;
  if (parsed && typeof parsed === 'object') {
    const obj = parsed as Record<string, unknown>;
    if (typeof obj.error === 'string' && obj.error) msg = obj.error;
    else if (typeof obj.message === 'string' && obj.message) msg = obj.message;
  } else if (text.trim()) {
    msg = `${msg}: ${text.trim().slice(0, 160)}`;
  }
  return msg;
}

async function rawFetch(path: string, opts: RequestOptions = {}): Promise<Response> {
  const { method = 'GET', body, auth = true, signal, accept } = opts;
  const headers: Record<string, string> = {};
  if (accept) {
    headers['Accept'] = accept;
  }
  if (body !== undefined) {
    headers['Content-Type'] = 'application/json';
  }
  const token = getStoredToken();
  if (auth && token) {
    headers['Authorization'] = `Bearer ${token}`;
  }

  let res: Response;
  try {
    res = await fetch(path, {
      method,
      headers,
      body: body !== undefined ? JSON.stringify(body) : undefined,
      signal,
    });
  } catch (err) {
    if (signal?.aborted || isAbortError(err)) {
      throw err;
    }
    throw new ApiError(
      0,
      `无法连接本地网关 (${err instanceof Error ? err.message : '网络错误'})`
    );
  }

  if (res.status === 401) {
    if (auth) {
      setStoredToken(null);
      if (onUnauthorized) onUnauthorized();
    }
    throw new ApiError(401, '本地密钥无效或尚未解锁');
  }

  return res;
}

async function apiFetch<T>(path: string, opts: RequestOptions = {}): Promise<T> {
  const res = await rawFetch(path, { accept: 'application/json', ...opts });

  const text = await res.text();
  let parsed: unknown = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
  }

  if (!res.ok) {
    throw new ApiError(res.status, extractErrorMessage(res.status, text, parsed));
  }

  return parsed as T;
}

function buildUsageQuery(
  hours: number,
  filter?: UsageFilterParams,
  extra?: Record<string, string>,
  source: UsageScope = 'all'
): string {
  const qs = new URLSearchParams();
  qs.set('hours', String(hours));
  qs.set('source', source);
  if (filter?.provider) qs.set('provider', filter.provider);
  if (filter?.model) qs.set('model', filter.model);
  if (filter?.group) qs.set('group', filter.group);
  if (filter?.client_key) qs.set('client_key', filter.client_key);
  if (filter?.agent) qs.set('agent', filter.agent);
  if (extra) {
    for (const [k, v] of Object.entries(extra)) {
      qs.set(k, v);
    }
  }
  return qs.toString();
}

export const api = {
  health: (signal?: AbortSignal) =>
    apiFetch<HealthResponse>('/api/health', { auth: false, signal }),

  overview: (signal?: AbortSignal) =>
    apiFetch<OverviewResponse>('/api/overview', { signal }),

  reload: () => apiFetch<{ reloaded: boolean }>('/api/reload', { method: 'POST' }),

  restart: () => apiFetch<RestartResponse>('/api/restart', { method: 'POST' }),

  updateGateway: (payload: GatewayUpdateRequest) =>
    apiFetch<GatewayInfo>('/api/gateway', { method: 'PUT', body: payload }),

  doctor: (signal?: AbortSignal) => apiFetch<DoctorResponse>('/api/doctor', { signal }),

  presets: (signal?: AbortSignal) => apiFetch<ProviderPreset[]>('/api/presets', { signal }),
  matchCatalogModels: (ids: string[]) =>
    apiFetch<{ models: Record<string, ModelInfo> }>('/api/catalog/match', {
      method: 'POST',
      body: { ids },
    }),

  providers: (signal?: AbortSignal) =>
    apiFetch<ProviderWithStatus[]>('/api/providers', { signal }),
  createProvider: (payload: { provider: ProviderConfig; api_key?: string }) =>
    apiFetch<ProviderWithStatus | ProviderConfig>('/api/providers', {
      method: 'POST',
      body: payload,
    }),
  updateProvider: (id: string, payload: UpdateProviderRequest) =>
    apiFetch<ProviderWithStatus>(`/api/providers/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: payload,
    }),
  fetchProviderModels: (id: string) =>
    apiFetch<FetchModelsResponse>(
      `/api/providers/${encodeURIComponent(id)}/fetch-models`,
      { method: 'POST' }
    ),
  deleteProvider: (id: string) =>
    apiFetch<unknown>(`/api/providers/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  getProviderIcon: (id: string, signal?: AbortSignal) =>
    apiFetch<ProviderIconResponse>(`/api/providers/${encodeURIComponent(id)}/icon`, {
      signal,
    }),
  fetchProviderIcon: (id: string, url?: string) =>
    apiFetch<ProviderIconResponse>(
      `/api/providers/${encodeURIComponent(id)}/fetch-icon`,
      { method: 'POST', body: url ? { url } : {} }
    ),
  deleteProviderIcon: (id: string) =>
    apiFetch<{ ok: boolean }>(`/api/providers/${encodeURIComponent(id)}/icon`, {
      method: 'DELETE',
    }),
  testProvider: (id: string, opts?: string | ProviderTestRequest) => {
    const body =
      typeof opts === 'string'
        ? { key_ref: opts }
        : opts && (opts.key_ref || opts.model_id || opts.upstream_id)
          ? opts
          : undefined;
    return apiFetch<ProviderTestResult>(`/api/providers/${encodeURIComponent(id)}/test`, {
      method: 'POST',
      body,
    });
  },

  groups: (signal?: AbortSignal) => apiFetch<RoutingGroup[]>('/api/groups', { signal }),
  saveGroup: (group: RoutingGroup) =>
    apiFetch<RoutingGroup>('/api/groups', { method: 'POST', body: group }),
  deleteGroup: (id: string) =>
    apiFetch<unknown>(`/api/groups/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  routingLive: (signal?: AbortSignal) =>
    apiFetch<RoutingLiveResponse>('/api/routing/live', { signal }),

  agents: (signal?: AbortSignal) => apiFetch<AgentStatus[]>('/api/agents', { signal }),
  syncAgents: () => apiFetch<{ synced: string[] }>('/api/agents/sync', { method: 'POST' }),
  wireAgent: (id: string, model: string, models?: string[]) =>
    apiFetch<AgentStatus>(`/api/agents/${encodeURIComponent(id)}/wire`, {
      method: 'POST',
      body: models !== undefined ? { model, models } : { model },
    }),
  disconnectAgent: (id: string) =>
    apiFetch<AgentStatus>(`/api/agents/${encodeURIComponent(id)}/disconnect`, {
      method: 'POST',
    }),

  declarativeAgents: (signal?: AbortSignal) =>
    apiFetch<DeclarativeAgentManifest[]>('/api/agents/declarative', { signal }),
  createDeclarativeAgent: (yaml: string) =>
    apiFetch<DeclarativeAgentManifest>('/api/agents/declarative', {
      method: 'POST',
      body: { yaml },
    }),
  updateDeclarativeAgent: (id: string, yaml: string) =>
    apiFetch<DeclarativeAgentManifest>(
      `/api/agents/declarative/${encodeURIComponent(id)}`,
      {
        method: 'PUT',
        body: { yaml },
      }
    ),
  deleteDeclarativeAgent: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/agents/declarative/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),

  profiles: (signal?: AbortSignal) => apiFetch<Profile[]>('/api/profiles', { signal }),
  captureProfile: (name: string) =>
    apiFetch<Profile>('/api/profiles/capture', { method: 'POST', body: { name } }),
  applyProfile: (name: string) =>
    apiFetch<unknown>(`/api/profiles/${encodeURIComponent(name)}/apply`, { method: 'POST' }),
  deleteProfile: (name: string) =>
    apiFetch<unknown>(`/api/profiles/${encodeURIComponent(name)}`, { method: 'DELETE' }),

  redact: (days = 7, signal?: AbortSignal) =>
    apiFetch<RedactResponse>(`/api/redact?days=${days}`, { signal }),
  saveRedact: (config: RedactConfig) =>
    apiFetch<RedactConfig>('/api/redact', { method: 'PUT', body: config }),
  testRedact: (text: string, config?: RedactConfig) =>
    apiFetch<RedactTestResponse>('/api/redact/test', {
      method: 'POST',
      body: config ? { text, config } : { text },
    }),

  usage: (
    hours = 24,
    filter?: UsageFilterParams,
    source: UsageScope = 'all',
    signal?: AbortSignal
  ) =>
    apiFetch<UsageResponse>(
      `/api/usage?${buildUsageQuery(hours, filter, undefined, source)}`,
      { signal }
    ),
  exportUsage: async (
    format: 'csv' | 'json',
    hours: number,
    filter?: UsageFilterParams,
    source: UsageScope = 'all',
    signal?: AbortSignal
  ): Promise<Blob> => {
    const res = await rawFetch(
      `/api/usage/export?${buildUsageQuery(hours, filter, { format }, source)}`,
      { signal }
    );
    if (!res.ok) {
      const text = await res.text().catch(() => '');
      let parsed: unknown = null;
      if (text) {
        try {
          parsed = JSON.parse(text);
        } catch {
          parsed = null;
        }
      }
      throw new ApiError(res.status, extractErrorMessage(res.status, text, parsed, '导出失败'));
    }
    return res.blob();
  },
  syncLocalUsage: () =>
    apiFetch<SyncLocalUsageResponse>('/api/usage/sync-local', {
      method: 'POST',
    }),
  pruneUsage: (days: number) =>
    apiFetch<{ deleted: number }>('/api/usage/prune', {
      method: 'POST',
      body: { days },
    }),
  requestRedactions: (requestId: string, signal?: AbortSignal) =>
    apiFetch<RedactionEventRecord[]>(
      `/api/usage/requests/${encodeURIComponent(requestId)}/redactions`,
      { signal }
    ),
  quotas: (signal?: AbortSignal) => apiFetch<QuotaSignal[]>('/api/quotas', { signal }),
  quotaCards: (signal?: AbortSignal) =>
    apiFetch<QuotaCardsResponse>('/api/quotas/cards', { signal }),
  refreshQuotaCards: (cardId?: string) =>
    apiFetch<QuotaCardsResponse>('/api/quotas/cards/refresh', {
      method: 'POST',
      body: cardId ? { card_id: cardId } : {},
    }),

  clientKeys: (signal?: AbortSignal) =>
    apiFetch<ClientKeyWithUsage[]>('/api/client-keys', { signal }),
  createClientKey: (payload: ClientKeyCreateRequest) =>
    apiFetch<ClientKeyCreated>('/api/client-keys', { method: 'POST', body: payload }),
  updateClientKey: (id: string, payload: boolean | ClientKeyUpdateRequest) =>
    apiFetch<ClientKeyConfig>(`/api/client-keys/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: typeof payload === 'boolean' ? { enabled: payload } : payload,
    }),
  rotateClientKey: (id: string) =>
    apiFetch<ClientKeyCreated>(`/api/client-keys/${encodeURIComponent(id)}/rotate`, {
      method: 'POST',
    }),
  revealClientKey: (id: string) =>
    apiFetch<{ id: string; raw_key: string }>(
      `/api/client-keys/${encodeURIComponent(id)}/reveal`
    ),
  rotateLocalKey: () =>
    apiFetch<{ raw_key: string }>('/api/client-keys/local/rotate', {
      method: 'POST',
    }),
  deleteClientKey: (id: string) =>
    apiFetch<unknown>(`/api/client-keys/${encodeURIComponent(id)}`, { method: 'DELETE' }),

  plugins: (signal?: AbortSignal) => apiFetch<PluginEntry[]>('/api/plugins', { signal }),
  createPlugin: (entry: PluginEntry) =>
    apiFetch<PluginEntry>('/api/plugins', { method: 'POST', body: entry }),
  updatePlugin: (id: string, payload: boolean | PluginUpdateRequest) =>
    apiFetch<PluginEntry>(`/api/plugins/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: typeof payload === 'boolean' ? { enabled: payload } : payload,
    }),
  deletePlugin: (id: string) =>
    apiFetch<{ ok: boolean }>(`/api/plugins/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  probePlugin: (id: string) =>
    apiFetch<PluginProbeResponse>(`/api/plugins/${encodeURIComponent(id)}/probe`, {
      method: 'POST',
    }),
  loginPlugin: (id: string, body?: PluginLoginRequest) =>
    apiFetch<PluginLoginResponse>(`/api/plugins/${encodeURIComponent(id)}/login`, {
      method: 'POST',
      ...(body ? { body } : {}),
    }),
  refreshPluginQuotas: (id: string) =>
    apiFetch<PluginQuotasResponse>(
      `/api/plugins/${encodeURIComponent(id)}/refresh-quotas`,
      { method: 'POST' }
    ),
  pluginModels: (id: string, params?: Record<string, unknown>) =>
    apiFetch<PluginModelsResponse>(`/api/plugins/${encodeURIComponent(id)}/models`, {
      method: 'POST',
      ...(params ? { body: params } : {}),
    }),

  exportConfig: (signal?: AbortSignal) =>
    apiFetch<ConfigExportBundle>('/api/config/export', { signal }),
  importConfig: (payload: ConfigImportRequest) =>
    apiFetch<ConfigImportResponse>('/api/config/import', {
      method: 'POST',
      body: payload,
    }),
};
