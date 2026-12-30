import { useState } from 'preact/hooks';
import type { QuotaWindowCard } from '../../lib/types';
import {
  type QuotaPaceSummary,
  type QuotaPaceTone,
  clampPct,
  classifyQuotaPace,
  formatQuotaAmount,
  formatQuotaPct,
  formatResetCountdown,
  formatWindowApiPriceEstimate,
  groupQuotaWindows,
  isMemberBreakdownPool,
  quotaRemainingTone,
} from '../../lib/utils/index.ts';
import styles from './quotas.module.css';

const DEFAULT_VISIBLE_MEMBERS = 4;
const DEFAULT_LABEL_SUFFIX = ' · 默认';

function toneClass(tone: 'ok' | 'warn' | 'danger'): string {
  if (tone === 'ok') return styles.toneOk;
  if (tone === 'warn') return styles.toneWarn;
  return styles.toneDanger;
}

function pacePillClass(tone: QuotaPaceTone): string {
  if (tone === 'tail') return `${styles.qcPacePill} ${styles.isTail}`;
  if (tone === 'danger') return `${styles.qcPacePill} ${styles.isDanger}`;
  if (tone === 'warn') return `${styles.qcPacePill} ${styles.isWarn}`;
  return `${styles.qcPacePill} ${styles.isOk}`;
}

function formatPaceTooltip(w: QuotaWindowCard, pace: QuotaPaceSummary): string {
  const elapsedRounded = Math.round(pace.elapsedPct);
  if (pace.kind === 'tail') {
    return `窗口已走过 ${elapsedRounded}%，接近重置`;
  }
  if (pace.kind === 'ahead') {
    return `消耗超前线性进度 ${Math.round(pace.deltaPct)}%（已用 ${formatQuotaPct(w.used_pct)}% vs 已过时间 ${elapsedRounded}%）`;
  }
  return `消耗节奏稳健（已用 ${formatQuotaPct(w.used_pct)}% vs 已过时间 ${elapsedRounded}%）`;
}

function splitDefaultMemberLabel(raw: string): { name: string; isDefault: boolean } {
  if (raw.endsWith(DEFAULT_LABEL_SUFFIX)) {
    return {
      name: raw.slice(0, -DEFAULT_LABEL_SUFFIX.length),
      isDefault: true,
    };
  }
  return { name: raw, isDefault: false };
}

function resetsDifferSignificantly(
  a: string | undefined | null,
  b: string | undefined | null
): boolean {
  if (!a) return false;
  if (!b) return true;
  const ta = Date.parse(a);
  const tb = Date.parse(b);
  if (!Number.isFinite(ta) || !Number.isFinite(tb)) return a !== b;
  return Math.abs(ta - tb) > 5 * 60 * 1000;
}

export interface QuotaWindowListProps {
  windows: QuotaWindowCard[];
  nowMs: number;
  currency: 'USD' | 'CNY';
  primaryResetsAt?: string | null;
}

