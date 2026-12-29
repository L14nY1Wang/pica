import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../api';
import type {
  ClientKeyWithUsage,
  GatewayInfo,
  ProviderWithStatus,
  RoutingGroup,
} from '../types';
import {
  CheckIcon,
  CopyIcon,
  EyeIcon,
  EyeOffIcon,
  PlusIcon,
  PowerIcon,
  RefreshIcon,
  TrashIcon,
} from '../icons';
import { restartGatewayAndWait } from '../restart';
import {
  clampPct,
  copyTextToClipboard,
  formatRelativeTime,
  formatTokens,
  formatUsd,
  isoToLocalDateInput,
} from '../utils';
import { ClientKeyModal } from './ClientKeyModal';
import { CopyButton } from './CopyButton';
import { Modal } from './Modal';
import { TagEditor } from './TagEditor';

interface GatewayViewProps {
  gateway: GatewayInfo | null;
  secretBackend: string;
  onGatewayUpdated: (info: GatewayInfo) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onRefresh?: () => void;
  onClientKeysCountChange?: (count: number) => void;
}

function isLoopbackHost(raw: string): boolean {
  const h = raw.trim().toLowerCase().replace(/^\[|\]$/g, '');
  return h === '127.0.0.1' || h === 'localhost' || h === '::1';
}

function formatHostForUrl(raw: string): string {
  const h = raw.trim();
  if (h.includes(':') && !h.startsWith('[')) return `[${h}]`;
  return h;
}

function usageBarTone(used: number, limit: number): 'ok' | 'warn' | 'danger' {
  if (!Number.isFinite(limit) || limit <= 0) return 'ok';
  const pct = (used / limit) * 100;
  if (pct >= 95) return 'danger';
  if (pct >= 80) return 'warn';
  return 'ok';
}

function describeKeyExpiry(expiresAt: string | null | undefined): {
  label: string;
  tone: 'neutral' | 'warn' | 'danger';
  expired: boolean;
  title?: string;
} {
  if (!expiresAt) return { label: '长期有效', tone: 'neutral', expired: false };
  const ts = Date.parse(expiresAt);
  if (!Number.isFinite(ts)) return { label: expiresAt, tone: 'neutral', expired: false };
  const diffMs = ts - Date.now();
  const datePart = isoToLocalDateInput(expiresAt) || expiresAt.slice(0, 10);
  if (diffMs <= 0) {
    return {
      label: '已过期',
      tone: 'danger',
      expired: true,
      title: `已于 ${datePart} 过期`,
    };
  }
  const days = Math.max(1, Math.ceil(diffMs / 86_400_000));
  return {
    label: `剩余 ${days} 天`,
    tone: days <= 3 ? 'warn' : 'neutral',
    expired: false,
    title: `有效期至 ${datePart}`,
  };
}

