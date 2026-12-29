import type { GatewayInfo } from '../../lib/types';
import { CopyButton } from '../../ui/CopyButton';
import { LockIcon, PowerIcon, RefreshIcon } from '../../ui/icons';
import styles from './settings.module.css';

export interface RetentionOption {
  value: number | null;
  label: string;
}

export interface SettingsSystemTabProps {
  gateway: GatewayInfo | null;
  secretBackend: string;
  version?: string;
  usageRetentionDays: number | null;
  retentionOptions: RetentionOption[];
  savingRetention: boolean;
  reloading: boolean;
  restarting: boolean;
  rotatedAdminKey: string | null;
  onDismissRotatedKey: () => void;
  onSelectRetention: (next: number | null) => void;
  onRestartPica: () => void;
  onReloadConfig: () => void;
  onRequestRotateAdmin: () => void;
  onOpenGateway?: () => void;
  onClose: () => void;
}

export function SettingsSystemTab({
  gateway,
  secretBackend,
  version,
  usageRetentionDays,
  retentionOptions,
  savingRetention,
  reloading,
  restarting,
  rotatedAdminKey,
  onDismissRotatedKey,
  onSelectRetention,
  onRestartPica,
  onReloadConfig,
  onRequestRotateAdmin,
  onOpenGateway,
  onClose,
}: SettingsSystemTabProps) {
  return (
    <div class="stack">
      {rotatedAdminKey && (
        <div class="callout callout-warn stack-sm">
          <div class="row-between">
            <span class="field-label" style={{ color: 'var(--warn)' }}>
              新 Admin Key（仅此次可见，当前会话已自动生效）
            </span>
            <button
              type="button"
              class="btn btn-xs"
              onClick={onDismissRotatedKey}
            >
              关闭
            </button>
          </div>
          <div class="code-box">
            <code class="privacy-sensitive">{rotatedAdminKey}</code>
            <CopyButton text={rotatedAdminKey} label="复制" compact />
          </div>
        </div>
      )}

      <div class={styles.settingsPanel}>
        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>版本</div>
          <div class={styles.settingsRowControl}>
            <span class="mono">{version ? `v${version}` : '—'}</span>
          </div>
        </div>

        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>
            <span>服务状态</span>
            {gateway?.restart_required && (
              <span class="field-hint" style={{ color: 'var(--warn)' }}>
                监听配置已变更，需重启生效
              </span>
            )}
          </div>
          <div class={styles.settingsRowControl}>
            <div class={styles.settingsServiceControl}>
              <span class="status-inline mono">
                <span
                  class={
                    gateway?.restart_required
                      ? 'status-dot warn'
                      : 'status-dot ok'
                  }
                />
                <span>
                  {gateway
                    ? `${gateway.runtime_host || gateway.host}:${gateway.runtime_port ?? gateway.port}`
                    : '运行中'}
                </span>
              </span>
              <button
                type="button"
                class={
                  gateway?.restart_required
                    ? 'btn btn-primary btn-sm'
                    : 'btn btn-sm'
                }
                disabled={restarting}
                onClick={onRestartPica}
              >
                <PowerIcon size={12} class={restarting ? 'spin' : ''} />
                <span>{restarting ? '重启中…' : '重启 Pica'}</span>
              </button>
            </div>
          </div>
        </div>

        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>密钥存储后端</div>
          <div class={styles.settingsRowControl}>
            <span class="mono">{secretBackend || 'encrypted-file-vault'}</span>
          </div>
        </div>

        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>用量保留</div>
          <div class={styles.settingsRowControl}>
            <div class={`seg-group ${styles.retentionSeg}`}>
              {retentionOptions.map((opt) => (
                <button
                  key={String(opt.value)}
                  type="button"
                  disabled={savingRetention}
                  class={usageRetentionDays === opt.value ? 'seg-btn active' : 'seg-btn'}
                  onClick={() => onSelectRetention(opt.value)}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>
        </div>
      </div>

      {onOpenGateway && (
        <button
          type="button"
          class={styles.gwSettingsJump}
          onClick={() => {
            onClose();
            onOpenGateway();
          }}
        >
          <span>前往网关与密钥管理 →</span>
          <span class="tiny-text mono">监听 · 局域网共享 · 客户端密钥</span>
        </button>
      )}

      <div class={`subpanel stack-sm ${styles.gwOpsCard}`}>
        <div class="row-between">
          <span class="field-label">安全操作</span>
          <span class="tiny-text">立即作用于当前运行实例</span>
        </div>
        <div class={styles.gatewayOpsRow}>
          <button
            type="button"
            class="btn btn-sm"
            disabled={reloading}
            onClick={onReloadConfig}
          >
            <RefreshIcon size={12} class={reloading ? 'spin' : ''} />
            <span>{reloading ? '重载中…' : '热重载配置'}</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            onClick={onRequestRotateAdmin}
          >
            <LockIcon size={12} />
            <span>轮换本机 Admin Key</span>
          </button>
        </div>
      </div>
    </div>
  );
}
