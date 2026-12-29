import { useState } from 'preact/hooks';
import { api } from '../../lib/api';
import { invalidateProviderWebIcon } from '../../lib/providerIcons';
import type { ProviderWithStatus } from '../../lib/types';
import { ProviderBrandIcon } from '../../ui/icons';
import styles from './providers.module.css';

export interface ProviderIconFieldProps {
  current: ProviderWithStatus;
  name: string;
  baseUrl: string;
  iconUrl: string;
  previewIconUrl: string | null;
  onIconUrlChange: (value: string) => void;
  onIconClearedChange: (cleared: boolean) => void;
  onCurrentUpdated: (updated: ProviderWithStatus) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

export function ProviderIconField({
  current,
  name,
  baseUrl,
  iconUrl,
  previewIconUrl,
  onIconUrlChange,
  onIconClearedChange,
  onCurrentUpdated,
  onNotify,
}: ProviderIconFieldProps) {
  const [iconBusy, setIconBusy] = useState<'fetch' | 'reset' | null>(null);

  async function handleFetchIcon() {
    setIconBusy('fetch');
    try {
      const explicitUrl = iconUrl.trim();
      const res = await api.fetchProviderIcon(current.id, explicitUrl || undefined);
      const dataUrl = res.found && res.data_url ? res.data_url : null;
      invalidateProviderWebIcon(current.id, dataUrl);
      if (explicitUrl) {
        onIconClearedChange(false);
        onCurrentUpdated({ ...current, icon_url: explicitUrl });
      }
      if (dataUrl) {
        onNotify('已获取图标', 'ok');
      } else {
        onNotify('未找到网页图标', 'info');
      }
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '抓取图标失败', 'danger');
    } finally {
      setIconBusy(null);
    }
  }

  async function handleResetIcon() {
    setIconBusy('reset');
    try {
      await api.deleteProviderIcon(current.id);
      invalidateProviderWebIcon(current.id, null);
      onIconUrlChange('');
      onIconClearedChange(true);
      onCurrentUpdated({ ...current, icon_url: null });
      onNotify('已重置图标', 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '重置图标失败', 'danger');
    } finally {
      setIconBusy(null);
    }
  }

  return (
    <div class={styles.settingsRow}>
      <div class={styles.settingsRowLabel}>
        <label for="edit-prov-icon-url">图标</label>
      </div>
      <div class={styles.settingsRowControl}>
        <div class={styles.iconRowControl}>
          <ProviderBrandIcon
            id={current.id}
            baseUrl={baseUrl}
            iconUrl={previewIconUrl}
            name={name || current.name}
            size={32}
          />
          <input
            id="edit-prov-icon-url"
            class={`input mono privacy-sensitive ${styles.iconUrlInput}`}
            value={iconUrl}
            placeholder="官网或图片链接（留空自动抓取）"
            onInput={(e) => {
              const nextVal = (e.currentTarget as HTMLInputElement).value;
              onIconUrlChange(nextVal);
              if (nextVal.trim()) onIconClearedChange(false);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault();
                void handleFetchIcon();
              }
            }}
          />
          <div class={styles.iconRowActions}>
            <button
              type="button"
              class="btn btn-sm"
              disabled={iconBusy !== null}
              onClick={() => void handleFetchIcon()}
            >
              {iconBusy === 'fetch' ? '抓取中…' : '抓取'}
            </button>
            <button
              type="button"
              class="btn btn-sm btn-ghost"
              disabled={iconBusy !== null}
              onClick={() => void handleResetIcon()}
            >
              {iconBusy === 'reset' ? '重置中…' : '重置'}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
