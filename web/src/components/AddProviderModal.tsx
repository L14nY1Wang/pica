import { useMemo, useState } from 'preact/hooks';
import type {
  ProviderConfig,
  ProviderKeyEntry,
  ProviderKind,
  ProviderPreset,
  ProviderPresetCategory,
  ProxyMode,
  WireProtocol,
} from '../types';
import {
  ProviderBrandIcon,
  SearchIcon,
} from '../icons';
import {
  PROTOCOL_LABELS,
  PROTOCOL_OPTIONS,
  PROTOCOL_SHORT,
  extractDomain,
  getPresetBaseUrl,
} from '../utils';
import { ProxyModeField, SecretKeyInput } from './FormFields';
import { Modal } from './Modal';
import { PluginAuthPanel } from './PluginAuthPanel';

interface AddProviderModalProps {
  presets: ProviderPreset[];
  existingProviderIds: Set<string>;
  onClose: () => void;
  onCreate: (payload: { provider: ProviderConfig; api_key?: string }) => Promise<void>;
  onNotify?: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

const CATEGORY_META: Array<{ id: ProviderPresetCategory; label: string }> = [
  { id: 'official', label: '官方' },
  { id: 'aggregator', label: '中转' },
  { id: 'local', label: '本地' },
  { id: 'custom', label: '自定义' },
];

function inferCategory(preset: ProviderPreset): ProviderPresetCategory {
  if (preset.category) return preset.category;
  const id = preset.id.toLowerCase();
  if (preset.kind.type === 'local' || id === 'ollama' || id === 'lmstudio') return 'local';
  if (
    id.includes('compat') ||
    id.includes('proxy') ||
    id.includes('relay') ||
    id.includes('gateway')
  ) {
    return 'custom';
  }
  if (
    id === 'openrouter' ||
    id === 'siliconflow' ||
    id === 'together' ||
    id === 'fireworks' ||
    id === 'groq'
  ) {
    return 'aggregator';
  }
  return 'official';
}

function suggestNextProviderId(
  baseId: string,
  existingIds: Set<string>
): { id: string; suffix: number | null } {
  if (!existingIds.has(baseId)) return { id: baseId, suffix: null };
  let suffix = 2;
  while (existingIds.has(`${baseId}-${suffix}`)) {
    suffix += 1;
  }
  return { id: `${baseId}-${suffix}`, suffix };
}

export function AddProviderModal({
  presets,
  existingProviderIds,
  onClose,
  onCreate,
  onNotify,
}: AddProviderModalProps) {
  const [step, setStep] = useState<'pick' | 'setup'>('pick');
  const [search, setSearch] = useState('');
  const [selectedPreset, setSelectedPreset] = useState<ProviderPreset | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [id, setId] = useState('');
  const [name, setName] = useState('');
  const [protocol, setProtocol] = useState<WireProtocol>('openai_chat');
  const [baseUrl, setBaseUrl] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [keyLabel, setKeyLabel] = useState('');
  const [showKey, setShowKey] = useState(false);
  const [proxyMode, setProxyMode] = useState<ProxyMode>({ mode: 'inherit' });
  const [kindType, setKindType] = useState<'api_key' | 'local' | 'plugin'>('api_key');
  const [pluginId, setPluginId] = useState('');
  const [modelsCount, setModelsCount] = useState(0);
  const [saving, setSaving] = useState(false);

  const q = search.trim().toLowerCase();

  const categorized = useMemo(() => {
    const map = new Map<ProviderPresetCategory, ProviderPreset[]>();
    for (const c of CATEGORY_META) map.set(c.id, []);
    for (const pr of presets) {
      if (q) {
        const hay = `${pr.id} ${pr.name} ${getPresetBaseUrl(pr)}`.toLowerCase();
        if (!hay.includes(q)) continue;
      }
      const cat = inferCategory(pr);
      map.get(cat)!.push(pr);
    }
    return map;
  }, [presets, q]);

  function choosePreset(pr: ProviderPreset) {
    const { id: suggestedId, suffix } = suggestNextProviderId(pr.id, existingProviderIds);
    setError(null);
    setSelectedPreset(pr);
    setId(suggestedId);
    setName(suffix ? `${pr.name} ${suffix}` : pr.name);
    setProtocol(pr.protocol);
    setBaseUrl(getPresetBaseUrl(pr));
    setApiKey('');
    setKeyLabel('');
    setShowKey(false);
    setProxyMode({ mode: 'inherit' });
    setKindType(
      pr.kind.type === 'local' ? 'local' : pr.kind.type === 'plugin' ? 'plugin' : 'api_key'
    );
    setPluginId(pr.kind.type === 'plugin' ? pr.kind.plugin_id : '');
    setModelsCount(pr.models.length);
    setStep('setup');
  }

  function chooseBlankCustom() {
    choosePreset({
      id: 'custom-provider',
      name: '自定义供应商',
      category: 'custom',
      kind: { type: 'api_key' },
      protocol: 'openai_chat',
      base_url: '',
      requires_api_key: true,
      models: [],
    });
  }

  async function handleSubmit(e: Event) {
    e.preventDefault();
    const trimmedId = id.trim();
    if (!trimmedId) return;
    if (existingProviderIds.has(trimmedId)) {
      setError('该供应商 ID 已存在，请直接编辑');
      onNotify?.('该供应商 ID 已存在，请直接编辑', 'danger');
      return;
    }
    const trimmedUrl = baseUrl.trim();
    if (!trimmedUrl) return;

    const kind: ProviderKind =
      kindType === 'plugin'
        ? { type: 'plugin', plugin_id: pluginId.trim() || 'default' }
        : kindType === 'local'
          ? { type: 'local' }
          : { type: 'api_key' };

    const trimmedKey = apiKey.trim();
    const normalizedProxy: ProxyMode =
      proxyMode.mode === 'custom'
        ? { mode: 'custom', url: proxyMode.url.trim() }
        : proxyMode;
    const proxyUrl =
      normalizedProxy.mode === 'custom' ? normalizedProxy.url : '';
    const keyRef = `provider:${trimmedId}:default`;
    const keyRefs = kindType === 'api_key' && trimmedKey ? [keyRef] : [];
    const keys: ProviderKeyEntry[] =
      kindType === 'api_key' && trimmedKey
        ? [
            {
              key_ref: keyRef,
              label: keyLabel.trim() || '默认 Key',
              enabled: true,
              proxy_mode: { mode: 'inherit' },
              weight: 1,
              max_rpm: null,
              cooldown_secs: null,
            },
          ]
        : [];

    const provider: ProviderConfig = {
      id: trimmedId,
      name: name.trim() || trimmedId,
      kind,
      protocol,
      base_url: trimmedUrl,
      icon_url: null,
      models: selectedPreset ? selectedPreset.models.map((m) => ({ ...m })) : [],
      key_refs: keyRefs,
      keys,
      enabled: true,
      proxy: proxyUrl || null,
      proxy_mode: normalizedProxy,
      extra_headers: {},
    };

    setSaving(true);
    try {
      await onCreate({
        provider,
        api_key: trimmedKey || undefined,
      });
      onClose();
    } finally {
      setSaving(false);
    }
  }

  if (step === 'pick') {
    return (
      <Modal
        title="添加供应商"
        wide
        onClose={onClose}
        footer={error ? <span class="modal-footer-error">{error}</span> : undefined}
      >
        <div class="add-provider-search">
          <SearchIcon size={14} class="picker-search-icon" />
          <input
            type="text"
            class="input"
            style={{ paddingLeft: '32px' }}
            placeholder="搜索供应商"
            value={search}
            onInput={(e) => setSearch((e.currentTarget as HTMLInputElement).value)}
            autoFocus
          />
        </div>

        <div class="preset-categories">
          {CATEGORY_META.map((cat) => {
            const items = categorized.get(cat.id) || [];
            const showBlankCustom = cat.id === 'custom' && !q;
            if (items.length === 0 && !showBlankCustom) return null;
            return (
              <section key={cat.id} class="preset-category">
                <div class="preset-cat-title">{cat.label}</div>
                <div class="preset-tiles">
                  {items.map((pr) => {
                    const exists = existingProviderIds.has(pr.id);
                    const domain = extractDomain(getPresetBaseUrl(pr));
                    return (
                      <button
                        key={pr.id}
                        type="button"
                        class={exists ? 'preset-tile exists' : 'preset-tile'}
                        onClick={() => choosePreset(pr)}
                      >
                        <ProviderBrandIcon
                          id={pr.id}
                          baseUrl={getPresetBaseUrl(pr)}
                          name={pr.name}
                          size={28}
                          allowWebFetch={false}
                        />
                        <div class="preset-tile-info">
                          <div class="preset-tile-name">
                            <span>{pr.name}</span>
                            {exists && (
                              <span
                                class="status-dot ok"
                                title="已添加 · 点击可添加多账号"
                                aria-label="已添加，可添加多账号"
                              />
                            )}
                          </div>
                          <div class="preset-tile-domain mono">
                            {domain || '自定义'}
                          </div>
                        </div>
                      </button>
                    );
                  })}
                  {showBlankCustom && (
                    <button
                      type="button"
                      class="preset-tile"
                      onClick={chooseBlankCustom}
                    >
                      <ProviderBrandIcon
                        id="custom"
                        name="自定义接口"
                        size={28}
                        allowWebFetch={false}
                      />
                      <div class="preset-tile-info">
                        <div class="preset-tile-name">
                          <span>自定义接口</span>
                        </div>
                        <div class="preset-tile-domain mono">手动配置</div>
                      </div>
                    </button>
                  )}
                </div>
              </section>
            );
          })}
          {presets.length === 0 && !q && (
            <div class="empty-state">暂无预设</div>
          )}
        </div>
      </Modal>
    );
  }

  return (
    <Modal
      title="配置供应商"
      onClose={onClose}
      footer={
        <>
          {error && <span class="modal-footer-error">{error}</span>}
          <button
            type="button"
            class="btn btn-ghost"
            onClick={() => {
              setError(null);
              setStep('pick');
            }}
            disabled={saving}
          >
            ← 返回
          </button>
          <div style={{ flex: 1 }} />
          <button type="button" class="btn" onClick={onClose} disabled={saving}>
            取消
          </button>
          <button
            type="submit"
            form="add-provider-form"
            class="btn btn-primary"
            disabled={saving || !id.trim() || !baseUrl.trim()}
          >
            {saving ? '保存中…' : '添加'}
          </button>
        </>
      }
    >
      <form id="add-provider-form" class="stack" onSubmit={handleSubmit}>
        <div class="selected-preset-head">
          <ProviderBrandIcon
            id={id || selectedPreset?.id || 'custom'}
            baseUrl={baseUrl}
            name={name || selectedPreset?.name || '自定义供应商'}
            size={32}
            allowWebFetch={false}
          />
          <div style={{ minWidth: 0 }}>
            <div class="selected-preset-name">{name || selectedPreset?.name || '自定义供应商'}</div>
            <div class="selected-preset-meta">
              {modelsCount > 0 ? `${modelsCount} 个预置模型` : '手动配置'}
              {selectedPreset && existingProviderIds.has(selectedPreset.id) && (
                <span> · 多账号模式（已自动生成唯一 ID）</span>
              )}
            </div>
          </div>
        </div>

        <div class="grid-2">
          <div class="field">
            <label class="field-label" for="add-prov-id">
              ID <span class="req">*</span>
            </label>
            <input
              id="add-prov-id"
              class="input mono"
              value={id}
              placeholder="deepseek"
              onInput={(e) => {
                setId((e.currentTarget as HTMLInputElement).value);
                setError(null);
              }}
            />
          </div>
          <div class="field">
            <label class="field-label" for="add-prov-name">
              名称
            </label>
            <input
              id="add-prov-name"
              class="input"
              value={name}
              placeholder="DeepSeek"
              onInput={(e) => setName((e.currentTarget as HTMLInputElement).value)}
            />
          </div>
        </div>

        <div class="field">
          <span class="field-label">协议</span>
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

        <div class="field">
          <span class="field-label">认证方式</span>
          <div class="seg-group full">
            {(
              [
                ['api_key', 'API Key'],
                ['local', '本地免密钥'],
                ['plugin', '隔离插件'],
              ] as Array<['api_key' | 'local' | 'plugin', string]>
            ).map(([k, label]) => (
              <button
                key={k}
                type="button"
                class={kindType === k ? 'seg-btn active' : 'seg-btn'}
                onClick={() => setKindType(k)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        {kindType === 'plugin' && (
          <>
            <div class="field">
              <label class="field-label" for="add-prov-plugin">
                Plugin ID
              </label>
              <input
                id="add-prov-plugin"
                class="input mono"
                value={pluginId}
                placeholder="plugin-id"
                onInput={(e) => setPluginId((e.currentTarget as HTMLInputElement).value)}
              />
            </div>

            <div class="field">
              <span class="field-label">插件账号登录</span>
              <PluginAuthPanel
                pluginId={pluginId}
                defaultSite={selectedPreset?.id || id.trim() || undefined}
                onNotify={onNotify}
              />
            </div>
          </>
        )}

        <div class="field">
          <label class="field-label" for="add-prov-url">
            Base URL <span class="req">*</span>
          </label>
          <input
            id="add-prov-url"
            class="input mono privacy-sensitive"
            value={baseUrl}
            placeholder="https://api.deepseek.com/v1"
            onInput={(e) => setBaseUrl((e.currentTarget as HTMLInputElement).value)}
          />
        </div>

        {kindType === 'api_key' && (
          <div class="grid-2">
            <div class="field">
              <label class="field-label" for="add-prov-key">
                API Key
              </label>
              <SecretKeyInput
                id="add-prov-key"
                value={apiKey}
                onInput={setApiKey}
                show={showKey}
                onToggleShow={() => setShowKey((v) => !v)}
                placeholder="粘贴或留空"
              />
            </div>

            <div class="field">
              <label class="field-label" for="add-prov-key-label">
                标签
              </label>
              <input
                id="add-prov-key-label"
                class="input privacy-sensitive"
                value={keyLabel}
                placeholder="默认 Key"
                onInput={(e) => setKeyLabel((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
          </div>
        )}

        <div class="field">
          <span class="field-label">代理</span>
          <ProxyModeField value={proxyMode} onChange={setProxyMode} />
        </div>
      </form>
    </Modal>
  );
}
