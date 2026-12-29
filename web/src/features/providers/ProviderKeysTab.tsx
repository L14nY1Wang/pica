import { useMemo, useState } from 'preact/hooks';
import { api } from '../../lib/api';
import type {
  ProviderConfig,
  ProviderKeyEntry,
  ProviderKeyStatus,
  ProviderTestResult,
  ProviderWithStatus,
  ProxyMode,
} from '../../lib/types';
import {
  normalizeProviderKeys,
  normalizeProxyMode,
  proxyResolvedLabel,
  truncateMiddle,
} from '../../lib/utils/index.ts';
import { ProxyModeField, SecretKeyInput } from '../../ui/FormFields';
import { TrashIcon } from '../../ui/icons';
import { PluginAuthPanel } from '../plugins/PluginAuthPanel';
import styles from './providers.module.css';

export interface ProviderKeysTabProps {
  current: ProviderWithStatus;
  keys: ProviderKeyEntry[];
  keyBusy: boolean;
  onKeyBusyChange: (busy: boolean) => void;
  onKeysChange: (updater: (prev: ProviderKeyEntry[]) => ProviderKeyEntry[]) => void;
  onCurrentUpdated: (updated: ProviderWithStatus) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

function serializeKeys(list: ProviderKeyEntry[]): ProviderKeyEntry[] {
  return list.map((k) => ({
    ...k,
    proxy_mode:
      k.proxy_mode.mode === 'custom'
        ? { mode: 'custom', url: k.proxy_mode.url.trim() }
        : k.proxy_mode,
  }));
}

function buildSavedSnapshotWithKeys(
  snap: ProviderWithStatus,
  keysList: ProviderKeyEntry[]
): ProviderConfig {
  const cleanKeys = serializeKeys(keysList);
  return {
    id: snap.id,
    name: snap.name,
    kind: snap.kind,
    protocol: snap.protocol,
    base_url: snap.base_url,
    icon_url: snap.icon_url ?? null,
    models: snap.models,
    key_refs: cleanKeys.map((k) => k.key_ref),
    keys: cleanKeys,
    enabled: snap.enabled,
    proxy: snap.proxy ?? null,
    ...(snap.proxy_mode !== undefined ? { proxy_mode: snap.proxy_mode } : {}),
    ...(snap.key_strategy !== undefined ? { key_strategy: snap.key_strategy } : {}),
    ...(snap.timeout_secs !== undefined ? { timeout_secs: snap.timeout_secs } : {}),
    extra_headers: snap.extra_headers || {},
    extra_query_params: snap.extra_query_params || {},
    skip_redaction: snap.skip_redaction ?? null,
  };
}

export function ProviderKeysTab({
  current,
  keys,
  keyBusy,
  onKeyBusyChange,
  onKeysChange,
  onCurrentUpdated,
  onNotify,
}: ProviderKeysTabProps) {
  const [newKeyLabel, setNewKeyLabel] = useState('');
  const [addKey, setAddKey] = useState('');
  const [showKey, setShowKey] = useState(false);
  const [newKeyProxyMode, setNewKeyProxyMode] = useState<ProxyMode>({ mode: 'inherit' });
  const [keyTestBusy, setKeyTestBusy] = useState<Record<string, boolean>>({});
  const [keyTestResults, setKeyTestResults] = useState<Record<string, ProviderTestResult>>(
    {}
  );

  const keyStatusMap = useMemo(() => {
    const map = new Map<string, ProviderKeyStatus>();
    for (const ks of current.key_statuses || []) {
      map.set(ks.key_ref, ks);
    }
    return map;
  }, [current.key_statuses]);

  if (current.kind.type === 'plugin') {
    return (
      <div class="stack">
        <PluginAuthPanel
          pluginId={current.kind.plugin_id}
          defaultSite={current.id}
          onNotify={onNotify}
        />
      </div>
    );
  }

  function updateKeyEntry(ref: string, patch: Partial<ProviderKeyEntry>) {
    onKeysChange((prev) => prev.map((k) => (k.key_ref === ref ? { ...k, ...patch } : k)));
  }

  async function handleAddApiKey() {
    const secret = addKey.trim();
    if (!secret) return;
    onKeyBusyChange(true);
    try {
      // Persist ONLY the key pool change against the last saved provider snapshot
      // so unsaved draft edits in Basic / Models / Advanced tabs stay intact.
      const payload = buildSavedSnapshotWithKeys(current, keys);
      const updated = await api.updateProvider(current.id, {
        provider: payload,
        add_api_key: secret,
        add_key_label: newKeyLabel.trim() || undefined,
        add_key_proxy_mode: normalizeProxyMode(newKeyProxyMode),
      });
      onCurrentUpdated(updated);
      onKeysChange(() => normalizeProviderKeys(updated));
      setAddKey('');
      setShowKey(false);
      setNewKeyLabel('');
      setNewKeyProxyMode({ mode: 'inherit' });
      onNotify('已追加密钥', 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '追加失败', 'danger');
    } finally {
      onKeyBusyChange(false);
    }
  }

  async function handleRemoveKeyRef(ref: string) {
    const nextKeys = keys.filter((k) => k.key_ref !== ref);
    onKeyBusyChange(true);
    try {
      // Persist ONLY the updated key list against the saved snapshot.
      const payload = buildSavedSnapshotWithKeys(current, nextKeys);
      const updated = await api.updateProvider(current.id, {
        provider: payload,
        remove_key_ref: ref,
      });
      onCurrentUpdated(updated);
      onKeysChange(() => normalizeProviderKeys(updated));
      setKeyTestResults((prev) => {
        const next = { ...prev };
        delete next[ref];
        return next;
      });
      onNotify('已移除密钥', 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '移除失败', 'danger');
    } finally {
      onKeyBusyChange(false);
    }
  }

  async function handleTestSingleKey(ref: string) {
    setKeyTestBusy((prev) => ({ ...prev, [ref]: true }));
    try {
      const res = await api.testProvider(current.id, ref);
      setKeyTestResults((prev) => ({ ...prev, [ref]: res }));
      const proxyTag = proxyResolvedLabel(res.resolved_proxy);
      onNotify(
        res.ok
          ? `测活通过 · ${proxyTag ? `${proxyTag} · ` : ''}${res.latency_ms}ms`
          : `测活失败 · ${res.message || `HTTP ${res.status}`}`,
        res.ok ? 'ok' : 'danger'
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : '测活失败';
      setKeyTestResults((prev) => ({
        ...prev,
        [ref]: { ok: false, status: 0, latency_ms: 0, message: msg },
      }));
      onNotify(msg, 'danger');
    } finally {
      setKeyTestBusy((prev) => ({ ...prev, [ref]: false }));
    }
  }

  return (
    <div class="stack">
      {keys.length === 0 ? (
        <div class="empty-state">暂无密钥</div>
      ) : (
        <div class={styles.keyEntryList}>
          {keys.map((k) => {
            const testing = !!keyTestBusy[k.key_ref];
            const testRes = keyTestResults[k.key_ref];
            const proxyTag = testRes ? proxyResolvedLabel(testRes.resolved_proxy) : '';
            const keyStatus = keyStatusMap.get(k.key_ref);
            const hasSecret = keyStatus ? keyStatus.has_secret : true;
            const cooldownSecs = keyStatus?.cooldown_remaining_secs ?? 0;

            return (
              <div
                key={k.key_ref}
                class={
                  k.enabled
                    ? styles.keyEntryCard
                    : `${styles.keyEntryCard} ${styles.disabled}`
                }
              >
                <div class={styles.keyEntryTop}>
                  <span
                    class={hasSecret ? 'status-dot ok' : 'status-dot danger'}
                    title={
                      hasSecret ? '密钥凭据已存储' : '未找到密钥凭据，请移除后重新添加'
                    }
                    aria-label={hasSecret ? '密钥凭据已存储' : '缺少密钥凭据'}
                  />
                  <input
                    class={`input ${styles.keyLabelInput} privacy-sensitive`}
                    value={k.label}
                    placeholder="标签"
                    aria-label={`标签 ${k.key_ref}`}
                    onInput={(e) =>
                      updateKeyEntry(k.key_ref, {
                        label: (e.currentTarget as HTMLInputElement).value,
                      })
                    }
                  />
                  <code
                    class={`mono ${styles.keypoolRef} privacy-sensitive`}
                    title={k.key_ref}
                  >
                    {truncateMiddle(k.key_ref, 28)}
                  </code>
                  {!hasSecret && (
                    <span class="badge badge-danger" title="Vault 中未找到对应密钥">
                      缺失凭据
                    </span>
                  )}
                  {cooldownSecs > 0 && (
                    <span
                      class={`badge badge-warn badge-mono ${styles.keyCooldownPill}`}
                      title={`当前处于熔断冷却中，约 ${cooldownSecs} 秒后恢复`}
                    >
                      冷却 {cooldownSecs}s
                    </span>
                  )}
                  <label class="switch" title="启用 / 停用">
                    <input
                      type="checkbox"
                      checked={k.enabled}
                      onChange={(e) =>
                        updateKeyEntry(k.key_ref, {
                          enabled: (e.currentTarget as HTMLInputElement).checked,
                        })
                      }
                    />
                    <span class="switch-track" />
                  </label>
                  <button
                    type="button"
                    class="btn btn-sm"
                    disabled={testing || keyBusy}
                    onClick={() => void handleTestSingleKey(k.key_ref)}
                  >
                    {testing ? '测活中…' : '测活'}
                  </button>
                  <button
                    type="button"
                    class={`btn btn-sm btn-ghost ${styles.keyRemoveBtn}`}
                    disabled={keyBusy}
                    onClick={() => void handleRemoveKeyRef(k.key_ref)}
                  >
                    <TrashIcon size={12} />
                    <span>移除</span>
                  </button>
                </div>

                <ProxyModeField
                  label="代理"
                  value={k.proxy_mode}
                  onChange={(pm) => updateKeyEntry(k.key_ref, { proxy_mode: pm })}
                  ariaLabel={`${k.label} 代理`}
                  urlClassName={styles.keyProxyUrl}
                />

                <div class={styles.keyKnobsGrid}>
                  <label class={styles.keyKnob}>
                    <span>权重</span>
                    <input
                      type="number"
                      min={1}
                      class="input mono"
                      value={k.weight}
                      onInput={(e) =>
                        updateKeyEntry(k.key_ref, {
                          weight: Math.max(
                            1,
                            Number((e.currentTarget as HTMLInputElement).value) || 1
                          ),
                        })
                      }
                    />
                  </label>
                  <label class={styles.keyKnob}>
                    <span>RPM 限速</span>
                    <input
                      type="number"
                      min={1}
                      class="input mono"
                      value={k.max_rpm ?? ''}
                      placeholder="不限"
                      onInput={(e) => {
                        const raw = (e.currentTarget as HTMLInputElement).value.trim();
                        const n = raw ? Number(raw) : NaN;
                        updateKeyEntry(k.key_ref, {
                          max_rpm: Number.isFinite(n) && n > 0 ? Math.floor(n) : null,
                        });
                      }}
                    />
                  </label>
                  <label class={styles.keyKnob}>
                    <span>冷却 (秒)</span>
                    <input
                      type="number"
                      min={1}
                      class="input mono"
                      value={k.cooldown_secs ?? ''}
                      placeholder="默认"
                      onInput={(e) => {
                        const raw = (e.currentTarget as HTMLInputElement).value.trim();
                        const n = raw ? Number(raw) : NaN;
                        updateKeyEntry(k.key_ref, {
                          cooldown_secs:
                            Number.isFinite(n) && n > 0 ? Math.floor(n) : null,
                        });
                      }}
                    />
                  </label>
                </div>

                {testRes && (
                  <div class="status-inline tiny-text tabular" style={{ paddingTop: '2px' }}>
                    <span class={`status-dot ${testRes.ok ? 'ok' : 'danger'}`} />
                    <span class={testRes.ok ? 'mono' : 'status-text danger'}>
                      {testRes.ok
                        ? `${proxyTag ? `${proxyTag} · ` : ''}${testRes.latency_ms}ms · HTTP ${testRes.status}`
                        : `失败 · ${testRes.message || `HTTP ${testRes.status}`}`}
                    </span>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}

      <div class={`${styles.addKeyBox} stack-sm`}>
        <div class="field-label">新增密钥</div>
        <div class="grid-2">
          <div class="field">
            <label class="field-label" for="edit-new-key-label">
              标签
            </label>
            <input
              id="edit-new-key-label"
              class="input privacy-sensitive"
              value={newKeyLabel}
              placeholder="主号"
              onInput={(e) => setNewKeyLabel((e.currentTarget as HTMLInputElement).value)}
            />
          </div>
          <div class="field">
            <label class="field-label" for="edit-add-key">
              API Key
            </label>
            <SecretKeyInput
              id="edit-add-key"
              value={addKey}
              onInput={setAddKey}
              show={showKey}
              onToggleShow={() => setShowKey((v) => !v)}
              onEnter={() => void handleAddApiKey()}
            />
          </div>
        </div>

        <ProxyModeField
          value={newKeyProxyMode}
          onChange={setNewKeyProxyMode}
          ariaLabel="新密钥代理"
          trailing={
            <button
              type="button"
              class="btn btn-sm btn-primary"
              disabled={keyBusy || !addKey.trim()}
              onClick={() => void handleAddApiKey()}
            >
              {keyBusy ? '追加中…' : '追加'}
            </button>
          }
        />
      </div>
    </div>
  );
}