export function GatewayView({
  gateway,
  secretBackend,
  onGatewayUpdated,
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onRefresh,
  onClientKeysCountChange,
}: GatewayViewProps) {
  // Gateway configuration form state
  const [host, setHost] = useState(gateway?.host || '127.0.0.1');
  const [port, setPort] = useState<string>(String(gateway?.port ?? 3426));
  const [allowedOrigins, setAllowedOrigins] = useState<string[]>(
    gateway?.allowed_origins || []
  );
  const [timeoutSecs, setTimeoutSecs] = useState<string>(
    String(gateway?.request_timeout_secs ?? 300)
  );
  const [defaultProxy, setDefaultProxy] = useState<string>(
    gateway?.default_proxy || ''
  );
  const [requireLocalAuth, setRequireLocalAuth] = useState<boolean>(
    gateway?.require_local_auth ?? true
  );
  const [allowLanAdmin, setAllowLanAdmin] = useState<boolean>(
    gateway?.allow_lan_admin ?? false
  );
  const [savingGateway, setSavingGateway] = useState(false);
  const [reloading, setReloading] = useState(false);
  const [restarting, setRestarting] = useState(false);

  // Endpoint host switcher state
  const lanAddresses = useMemo(
    () => (gateway?.lan_addresses || []).filter((ip) => ip && !isLoopbackHost(ip)),
    [gateway?.lan_addresses]
  );
  const hostSelectionInitializedRef = useRef(Boolean(gateway));
  const [selectedHost, setSelectedHost] = useState<string>(() => {
    const addrs = (gateway?.lan_addresses || []).filter((ip) => ip && !isLoopbackHost(ip));
    if (gateway?.lan_enabled && addrs.length > 0) return addrs[0];
    const rt = gateway?.runtime_host || gateway?.host || '127.0.0.1';
    return isLoopbackHost(rt) ? rt : '127.0.0.1';
  });

  // Client keys & scope catalog state
  const [clientKeys, setClientKeys] = useState<ClientKeyWithUsage[]>([]);
  const [providers, setProviders] = useState<ProviderWithStatus[]>([]);
  const [groups, setGroups] = useState<RoutingGroup[]>([]);
  const [loadingKeys, setLoadingKeys] = useState(true);
  const [revealedKeys, setRevealedKeys] = useState<Record<string, string>>({});
  const [visibleKeyIds, setVisibleKeyIds] = useState<Record<string, boolean>>({});
  const [revealingKeyId, setRevealingKeyId] = useState<string | null>(null);
  const [copyingKeyId, setCopyingKeyId] = useState<string | null>(null);
  const [copiedKeyId, setCopiedKeyId] = useState<string | null>(null);
  const copiedTimerRef = useRef<number | null>(null);
  const [busyKeyId, setBusyKeyId] = useState<string | null>(null);
  const [rotateKeyTarget, setRotateKeyTarget] = useState<ClientKeyWithUsage | null>(null);
  const [rotatingKey, setRotatingKey] = useState(false);
  const [deleteKeyTarget, setDeleteKeyTarget] = useState<ClientKeyWithUsage | null>(null);

  // Create / Edit Client Key modal state
  const [keyModalMode, setKeyModalMode] = useState<'create' | 'edit' | null>(null);
  const [editingKey, setEditingKey] = useState<ClientKeyWithUsage | null>(null);

  useEffect(() => {
    return () => {
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (!gateway) return;
    setHost(gateway.host);
    setPort(String(gateway.port));
    setAllowedOrigins(gateway.allowed_origins || []);
    setTimeoutSecs(String(gateway.request_timeout_secs ?? 300));
    setDefaultProxy(gateway.default_proxy || '');
    setRequireLocalAuth(gateway.require_local_auth);
    setAllowLanAdmin(Boolean(gateway.allow_lan_admin));

    const addrs = (gateway.lan_addresses || []).filter((ip) => ip && !isLoopbackHost(ip));
    const rt = gateway.runtime_host || gateway.host || '127.0.0.1';
    const fallbackLocal = isLoopbackHost(rt) ? rt : '127.0.0.1';

    if (!hostSelectionInitializedRef.current) {
      hostSelectionInitializedRef.current = true;
      setSelectedHost(
        gateway.lan_enabled && addrs.length > 0 ? addrs[0] : fallbackLocal
      );
    } else {
      setSelectedHost((prev) => {
        if (prev === fallbackLocal || addrs.includes(prev)) return prev;
        return gateway.lan_enabled && addrs.length > 0 ? addrs[0] : fallbackLocal;
      });
    }
  }, [gateway]);

  const loadClientKeys = useCallback(async () => {
    try {
      const list = await api.clientKeys();
      setClientKeys(list);
      onClientKeysCountChange?.(list.length);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '加载失败', 'danger');
    }
  }, [onNotify, onClientKeysCountChange]);

  const loadAll = useCallback(
    async (silent = false, signal?: AbortSignal) => {
      if (!silent) setLoadingKeys(true);
      onRefreshingChange?.(true);
      try {
        const [keys, provs, grps] = await Promise.all([
          api.clientKeys(signal),
          api.providers(signal),
          api.groups(signal),
        ]);
        if (signal?.aborted) return;
        setClientKeys(keys);
        setProviders(provs);
        setGroups(grps);
        onClientKeysCountChange?.(keys.length);
      } catch (err) {
        if (signal?.aborted || isAbortError(err)) return;
        onNotify(err instanceof Error ? err.message : '加载失败', 'danger');
      } finally {
        if (!signal?.aborted) {
          setLoadingKeys(false);
          onRefreshingChange?.(false);
        }
      }
    },
    [onNotify, onRefreshingChange, onClientKeysCountChange]
  );

  useEffect(() => {
    const ac = new AbortController();
    void loadAll(refreshSignal > 0, ac.signal);
    return () => ac.abort();
  }, [loadAll, refreshSignal]);

  const isNonLoopback = !isLoopbackHost(host);
  const runtimeHost = gateway?.runtime_host || gateway?.host || '127.0.0.1';
  const effectivePort = gateway?.runtime_port ?? gateway?.port ?? (Number(port) || 3426);
  const runtimeUrl = `http://${formatHostForUrl(runtimeHost)}:${effectivePort}`;

  const localHost = isLoopbackHost(runtimeHost) ? runtimeHost : '127.0.0.1';
  const effectiveHost =
    selectedHost === localHost || lanAddresses.includes(selectedHost)
      ? selectedHost
      : localHost;
  const isLanHostSelected = effectiveHost !== localHost;
  const selectedBaseUrl = `http://${formatHostForUrl(effectiveHost)}:${effectivePort}`;

  const envSnippet = [
    `export OPENAI_BASE_URL=${selectedBaseUrl}/v1`,
    `export ANTHROPIC_BASE_URL=${selectedBaseUrl}`,
    `export GOOGLE_GEMINI_BASE_URL=${selectedBaseUrl}`,
  ].join('\n');

  const protocolEndpoints = [
    {
      id: 'openai',
      title: 'OpenAI Chat / Responses',
      envVar: 'OPENAI_BASE_URL',
      url: `${selectedBaseUrl}/v1`,
      paths: 'POST /v1/chat/completions · /v1/responses · GET /v1/models',
    },
    {
      id: 'anthropic',
      title: 'Anthropic Messages',
      envVar: 'ANTHROPIC_BASE_URL',
      url: selectedBaseUrl,
      paths: 'POST /v1/messages',
    },
    {
      id: 'gemini',
      title: 'Google Gemini',
      envVar: 'GOOGLE_GEMINI_BASE_URL',
      url: selectedBaseUrl,
      paths: 'POST /v1beta/models/{model}:generateContent',
    },
  ];

  function selectAccessMode(mode: 'local' | 'lan') {
    if (mode === 'local') {
      setHost('127.0.0.1');
    } else {
      setHost('0.0.0.0');
      setRequireLocalAuth(true);
      if (lanAddresses.length > 0) setSelectedHost(lanAddresses[0]);
    }
  }

  async function handleSaveGateway(e: Event) {
    e.preventDefault();
    const parsedPort = Number(port.trim());
    if (!Number.isInteger(parsedPort) || parsedPort < 1 || parsedPort > 65535) {
      onNotify('端口必须为 1-65535 的整数', 'danger');
      return;
    }
    const rawTimeout = timeoutSecs.trim();
    const parsedTimeout = rawTimeout ? Number(rawTimeout) : 300;
    if (!Number.isInteger(parsedTimeout) || parsedTimeout < 1) {
      onNotify('超时必须为不小于 1 的整数秒', 'danger');
      return;
    }
    const trimmedHost = host.trim() || '127.0.0.1';
    const nonLoopback = !isLoopbackHost(trimmedHost);

    setSavingGateway(true);
    try {
      const updated = await api.updateGateway({
        host: trimmedHost,
        port: parsedPort,
        allowed_origins: allowedOrigins,
        request_timeout_secs: parsedTimeout,
        require_local_auth: nonLoopback ? true : requireLocalAuth,
        allow_lan_admin: allowLanAdmin,
        default_proxy: defaultProxy.trim(),
      });
      onGatewayUpdated(updated);
      onNotify(
        updated.restart_required ? '已保存，监听地址变更需重启 pica 生效' : '配置已保存',
        'ok'
      );
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '保存失败', 'danger');
    } finally {
      setSavingGateway(false);
    }
  }

  async function handleReloadConfig() {
    setReloading(true);
    try {
      const res = await api.reload();
      onNotify(res.reloaded ? '配置已热重载' : '配置无变化', 'ok');
      onRefresh?.();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '热重载失败', 'danger');
    } finally {
      setReloading(false);
    }
  }

  async function handleRestartPica() {
    if (restarting) return;
    setRestarting(true);
    try {
      await restartGatewayAndWait({ onStatus: onNotify });
    } catch (err) {
      setRestarting(false);
      onNotify(err instanceof Error ? err.message : '重启失败', 'danger');
    }
  }

  function openCreateKeyModal() {
    setEditingKey(null);
    setKeyModalMode('create');
  }

  function openEditKeyModal(k: ClientKeyWithUsage) {
    setEditingKey(k);
    setKeyModalMode('edit');
  }

  function closeKeyModal() {
    setKeyModalMode(null);
    setEditingKey(null);
  }

  async function ensureRevealedKey(keyId: string): Promise<string> {
    const cached = revealedKeys[keyId];
    if (cached) return cached;
    const res = await api.revealClientKey(keyId);
    setRevealedKeys((prev) => ({ ...prev, [keyId]: res.raw_key }));
    return res.raw_key;
  }

  async function handleToggleKeyVisible(k: ClientKeyWithUsage) {
    if (visibleKeyIds[k.id]) {
      setVisibleKeyIds((prev) => ({ ...prev, [k.id]: false }));
      return;
    }
    if (revealedKeys[k.id]) {
      setVisibleKeyIds((prev) => ({ ...prev, [k.id]: true }));
      return;
    }
    setRevealingKeyId(k.id);
    try {
      await ensureRevealedKey(k.id);
      setVisibleKeyIds((prev) => ({ ...prev, [k.id]: true }));
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '读取密钥失败', 'danger');
    } finally {
      setRevealingKeyId((prev) => (prev === k.id ? null : prev));
    }
  }

  async function handleCopyClientKey(k: ClientKeyWithUsage) {
    setCopyingKeyId(k.id);
    try {
      const rawKey = await ensureRevealedKey(k.id);
      const ok = await copyTextToClipboard(rawKey);
      if (ok) {
        setCopiedKeyId(k.id);
        if (copiedTimerRef.current !== null) {
          window.clearTimeout(copiedTimerRef.current);
        }
        copiedTimerRef.current = window.setTimeout(() => {
          setCopiedKeyId((prev) => (prev === k.id ? null : prev));
          copiedTimerRef.current = null;
        }, 1600);
        onNotify(`已复制「${k.name}」的密钥`, 'ok');
      } else {
        onNotify('复制失败，请点击显示后手动复制', 'danger');
      }
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '读取密钥失败', 'danger');
    } finally {
      setCopyingKeyId((prev) => (prev === k.id ? null : prev));
    }
  }

  async function toggleClientKey(k: ClientKeyWithUsage, enabled: boolean) {
    setBusyKeyId(k.id);
    try {
      await api.updateClientKey(k.id, enabled);
      await loadClientKeys();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '更新失败', 'danger');
    } finally {
      setBusyKeyId(null);
    }
  }

  async function confirmRotateClientKey() {
    if (!rotateKeyTarget) return;
    setRotatingKey(true);
    try {
      const res = await api.rotateClientKey(rotateKeyTarget.id);
      setRevealedKeys((prev) => ({ ...prev, [res.config.id]: res.raw_key }));
      onNotify(`已轮换 ${res.config.name} 的密钥`, 'ok');
      setRotateKeyTarget(null);
      await loadClientKeys();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '轮换失败', 'danger');
    } finally {
      setRotatingKey(false);
    }
  }

  async function confirmDeleteKey() {
    if (!deleteKeyTarget) return;
    const deletedId = deleteKeyTarget.id;
    try {
      await api.deleteClientKey(deletedId);
      setRevealedKeys((prev) => {
        if (!(deletedId in prev)) return prev;
        const next = { ...prev };
        delete next[deletedId];
        return next;
      });
      setVisibleKeyIds((prev) => {
        if (!(deletedId in prev)) return prev;
        const next = { ...prev };
        delete next[deletedId];
        return next;
      });
      onNotify(`已删除 ${deleteKeyTarget.name}`, 'ok');
      setDeleteKeyTarget(null);
      await loadClientKeys();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '删除失败', 'danger');
    }
  }

  const enabledKeysCount = clientKeys.filter((k) => k.enabled).length;

  return (
    <div class="page-stack">
      {/* Page Header */}
      <header class="page-head">
        <div class="gw-head-left">
          <h1 class="page-title">网关</h1>
          <span class="gw-status-pill mono" title={`当前运行监听 ${runtimeUrl}`}>
            <span class="live-dot" />
            <span>{runtimeUrl}</span>
          </span>
          {gateway?.lan_enabled && (
            <span class="badge badge-info">局域网共享</span>
          )}
          {gateway?.restart_required && (
            <span
              class="badge badge-warn"
              title={
                gateway
                  ? `已保存为 ${gateway.host}:${gateway.port}，重启 pica 后生效`
                  : undefined
              }
            >
              配置已变更 · 需重启
            </span>
          )}
        </div>

        <div class="page-head-actions">
          <button
            type="button"
            class="btn"
            disabled={reloading}
            onClick={() => void handleReloadConfig()}
          >
            <RefreshIcon size={13} class={reloading ? 'spin' : ''} />
            <span>{reloading ? '重载中…' : '热重载配置'}</span>
          </button>
          <button
            type="button"
            class="btn btn-primary"
            onClick={openCreateKeyModal}
          >
            <PlusIcon size={13} />
            <span>签发密钥</span>
          </button>
        </div>
      </header>

      {/* Section 1: Listener & LAN Sharing (2-column balanced layout) */}
      <section class="gw-grid" aria-label="监听与局域网共享">
        {/* Left Card: Service Configuration */}
        <form class="card gw-card" onSubmit={handleSaveGateway}>
          <div class="gw-section-head">
            <h2 class="section-title">服务配置</h2>
            {secretBackend && (
              <span class="tiny-text mono" title="密钥存储后端">
                {secretBackend}
              </span>
            )}
          </div>

          <div class="settings-panel">
            <div class="settings-row">
              <div class="settings-row-label">访问模式</div>
              <div class="settings-row-control">
                <div class="seg-group full">
                  <button
                    type="button"
                    class={!isNonLoopback ? 'seg-btn active' : 'seg-btn'}
                    onClick={() => selectAccessMode('local')}
                  >
                    仅本机
                  </button>
                  <button
                    type="button"
                    class={isNonLoopback ? 'seg-btn active' : 'seg-btn'}
                    onClick={() => selectAccessMode('lan')}
                  >
                    局域网共享
                  </button>
                </div>
              </div>
            </div>

            <div class="settings-row">
              <div class="settings-row-label">
                <label for="gw-host">监听</label>
              </div>
              <div class="settings-row-control">
                <div class="gw-listen-grid">
                  <input
                    id="gw-host"
                    class="input mono"
                    value={host}
                    aria-label="Host"
                    onInput={(e) => {
                      const next = (e.currentTarget as HTMLInputElement).value;
                      setHost(next);
                      if (!isLoopbackHost(next)) {
                        setRequireLocalAuth(true);
                      }
                    }}
                  />
                  <input
                    id="gw-port"
                    type="number"
                    min={1}
                    max={65535}
                    step={1}
                    class="input mono"
                    value={port}
                    aria-label="Port"
                    onInput={(e) => setPort((e.currentTarget as HTMLInputElement).value)}
                  />
                </div>
              </div>
            </div>

            <div class="settings-row">
              <div class="settings-row-label">
                <span>本地鉴权</span>
              </div>
              <div class="settings-row-control">
                <div class="settings-toggle-end">
                  {isNonLoopback && (
                    <span class="badge badge-warn">局域网强制开启</span>
                  )}
                  <label class="switch">
                    <input
                      type="checkbox"
                      checked={isNonLoopback ? true : requireLocalAuth}
                      disabled={isNonLoopback}
                      onChange={(e) =>
                        setRequireLocalAuth((e.currentTarget as HTMLInputElement).checked)
                      }
                    />
                    <span class="switch-track" />
                  </label>
                </div>
              </div>
            </div>

            {isNonLoopback && (
              <div class="settings-row gw-settings-row-toggle">
                <div class="settings-row-label">
                  <span>允许局域网访问管理台</span>
                  <span class="field-hint">
                    关闭时局域网仅允许客户端 Key 调用 /v1/* 接口
                  </span>
                </div>
                <div class="settings-row-control">
                  <label class="switch">
                    <input
                      type="checkbox"
                      checked={allowLanAdmin}
                      onChange={(e) =>
                        setAllowLanAdmin((e.currentTarget as HTMLInputElement).checked)
                      }
                    />
                    <span class="switch-track" />
                  </label>
                </div>
              </div>
            )}

            <div class="settings-row">
              <div class="settings-row-label">
                <label for="gw-timeout">超时 (秒)</label>
              </div>
              <div class="settings-row-control">
                <input
                  id="gw-timeout"
                  type="number"
                  min={1}
                  step={1}
                  class="input mono ttl-input"
                  value={timeoutSecs}
                  onInput={(e) => setTimeoutSecs((e.currentTarget as HTMLInputElement).value)}
                />
              </div>
            </div>

            <div class="settings-row">
              <div class="settings-row-label">
                <label for="gw-default-proxy">全局代理</label>
              </div>
              <div class="settings-row-control">
                <input
                  id="gw-default-proxy"
                  class="input mono privacy-sensitive"
                  value={defaultProxy}
                  placeholder="留空直连"
                  onInput={(e) => setDefaultProxy((e.currentTarget as HTMLInputElement).value)}
                />
              </div>
            </div>

            <div class="settings-row gw-settings-row-top">
              <div class="settings-row-label">允许来源</div>
              <div class="settings-row-control">
                <TagEditor
                  values={allowedOrigins}
                  onChange={setAllowedOrigins}
                  placeholder="http://127.0.0.1:8080"
                  emptyHint="同源"
                />
              </div>
            </div>
          </div>

          <div class="gw-card-footer">
            {gateway?.restart_required ? (
              <span class="gw-restart-notice">
                <span class="status-dot warn" />
                <span>
                  已保存为 <code class="mono">{gateway.host}:{gateway.port}</code>，重启 pica 后生效
                </span>
                <button
                  type="button"
                  class="btn btn-xs"
                  disabled={restarting}
                  onClick={() => void handleRestartPica()}
                >
                  <PowerIcon size={11} class={restarting ? 'spin' : ''} />
                  <span>{restarting ? '重启中…' : '立即重启'}</span>
                </button>
              </span>
            ) : (
              <span />
            )}
            <button type="submit" class="btn btn-primary" disabled={savingGateway || restarting}>
              {savingGateway ? '保存中…' : '保存配置'}
            </button>
          </div>
        </form>

        {/* Right Card: Access Endpoints */}
        <section class="card gw-card">
          <div class="gw-section-head">
            <h2 class="section-title">接入地址</h2>
            <CopyButton text={envSnippet} label="复制环境变量" compact />
          </div>

          <div class="gw-host-switcher">
            <div class="gw-host-pills" role="radiogroup" aria-label="选择接入地址主机">
              <button
                type="button"
                role="radio"
                aria-checked={!isLanHostSelected}
                class={!isLanHostSelected ? 'gw-host-pill active' : 'gw-host-pill'}
                onClick={() => setSelectedHost(localHost)}
              >
                <span class="status-dot ok" />
                <span>
                  本机 · <span class="mono">{localHost}</span>
                </span>
              </button>

              {lanAddresses.map((ip, idx) => {
                const active = effectiveHost === ip;
                return (
                  <button
                    key={ip}
                    type="button"
                    role="radio"
                    aria-checked={active}
                    class={active ? 'gw-host-pill active' : 'gw-host-pill'}
                    onClick={() => setSelectedHost(ip)}
                  >
                    <span class={gateway?.lan_enabled ? 'status-dot ok' : 'status-dot muted'} />
                    {idx === 0 ? (
                      <span>
                        局域网 · <span class="mono">{ip}</span>
                      </span>
                    ) : (
                      <span class="mono">{ip}</span>
                    )}
                  </button>
                );
              })}
            </div>

            {isLanHostSelected && !gateway?.lan_enabled && (
              <div class="gw-host-note">
                <span class="status-dot warn" />
                <span>开启局域网共享并重启后外部可访问</span>
              </div>
            )}
          </div>

          <div class="gw-endpoint-list">
            {protocolEndpoints.map((ep) => (
              <div key={ep.id} class="gw-endpoint-item">
                <div class="gw-endpoint-head">
                  <span class="gw-endpoint-title">{ep.title}</span>
                  <span class="gw-endpoint-env mono">{ep.envVar}</span>
                </div>
                <div class="gw-endpoint-url-row">
                  <code class="gw-endpoint-url mono">{ep.url}</code>
                  <CopyButton text={ep.url} label="复制" compact />
                </div>
                <div class="gw-endpoint-paths mono">{ep.paths}</div>
              </div>
            ))}
          </div>
        </section>
      </section>

      {/* Section 2: Multi-Client Keys (Full-Width Spacious Card) */}
      <section class="card gw-card" aria-label="多客户端密钥">
        <div class="gw-section-head">
          <div class="gw-section-title-group">
            <h2 class="section-title">多客户端密钥</h2>
            <span class="badge badge-mono tabular">
              {enabledKeysCount}/{clientKeys.length} 启用
            </span>
          </div>
          <span class="tiny-text">
            支持按供应商 / 模型授权、每日/每月预算与 Token 限额、RPM 限流及有效期
          </span>
        </div>

        <div class="gw-keys-list">
          {loadingKeys && clientKeys.length === 0 ? (
            <div class="empty-state">加载中…</div>
          ) : clientKeys.length === 0 ? (
            <div class="empty-state gw-keys-empty">
              <span>暂无客户端密钥</span>
              <button
                type="button"
                class="btn btn-sm"
                onClick={openCreateKeyModal}
              >
                <PlusIcon size={12} />
                <span>签发第一把密钥</span>
              </button>
            </div>
          ) : (
            clientKeys.map((k) => {
              const expiry = describeKeyExpiry(k.expires_at);
              const dotCls = !k.enabled ? 'muted' : expiry.expired ? 'danger' : 'ok';
              const allowedProvs = k.allowed_providers || [];
              const allowedMods = k.allowed_models || [];
              const hasScopeLimit = allowedProvs.length > 0 || allowedMods.length > 0;
              const scopeParts: string[] = [];
              if (allowedProvs.length > 0) scopeParts.push(`${allowedProvs.length} 供应商`);
              if (allowedMods.length > 0) scopeParts.push(`${allowedMods.length} 模型`);
              const scopeTooltip = [
                allowedProvs.length > 0 ? `供应商: ${allowedProvs.join(', ')}` : '',
                allowedMods.length > 0 ? `模型/路由组: ${allowedMods.join(', ')}` : '',
              ]
                .filter(Boolean)
                .join('\n');

              const revealedKey = revealedKeys[k.id];
              const isRevealed = Boolean(visibleKeyIds[k.id] && revealedKey);
              const canReveal = Boolean(k.can_reveal || revealedKey);

              const u = k.usage;
              const todayCost = u?.today_cost_usd ?? 0;
              const monthCost = u?.month_cost_usd ?? 0;
              const todayTokens = u?.today_tokens ?? 0;

              const dailyCostPct =
                k.daily_budget_usd != null && k.daily_budget_usd > 0
                  ? clampPct((todayCost / k.daily_budget_usd) * 100)
                  : null;
              const monthCostPct =
                k.monthly_budget_usd != null && k.monthly_budget_usd > 0
                  ? clampPct((monthCost / k.monthly_budget_usd) * 100)
                  : null;
              const dailyTokPct =
                k.daily_token_limit != null && k.daily_token_limit > 0
                  ? clampPct((todayTokens / k.daily_token_limit) * 100)
                  : null;

              return (
                <div
                  key={k.id}
                  class={
                    k.enabled && !expiry.expired
                      ? 'client-key-card'
                      : 'client-key-card disabled'
                  }
                >
                  <div class="client-key-card-top">
                    <div class="client-key-ident">
                      <span class={`status-dot ${dotCls}`} />
                      <strong class="client-key-name">{k.name}</strong>
                      <span
                        class={
                          expiry.tone === 'danger'
                            ? 'badge badge-danger'
                            : expiry.tone === 'warn'
                              ? 'badge badge-warn'
                              : 'badge'
                        }
                        title={expiry.title}
                      >
                        {expiry.label}
                      </span>
                    </div>
                    <div class="client-key-actions">
                      <button
                        type="button"
                        class="btn btn-ghost btn-xs"
                        disabled={busyKeyId === k.id}
                        onClick={() => openEditKeyModal(k)}
                      >
                        编辑
                      </button>
                      <button
                        type="button"
                        class="btn btn-ghost btn-xs"
                        disabled={busyKeyId === k.id}
                        onClick={() => setRotateKeyTarget(k)}
                      >
                        轮换
                      </button>
                      <label class="switch" title={k.enabled ? '停用' : '启用'}>
                        <input
                          type="checkbox"
                          checked={k.enabled}
                          disabled={busyKeyId === k.id}
                          onChange={(e) =>
                            void toggleClientKey(
                              k,
                              (e.currentTarget as HTMLInputElement).checked
                            )
                          }
                        />
                        <span class="switch-track" />
                      </label>
                      <button
                        type="button"
                        class="icon-btn danger"
                        title="删除"
                        aria-label="删除"
                        onClick={() => setDeleteKeyTarget(k)}
                      >
                        <TrashIcon size={13} />
                      </button>
                    </div>
                  </div>

                  <div class="gw-key-secret-row">
                    <code
                      class={
                        isRevealed
                          ? 'gw-key-token mono privacy-sensitive'
                          : 'gw-key-token is-masked mono privacy-sensitive'
                      }
                    >
                      {isRevealed ? revealedKey : `${k.prefix}…`}
                    </code>
                    <div class="gw-key-secret-actions">
                      {canReveal ? (
                        <>
                          <button
                            type="button"
                            class="icon-btn gw-key-icon-btn"
                            title={isRevealed ? '隐藏密钥' : '显示完整密钥'}
                            aria-label={isRevealed ? '隐藏密钥' : '显示完整密钥'}
                            disabled={revealingKeyId === k.id || busyKeyId === k.id}
                            onClick={() => void handleToggleKeyVisible(k)}
                          >
                            {isRevealed ? <EyeOffIcon size={13} /> : <EyeIcon size={13} />}
                          </button>
                          <button
                            type="button"
                            class={
                              copiedKeyId === k.id
                                ? 'btn btn-xs gw-key-copy-btn is-copied'
                                : 'btn btn-xs gw-key-copy-btn'
                            }
                            disabled={copyingKeyId === k.id || busyKeyId === k.id}
                            onClick={() => void handleCopyClientKey(k)}
                          >
                            {copiedKeyId === k.id ? (
                              <CheckIcon size={12} />
                            ) : (
                              <CopyIcon size={12} />
                            )}
                            <span>
                              {copyingKeyId === k.id
                                ? '读取中…'
                                : copiedKeyId === k.id
                                  ? '已复制'
                                  : '复制密钥'}
                            </span>
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          class="btn btn-ghost btn-xs gw-key-legacy-btn"
                          title="此密钥创建于旧版本，轮换后即可随时显示与复制"
                          disabled={busyKeyId === k.id}
                          onClick={() => setRotateKeyTarget(k)}
                        >
                          轮换后可复制
                        </button>
                      )}
                    </div>
                  </div>

                  {k.notes && <div class="client-key-notes">{k.notes}</div>}

                  <div class="client-key-pills">
                    <span class="badge" title={scopeTooltip || '允许访问全部供应商与模型'}>
                      {hasScopeLimit ? scopeParts.join(' · ') : '全部模型'}
                    </span>
                    {k.rpm_limit != null && (
                      <span class="badge badge-mono">{k.rpm_limit} RPM</span>
                    )}
                    {k.monthly_token_limit != null && (
                      <span class="badge badge-mono">
                        月限 {formatTokens(k.monthly_token_limit)} tok
                      </span>
                    )}
                    <span class="tiny-text" style={{ marginLeft: 'auto' }}>
                      {u?.last_used_at
                        ? `上次使用 ${formatRelativeTime(u.last_used_at)}`
                        : `创建于 ${formatRelativeTime(k.created_at)}`}
                    </span>
                  </div>

                  <div class="client-key-usage-strip tabular">
                    <div class="ck-usage-metric">
                      <div class="ck-usage-metric-text mono">
                        <span>今日 {formatUsd(todayCost)}</span>
                        {k.daily_budget_usd != null && (
                          <span class="muted-text"> / {formatUsd(k.daily_budget_usd)}</span>
                        )}
                      </div>
                      {dailyCostPct !== null && (
                        <div class="ck-mini-bar">
                          <div
                            class={`progress-fill ${usageBarTone(todayCost, k.daily_budget_usd!)}`}
                            style={{ width: `${dailyCostPct}%` }}
                          />
                        </div>
                      )}
                    </div>

                    <div class="ck-usage-metric">
                      <div class="ck-usage-metric-text mono">
                        <span>本月 {formatUsd(monthCost)}</span>
                        {k.monthly_budget_usd != null && (
                          <span class="muted-text"> / {formatUsd(k.monthly_budget_usd)}</span>
                        )}
                      </div>
                      {monthCostPct !== null && (
                        <div class="ck-mini-bar">
                          <div
                            class={`progress-fill ${usageBarTone(monthCost, k.monthly_budget_usd!)}`}
                            style={{ width: `${monthCostPct}%` }}
                          />
                        </div>
                      )}
                    </div>

                    <div class="ck-usage-metric">
                      <div class="ck-usage-metric-text mono">
                        <span>今日 {formatTokens(todayTokens)} tok</span>
                        {k.daily_token_limit != null && (
                          <span class="muted-text">
                            {' '}
                            / {formatTokens(k.daily_token_limit)} tok
                          </span>
                        )}
                      </div>
                      {dailyTokPct !== null && (
                        <div class="ck-mini-bar">
                          <div
                            class={`progress-fill ${usageBarTone(todayTokens, k.daily_token_limit!)}`}
                            style={{ width: `${dailyTokPct}%` }}
                          />
                        </div>
                      )}
                    </div>
                  </div>
                </div>
              );
            })
          )}
        </div>
      </section>

      {/* Modal: Create / Edit Client Key */}
      {keyModalMode && (
        <ClientKeyModal
          key={`${keyModalMode}:${editingKey?.id ?? 'new'}`}
          mode={keyModalMode}
          editingKey={editingKey}
          providers={providers}
          groups={groups}
          onClose={closeKeyModal}
          onCreated={(res) =>
            setRevealedKeys((prev) => ({ ...prev, [res.config.id]: res.raw_key }))
          }
          onSaved={loadClientKeys}
          onNotify={onNotify}
        />
      )}

      {/* Confirm Rotate Client Key */}
      {rotateKeyTarget && (
        <Modal
          title="轮换客户端密钥"
          small
          onClose={() => !rotatingKey && setRotateKeyTarget(null)}
          footer={
            <>
              <button
                type="button"
                class="btn"
                disabled={rotatingKey}
                onClick={() => setRotateKeyTarget(null)}
              >
                取消
              </button>
              <button
                type="button"
                class="btn btn-danger"
                disabled={rotatingKey}
                onClick={() => void confirmRotateClientKey()}
              >
                {rotatingKey ? '轮换中…' : '确认轮换'}
              </button>
            </>
          }
        >
          <p style={{ margin: 0 }}>
            轮换 <strong>{rotateKeyTarget.name}</strong>？原密钥将立即失效，限额与授权配置保持不变。
          </p>
        </Modal>
      )}

      {/* Confirm Delete Client Key */}
      {deleteKeyTarget && (
        <Modal
          title="删除客户端密钥"
          small
          onClose={() => setDeleteKeyTarget(null)}
          footer={
            <>
              <button type="button" class="btn" onClick={() => setDeleteKeyTarget(null)}>
                取消
              </button>
              <button type="button" class="btn btn-danger" onClick={() => void confirmDeleteKey()}>
                删除
              </button>
            </>
          }
        >
          <p style={{ margin: 0 }}>
            删除 <strong>{deleteKeyTarget.name}</strong>？
          </p>
        </Modal>
      )}
    </div>
  );
}
