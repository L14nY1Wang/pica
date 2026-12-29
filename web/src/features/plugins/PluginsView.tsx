import { useCallback, useEffect, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type { PluginEntry } from '../../lib/types';
import { EmptyState } from '../../ui/EmptyState';
import { ProviderBrandIcon } from '../../ui/icons';
import styles from './plugins.module.css';

export interface PluginsViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
}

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
    if (loaded) onCountChange?.(plugins.length);
  }, [loaded, plugins.length, onCountChange]);

  async function handleTogglePlugin(p: PluginEntry, enabled: boolean) {
    setBusyPlugins((prev) => ({ ...prev, [p.id]: true }));
    try {
      const updated = await api.updatePlugin(p.id, enabled);
      setPlugins((prev) => prev.map((item) => (item.id === p.id ? updated : item)));
      onNotify(`${p.name} 已${enabled ? '启用' : '停用'}`, 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '更新失败', 'danger');
    } finally {
      setBusyPlugins((prev) => ({ ...prev, [p.id]: false }));
    }
  }

  return (
    <div class="page-stack">
      <header class="page-head">
        <h1 class="page-title">插件</h1>
      </header>

      {plugins.length === 0 && !loading ? (
        <EmptyState showEmblem={false} title="暂无插件" />
      ) : (
        <div class={styles.pluginGrid}>
          {plugins.map((p) => {
            const busy = Boolean(busyPlugins[p.id]);
            const firstProvider = p.providers[0] || p.id;

            return (
              <article
                key={p.id}
                class={
                  p.enabled
                    ? styles.pluginCard
                    : `${styles.pluginCard} ${styles.disabled}`
                }
              >
                <div class={styles.pluginCardHead}>
                  <div class={styles.pluginCardIdent}>
                    <ProviderBrandIcon id={firstProvider} size={28} />
                    <span class={styles.pluginCardName}>{p.name}</span>
                  </div>
                  <label class="toggle-switch" title={p.enabled ? '停用' : '启用'}>
                    <input
                      type="checkbox"
                      checked={p.enabled}
                      disabled={busy}
                      onChange={(e) =>
                        void handleTogglePlugin(
                          p,
                          (e.currentTarget as HTMLInputElement).checked
                        )
                      }
                    />
                    <span class="switch-track" />
                  </label>
                </div>
              </article>
            );
          })}
        </div>
      )}
    </div>
  );
}
