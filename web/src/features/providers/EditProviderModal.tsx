import { useState } from 'preact/hooks';
import { api } from '../../lib/api';
import {
  normalizeModelForEdit,
  resolveProviderIconUrlForSave,
} from '../../lib/catalogMatch.ts';
import type {
  ModelInfo,
  ProviderConfig,
  ProviderKeyEntry,
  ProviderWithStatus,
  ProxyMode,
  RoutingStrategy,
  WireProtocol,
} from '../../lib/types';
import {
  normalizeProviderKeys,
  normalizeProxyMode,
  resolveProviderProxyMode,
} from '../../lib/utils/index.ts';
import { ProviderBrandIcon } from '../../ui/icons';
import { Modal } from '../../ui/Modal';
import { type KeyValueRow, ProviderAdvancedTab } from './ProviderAdvancedTab';
import { ProviderGeneralTab } from './ProviderGeneralTab';
import { ProviderKeysTab } from './ProviderKeysTab';
import { ProviderModelsTab } from './ProviderModelsTab';
import styles from './providers.module.css';

export interface EditProviderModalProps {
  provider: ProviderWithStatus;
  onClose: () => void;
  onUpdated: (updated: ProviderWithStatus) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

type EditTab = 'basic' | 'keys' | 'models' | 'headers';

export function EditProviderModal({
  provider,
  onClose,
  onUpdated,
  onNotify,
}: EditProviderModalProps) {
  const [current, setCurrent] = useState<ProviderWithStatus>(provider);
  const [tab, setTab] = useState<EditTab>('basic');

  const [name, setName] = useState(provider.name);
  const [protocol, setProtocol] = useState<WireProtocol>(provider.protocol);
  const [baseUrl, setBaseUrl] = useState(provider.base_url);
  const [iconUrl, setIconUrl] = useState(
    provider.icon_url && !provider.icon_url.startsWith('data:')
      ? provider.icon_url
      : ''
  );
  const [iconCleared, setIconCleared] = useState(false);
  const [enabled, setEnabled] = useState(provider.enabled);
  const [proxyMode, setProxyMode] = useState<ProxyMode>(
    resolveProviderProxyMode(provider)
  );
  const [keyStrategy, setKeyStrategy] = useState<RoutingStrategy>(
    provider.key_strategy || 'order'
  );
  const [timeoutSecs, setTimeoutSecs] = useState<string>(
    provider.timeout_secs != null && provider.timeout_secs > 0
      ? String(provider.timeout_secs)
      : ''
  );

  const [keys, setKeys] = useState<ProviderKeyEntry[]>(() =>
    normalizeProviderKeys(provider)
  );
  const [keyBusy, setKeyBusy] = useState(false);

  const [models, setModels] = useState<ModelInfo[]>(() =>
    (provider.models || []).map(normalizeModelForEdit)
  );

  const [headers, setHeaders] = useState<KeyValueRow[]>(
    Object.entries(provider.extra_headers || {}).map(([key, value]) => ({ key, value }))
  );
  const [queryParams, setQueryParams] = useState<KeyValueRow[]>(
    Object.entries(provider.extra_query_params || {}).map(([key, value]) => ({
      key,
      value,
    }))
  );
  const [skipRedaction, setSkipRedaction] = useState<boolean | null>(
    provider.skip_redaction ?? null
  );

  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);

  const inlineStoredIconUrl =
    current.icon_url && current.icon_url.startsWith('data:')
      ? current.icon_url
      : null;

  function syncCurrent(updated: ProviderWithStatus) {
    setCurrent(updated);
    onUpdated(updated);
  }

  function buildPayload(): ProviderConfig {
    const extra_headers: Record<string, string> = {};
    for (const h of headers) {
      const k = h.key.trim();
      if (k) extra_headers[k] = h.value.trim();
    }
    const extra_query_params: Record<string, string> = {};
    for (const q of queryParams) {
      const k = q.key.trim();
      if (k) extra_query_params[k] = q.value.trim();
    }
    const finalKeys = keys.map((k) => ({
      ...k,
      proxy_mode:
        k.proxy_mode.mode === 'custom'
          ? { mode: 'custom' as const, url: k.proxy_mode.url.trim() }
          : k.proxy_mode,
    }));
    const normalizedProxy = normalizeProxyMode(proxyMode);
    const proxyUrl =
      normalizedProxy.mode === 'custom' ? normalizedProxy.url.trim() : '';
    const parsedTimeout = timeoutSecs.trim() ? Number(timeoutSecs.trim()) : NaN;
    const resolvedIconUrl = resolveProviderIconUrlForSave(
      iconUrl,
      inlineStoredIconUrl,
      iconCleared
    );

    return {
      id: current.id,
      name: name.trim() || current.id,
      kind: current.kind,
      protocol,
      base_url: baseUrl.trim(),
      icon_url: resolvedIconUrl,
      models: models.map((m) => ({
        ...m,
        display_name: (m.display_name || '').trim() || m.id,
        upstream_id: (m.upstream_id || '').trim() || null,
        user_modified: Boolean(m.user_modified),
        cache_write_price_per_m:
          Number.isFinite(m.cache_write_price_per_m) &&
          (m.cache_write_price_per_m ?? 0) >= 0
            ? m.cache_write_price_per_m!
            : 0,
        supports_vision: !!m.supports_vision,
        reasoning_levels: Array.isArray(m.reasoning_levels) ? m.reasoning_levels : [],
        enabled: m.enabled !== false,
      })),
      key_refs: finalKeys.map((k) => k.key_ref),
      keys: finalKeys,
      enabled,
      proxy: normalizedProxy.mode === 'custom' ? proxyUrl || null : null,
      proxy_mode:
        normalizedProxy.mode === 'custom'
          ? { mode: 'custom', url: proxyUrl }
          : normalizedProxy,
      key_strategy: keyStrategy,
      timeout_secs:
        Number.isFinite(parsedTimeout) && parsedTimeout > 0
          ? Math.floor(parsedTimeout)
          : null,
      extra_headers,
      extra_query_params,
      skip_redaction: skipRedaction,
    };
  }

