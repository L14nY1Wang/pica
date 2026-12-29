import { useState } from 'preact/hooks';
import { api } from '../api';
import { normalizeModelForEdit, resolveProviderIconUrlForSave } from '../catalogMatch';
import type {
  ModelInfo,
  ProviderConfig,
  ProviderKeyEntry,
  ProviderWithStatus,
  ProxyMode,
  RoutingStrategy,
  WireProtocol,
} from '../types';
import {
  PlusIcon,
  ProviderBrandIcon,
  TrashIcon,
  invalidateProviderWebIcon,
} from '../icons';
import {
  PROTOCOL_LABELS,
  PROTOCOL_OPTIONS,
  PROTOCOL_SHORT,
  STRATEGY_META,
  STRATEGY_OPTIONS,
  normalizeProviderKeys,
  normalizeProxyMode,
  resolveProviderProxyMode,
} from '../utils';
import { ProxyModeField } from './FormFields';
import { Modal } from './Modal';
import { PluginAuthPanel } from './PluginAuthPanel';
import { ProviderKeysTab } from './ProviderKeysTab';
import { ProviderModelsTab } from './ProviderModelsTab';

interface EditProviderModalProps {
  provider: ProviderWithStatus;
  onClose: () => void;
  onUpdated: (updated: ProviderWithStatus) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

interface HeaderRow {
  key: string;
  value: string;
}

type EditTab = 'basic' | 'keys' | 'models' | 'headers';

const KEY_STRATEGY_OPTIONS = STRATEGY_OPTIONS.map((id) => ({
  id,
  label: STRATEGY_META[id].label,
}));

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
  const [iconBusy, setIconBusy] = useState<'fetch' | 'reset' | null>(null);
  const [proxyMode, setProxyMode] = useState<ProxyMode>(resolveProviderProxyMode(provider));
  const [keyStrategy, setKeyStrategy] = useState<RoutingStrategy>(
    provider.key_strategy || 'order'
  );
  const [timeoutSecs, setTimeoutSecs] = useState<string>(
    provider.timeout_secs != null && provider.timeout_secs > 0
      ? String(provider.timeout_secs)
      : ''
  );

  const [keys, setKeys] = useState<ProviderKeyEntry[]>(() => normalizeProviderKeys(provider));
  const [keyBusy, setKeyBusy] = useState(false);

  const [models, setModels] = useState<ModelInfo[]>(() =>
    (provider.models || []).map(normalizeModelForEdit)
  );

