import type { PluginEntry } from '../../lib/types';
import { ProviderBrandIcon } from '../../ui/icons';
import styles from './plugins.module.css';

export interface PluginCardProps {
  plugin: PluginEntry;
  busy?: boolean;
  onToggleEnabled: (plugin: PluginEntry, enabled: boolean) => void;
}

export function PluginCard({
  plugin,
  busy = false,
  onToggleEnabled,
}: PluginCardProps) {
  const firstProvider = plugin.providers[0] || plugin.id;
  const versionText = (plugin.version || '').trim();
  const descriptionText =
    (plugin.description || '').trim() ||
    (plugin.providers.length > 0
      ? `提供 ${plugin.providers.join(' / ')} 扩展支持`
      : '独立进程扩展插件');

  return (
    <article
      class={
        plugin.enabled
          ? styles.pluginCard
          : `${styles.pluginCard} ${styles.disabled}`
      }
    >
      <div class={styles.pluginCardHead}>
        <div class={styles.pluginCardIdent}>
          <ProviderBrandIcon id={firstProvider} name={plugin.name} size={32} />
          <div class={styles.pluginIdentText}>
            <div class={styles.pluginTitleRow}>
              <span class={styles.pluginCardName} title={plugin.name}>
                {plugin.name}
              </span>
              {versionText && (
                <span class="badge badge-mono">
                  {versionText.startsWith('v') ? versionText : `v${versionText}`}
                </span>
              )}
            </div>
            <div class={styles.pluginIdLine}>
              <span class="mono">{plugin.id}</span>
            </div>
          </div>
        </div>

        <label
          class="toggle-switch"
          title={plugin.enabled ? '停用插件' : '启用插件'}
        >
          <input
            type="checkbox"
            checked={plugin.enabled}
            disabled={busy}
            aria-label={plugin.enabled ? `停用 ${plugin.name}` : `启用 ${plugin.name}`}
            onChange={(e) => {
              const el = e.currentTarget as HTMLInputElement;
              const nextEnabled = el.checked;
              // Keep controlled visual state aligned until async toggle commits.
              el.checked = plugin.enabled;
              onToggleEnabled(plugin, nextEnabled);
            }}
          />
          <span class="switch-track" />
        </label>
      </div>

      <p class={styles.pluginDescription}>{descriptionText}</p>

      {plugin.providers.length > 0 && (
        <div class={styles.pluginPillsRow}>
          {plugin.providers.map((pid) => (
            <span key={pid} class="tag-pill mono">
              {pid}
            </span>
          ))}
        </div>
      )}
    </article>
  );
}
