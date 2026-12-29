import type {
  ProviderWithStatus,
  ProxyMode,
  RoutingStrategy,
  WireProtocol,
} from '../../lib/types';
import {
  PROTOCOL_LABELS,
  PROTOCOL_OPTIONS,
  PROTOCOL_SHORT,
  STRATEGY_META,
  STRATEGY_OPTIONS,
} from '../../lib/utils/index.ts';
import { ProxyModeField } from '../../ui/FormFields';
import { PluginAuthPanel } from '../plugins/PluginAuthPanel';
import { ProviderIconField } from './ProviderIconField';
import styles from './providers.module.css';

const KEY_STRATEGY_OPTIONS = STRATEGY_OPTIONS.map((id) => ({
  id,
  label: STRATEGY_META[id].label,
}));

export interface ProviderGeneralTabProps {
  current: ProviderWithStatus;
  name: string;
  protocol: WireProtocol;
  baseUrl: string;
  iconUrl: string;
  previewIconUrl: string | null;
  proxyMode: ProxyMode;
  keyStrategy: RoutingStrategy;
  timeoutSecs: string;
  onNameChange: (value: string) => void;
  onProtocolChange: (value: WireProtocol) => void;
  onBaseUrlChange: (value: string) => void;
  onIconUrlChange: (value: string) => void;
  onIconClearedChange: (cleared: boolean) => void;
  onProxyModeChange: (value: ProxyMode) => void;
  onKeyStrategyChange: (value: RoutingStrategy) => void;
  onTimeoutSecsChange: (value: string) => void;
  onCurrentUpdated: (updated: ProviderWithStatus) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

export function ProviderGeneralTab({
  current,
  name,
  protocol,
  baseUrl,
  iconUrl,
  previewIconUrl,
  proxyMode,
  keyStrategy,
  timeoutSecs,
  onNameChange,
  onProtocolChange,
  onBaseUrlChange,
  onIconUrlChange,
  onIconClearedChange,
  onProxyModeChange,
  onKeyStrategyChange,
  onTimeoutSecsChange,
  onCurrentUpdated,
  onNotify,
}: ProviderGeneralTabProps) {
  return (
    <div class={styles.settingsPanel}>
      <div class={styles.settingsRow}>
        <div class={styles.settingsRowLabel}>
          <label for="edit-prov-name">名称</label>
        </div>
        <div class={styles.settingsRowControl}>
          <input
            id="edit-prov-name"
            class="input"
            value={name}
            onInput={(e) => onNameChange((e.currentTarget as HTMLInputElement).value)}
          />
        </div>
      </div>

      <div class={styles.settingsRow}>
        <div class={styles.settingsRowLabel}>
          <span>协议</span>
        </div>
        <div class={styles.settingsRowControl}>
          <div class="seg-group full">
            {PROTOCOL_OPTIONS.map((pr) => (
              <button
                key={pr}
                type="button"
                class={protocol === pr ? 'seg-btn active' : 'seg-btn'}
                title={PROTOCOL_LABELS[pr]}
                onClick={() => onProtocolChange(pr)}
              >
                {PROTOCOL_SHORT[pr]}
              </button>
            ))}
          </div>
        </div>
      </div>

      <div class={styles.settingsRow}>
        <div class={styles.settingsRowLabel}>
          <label for="edit-prov-url">Base URL</label>
        </div>
        <div class={styles.settingsRowControl}>
          <input
            id="edit-prov-url"
            class="input mono privacy-sensitive"
            value={baseUrl}
            onInput={(e) => onBaseUrlChange((e.currentTarget as HTMLInputElement).value)}
          />
        </div>
      </div>

      <ProviderIconField
        current={current}
        name={name}
        baseUrl={baseUrl}
        iconUrl={iconUrl}
        previewIconUrl={previewIconUrl}
        onIconUrlChange={onIconUrlChange}
        onIconClearedChange={onIconClearedChange}
        onCurrentUpdated={onCurrentUpdated}
        onNotify={onNotify}
      />

      <div class={styles.settingsRow}>
        <div class={styles.settingsRowLabel}>
          <span>代理</span>
        </div>
        <div class={`${styles.settingsRowControl} stack-sm`}>
          <ProxyModeField value={proxyMode} onChange={onProxyModeChange} />
        </div>
      </div>

      {current.kind.type === 'plugin' && (
        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>
            <span>插件鉴权</span>
          </div>
          <div class={styles.settingsRowControl}>
            <PluginAuthPanel
              pluginId={current.kind.plugin_id}
              defaultSite={current.id}
              onNotify={onNotify}
            />
          </div>
        </div>
      )}

      {current.kind.type === 'api_key' && (
        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>
            <label for="edit-prov-key-strategy">密钥策略</label>
          </div>
          <div class={styles.settingsRowControl}>
            <select
              id="edit-prov-key-strategy"
              class="select"
              value={keyStrategy}
              onChange={(e) =>
                onKeyStrategyChange(
                  (e.currentTarget as HTMLSelectElement).value as RoutingStrategy
                )
              }
            >
              {KEY_STRATEGY_OPTIONS.map((opt) => (
                <option key={opt.id} value={opt.id}>
                  {opt.label}
                </option>
              ))}
            </select>
          </div>
        </div>
      )}

      <div class={styles.settingsRow}>
        <div class={styles.settingsRowLabel}>
          <label for="edit-prov-timeout">超时 (秒)</label>
        </div>
        <div class={styles.settingsRowControl}>
          <input
            id="edit-prov-timeout"
            type="number"
            min={1}
            class="input mono ttl-input"
            value={timeoutSecs}
            placeholder="继承全局"
            onInput={(e) =>
              onTimeoutSecsChange((e.currentTarget as HTMLInputElement).value)
            }
          />
        </div>
      </div>
    </div>
  );
}