  const [headers, setHeaders] = useState<HeaderRow[]>(
    Object.entries(provider.extra_headers || {}).map(([key, value]) => ({ key, value }))
  );
  const [queryParams, setQueryParams] = useState<HeaderRow[]>(
    Object.entries(provider.extra_query_params || {}).map(([key, value]) => ({ key, value }))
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
          Number.isFinite(m.cache_write_price_per_m) && (m.cache_write_price_per_m ?? 0) >= 0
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

  async function handleFetchIcon() {
    setIconBusy('fetch');
    try {
      const explicitUrl = iconUrl.trim();
      const res = await api.fetchProviderIcon(current.id, explicitUrl || undefined);
      const dataUrl = res.found && res.data_url ? res.data_url : null;
      invalidateProviderWebIcon(current.id, dataUrl);
      if (explicitUrl) {
        setIconCleared(false);
        syncCurrent({ ...current, icon_url: explicitUrl });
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
      setIconUrl('');
      setIconCleared(true);
      syncCurrent({ ...current, icon_url: null });
      onNotify('已重置图标', 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '重置图标失败', 'danger');
    } finally {
      setIconBusy(null);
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
          {formError && <span class="modal-footer-error">{formError}</span>}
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
        <div class="selected-preset-head edit-modal-head">
          <ProviderBrandIcon
            id={current.id}
            baseUrl={baseUrl}
            iconUrl={previewIconUrl}
            name={name || current.name}
            size={32}
          />
          <div style={{ minWidth: 0, flex: 1 }}>
            <div class="selected-preset-name">{name || current.name}</div>
            <div class="selected-preset-meta mono">{current.id}</div>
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

        <div class="modal-tabs-bar">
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
          <div class="settings-panel">
            <div class="settings-row">
              <div class="settings-row-label">
                <label for="edit-prov-name">名称</label>
              </div>
              <div class="settings-row-control">
                <input
                  id="edit-prov-name"
                  class="input"
                  value={name}
                  onInput={(e) => setName((e.currentTarget as HTMLInputElement).value)}
                />
              </div>
            </div>

            <div class="settings-row">
              <div class="settings-row-label">
                <span>协议</span>
              </div>
              <div class="settings-row-control">
                <div class="seg-group full">
                  {PROTOCOL_OPTIONS.map((pr) => (
                    <button
                      key={pr}
                      type="button"
                      class={protocol === pr ? 'seg-btn active' : 'seg-btn'}
                      title={PROTOCOL_LABELS[pr]}
                      onClick={() => setProtocol(pr)}
                    >
                      {PROTOCOL_SHORT[pr]}
                    </button>
                  ))}
                </div>
              </div>
            </div>

            <div class="settings-row">
              <div class="settings-row-label">
                <label for="edit-prov-url">Base URL</label>
              </div>
              <div class="settings-row-control">
                <input
                  id="edit-prov-url"
                  class="input mono privacy-sensitive"
                  value={baseUrl}
                  onInput={(e) => setBaseUrl((e.currentTarget as HTMLInputElement).value)}
                />
              </div>
            </div>

            <div class="settings-row">
              <div class="settings-row-label">
                <label for="edit-prov-icon-url">图标</label>
              </div>
              <div class="settings-row-control">
                <div class="icon-row-control">
                  <ProviderBrandIcon
                    id={current.id}
                    baseUrl={baseUrl}
                    iconUrl={previewIconUrl}
                    name={name || current.name}
                    size={32}
                  />
                  <input
                    id="edit-prov-icon-url"
                    class="input mono privacy-sensitive icon-url-input"
                    value={iconUrl}
                    placeholder="官网或图片链接（留空自动抓取）"
                    onInput={(e) => {
                      const nextVal = (e.currentTarget as HTMLInputElement).value;
                      setIconUrl(nextVal);
                      if (nextVal.trim()) setIconCleared(false);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault();
                        void handleFetchIcon();
                      }
                    }}
                  />
                  <div class="icon-row-actions">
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

            <div class="settings-row">
              <div class="settings-row-label">
                <span>代理</span>
              </div>
              <div class="settings-row-control stack-sm">
                <ProxyModeField value={proxyMode} onChange={setProxyMode} />
              </div>
            </div>

            {current.kind.type === 'plugin' && (
              <div class="settings-row">
                <div class="settings-row-label">
                  <span>插件鉴权</span>
                </div>
                <div class="settings-row-control">
                  <PluginAuthPanel
                    pluginId={current.kind.plugin_id}
                    defaultSite={current.id}
                    onNotify={onNotify}
                  />
                </div>
              </div>
            )}

            {current.kind.type === 'api_key' && (
              <div class="settings-row">
                <div class="settings-row-label">
                  <label for="edit-prov-key-strategy">密钥策略</label>
                </div>
                <div class="settings-row-control">
                  <select
                    id="edit-prov-key-strategy"
                    class="select"
                    value={keyStrategy}
                    onChange={(e) =>
                      setKeyStrategy(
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

            <div class="settings-row">
              <div class="settings-row-label">
                <label for="edit-prov-timeout">超时 (秒)</label>
              </div>
              <div class="settings-row-control">
                <input
                  id="edit-prov-timeout"
                  type="number"
                  min={1}
                  class="input mono ttl-input"
                  value={timeoutSecs}
                  placeholder="继承全局"
                  onInput={(e) =>
                    setTimeoutSecs((e.currentTarget as HTMLInputElement).value)
                  }
                />
              </div>
            </div>
          </div>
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
          <div class="stack">
            <div class="settings-panel">
              <div class="settings-row">
                <div class="settings-row-label">
                  <span>隐私脱敏策略</span>
                </div>
                <div class="settings-row-control">
                  <div class="seg-group full">
                    {(
                      [
                        [null, '跟随默认'],
                        [true, '跳过脱敏'],
                        [false, '强制脱敏'],
                      ] as Array<[boolean | null, string]>
                    ).map(([val, label]) => (
                      <button
                        key={String(val)}
                        type="button"
                        class={skipRedaction === val ? 'seg-btn active' : 'seg-btn'}
                        onClick={() => setSkipRedaction(val)}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                  <span class="field-hint">
                    Local 本地类型默认跳过脱敏，云端供应商默认跟随全局脱敏开关
                  </span>
                </div>
              </div>
            </div>

            <div class="stack-sm">
              <div class="row-between">
                <span class="field-label">附加请求头</span>
                <button
                  type="button"
                  class="btn btn-sm"
                  onClick={() => setHeaders((prev) => [...prev, { key: '', value: '' }])}
                >
                  <PlusIcon size={12} />
                  <span>添加</span>
                </button>
              </div>

              {headers.length === 0 ? (
                <div class="empty-state">无附加请求头</div>
              ) : (
                <div class="stack" style={{ gap: '6px' }}>
                  {headers.map((h, idx) => (
                    <div key={idx} class="header-row">
                      <input
                        class="input mono"
                        placeholder="Header"
                        value={h.key}
                        onInput={(e) => {
                          const v = (e.currentTarget as HTMLInputElement).value;
                          setHeaders((prev) =>
                            prev.map((item, i) => (i === idx ? { ...item, key: v } : item))
                          );
                        }}
                      />
                      <input
                        class="input mono"
                        placeholder="值"
                        value={h.value}
                        onInput={(e) => {
                          const v = (e.currentTarget as HTMLInputElement).value;
                          setHeaders((prev) =>
                            prev.map((item, i) => (i === idx ? { ...item, value: v } : item))
                          );
                        }}
                      />
                      <button
                        type="button"
                        class="icon-btn danger"
                        aria-label="移除"
                        onClick={() => setHeaders((prev) => prev.filter((_, i) => i !== idx))}
                      >
                        <TrashIcon size={13} />
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </div>

            <div class="stack-sm">
              <div class="row-between">
                <span class="field-label">额外查询参数 (Query Params)</span>
                <button
                  type="button"
                  class="btn btn-sm"
                  onClick={() =>
                    setQueryParams((prev) => [...prev, { key: '', value: '' }])
                  }
                >
                  <PlusIcon size={12} />
                  <span>添加</span>
                </button>
              </div>

              {queryParams.length === 0 ? (
                <div class="empty-state">无额外查询参数</div>
              ) : (
                <div class="stack" style={{ gap: '6px' }}>
                  {queryParams.map((q, idx) => (
                    <div key={idx} class="header-row">
                      <input
                        class="input mono"
                        placeholder="如 api-version"
                        value={q.key}
                        onInput={(e) => {
                          const v = (e.currentTarget as HTMLInputElement).value;
                          setQueryParams((prev) =>
                            prev.map((item, i) => (i === idx ? { ...item, key: v } : item))
                          );
                        }}
                      />
                      <input
                        class="input mono"
                        placeholder="参数值"
                        value={q.value}
                        onInput={(e) => {
                          const v = (e.currentTarget as HTMLInputElement).value;
                          setQueryParams((prev) =>
                            prev.map((item, i) => (i === idx ? { ...item, value: v } : item))
                          );
                        }}
                      />
                      <button
                        type="button"
                        class="icon-btn danger"
                        aria-label="移除"
                        onClick={() =>
                          setQueryParams((prev) => prev.filter((_, i) => i !== idx))
                        }
                      >
                        <TrashIcon size={13} />
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </div>
        )}
      </form>
    </Modal>
  );
}
