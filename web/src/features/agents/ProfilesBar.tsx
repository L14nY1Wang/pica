import { useEffect, useRef, useState } from 'preact/hooks';
import { api } from '../../lib/api';
import type { Profile } from '../../lib/types';
import { XIcon } from '../../ui/icons';
import styles from './agents.module.css';

export interface ProfilesBarProps {
  profiles: Profile[];
  showCapture: boolean;
  onCloseCapture: () => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  onReload: () => Promise<void>;
}

export function ProfilesBar({
  profiles,
  showCapture,
  onCloseCapture,
  onNotify,
  onReload,
}: ProfilesBarProps) {
  const [captureName, setCaptureName] = useState('');
  const [capturing, setCapturing] = useState(false);
  const [busyProfile, setBusyProfile] = useState<string | null>(null);
  const captureInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!showCapture) return;
    const timer = window.setTimeout(() => captureInputRef.current?.focus(), 30);
    return () => window.clearTimeout(timer);
  }, [showCapture]);

  async function handleCaptureProfile(e?: Event) {
    e?.preventDefault();
    const name = captureName.trim();
    if (!name) return;
    setCapturing(true);
    try {
      await api.captureProfile(name);
      onNotify(`已保存方案「${name}」`, 'ok');
      setCaptureName('');
      onCloseCapture();
      await onReload();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '保存失败', 'danger');
    } finally {
      setCapturing(false);
    }
  }

  async function handleApplyProfile(pr: Profile) {
    setBusyProfile(pr.name);
    try {
      await api.applyProfile(pr.name);
      onNotify(`已应用「${pr.name}」`, 'ok');
      await onReload();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '应用失败', 'danger');
    } finally {
      setBusyProfile(null);
    }
  }

  async function handleDeleteProfile(pr: Profile) {
    setBusyProfile(pr.name);
    try {
      await api.deleteProfile(pr.name);
      onNotify(`已删除「${pr.name}」`, 'ok');
      await onReload();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '删除失败', 'danger');
    } finally {
      setBusyProfile(null);
    }
  }

  return (
    <section class="panel-flat">
      <div class={styles.profilesBar} style={{ borderTop: 'none' }}>
        <div class={styles.profilesBarLeft}>
          <span class={styles.profilesLabel}>配置方案</span>
          <div class={styles.profileChips}>
            {profiles.length === 0 ? (
              <span class={styles.profilesEmpty}>无</span>
            ) : (
              profiles.map((pr) => {
                const summary =
                  Object.keys(pr.agent_models).length === 0
                    ? '无已接入 Agent'
                    : Object.entries(pr.agent_models)
                        .map(([aid, mref]) => `${aid} → ${mref}`)
                        .join('\n');
                const applying = busyProfile === pr.name;
                return (
                  <span key={pr.name} class={styles.profileChipWrap}>
                    <button
                      type="button"
                      class={styles.profileChip}
                      title={`应用「${pr.name}」\n${summary}`}
                      disabled={applying}
                      onClick={() => void handleApplyProfile(pr)}
                    >
                      {applying ? '应用中…' : pr.name}
                    </button>
                    <button
                      type="button"
                      class={styles.profileChipDel}
                      title={`删除 ${pr.name}`}
                      aria-label={`删除 ${pr.name}`}
                      disabled={applying}
                      onClick={() => void handleDeleteProfile(pr)}
                    >
                      <XIcon size={10} />
                    </button>
                  </span>
                );
              })
            )}
          </div>
        </div>

        {showCapture && (
          <div class={styles.profilesBarRight}>
            <form class={styles.profileCaptureForm} onSubmit={(e) => void handleCaptureProfile(e)}>
              <input
                ref={captureInputRef}
                type="text"
                class={`input ${styles.profileCaptureInput}`}
                placeholder="方案名称"
                value={captureName}
                onInput={(e) => setCaptureName((e.currentTarget as HTMLInputElement).value)}
                onKeyDown={(e) => {
                  if (e.key === 'Escape') {
                    onCloseCapture();
                    setCaptureName('');
                  }
                }}
              />
              <button
                type="submit"
                class="btn btn-primary btn-sm"
                disabled={capturing || !captureName.trim()}
              >
                {capturing ? '保存中…' : '保存'}
              </button>
              <button
                type="button"
                class="btn btn-ghost btn-sm"
                onClick={() => {
                  onCloseCapture();
                  setCaptureName('');
                }}
              >
                取消
              </button>
            </form>
          </div>
        )}
      </div>
    </section>
  );
}
