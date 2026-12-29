import { useEffect, useState } from 'preact/hooks';
import { api } from '../../lib/api';
import { restartGatewayAndWait } from '../../lib/restart';
import type { GatewayInfo } from '../../lib/types';
import { PowerIcon } from '../../ui/icons';
import { TagEditor } from '../../ui/TagEditor';
import { isLoopbackHost } from './gatewayHelpers.ts';
import styles from './gateway.module.css';

export interface GatewayRuntimeCardProps {
  gateway: GatewayInfo | null;
  secretBackend: string;
  onGatewayUpdated: (info: GatewayInfo) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  onLanModeSelected?: () => void;
}

export function GatewayRuntimeCard({
  gateway,
  secretBackend,
  onGatewayUpdated,
  onNotify,
  onLanModeSelected,
}: GatewayRuntimeCardProps) {
  const [host, setHost] = useState(gateway?.host || '127.0.0.1');
  const [port, setPort] = useState<string>(String(gateway?.port ?? 3426));
  const [allowedOrigins, setAllowedOrigins] = useState<string[]>(
    gateway?.allowed_origins || []
  );
  const [timeoutSecs, setTimeoutSecs] = useState<string>(
    String(gateway?.request_timeout_secs ?? 300)
  );
  const [defaultProxy, setDefaultProxy] = useState<string>(gateway?.default_proxy || '');
  const [requireLocalAuth, setRequireLocalAuth] = useState<boolean>(
    gateway?.require_local_auth ?? true
  );
  const [allowLanAdmin, setAllowLanAdmin] = useState<boolean>(
    gateway?.allow_lan_admin ?? false
  );
  const [savingGateway, setSavingGateway] = useState(false);
  const [restarting, setRestarting] = useState(false);

  useEffect(() => {
    if (!gateway) return;
    setHost(gateway.host);
    setPort(String(gateway.port));
    setAllowedOrigins(gateway.allowed_origins || []);
    setTimeoutSecs(String(gateway.request_timeout_secs ?? 300));
    setDefaultProxy(gateway.default_proxy || '');
    setRequireLocalAuth(gateway.require_local_auth);
    setAllowLanAdmin(Boolean(gateway.allow_lan_admin));
  }, [gateway]);

  const isNonLoopback = !isLoopbackHost(host);

  function selectAccessMode(mode: 'local' | 'lan') {
    if (mode === 'local') {
      setHost('127.0.0.1');
    } else {
      setHost('0.0.0.0');
      setRequireLocalAuth(true);
      onLanModeSelected?.();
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

  return (
    <form class={`card ${styles.gwCard}`} onSubmit={(e) => void handleSaveGateway(e)}>
      <div class={styles.gwSectionHead}>
        <h2 class="section-title">服务配置</h2>
        {secretBackend && (
          <span class="tiny-text mono" title="密钥存储后端">
            {secretBackend}
          </span>
        )}
      </div>

      <div class={styles.settingsPanel}>
        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>访问模式</div>
          <div class={styles.settingsRowControl}>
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

        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>
            <label for="gw-host">监听</label>
          </div>
          <div class={styles.settingsRowControl}>
            <div class={styles.gwListenGrid}>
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

        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>
            <span>本地鉴权</span>
          </div>
          <div class={styles.settingsRowControl}>
            <div class={styles.settingsToggleEnd}>
              {isNonLoopback && <span class="badge badge-warn">局域网强制开启</span>}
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
          <div class={`${styles.settingsRow} ${styles.gwSettingsRowToggle}`}>
            <div class={styles.settingsRowLabel}>
              <span>允许局域网访问管理台</span>
              <span class="field-hint">
                关闭时局域网仅允许客户端 Key 调用 /v1/* 接口
              </span>
            </div>
            <div class={styles.settingsRowControl}>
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

        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>
            <label for="gw-timeout">超时 (秒)</label>
          </div>
          <div class={styles.settingsRowControl}>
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

        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>
            <label for="gw-default-proxy">全局代理</label>
          </div>
          <div class={styles.settingsRowControl}>
            <input
              id="gw-default-proxy"
              class="input mono privacy-sensitive"
              value={defaultProxy}
              placeholder="留空直连"
              onInput={(e) => setDefaultProxy((e.currentTarget as HTMLInputElement).value)}
            />
          </div>
        </div>

        <div class={`${styles.settingsRow} ${styles.gwSettingsRowTop}`}>
          <div class={styles.settingsRowLabel}>允许来源</div>
          <div class={styles.settingsRowControl}>
            <TagEditor
              values={allowedOrigins}
              onChange={setAllowedOrigins}
              placeholder="http://127.0.0.1:8080"
              emptyHint="同源"
            />
          </div>
        </div>
      </div>

      <div class={styles.gwCardFooter}>
        {gateway?.restart_required ? (
          <span class={styles.gwRestartNotice}>
            <span class="status-dot warn" />
            <span>
              已保存为{' '}
              <code class="mono">
                {gateway.host}:{gateway.port}
              </code>
              ，重启 pica 后生效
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
  );
}
