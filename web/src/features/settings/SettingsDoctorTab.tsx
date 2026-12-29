import type { DoctorResponse } from '../../lib/types';
import { RefreshIcon } from '../../ui/icons';
import styles from './settings.module.css';

export interface SettingsDoctorTabProps {
  doctor: DoctorResponse | null;
  loading: boolean;
  onRunDoctor: () => void;
}

export function SettingsDoctorTab({
  doctor,
  loading,
  onRunDoctor,
}: SettingsDoctorTabProps) {
  return (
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
          disabled={loading}
          onClick={onRunDoctor}
        >
          <RefreshIcon size={12} class={loading ? 'spin' : ''} />
          <span>{loading ? '自检中…' : '重新自检'}</span>
        </button>
      </div>

      {!doctor && loading && <div class="empty-state">自检中…</div>}

      {doctor && (
        <div class={styles.doctorList}>
          {doctor.checks.map((chk, idx) => {
            const dotCls =
              chk.status === 'pass'
                ? 'ok'
                : chk.status === 'warn'
                  ? 'warn'
                  : 'danger';
            return (
              <div
                key={`${chk.title}:${idx}`}
                class={styles.doctorCard}
                data-status={chk.status}
              >
                <span
                  class={`status-dot ${dotCls}`}
                  style={{ marginTop: '6px' }}
                  aria-label={chk.status}
                />
                <div class={styles.doctorText}>
                  <div class={styles.doctorTitle}>{chk.title}</div>
                  <div class={styles.doctorDetail}>{chk.detail}</div>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
