import { useCallback, useEffect, useMemo, useState } from 'preact/hooks';
import { api, isAbortError } from '../api';
import type {
  ProviderConfig,
  ProviderPreset,
  ProviderTestResult,
  ProviderWithStatus,
} from '../types';
import {
  ChevronDownIcon,
  PicaLogo,
  PlusIcon,
  ProviderBrandIcon,
  SearchIcon,
} from '../icons';
import {
  copyTextToClipboard,
  fmtCount,
  normalizeProviderKeys,
  proxyResolvedLabel,
  summarizeProviderProxy,
  truncateMiddle,
} from '../utils';
import { AddProviderModal } from './AddProviderModal';
import { EditProviderModal } from './EditProviderModal';
import { Modal } from './Modal';

interface ProvidersViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
}

function protocolBadgeLabel(p: ProviderWithStatus): string {
  if (p.kind.type === 'plugin') return 'Plugin';
  if (p.protocol === 'anthropic') return 'Anthropic';
  if (p.protocol === 'gemini') return 'Gemini';
  return 'OpenAI';
}

function toProviderConfig(p: ProviderWithStatus): ProviderConfig {
  return {
    id: p.id,
    name: p.name,
    kind: p.kind,
    protocol: p.protocol,
    base_url: p.base_url,
    icon_url: p.icon_url ?? null,
    models: p.models,
    key_refs: p.key_refs,
    ...(p.keys !== undefined ? { keys: p.keys } : {}),
    enabled: p.enabled,
    proxy: p.proxy ?? null,
    ...(p.proxy_mode !== undefined ? { proxy_mode: p.proxy_mode } : {}),
    ...(p.key_strategy !== undefined ? { key_strategy: p.key_strategy } : {}),
    ...(p.timeout_secs !== undefined ? { timeout_secs: p.timeout_secs } : {}),
    extra_headers: p.extra_headers || {},
    extra_query_params: p.extra_query_params || {},
    skip_redaction: p.skip_redaction ?? null,
  };
}

function simplifyProxyLabel(label: string): string {
  if (label === '继承全局代理') return '继承代理';
  if (label === '强制直连') return '直连';
  return label;
}