  async function handleSave(e: Event) {
    e.preventDefault();
    if (!baseUrl.trim()) {
      setFormError('Base URL 不能为空');
      onNotify('Base URL 不能为空', 'danger');
      setTab('basic');
      return;
    }
    setFormError(null);
    setSaving(true);
    try {
      const payload = buildPayload();
      const updated = await api.updateProvider(current.id, { provider: payload });
      syncCurrent(updated);
      onNotify(`已保存「${updated.name}」`, 'ok');
      onClose();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '保存失败', 'danger');
    } finally {
      setSaving(false);
    }
  }

  const previewIconUrl =
    iconUrl.trim() || (!iconCleared ? inlineStoredIconUrl : null);

  return (
    <Modal
      title={`编辑 · ${current.name}`}
      wide
      onClose={onClose}
      footer={
        <>
          {formError && <span class={styles.modalFooterError}>{formError}</span>}
          <div style={{ flex: 1 }} />
          <button type="button" class="btn" onClick={onClose} disabled={saving}>
            取消
          </button>
          <button
            type="submit"
            form="edit-provider-form"
            class="btn btn-primary"
            disabled={saving}
          >
            {saving ? '保存中…' : '保存'}
          </button>
        </>
      }
    >
      <form id="edit-provider-form" class="stack" onSubmit={handleSave}>
        <div class={`${styles.selectedPresetHead} ${styles.editModalHead}`}>
          <ProviderBrandIcon
            id={current.id}
            baseUrl={baseUrl}
            iconUrl={previewIconUrl}
            name={name || current.name}
            size={32}
          />
          <div style={{ minWidth: 0, flex: 1 }}>
            <div class={styles.selectedPresetName}>{name || current.name}</div>
            <div class={`${styles.selectedPresetMeta} mono`}>{current.id}</div>
          </div>
          <label class="switch">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(e) => setEnabled((e.currentTarget as HTMLInputElement).checked)}
            />
            <span class="switch-track" />
          </label>
        </div>

        <div class={styles.modalTabsBar}>
          <div class="seg-group full tabular">
            <button
              type="button"
              class={tab === 'basic' ? 'seg-btn active' : 'seg-btn'}
              onClick={() => setTab('basic')}
            >
              基础
            </button>
            <button
              type="button"
              class={tab === 'keys' ? 'seg-btn active' : 'seg-btn'}
              onClick={() => setTab('keys')}
            >
              {current.kind.type === 'plugin' ? '插件鉴权' : `密钥 (${keys.length})`}
            </button>
            <button
              type="button"
              class={tab === 'models' ? 'seg-btn active' : 'seg-btn'}
              onClick={() => setTab('models')}
            >
              模型 ({models.length})
            </button>
            <button
              type="button"
              class={tab === 'headers' ? 'seg-btn active' : 'seg-btn'}
              onClick={() => setTab('headers')}
            >
              高级
              {headers.length + queryParams.length > 0
                ? ` (${headers.length + queryParams.length})`
                : ''}
            </button>
          </div>
        </div>

        {tab === 'basic' && (
          <ProviderGeneralTab
            current={current}
            name={name}
            protocol={protocol}
            baseUrl={baseUrl}
            iconUrl={iconUrl}
            previewIconUrl={previewIconUrl}
            proxyMode={proxyMode}
            keyStrategy={keyStrategy}
            timeoutSecs={timeoutSecs}
            onNameChange={setName}
            onProtocolChange={setProtocol}
            onBaseUrlChange={setBaseUrl}
            onIconUrlChange={setIconUrl}
            onIconClearedChange={setIconCleared}
            onProxyModeChange={setProxyMode}
            onKeyStrategyChange={setKeyStrategy}
            onTimeoutSecsChange={setTimeoutSecs}
            onCurrentUpdated={syncCurrent}
            onNotify={onNotify}
          />
        )}

        {tab === 'keys' && (
          <ProviderKeysTab
            current={current}
            keys={keys}
            keyBusy={keyBusy}
            onKeyBusyChange={setKeyBusy}
            onKeysChange={setKeys}
            onCurrentUpdated={syncCurrent}
            onNotify={onNotify}
          />
        )}

        {tab === 'models' && (
          <ProviderModelsTab
            providerId={current.id}
            models={models}
            keyBusy={keyBusy}
            onModelsChange={setModels}
            onProviderFetched={syncCurrent}
            onNotify={onNotify}
          />
        )}

        {tab === 'headers' && (
          <ProviderAdvancedTab
            skipRedaction={skipRedaction}
            headers={headers}
            queryParams={queryParams}
            onSkipRedactionChange={setSkipRedaction}
            onHeadersChange={setHeaders}
            onQueryParamsChange={setQueryParams}
          />
        )}
      </form>
    </Modal>
  );
}
