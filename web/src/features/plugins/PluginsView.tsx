import { useCallback, useEffect, useMemo, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type {
  PluginEntry,
  PluginModel,
  PluginProbeResponse,
  PluginUpdateRequest,
  QuotaCard,
} from '../../lib/types';
import { CopyButton } from '../../ui/CopyButton';
import { EmptyState } from '../../ui/EmptyState';
import { Modal } from '../../ui/Modal';
import { PlusIcon, RefreshIcon } from '../../ui/icons';
import { PluginCard } from './PluginCard';
import { PluginEditorModal } from './PluginEditorModal';
import styles from './plugins.module.css';

export interface PluginsViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
}

const ONBOARDING_CLI_CMD =
  'pica plugin add opencode-bridge /path/to/pica-opencode-bridge.mjs --provider custom --arg --plugin --arg /path/to/plugin.mjs';

function matchQuotaCardsForPlugin(
  plugin: PluginEntry,
  cards: QuotaCard[]
): QuotaCard[] {
  const providerSet = new Set(plugin.providers);
  return cards.filter(
    (card) =>
      card.source === `plugin:${plugin.id}` ||
      card.source === plugin.id ||
      card.id === `plugin:${plugin.id}` ||
      card.id.startsWith(`plugin:${plugin.id}:`) ||
      (providerSet.size > 0 && providerSet.has(card.provider_id))
  );
}

