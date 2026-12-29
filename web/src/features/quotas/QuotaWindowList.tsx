import type { QuotaWindowCard } from '../../lib/types';
import {
  clampPct,
  computeWindowPaceRemainingPct,
  formatQuotaAmount,
  formatQuotaPct,
  formatResetCountdown,
  groupQuotaWindows,
  quotaRemainingTone,
} from '../../lib/utils/index.ts';
import styles from './quotas.module.css';

function toneClass(tone: 'ok' | 'warn' | 'danger'): string {
  if (tone === 'ok') return styles.toneOk;
  if (tone === 'warn') return styles.toneWarn;
  return styles.toneDanger;
}

interface WindowPaceBadge {
  text: string;
  cls: string;
  title: string;
}

function getWindowPaceBadge(
  w: QuotaWindowCard,
  remPct: number,
  pace: { remainingPacePct: number; elapsedPct: number } | null
): WindowPaceBadge | null {
  if (!pace) return null;
  const paceDelta = pace.remainingPacePct - remPct;
  const elapsedRounded = Math.round(pace.elapsedPct);
  if (pace.elapsedPct >= 95) {
    return {
      text: '末段释放',
      cls: `${styles.qcPacePill} ${styles.isTail}`,
      title: `窗口已走过 ${elapsedRounded}%，接近重置`,
    };
  }
  if (paceDelta > 2) {
    const deltaRounded = Math.round(paceDelta);
    return {
      text: `节奏超前 +${deltaRounded}%`,
      cls:
        paceDelta > 15
          ? `${styles.qcPacePill} ${styles.isDanger}`
          : `${styles.qcPacePill} ${styles.isWarn}`,
      title: `消耗超前线性进度 ${deltaRounded}%（已用 ${formatQuotaPct(w.used_pct)}% vs 已过时间 ${elapsedRounded}%）`,
    };
  }
  return {
    text: '节拍稳健',
    cls: `${styles.qcPacePill} ${styles.isOk}`,
    title: `消耗节奏稳健（已用 ${formatQuotaPct(w.used_pct)}% vs 已过时间 ${elapsedRounded}%）`,
  };
}

export interface QuotaWindowListProps {
  windows: QuotaWindowCard[];
  nowMs: number;
}

export function QuotaWindowList({ windows, nowMs }: QuotaWindowListProps) {
  if (windows.length === 0) return null;
  const windowGroups = groupQuotaWindows(windows);

  return (
    <div class={styles.qcWindows}>
      {windowGroups.map((grp, gIdx) => (
        <div key={grp.pool || `default-${gIdx}`} class={styles.qcWindowGroup}>
          {grp.pool && <div class={styles.qcPoolHeader}>{grp.pool}</div>}
          {grp.windows.map((w, wIdx) => {
            const remPct = clampPct(w.remaining_pct);
            const tone = quotaRemainingTone(remPct);
            const tc = toneClass(tone);
            const amountText = formatQuotaAmount(w);
            const pace = computeWindowPaceRemainingPct(
              w.window_secs,
              w.resets_at,
              nowMs
            );
            const paceBadge = getWindowPaceBadge(w, remPct, pace);
            const resetInfo = formatResetCountdown(w.resets_at, nowMs);

            return (
              <div
                key={`${w.name}-${wIdx}`}
                class={
                  w.aside
                    ? `${styles.qcWindow} ${styles.isAside}`
                    : styles.qcWindow
                }
              >
                <div class={styles.qcWinTop}>
                  <div class={styles.qcWinLabelWrap}>
                    <span class={styles.qcWinLabel} title={w.label || w.name}>
                      {w.label || w.name}
                    </span>
                    {w.aside && <span class={styles.qcAsidePill}>附加</span>}
                    {paceBadge && (
                      <span class={paceBadge.cls} title={paceBadge.title}>
                        {paceBadge.text}
                      </span>
                    )}
                  </div>
                  <div class={styles.qcWinStats}>
                    {amountText && (
                      <span
                        class={`${styles.qcWinAmount} mono tabular`}
                        title={amountText}
                      >
                        {amountText}
                      </span>
                    )}
                    <span class={`${styles.qcWinPct} mono tabular ${tc}`}>
                      剩余 {formatQuotaPct(remPct)}%
                    </span>
                  </div>
                </div>

                <div class={styles.qcMeterTrack}>
                  <div class={styles.qcMeterBar}>
                    <div
                      class={`${styles.qcMeterFill} ${tc}`}
                      style={{ width: `${remPct}%` }}
                    />
                  </div>
                  {pace && (
                    <span
                      class={styles.qcPaceMarker}
                      style={{ left: `${pace.remainingPacePct}%` }}
                      title={`时间进度参考线：窗口已过 ${Math.round(pace.elapsedPct)}%`}
                      aria-label={`时间进度参考线：窗口已过 ${Math.round(pace.elapsedPct)}%`}
                    />
                  )}
                </div>

                <div class={styles.qcWinSub}>
                  <span
                    class={
                      resetInfo.expired
                        ? `${styles.qcResetText} ${styles.isExpired}`
                        : styles.qcResetText
                    }
                    title={resetInfo.fullTitle || undefined}
                  >
                    {resetInfo.text}
                  </span>
                  <span class={`${styles.qcUsedHint} mono tabular`}>
                    已用 {formatQuotaPct(w.used_pct)}%
                  </span>
                </div>
              </div>
            );
          })}
        </div>
      ))}
    </div>
  );
}
