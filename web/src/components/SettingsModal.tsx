import { useCallback, useEffect, useMemo, useState } from 'preact/hooks';
import { api, setStoredToken } from '../api';
import type { DoctorResponse, GatewayInfo } from '../types';
import { LockIcon, PowerIcon, RefreshIcon } from '../icons';
import { restartGatewayAndWait } from '../restart';
import { CopyButton } from './CopyButton';
import { Modal } from './Modal';

interface SettingsModalProps {
  onClose: () => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  gateway: GatewayInfo | null;
  secretBackend: string;
  version?: string;
  hasToken: boolean;
  authRequired: boolean;
  onLock: () => void;
  onGatewayUpdated: (info: GatewayInfo) => void;
  onRefresh?: () => void;
  onOpenGateway?: () => void;
}

type SettingsTab = 'system' | 'doctor';

const RETENTION_PRESETS: Array<{ value: number | null; label: string }> = [
  { value: null, label: '不限' },
  { value: 30, label: '30 天' },
  { value: 90, label: '90 天' },
  { value: 180, label: '180 天' },
  { value: 365, label: '365 天' },
];

export function SettingsModal({
  onClose,
  onNotify,
  gateway,
  secretBackend,
  version,
  hasToken,
  authRequired,
  onLock,
  onGatewayUpdated,
  onRefresh,
  onOpenGateway,
}: SettingsModalProps) {
  const [tab, setTab] = useState<SettingsTab>('system');

  // System settings state
  const [usageRetentionDays, setUsageRetentionDays] = useState<number | null>(
    gateway?.usage_retention_days ?? null
  );
  const [savingRetention, setSavingRetention] = useState(false);

  // Security & lifecycle operations state
  const [reloading, setReloading] = useState(false);
  const [restarting, setRestarting] = useState(false);
  const [confirmRotateAdmin, setConfirmRotateAdmin] = useState(false);
  const [rotatingAdmin, setRotatingAdmin] = useState(false);
  const [rotatedAdminKey, setRotatedAdminKey] = useState<string | null>(null);

  // Doctor state
  const [doctor, setDoctor] = useState<DoctorResponse | null>(null);
  const [doctorLoading, setDoctorLoading] = useState(false);

  useEffect(() => {
    if (gateway) {
      setUsageRetentionDays(gateway.usage_retention_days ?? null);
    }
  }, [gateway]);

  const runDoctor = useCallback(async () => {
    setDoctorLoading(true);
    try {
      const res = await api.doctor();
      setDoctor(res);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '自检失败', 'danger');
    } finally {
      setDoctorLoading(false);
    }
  }, [onNotify]);

  useEffect(() => {
    if (tab === 'doctor' && !doctor) {
      void runDoctor();
    }
  }, [tab, doctor, runDoctor]);

  const retentionOptions = useMemo(() => {
    if (
      usageRetentionDays != null &&
      !RETENTION_PRESETS.some((p) => p.value === usageRetentionDays)
    ) {
      return [
        ...RETENTION_PRESETS,
        { value: usageRetentionDays, label: `${usageRetentionDays} 天` },
      ];
    }
    return RETENTION_PRESETS;
  }, [usageRetentionDays]);

  async function handleSelectRetention(next: number | null) {
    if (savingRetention || next === usageRetentionDays) return;
    const prev = usageRetentionDays;
    setUsageRetentionDays(next);
    setSavingRetention(true);
    try {
      const updated = await api.updateGateway({ usage_retention_days: next });
      onGatewayUpdated(updated);
      onNotify(
        next === null ? '用量保留已设为不限' : `用量保留已设为 ${next} 天`,
        'ok'
      );
    } catch (err) {
      setUsageRetentionDays(prev);
      onNotify(err instanceof Error ? err.message : '保存失败', 'danger');
    } finally {
      setSavingRetention(false);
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

  async function handleConfirmRotateAdmin() {
    setRotatingAdmin(true);
    try {
      const res = await api.rotateLocalKey();
      setStoredToken(res.raw_key);
      setRotatedAdminKey(res.raw_key);
      setConfirmRotateAdmin(false);
      onNotify('Admin Key 已轮换，当前会话已自动更新', 'ok');
      onRefresh?.();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '轮换失败', 'danger');
    } finally {
      setRotatingAdmin(false);
    }
  }

  return (
    <>
      <Modal
        title={version ? `设置 · v${version}` : '设置'}
        onClose={onClose}
        footer={
          <>
            {hasToken && authRequired && (
              <button
                type="button"
                class="btn btn-danger btn-sm"
                onClick={() => {
                  onClose();
                  onLock();
                }}
              >
                <LockIcon size={12} />
                <span>锁定</span>
              </button>
            )}
            <div style={{ flex: 1 }} />
            <button type="button" class="btn" onClick={onClose}>
              关闭
            </button>
          </>
        }
      >
        <div class="settings-tabs">
          <div class="seg-group">
            <button
              type="button"
              class={tab === 'system' ? 'seg-btn active' : 'seg-btn'}
              onClick={() => setTab('system')}
            >
              系统
            </button>
            <button
              type="button"
              class={tab === 'doctor' ? 'seg-btn active' : 'seg-btn'}
              onClick={() => setTab('doctor')}
            >
              自检
            </button>
          </div>
        </div>

        {tab === 'system' && (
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
                    onClick={() => setRotatedAdminKey(null)}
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

            <div class="settings-panel">
              <div class="settings-row">
                <div class="settings-row-label">版本</div>
                <div class="settings-row-control">
                  <span class="mono">{version ? `v${version}` : '—'}</span>
                </div>
              </div>

              <div class="settings-row">
                <div class="settings-row-label">
                  <span>服务状态</span>
                  {gateway?.restart_required && (
                    <span class="field-hint" style={{ color: 'var(--warn)' }}>
                      监听配置已变更，需重启生效
                    </span>
                  )}
                </div>
                <div class="settings-row-control">
                  <div class="settings-service-control">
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
                      onClick={() => void handleRestartPica()}
                    >
                      <PowerIcon size={12} class={restarting ? 'spin' : ''} />
                      <span>{restarting ? '重启中…' : '重启 Pica'}</span>
                    </button>
                  </div>
                </div>
              </div>

              <div class="settings-row">
                <div class="settings-row-label">密钥存储后端</div>
                <div class="settings-row-control">
                  <span class="mono">{secretBackend || 'encrypted-file-vault'}</span>
                </div>
              </div>

              <div class="settings-row">
                <div class="settings-row-label">用量保留</div>
                <div class="settings-row-control">
                  <div class="seg-group retention-seg">
                    {retentionOptions.map((opt) => (
                      <button
                        key={String(opt.value)}
                        type="button"
                        disabled={savingRetention}
                        class={usageRetentionDays === opt.value ? 'seg-btn active' : 'seg-btn'}
                        onClick={() => void handleSelectRetention(opt.value)}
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
                class="gw-settings-jump"
                onClick={() => {
                  onClose();
                  onOpenGateway();
                }}
              >
                <span>前往网关与密钥管理 →</span>
                <span class="tiny-text mono">监听 · 局域网共享 · 客户端密钥</span>
              </button>
            )}

            <div class="subpanel stack-sm gw-ops-card">
              <div class="row-between">
                <span class="field-label">安全操作</span>
                <span class="tiny-text">立即作用于当前运行实例</span>
              </div>
              <div class="gateway-ops-row">
                <button
                  type="button"
                  class="btn btn-sm"
                  disabled={reloading}
                  onClick={() => void handleReloadConfig()}
                >
                  <RefreshIcon size={12} class={reloading ? 'spin' : ''} />
                  <span>{reloading ? '重载中…' : '热重载配置'}</span>
                </button>
                <button
                  type="button"
                  class="btn btn-sm"
                  onClick={() => setConfirmRotateAdmin(true)}
                >
                  <LockIcon size={12} />
                  <span>轮换本机 Admin Key</span>
                </button>
              </div>
            </div>
          </div>
        )}

        {tab === 'doctor' && (
          <div class="stack">
            <div class="row-between">
              <div class="row-wrap tabular" style={{ gap: '12px', fontSize: '12px' }}>
                {doctor && (
                  <>
                    <span class="status-inline">
                      <span class="status-dot ok" />
                      <span>{doctor.pass_count} 通过</span>
                    </span>
                    {doctor.warn_count > 0 && (
                      <span class="status-inline">
                        <span class="status-dot warn" />
                        <span class="status-text warn">{doctor.warn_count} 警告</span>
                      </span>
                    )}
                    {doctor.fail_count > 0 && (
                      <span class="status-inline">
                        <span class="status-dot danger" />
                        <span class="status-text danger">{doctor.fail_count} 失败</span>
                      </span>
                    )}
                  </>
                )}
              </div>
              <button
                type="button"
                class="btn btn-sm"
                disabled={doctorLoading}
                onClick={() => void runDoctor()}
              >
                <RefreshIcon size={12} class={doctorLoading ? 'spin' : ''} />
                <span>{doctorLoading ? '自检中…' : '重新自检'}</span>
              </button>
            </div>

            {!doctor && doctorLoading && <div class="empty-state">自检中…</div>}

            {doctor && (
              <div class="doctor-list">
                {doctor.checks.map((chk, idx) => {
                  const dotCls =
                    chk.status === 'pass'
                      ? 'ok'
                      : chk.status === 'warn'
                        ? 'warn'
                        : 'danger';
                  return (
                    <div key={`${chk.title}:${idx}`} class={`doctor-card ${chk.status}`}>
                      <span
                        class={`status-dot ${dotCls}`}
                        style={{ marginTop: '6px' }}
                        aria-label={chk.status}
                      />
                      <div class="doctor-text">
                        <div class="doctor-title">{chk.title}</div>
                        <div class="doctor-detail">{chk.detail}</div>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}
      </Modal>

      {/* Confirm Rotate Admin Key */}
      {confirmRotateAdmin && (
        <Modal
          title="轮换本机 Admin Key"
          small
          onClose={() => !rotatingAdmin && setConfirmRotateAdmin(false)}
          footer={
            <>
              <button
                type="button"
                class="btn"
                disabled={rotatingAdmin}
                onClick={() => setConfirmRotateAdmin(false)}
              >
                取消
              </button>
              <button
                type="button"
                class="btn btn-danger"
                disabled={rotatingAdmin}
                onClick={() => void handleConfirmRotateAdmin()}
              >
                {rotatingAdmin ? '轮换中…' : '确认轮换'}
              </button>
            </>
          }
        >
          <p style={{ margin: 0 }}>
            确认生成新的本地 Admin Key？旧密钥将立即失效，当前浏览器会话与已接入 Agent 会自动同步更新。
          </p>
        </Modal>
      )}
    </>
  );
}