export function ProvidersView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onCountChange,
}: ProvidersViewProps) {
  const [providers, setProviders] = useState<ProviderWithStatus[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [presets, setPresets] = useState<ProviderPreset[]>([]);
  const [loading, setLoading] = useState(true);
  const [search, setSearch] = useState('');

  const [testingIds, setTestingIds] = useState<Record<string, boolean>>({});
  const [testResults, setTestResults] = useState<Record<string, ProviderTestResult>>({});
  const [fetchingIds, setFetchingIds] = useState<Record<string, boolean>>({});
  const [togglingIds, setTogglingIds] = useState<Record<string, boolean>>({});
  const [expandedModels, setExpandedModels] = useState<Record<string, boolean>>({});

  const [showAddModal, setShowAddModal] = useState(false);
  const [editingProvider, setEditingProvider] = useState<ProviderWithStatus | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<ProviderWithStatus | null>(null);

  const loadAll = useCallback(
    async (silent = false, signal?: AbortSignal) => {
      if (!silent) {
        setLoading(true);
      }
      onRefreshingChange?.(true);
      try {
        const [p, pr] = await Promise.all([api.providers(signal), api.presets(signal)]);
        if (signal?.aborted) return;
        setProviders(p);
        setPresets(pr);
        setLoaded(true);
      } catch (err) {
        if (signal?.aborted || isAbortError(err)) return;
        onNotify(err instanceof Error ? err.message : '加载失败', 'danger');
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
          onRefreshingChange?.(false);
        }
      }
    },
    [onNotify, onRefreshingChange]
  );

  useEffect(() => {
    const ac = new AbortController();
    void loadAll(refreshSignal > 0, ac.signal);
    return () => ac.abort();
  }, [loadAll, refreshSignal]);

  useEffect(() => {
    if (loaded) onCountChange?.(providers.length);
  }, [loaded, providers.length, onCountChange]);

  const existingIds = useMemo(() => new Set(providers.map((p) => p.id)), [providers]);

  const { enabledCount, totalKeyPool, totalModels } = useMemo(() => {
    let enabled = 0;
    let keyPool = 0;
    let models = 0;
    for (const p of providers) {
      if (p.enabled) enabled += 1;
      const keys = normalizeProviderKeys(p);
      keyPool += keys.length > 0 ? keys.length : p.has_keys ? p.key_count : 0;
      const activeModels = p.models.filter((m) => m.enabled !== false).length;
      models += activeModels;
    }
    return { enabledCount: enabled, totalKeyPool: keyPool, totalModels: models };
  }, [providers]);

  const filteredProviders = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return providers;
    return providers.filter((p) => {
      const hay = [
        p.id,
        p.name,
        p.base_url,
        p.protocol,
        ...(p.models || []).map((m) => `${m.id} ${m.display_name}`),
      ]
        .join(' ')
        .toLowerCase();
      return hay.includes(q);
    });
  }, [providers, search]);

  async function handleCreate(payload: { provider: ProviderConfig; api_key?: string }) {
    try {
      await api.createProvider(payload);
      onNotify(`已添加「${payload.provider.name}」`, 'ok');
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '添加失败', 'danger');
      throw err;
    }
  }

  async function handleToggleEnabled(p: ProviderWithStatus, next: boolean) {
    setTogglingIds((prev) => ({ ...prev, [p.id]: true }));
    try {
      const updated = await api.updateProvider(p.id, {
        provider: toProviderConfig({ ...p, enabled: next }),
      });
      setProviders((prev) => prev.map((x) => (x.id === updated.id ? updated : x)));
      onNotify(`${updated.name} 已${updated.enabled ? '启用' : '停用'}`, 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '更新失败', 'danger');
    } finally {
      setTogglingIds((prev) => ({ ...prev, [p.id]: false }));
    }
  }

  async function handleTest(id: string) {
    setTestingIds((prev) => ({ ...prev, [id]: true }));
    try {
      const res = await api.testProvider(id);
      setTestResults((prev) => ({ ...prev, [id]: res }));
      onNotify(
        res.ok
          ? `${id} · HTTP ${res.status} · ${res.latency_ms}ms`
          : `${id} 失败 · ${res.message || `HTTP ${res.status}`}`,
        res.ok ? 'ok' : 'danger'
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : '测试失败';
      setTestResults((prev) => ({
        ...prev,
        [id]: { ok: false, status: 0, latency_ms: 0, message: msg },
      }));
      onNotify(msg, 'danger');
    } finally {
      setTestingIds((prev) => ({ ...prev, [id]: false }));
    }
  }

  async function handleFetchModels(id: string) {
    setFetchingIds((prev) => ({ ...prev, [id]: true }));
    try {
      const res = await api.fetchProviderModels(id);
      setProviders((prev) => prev.map((p) => (p.id === id ? res.provider : p)));
      onNotify(`+${res.added} · 共 ${res.total} 模型`, 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '拉取失败', 'danger');
    } finally {
      setFetchingIds((prev) => ({ ...prev, [id]: false }));
    }
  }

  async function handleConfirmDelete() {
    if (!deleteTarget) return;
    const target = deleteTarget;
    try {
      await api.deleteProvider(target.id);
      onNotify(`已删除「${target.name}」`, 'ok');
      setDeleteTarget(null);
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '删除失败', 'danger');
    }
  }

  function handleProviderUpdated(updated: ProviderWithStatus) {
    setProviders((prev) => prev.map((p) => (p.id === updated.id ? updated : p)));
    if (editingProvider && editingProvider.id === updated.id) {
      setEditingProvider(updated);
    }
  }

  return (
    <div class="page-stack">
      <header class="page-head">
        <h1 class="page-title">供应商</h1>
        <div class="page-head-actions">
          {providers.length > 0 && (
            <div class="provider-search-wrap">
              <SearchIcon size={13} class="picker-search-icon" />
              <input
                type="text"
                class="input provider-search-input"
                placeholder="筛选供应商或模型"
                value={search}
                onInput={(e) => setSearch((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
          )}
          <button
            type="button"
            class="btn btn-primary btn-sm"
            onClick={() => setShowAddModal(true)}
          >
            <PlusIcon size={12} />
            <span>添加供应商</span>
          </button>
        </div>
      </header>

      <div class="kpi-strip">
        <div class="kpi-cell">
          <div class="kpi-label">供应商</div>
          <div class="kpi-value">{fmtCount(providers.length)}</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-label">已启用</div>
          <div class="kpi-value">{fmtCount(enabledCount)}</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-label">密钥池</div>
          <div class="kpi-value">{fmtCount(totalKeyPool)}</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-label">模型数</div>
          <div class="kpi-value">{fmtCount(totalModels)}</div>
        </div>
      </div>

      {providers.length === 0 && !loading ? (
        <div class="empty-state-art">
          <PicaLogo size={42} />
          <p class="empty-state-title">暂无供应商</p>
          <button
            type="button"
            class="btn btn-primary btn-sm"
            onClick={() => setShowAddModal(true)}
          >
            <PlusIcon size={12} />
            <span>添加供应商</span>
          </button>
        </div>
      ) : filteredProviders.length === 0 ? (
        <div class="empty-state">无匹配供应商</div>
      ) : (
        <section class="ledger-card">
          <div class="provider-list-rows">
            {filteredProviders.map((p) => {
              const testRes = testResults[p.id];
              const testing = !!testingIds[p.id];
              const fetching = !!fetchingIds[p.id];
              const toggling = !!togglingIds[p.id];
              const expanded = !!expandedModels[p.id];
              const maxPreview = 4;
              const visibleModels = expanded ? p.models : p.models.slice(0, maxPreview);
              const hideCount = p.models.length - maxPreview;

              const keys = normalizeProviderKeys(p);
              const enabledKeyCount = keys.filter((k) => k.enabled !== false).length;
              const enabledModelCount = p.models.filter((m) => m.enabled !== false).length;
              const proxySummary = summarizeProviderProxy(p);
              const proxyLabel = simplifyProxyLabel(proxySummary.label);
              const proxyTag = testRes ? proxyResolvedLabel(testRes.resolved_proxy) : '';

              const keyStatuses = p.key_statuses || [];
              const cooldownKeys = keyStatuses.filter(
                (ks) => ks.enabled && (ks.cooldown_remaining_secs ?? 0) > 0
              );
              const missingSecretKeys = keyStatuses.filter(
                (ks) => ks.enabled && !ks.has_secret
              );
              const maxCooldownSecs = cooldownKeys.reduce(
                (acc, ks) => Math.max(acc, ks.cooldown_remaining_secs ?? 0),
                0
              );
              const skipRedactionActive =
                p.skip_redaction === true ||
                (p.skip_redaction == null && p.kind.type === 'local');

              const missingKey = !p.has_keys && keys.length === 0 && p.kind.type === 'api_key';
              const keyLabel =
                keys.length > 0
                  ? enabledKeyCount < keys.length
                    ? `${enabledKeyCount}/${keys.length} 密钥`
                    : `${keys.length} 密钥`
                  : p.has_keys
                    ? `${p.key_count} 密钥`
                    : p.kind.type === 'local'
                      ? '免密钥'
                      : p.kind.type === 'plugin'
                        ? '插件鉴权'
                        : '未配密钥';
              const keyDotClass =
                missingSecretKeys.length > 0
                  ? 'status-dot danger'
                  : missingKey || cooldownKeys.length > 0
                    ? 'status-dot warn'
                    : p.enabled
                      ? 'status-dot ok'
                      : 'status-dot muted';

              return (
                <article
                  key={p.id}
                  class={p.enabled ? 'provider-row' : 'provider-row disabled'}
                >
                  <div class="provider-row-top">
                    <div class="provider-row-left">
                      <div class="provider-row-head">
                        <ProviderBrandIcon
                          id={p.id}
                          baseUrl={p.base_url}
                          iconUrl={p.icon_url}
                          name={p.name}
                          size={30}
                        />
                        <div class="provider-title-text">
                          <div class="provider-name-row">
                            <span class="provider-name">{p.name}</span>
                            <span class="badge badge-mono">{protocolBadgeLabel(p)}</span>
                            {skipRedactionActive && (
                              <span
                                class="badge"
                                title={
                                  p.skip_redaction === true
                                    ? '已配置跳过隐私脱敏'
                                    : '本地供应商默认跳过隐私脱敏'
                                }
                              >
                                免脱敏
                              </span>
                            )}
                            {cooldownKeys.length > 0 && (
                              <span
                                class="badge badge-warn badge-mono"
                                title={cooldownKeys
                                  .map(
                                    (ks) =>
                                      `${ks.label || ks.key_ref}: 冷却 ${ks.cooldown_remaining_secs}s`
                                  )
                                  .join('\n')}
                              >
                                冷却中 {maxCooldownSecs}s
                              </span>
                            )}
                            {missingSecretKeys.length > 0 && (
                              <span
                                class="badge badge-danger"
                                title={`缺少密钥凭据：${missingSecretKeys
                                  .map((ks) => ks.label || ks.key_ref)
                                  .join(', ')}`}
                              >
                                缺凭据 ×{missingSecretKeys.length}
                              </span>
                            )}
                            <span class="provider-id-sub mono">{p.id}</span>
                          </div>

                          <div class="provider-meta-line mono" title={proxySummary.title}>
                            <button
                              type="button"
                              class="provider-url-btn mono"
                              style={{ marginLeft: 0, display: 'inline', padding: 0 }}
                              title={`复制 ${p.base_url}`}
                              onClick={async () => {
                                const ok = await copyTextToClipboard(p.base_url);
                                if (ok) onNotify(`已复制 ${p.base_url}`, 'ok');
                              }}
                            >
                              <span class="privacy-sensitive">
                                {truncateMiddle(p.base_url, 42)}
                              </span>
                            </button>
                            <span class="dot-sep">·</span>
                            <span>
                              {proxySummary.customUrl
                                ? `${proxyLabel} ${truncateMiddle(proxySummary.customUrl, 20)}`
                                : proxyLabel}
                            </span>
                            <span class="dot-sep">·</span>
                            <span class="status-inline" style={{ gap: '5px' }}>
                              <span class={keyDotClass} />
                              <span style={missingKey ? { color: 'var(--warn)' } : undefined}>
                                {keyLabel}
                              </span>
                            </span>
                            <span class="dot-sep">·</span>
                            <span>{enabledModelCount} 模型</span>
                          </div>
                        </div>
                      </div>

                      {p.models.length > 0 && (
                        <div class="model-chips">
                          {visibleModels.map((m) => (
                            <span
                              key={m.id}
                              class={
                                m.enabled === false
                                  ? 'model-chip mono disabled'
                                  : 'model-chip mono'
                              }
                            >
                              {m.id}
                            </span>
                          ))}
                          {hideCount > 0 && (
                            <button
                              type="button"
                              class="model-chip more mono"
                              onClick={() =>
                                setExpandedModels((prev) => ({
                                  ...prev,
                                  [p.id]: !prev[p.id],
                                }))
                              }
                            >
                              <span>{expanded ? '收起' : `+${hideCount}`}</span>
                              <ChevronDownIcon size={10} class={expanded ? 'flip' : ''} />
                            </button>
                          )}
                        </div>
                      )}

                      {testRes && (
                        <div
                          class="status-inline mono"
                          style={{
                            marginLeft: '41px',
                            marginTop: '4px',
                            fontSize: '11.5px',
                            color: testRes.ok ? 'var(--text-muted)' : 'var(--danger)',
                          }}
                        >
                          <span class={testRes.ok ? 'status-dot ok' : 'status-dot danger'} />
                          <span>
                            {testRes.ok
                              ? `HTTP ${testRes.status} · ${proxyTag ? `${proxyTag} · ` : ''}${testRes.latency_ms}ms`
                              : `${testRes.message || `HTTP ${testRes.status}`}`}
                          </span>
                        </div>
                      )}
                    </div>

                    <div class="provider-row-right">
                      <label class="toggle-switch" title={p.enabled ? '停用' : '启用'}>
                        <input
                          type="checkbox"
                          checked={p.enabled}
                          disabled={toggling}
                          onChange={(e) =>
                            void handleToggleEnabled(
                              p,
                              (e.currentTarget as HTMLInputElement).checked
                            )
                          }
                        />
                        <span class="switch-track" />
                      </label>

                      <div class="provider-row-actions">
                        <button
                          type="button"
                          class="btn btn-ghost btn-xs"
                          disabled={fetching || toggling}
                          onClick={() => void handleFetchModels(p.id)}
                        >
                          {fetching ? '拉取中…' : '拉取'}
                        </button>
                        <button
                          type="button"
                          class="btn btn-ghost btn-xs"
                          disabled={testing || toggling}
                          onClick={() => void handleTest(p.id)}
                        >
                          {testing ? '测试中…' : '测试'}
                        </button>
                        <button
                          type="button"
                          class="btn btn-ghost btn-xs"
                          onClick={() => setEditingProvider(p)}
                        >
                          编辑
                        </button>
                        <button
                          type="button"
                          class="btn btn-ghost btn-xs"
                          style={{ color: 'var(--danger)' }}
                          onClick={() => setDeleteTarget(p)}
                        >
                          删除
                        </button>
                      </div>
                    </div>
                  </div>
                </article>
              );
            })}
          </div>
        </section>
      )}

      {showAddModal && (
        <AddProviderModal
          presets={presets}
          existingProviderIds={existingIds}
          onClose={() => setShowAddModal(false)}
          onCreate={handleCreate}
          onNotify={onNotify}
        />
      )}

      {editingProvider && (
        <EditProviderModal
          provider={editingProvider}
          onClose={() => setEditingProvider(null)}
          onUpdated={handleProviderUpdated}
          onNotify={onNotify}
        />
      )}

      {deleteTarget && (
        <Modal
          title="删除供应商"
          small
          onClose={() => setDeleteTarget(null)}
          footer={
            <>
              <button
                type="button"
                class="btn"
                onClick={() => setDeleteTarget(null)}
              >
                取消
              </button>
              <button
                type="button"
                class="btn btn-danger"
                onClick={() => void handleConfirmDelete()}
              >
                删除
              </button>
            </>
          }
        >
          <p style={{ margin: 0 }}>
            删除 <strong>{deleteTarget.name}</strong>（<code class="mono">{deleteTarget.id}</code>）？密钥引用将一并清理。
          </p>
        </Modal>
      )}
    </div>
  );
}
