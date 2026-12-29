import { useCallback, useEffect, useMemo, useState } from 'preact/hooks';
import { api, setStoredToken } from '../../lib/api';
import { restartGatewayAndWait } from '../../lib/restart';
import type { DoctorResponse, GatewayInfo } from '../../lib/types';
import { Modal } from '../../ui/Modal';
import { LockIcon } from '../../ui/icons';
import { SettingsDoctorTab } from './SettingsDoctorTab';
import { type RetentionOption, SettingsSystemTab } from './SettingsSystemTab';
import styles from './settings.module.css';

export interface SettingsModalProps {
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

const RETENTION_PRESETS: RetentionOption[] = [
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

  const [usageRetentionDays, setUsageRetentionDays] = useState<number | null>(
    gateway?.usage_retention_days ?? null
  );
  const [savingRetention, setSavingRetention] = useState(false);

  const [reloading, setReloading] = useState(false);
  const [restarting, setRestarting] = useState(false);
  const [confirmRotateAdmin, setConfirmRotateAdmin] = useState(false);
  const [rotatingAdmin, setRotatingAdmin] = useState(false);
  const [rotatedAdminKey, setRotatedAdminKey] = useState<string | null>(null);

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
        <div class={styles.settingsTabs}>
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
          <SettingsSystemTab
            gateway={gateway}
            secretBackend={secretBackend}
            version={version}
            usageRetentionDays={usageRetentionDays}
            retentionOptions={retentionOptions}
            savingRetention={savingRetention}
            reloading={reloading}
            restarting={restarting}
            rotatedAdminKey={rotatedAdminKey}
            onDismissRotatedKey={() => setRotatedAdminKey(null)}
            onSelectRetention={(next) => void handleSelectRetention(next)}
            onRestartPica={() => void handleRestartPica()}
            onReloadConfig={() => void handleReloadConfig()}
            onRequestRotateAdmin={() => setConfirmRotateAdmin(true)}
            onOpenGateway={onOpenGateway}
            onClose={onClose}
          />
        )}

        {tab === 'doctor' && (
          <SettingsDoctorTab
            doctor={doctor}
            loading={doctorLoading}
            onRunDoctor={() => void runDoctor()}
          />
        )}
      </Modal>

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
