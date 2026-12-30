import { useCallback, useEffect, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type { PluginEntry } from '../../lib/types';
import { CopyButton } from '../../ui/CopyButton';
import { EmptyState } from '../../ui/EmptyState';
import { PluginCard } from './PluginCard';
import styles from './plugins.module.css';

export interface PluginsViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
}

const ONBOARDING_CLI_CMD =
  'pica plugin add opencode-bridge /path/to/pica-opencode-bridge.mjs --provider custom --arg --plugin --arg /path/to/plugin.mjs';

export function PluginsView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onCountChange,
}: PluginsViewProps) {
  const [plugins, setPlugins] = useState<PluginEntry[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [loading, setLoading] = useState(true);
  const [busyPlugins, setBusyPlugins] = useState<Record<string, boolean>>({});

  const loadAll = useCallback(
    async (silent = false, signal?: AbortSignal) => {
      if (!silent) setLoading(true);
      onRefreshingChange?.(true);
      try {
        const list = await api.plugins(signal);
        if (signal?.aborted) return;
        setPlugins(list);
        setLoaded(true);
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
    [onNotify, onRefreshingChange]
  );

  useEffect(() => {
    const ac = new AbortController();
    void loadAll(refreshSignal > 0, ac.signal);
    return () => ac.abort();
  }, [loadAll, refreshSignal]);

  useEffect(() => {
    if (loaded) onCountChange?.(plugins.length);
  }, [loaded, plugins.length, onCountChange]);

  async function handleTogglePlugin(p: PluginEntry, enabled: boolean) {
    setBusyPlugins((prev) => ({ ...prev, [p.id]: true }));
    try {
      const updated = await api.updatePlugin(p.id, enabled);
      setPlugins((prev) =>
        prev.map((item) =>
          item.id === p.id
            ? {
                ...updated,
                version: updated.version ?? item.version,
                description: updated.description ?? item.description,
              }
            : item
        )
      );
      onNotify(`${p.name} 已${enabled ? '启用' : '停用'}`, 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '更新失败', 'danger');
    } finally {
      setBusyPlugins((prev) => ({ ...prev, [p.id]: false }));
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
              {enabledCount}/{plugins.length} 启用
            </span>
          )}
        </div>
      </header>

      {plugins.length === 0 && !loading ? (
        <EmptyState
          variant="art"
          title="暂无已安装插件"
          description="通过独立进程插件扩展认证、配额或协议适配，可使用 CLI 注册插件。"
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
              busy={Boolean(busyPlugins[p.id])}
              onToggleEnabled={(item, en) => void handleTogglePlugin(item, en)}
            />
          ))}
        </div>
      )}
    </div>
  );
}