export function PluginsView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onCountChange,
}: PluginsViewProps) {
  const [plugins, setPlugins] = useState<PluginEntry[]>([]);
  const [quotaCards, setQuotaCards] = useState<QuotaCard[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [loading, setLoading] = useState(true);
  const [busyPlugins, setBusyPlugins] = useState<Record<string, boolean>>({});
  const [probingIds, setProbingIds] = useState<Record<string, boolean>>({});
  const [probes, setProbes] = useState<Record<string, PluginProbeResponse>>({});
  const [probeErrors, setProbeErrors] = useState<Record<string, string>>({});
  const [modelsMap, setModelsMap] = useState<Record<string, PluginModel[]>>({});
  const [loadingModelsIds, setLoadingModelsIds] = useState<Record<string, boolean>>({});
  const [refreshingQuotaIds, setRefreshingQuotaIds] = useState<Record<string, boolean>>({});

  const [editorMode, setEditorMode] = useState<'create' | 'edit' | null>(null);
  const [editingPlugin, setEditingPlugin] = useState<PluginEntry | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<PluginEntry | null>(null);

  const probePluginById = useCallback(async (id: string, signal?: AbortSignal) => {
    setProbingIds((prev) => ({ ...prev, [id]: true }));
    try {
      const res = await api.probePlugin(id);
      if (signal?.aborted) return;
      setProbes((prev) => ({ ...prev, [id]: res }));
      setProbeErrors((prev) => {
        if (!(id in prev)) return prev;
        const next = { ...prev };
        delete next[id];
        return next;
      });
    } catch (err) {
      if (signal?.aborted || isAbortError(err)) return;
      const msg = err instanceof Error ? err.message : '探测失败';
      setProbeErrors((prev) => ({ ...prev, [id]: msg }));
    } finally {
      if (!signal?.aborted) {
        setProbingIds((prev) => ({ ...prev, [id]: false }));
      }
    }
  }, []);

  const loadAll = useCallback(
    async (silent = false, signal?: AbortSignal) => {
      if (!silent) setLoading(true);
      onRefreshingChange?.(true);
      try {
        const [list, quotaRes] = await Promise.all([
          api.plugins(signal),
          api.quotaCards(signal).catch(() => ({ cards: [] as QuotaCard[] })),
        ]);
        if (signal?.aborted) return;
        setPlugins(list);
        setQuotaCards(quotaRes.cards || []);
        setLoaded(true);

        const enabled = list.filter((p) => p.enabled);
        if (enabled.length > 0) {
          void Promise.allSettled(
            enabled.map((p) => probePluginById(p.id, signal))
          );
        }
      } catch (err) {
        if (signal?.aborted || isAbortError(err)) return;
        onNotify(err instanceof Error ? err.message : '加载插件失败', 'danger');
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
          onRefreshingChange?.(false);
        }
      }
    },
    [onNotify, onRefreshingChange, probePluginById]
  );

  useEffect(() => {
    const ac = new AbortController();
    void loadAll(refreshSignal > 0, ac.signal);
    return () => ac.abort();
  }, [loadAll, refreshSignal]);

  useEffect(() => {
    if (loaded) onCountChange?.(plugins.length);
  }, [loaded, plugins.length, onCountChange]);

  const existingIds = useMemo(
    () => new Set(plugins.map((p) => p.id)),
    [plugins]
  );

  async function handleTogglePlugin(p: PluginEntry, enabled: boolean) {
    setBusyPlugins((prev) => ({ ...prev, [p.id]: true }));
    try {
      const updated = await api.updatePlugin(p.id, enabled);
      setPlugins((prev) => prev.map((item) => (item.id === p.id ? updated : item)));
      onNotify(`${p.name} 已${enabled ? '启用' : '停用'}`, 'ok');
      if (enabled) void probePluginById(p.id);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '更新失败', 'danger');
    } finally {
      setBusyPlugins((prev) => ({ ...prev, [p.id]: false }));
    }
  }

  async function handleProbe(p: PluginEntry) {
    await probePluginById(p.id);
  }

  async function handleRefreshQuotas(p: PluginEntry) {
    setRefreshingQuotaIds((prev) => ({ ...prev, [p.id]: true }));
    try {
      const res = await api.refreshPluginQuotas(p.id);
      const cardRes = await api.quotaCards().catch(() => null);
      if (cardRes) setQuotaCards(cardRes.cards || []);
      onNotify(
        res.updated > 0
          ? `已刷新 ${p.name} 的 ${res.updated} 条额度信号`
          : `${p.name} 暂无新额度更新`,
        'ok'
      );
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '刷新额度失败', 'danger');
    } finally {
      setRefreshingQuotaIds((prev) => ({ ...prev, [p.id]: false }));
    }
  }

  async function handleLoadModels(p: PluginEntry) {
    setLoadingModelsIds((prev) => ({ ...prev, [p.id]: true }));
    try {
      const res = await api.pluginModels(p.id);
      setModelsMap((prev) => ({ ...prev, [p.id]: res.models || [] }));
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '获取插件模型失败', 'danger');
    } finally {
      setLoadingModelsIds((prev) => ({ ...prev, [p.id]: false }));
    }
  }

  async function handleCreatePlugin(entry: PluginEntry) {
    const created = await api.createPlugin(entry);
    setPlugins((prev) => [...prev.filter((item) => item.id !== created.id), created]);
    onNotify(`已注册插件「${created.name}」`, 'ok');
    if (created.enabled) void probePluginById(created.id);
  }

  async function handleUpdatePlugin(id: string, req: PluginUpdateRequest) {
    const updated = await api.updatePlugin(id, req);
    setPlugins((prev) => prev.map((item) => (item.id === id ? updated : item)));
    onNotify(`已保存插件「${updated.name}」`, 'ok');
    if (updated.enabled) void probePluginById(id);
  }

  async function confirmDeletePlugin() {
    if (!deleteTarget) return;
    const target = deleteTarget;
    setBusyPlugins((prev) => ({ ...prev, [target.id]: true }));
    try {
      await api.deletePlugin(target.id);
      setPlugins((prev) => prev.filter((item) => item.id !== target.id));
      setDeleteTarget(null);
      onNotify(`已删除插件「${target.name}」`, 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '删除插件失败', 'danger');
    } finally {
      setBusyPlugins((prev) => ({ ...prev, [target.id]: false }));
    }
  }

  const enabledCount = plugins.filter((p) => p.enabled).length;

  return (
    <div class="page-stack">
      <header class="page-head">
        <div class="row-wrap" style={{ gap: '10px' }}>
          <h1 class="page-title">插件</h1>
          {plugins.length > 0 && (
            <span class="page-head-meta tabular">
              {enabledCount}/{plugins.length} 启用 · SHA-256 隔离校验
            </span>
          )}
        </div>
        <div class="page-head-actions">
          <button
            type="button"
            class="btn"
            disabled={loading}
            onClick={() => void loadAll(false)}
          >
            <RefreshIcon size={13} class={loading ? 'spin' : ''} />
            <span>全部探测</span>
          </button>
          <button
            type="button"
            class="btn btn-primary"
            onClick={() => {
              setEditingPlugin(null);
              setEditorMode('create');
            }}
          >
            <PlusIcon size={13} />
            <span>注册插件</span>
          </button>
        </div>
      </header>

      {plugins.length === 0 && !loading ? (
        <EmptyState
          variant="art"
          title="暂无已注册插件"
          description="通过独立进程插件扩展 OAuth 登录、配额查询与 OpenCode Bridge 协议适配，启动前严格校验 SHA-256 摘要并隔离环境变量。"
          action={
            <button
              type="button"
              class="btn btn-primary btn-sm"
              onClick={() => {
                setEditingPlugin(null);
                setEditorMode('create');
              }}
            >
              <PlusIcon size={13} />
              <span>注册第一个插件</span>
            </button>
          }
        >
          <div class={`code-box ${styles.onboardingCodeBox}`}>
            <code>{ONBOARDING_CLI_CMD}</code>
            <CopyButton text={ONBOARDING_CLI_CMD} iconOnly />
          </div>
        </EmptyState>
      ) : (
        <div class={styles.pluginGrid}>
          {plugins.map((p) => (
            <PluginCard
              key={p.id}
              plugin={p}
              probe={probes[p.id] || null}
              probeError={probeErrors[p.id] || null}
              probing={Boolean(probingIds[p.id])}
              models={modelsMap[p.id] || null}
              loadingModels={Boolean(loadingModelsIds[p.id])}
              quotaCards={matchQuotaCardsForPlugin(p, quotaCards)}
              busy={Boolean(busyPlugins[p.id])}
              refreshingQuotas={Boolean(refreshingQuotaIds[p.id])}
              onToggleEnabled={(item, en) => void handleTogglePlugin(item, en)}
              onProbe={(item) => void handleProbe(item)}
              onRefreshQuotas={(item) => void handleRefreshQuotas(item)}
              onLoadModels={(item) => void handleLoadModels(item)}
              onEdit={(item) => {
                setEditingPlugin(item);
                setEditorMode('edit');
              }}
              onDelete={(item) => setDeleteTarget(item)}
              onProbeUpdate={(id, nextProbe) => {
                setProbes((prev) => ({ ...prev, [id]: nextProbe }));
                setProbeErrors((prev) => {
                  if (!(id in prev)) return prev;
                  const next = { ...prev };
                  delete next[id];
                  return next;
                });
              }}
              onNotify={onNotify}
            />
          ))}
        </div>
      )}

      {editorMode && (
        <PluginEditorModal
          key={`${editorMode}:${editingPlugin?.id ?? 'new'}`}
          mode={editorMode}
          plugin={editingPlugin}
          existingIds={existingIds}
          onClose={() => {
            setEditorMode(null);
            setEditingPlugin(null);
          }}
          onCreate={handleCreatePlugin}
          onUpdate={handleUpdatePlugin}
        />
      )}

      {deleteTarget && (
        <Modal
          title="删除插件"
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
                onClick={() => void confirmDeletePlugin()}
              >
                删除
              </button>
            </>
          }
        >
          <p style={{ margin: 0 }}>
            确定移除插件 <strong>{deleteTarget.name}</strong>（
            <code class="mono">{deleteTarget.id}</code>）？这不会删除磁盘上的插件文件。
          </p>
        </Modal>
      )}
    </div>
  );
}