export function QuotaWindowList({
  windows,
  nowMs,
  currency,
  primaryResetsAt,
}: QuotaWindowListProps) {
  const [expandedPools, setExpandedPools] = useState<Record<string, boolean>>({});

  if (windows.length === 0) return null;
  const windowGroups = groupQuotaWindows(windows);
  const primaryCount = windows.filter((w) => !w.aside).length;

  return (
    <div class={styles.qcWindows}>
      {windowGroups.map((grp, gIdx) => {
        if (isMemberBreakdownPool(grp.pool)) {
          const poolKey = grp.pool || `members-${gIdx}`;
          const expanded = Boolean(expandedPools[poolKey]);
          const hasOverflow = grp.windows.length > DEFAULT_VISIBLE_MEMBERS;
          const visibleRows =
            hasOverflow && !expanded
              ? grp.windows.slice(0, DEFAULT_VISIBLE_MEMBERS)
              : grp.windows;

          return (
            <div key={poolKey} class={styles.qcWindowGroup}>
              <div class={styles.qcMemberHeader}>
                <div class={styles.qcMemberTitleWrap}>
                  <span class={styles.qcPoolHeader}>{grp.pool}</span>
                  <span class={`${styles.qcMemberCount} mono`}>
                    {grp.windows.length}
                  </span>
                </div>
                {hasOverflow && (
                  <button
                    type="button"
                    class={styles.qcMemberToggle}
                    onClick={() =>
                      setExpandedPools((prev) => ({
                        ...prev,
                        [poolKey]: !prev[poolKey],
                      }))
                    }
                  >
                    {expanded
                      ? '收起'
                      : `展开全部 ${grp.windows.length} 项`}
                  </button>
                )}
              </div>

              <div class={styles.qcMemberList}>
                {visibleRows.map((w, wIdx) => {
                  const remPct = clampPct(w.remaining_pct);
                  const tone = quotaRemainingTone(remPct);
                  const tc = toneClass(tone);
                  const { name, isDefault } = splitDefaultMemberLabel(
                    w.label || w.name
                  );
                  const amountText = formatQuotaAmount(w);
                  const memberApiPrice = formatWindowApiPriceEstimate(
                    w.api_value,
                    currency
                  );
                  const showReset = resetsDifferSignificantly(
                    w.resets_at,
                    primaryResetsAt
                  );
                  const resetInfo = showReset
                    ? formatResetCountdown(w.resets_at, nowMs)
                    : null;

                  return (
                    <div key={`${w.name}-${wIdx}`} class={styles.qcMemberRow}>
                      <div class={styles.qcMemberTop}>
                        <div class={styles.qcMemberNameWrap}>
                          <span
                            class={`${styles.qcMemberName} privacy-sensitive`}
                            title={name}
                          >
                            {name}
                          </span>
                          {isDefault && (
                            <span class={styles.qcMemberDefaultPill}>默认</span>
                          )}
                        </div>
                        <div class={styles.qcMemberStats}>
                          {amountText && (
                            <span
                              class={`${styles.qcMemberAmount} mono tabular`}
                              title={amountText}
                            >
                              {amountText}
                            </span>
                          )}
                          {memberApiPrice && (
                            <span
                              class={`${styles.qcMemberPrice} mono tabular`}
                              title={`按 API 价折算：整窗 ${memberApiPrice.primaryText}（${memberApiPrice.secondaryCurrencyText}）· ${memberApiPrice.remainingText}`}
                            >
                              {memberApiPrice.memberBadge}
                            </span>
                          )}
                          <span class={`${styles.qcMemberPct} mono tabular ${tc}`}>
                            {formatQuotaPct(remPct)}%
                          </span>
                        </div>
                      </div>
                      <div class={styles.qcMemberMeterBar}>
                        <div
                          class={`${styles.qcMemberMeterFill} ${tc}`}
                          style={{ width: `${remPct}%` }}
                        />
                      </div>
                      {resetInfo && (
                        <div
                          class={styles.qcMemberReset}
                          title={resetInfo.fullTitle || undefined}
                        >
                          {resetInfo.text}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          );
        }

        return (
          <div key={grp.pool || `default-${gIdx}`} class={styles.qcWindowGroup}>
            {grp.pool && <div class={styles.qcPoolHeader}>{grp.pool}</div>}
            {grp.windows.map((w, wIdx) => {
              const remPct = clampPct(w.remaining_pct);
              const tone = quotaRemainingTone(remPct);
              const tc = toneClass(tone);
              const amountText = formatQuotaAmount(w);
              const pace = classifyQuotaPace(
                remPct,
                w.window_secs,
                w.resets_at,
                nowMs
              );
              const resetInfo = formatResetCountdown(w.resets_at, nowMs);
              const inlineApiPrice =
                !w.aside && primaryCount > 1
                  ? formatWindowApiPriceEstimate(w.api_value, currency)
                  : null;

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
                      {pace && (
                        <span
                          class={pacePillClass(pace.tone)}
                          title={formatPaceTooltip(w, pace)}
                        >
                          {pace.label}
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
                    <div class={styles.qcWinSubLeft}>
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
                      {inlineApiPrice && (
                        <span
                          class={`${styles.qcWinForecastHint} mono tabular`}
                          title={inlineApiPrice.title}
                        >
                          · {inlineApiPrice.shortBadge}
                        </span>
                      )}
                    </div>
                    <span class={`${styles.qcUsedHint} mono tabular`}>
                      已用 {formatQuotaPct(w.used_pct)}%
                    </span>
                  </div>
                </div>
              );
            })}
          </div>
        );
      })}
    </div>
  );
}
