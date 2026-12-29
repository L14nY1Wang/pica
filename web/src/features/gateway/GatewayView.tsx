import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type {
  ClientKeyWithUsage,
  GatewayInfo,
  ProviderWithStatus,
  RoutingGroup,
} from '../../lib/types';
import { copyTextToClipboard } from '../../lib/utils/index.ts';
import { Modal } from '../../ui/Modal';
import { PlusIcon, RefreshIcon } from '../../ui/icons';
import { ClientKeyModal } from './ClientKeyModal';
import { GatewayClientKeysPanel } from './GatewayClientKeysPanel';
import { GatewayEndpointsCard } from './GatewayEndpointsCard';
import { GatewayRuntimeCard } from './GatewayRuntimeCard';
import { formatHostForUrl, isLoopbackHost } from './gatewayHelpers.ts';
import styles from './gateway.module.css';

export interface GatewayViewProps {
  gateway: GatewayInfo | null;
  secretBackend: string;
  onGatewayUpdated: (info: GatewayInfo) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onRefresh?: () => void;
  onClientKeysCountChange?: (count: number) => void;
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
  const [reloading, setReloading] = useState(false);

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
    const addrs = (gateway.lan_addresses || []).filter((ip) => ip && !isLoopbackHost(ip));
    const rt = gateway.runtime_host || gateway.host || '127.0.0.1';
    const fallbackLocal = isLoopbackHost(rt) ? rt : '127.0.0.1';

    if (!hostSelectionInitializedRef.current) {
      hostSelectionInitializedRef.current = true;
      setSelectedHost(gateway.lan_enabled && addrs.length > 0 ? addrs[0] : fallbackLocal);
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

  const runtimeHost = gateway?.runtime_host || gateway?.host || '127.0.0.1';
  const effectivePort = gateway?.runtime_port ?? gateway?.port ?? 3426;
  const runtimeUrl = `http://${formatHostForUrl(runtimeHost)}:${effectivePort}`;

  const localHost = isLoopbackHost(runtimeHost) ? runtimeHost : '127.0.0.1';
  const effectiveHost =
    selectedHost === localHost || lanAddresses.includes(selectedHost)
      ? selectedHost
      : localHost;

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

  return (
    <div class="page-stack">
      {/* Page Header */}
      <header class="page-head">
        <div class={styles.gwHeadLeft}>
          <h1 class="page-title">网关</h1>
          <span class={`${styles.gwStatusPill} mono`} title={`当前运行监听 ${runtimeUrl}`}>
            <span class="live-dot" />
            <span>{runtimeUrl}</span>
          </span>
          {gateway?.lan_enabled && <span class="badge badge-info">局域网共享</span>}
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
          <button type="button" class="btn btn-primary" onClick={openCreateKeyModal}>
            <PlusIcon size={13} />
            <span>签发密钥</span>
          </button>
        </div>
      </header>

      {/* Section 1: Listener & LAN Sharing (2-column balanced layout) */}
      <section class={styles.gwGrid} aria-label="监听与局域网共享">
        <GatewayRuntimeCard
          gateway={gateway}
          secretBackend={secretBackend}
          onGatewayUpdated={onGatewayUpdated}
          onNotify={onNotify}
          onLanModeSelected={() => {
            if (lanAddresses.length > 0) setSelectedHost(lanAddresses[0]);
          }}
        />

        <GatewayEndpointsCard
          localHost={localHost}
          lanAddresses={lanAddresses}
          effectiveHost={effectiveHost}
          effectivePort={effectivePort}
          lanEnabled={Boolean(gateway?.lan_enabled)}
          onSelectHost={setSelectedHost}
        />
      </section>

      {/* Section 2: Multi-Client Keys (Full-Width Spacious Card) */}
      <GatewayClientKeysPanel
        clientKeys={clientKeys}
        loadingKeys={loadingKeys}
        revealedKeys={revealedKeys}
        visibleKeyIds={visibleKeyIds}
        revealingKeyId={revealingKeyId}
        copyingKeyId={copyingKeyId}
        copiedKeyId={copiedKeyId}
        busyKeyId={busyKeyId}
        onCreateKey={openCreateKeyModal}
        onEditKey={openEditKeyModal}
        onRotateKey={setRotateKeyTarget}
        onDeleteKey={setDeleteKeyTarget}
        onToggleKeyEnabled={(k, enabled) => void toggleClientKey(k, enabled)}
        onToggleKeyVisible={(k) => void handleToggleKeyVisible(k)}
        onCopyKey={(k) => void handleCopyClientKey(k)}
      />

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
