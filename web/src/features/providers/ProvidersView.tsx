import { useCallback, useEffect, useMemo, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type {
  ProviderConfig,
  ProviderPreset,
  ProviderTestResult,
  ProviderWithStatus,
} from '../../lib/types';
import { fmtCount, normalizeProviderKeys } from '../../lib/utils/index.ts';
import { EmptyState } from '../../ui/EmptyState';
import { PlusIcon, SearchIcon } from '../../ui/icons';
import { Modal } from '../../ui/Modal';
import { AddProviderModal } from './AddProviderModal';
import { EditProviderModal } from './EditProviderModal';
import { ProviderRow } from './ProviderRow';
import styles from './providers.module.css';

export interface ProvidersViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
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
            <div class={styles.providerSearchWrap}>
              <SearchIcon size={13} class="picker-search-icon" />
              <input
                type="text"
                class={`input ${styles.providerSearchInput}`}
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
        <EmptyState
          title="暂无供应商"
          action={
            <button
              type="button"
              class="btn btn-primary btn-sm"
              onClick={() => setShowAddModal(true)}
            >
              <PlusIcon size={12} />
              <span>添加供应商</span>
            </button>
          }
        />
      ) : filteredProviders.length === 0 ? (
        <EmptyState variant="compact" title="无匹配供应商" />
      ) : (
        <section class="ledger-card">
          <div class={styles.providerListRows}>
            {filteredProviders.map((p) => (
              <ProviderRow
                key={p.id}
                provider={p}
                testRes={testResults[p.id]}
                testing={!!testingIds[p.id]}
                fetching={!!fetchingIds[p.id]}
                toggling={!!togglingIds[p.id]}
                expanded={!!expandedModels[p.id]}
                onToggleExpanded={() =>
                  setExpandedModels((prev) => ({
                    ...prev,
                    [p.id]: !prev[p.id],
                  }))
                }
                onToggleEnabled={(next) => void handleToggleEnabled(p, next)}
                onFetchModels={() => void handleFetchModels(p.id)}
                onTest={() => void handleTest(p.id)}
                onEdit={() => setEditingProvider(p)}
                onDelete={() => setDeleteTarget(p)}
                onNotify={onNotify}
              />
            ))}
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
