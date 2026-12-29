import { useMemo } from 'preact/hooks';
import type { QuotaCard, QuotaWindowCard } from '../../lib/types';
import {
  clampPct,
  computeWindowPaceRemainingPct,
  formatCountdownCompact,
  formatQuotaPct,
  formatResetCountdown,
  quotaRemainingTone,
} from '../../lib/utils/index.ts';
import styles from './quotas.module.css';

function toneClass(tone: 'ok' | 'warn' | 'danger' | null): string {
  if (tone === 'ok') return styles.toneOk;
  if (tone === 'warn') return styles.toneWarn;
  if (tone === 'danger') return styles.toneDanger;
  return '';
}

export interface QuotaKpiStripProps {
  cards: QuotaCard[];
  nowMs: number;
}

export function QuotaKpiStrip({ cards, nowMs }: QuotaKpiStripProps) {
  const kpiMetrics = useMemo(() => {
    let healthyCount = 0;
    let errorCount = 0;
    let tightest: { card: QuotaCard; window: QuotaWindowCard } | null = null;
    let soonest: { card: QuotaCard; window: QuotaWindowCard; targetMs: number } | null = null;
    const balanceCards: QuotaCard[] = [];

    for (const card of cards) {
      if (card.error) errorCount += 1;
      else healthyCount += 1;

      if (card.balance && card.balance.trim()) {
        balanceCards.push(card);
      }

      for (const w of card.windows || []) {
        if (!w.aside && Number.isFinite(w.remaining_pct)) {
          if (!tightest || w.remaining_pct < tightest.window.remaining_pct) {
            tightest = { card, window: w };
          }
        }
        if (w.resets_at) {
          const targetMs = Date.parse(w.resets_at);
          if (Number.isFinite(targetMs) && targetMs > nowMs) {
            if (!soonest || targetMs < soonest.targetMs) {
              soonest = { card, window: w, targetMs };
            }
          }
        }
      }
    }

    return {
      totalCount: cards.length,
      healthyCount,
      errorCount,
      tightest,
      soonest,
      balanceCards,
    };
  }, [cards, nowMs]);

  const tightestTone = kpiMetrics.tightest
    ? quotaRemainingTone(kpiMetrics.tightest.window.remaining_pct)
    : null;
  const tightestPace = kpiMetrics.tightest
    ? computeWindowPaceRemainingPct(
        kpiMetrics.tightest.window.window_secs,
        kpiMetrics.tightest.window.resets_at,
        nowMs
      )
    : null;
  const tightestPaceDelta =
    kpiMetrics.tightest && tightestPace
      ? tightestPace.remainingPacePct - clampPct(kpiMetrics.tightest.window.remaining_pct)
      : null;

  const soonestCountdown = kpiMetrics.soonest
    ? formatCountdownCompact(kpiMetrics.soonest.window.resets_at)
    : null;
  const soonestResetInfo = kpiMetrics.soonest
    ? formatResetCountdown(kpiMetrics.soonest.window.resets_at, nowMs)
    : null;

  const balancePreview = useMemo(() => {
    if (kpiMetrics.balanceCards.length === 0) return null;
    return kpiMetrics.balanceCards
      .slice(0, 2)
      .map((c) => `${c.name} ${c.balance}`)
      .join(' · ');
  }, [kpiMetrics.balanceCards]);

  return (
    <div class={`kpi-strip ${styles.quotasKpiStrip}`}>
      <div class={`kpi-cell ${styles.quotasKpiPrimary}`}>
        <div class="kpi-label">最紧缺窗口</div>
        <div class={styles.quotasKpiValueRow}>
          <div
            class={
              tightestTone
                ? `kpi-value ${styles.quotasKpiHeroVal} ${toneClass(tightestTone)}`
                : `kpi-value ${styles.quotasKpiHeroVal}`
            }
          >
            {kpiMetrics.tightest
              ? `${formatQuotaPct(kpiMetrics.tightest.window.remaining_pct)}%`
              : '—'}
          </div>
          {tightestPace && tightestPaceDelta !== null && (
            <span
              class={
                tightestPace.elapsedPct >= 95
                  ? `${styles.qcPacePill} ${styles.isTail}`
                  : tightestPaceDelta > 2
                    ? tightestPaceDelta > 15
                      ? `${styles.qcPacePill} ${styles.isDanger}`
                      : `${styles.qcPacePill} ${styles.isWarn}`
                    : `${styles.qcPacePill} ${styles.isOk}`
              }
            >
              {tightestPace.elapsedPct >= 95
                ? '末段释放'
                : tightestPaceDelta > 2
                  ? `超前 +${Math.round(tightestPaceDelta)}%`
                  : '节拍稳健'}
            </span>
          )}
        </div>
        <div
          class="kpi-sub"
          title={
            kpiMetrics.tightest
              ? `${kpiMetrics.tightest.card.name} · ${kpiMetrics.tightest.window.label || kpiMetrics.tightest.window.name}`
              : undefined
          }
        >
          {kpiMetrics.tightest
            ? `${kpiMetrics.tightest.card.name} · ${kpiMetrics.tightest.window.label || kpiMetrics.tightest.window.name}`
            : '暂无活跃窗口'}
        </div>
      </div>

      <div class={`kpi-cell ${styles.quotasKpiPrimary}`}>
        <div class="kpi-label">可用余额</div>
        <div class={`kpi-value ${styles.quotasKpiHeroVal}`}>
          {kpiMetrics.balanceCards.length === 1
            ? kpiMetrics.balanceCards[0].balance
            : kpiMetrics.balanceCards.length}
          {kpiMetrics.balanceCards.length > 1 && (
            <span class="kpi-unit">项</span>
          )}
        </div>
        <div class="kpi-sub mono" title={balancePreview || undefined}>
          {kpiMetrics.balanceCards.length === 0
            ? '暂无余额上报'
            : kpiMetrics.balanceCards.length === 1
              ? kpiMetrics.balanceCards[0].name
              : balancePreview}
        </div>
      </div>

      <div class={`kpi-cell ${styles.quotasKpiSecondary}`}>
        <div class="kpi-label">最早重置</div>
        <div
          class={`kpi-value ${styles.quotasKpiMetaVal}`}
          title={soonestResetInfo?.fullTitle || undefined}
        >
          {soonestCountdown ? soonestCountdown.compact : '—'}
        </div>
        <div
          class="kpi-sub"
          title={
            kpiMetrics.soonest
              ? `${kpiMetrics.soonest.card.name} · ${kpiMetrics.soonest.window.label || kpiMetrics.soonest.window.name}`
              : undefined
          }
        >
          {kpiMetrics.soonest
            ? `${kpiMetrics.soonest.card.name} · ${kpiMetrics.soonest.window.label || kpiMetrics.soonest.window.name}`
            : '暂无倒计时'}
        </div>
      </div>

      <div class={`kpi-cell ${styles.quotasKpiSecondary}`}>
        <div class="kpi-label">已配置额度源</div>
        <div class={`kpi-value ${styles.quotasKpiMetaVal}`}>
          {kpiMetrics.healthyCount}
          {kpiMetrics.errorCount > 0 && (
            <span class="kpi-unit mono">
              / {kpiMetrics.totalCount}
            </span>
          )}
        </div>
        <div
          class={
            kpiMetrics.errorCount > 0
              ? 'kpi-sub warn'
              : kpiMetrics.totalCount > 0
                ? 'kpi-sub ok'
                : 'kpi-sub'
          }
        >
          {kpiMetrics.totalCount === 0
            ? '暂无已配置额度源'
            : kpiMetrics.errorCount > 0
              ? `${kpiMetrics.healthyCount} 正常 · ${kpiMetrics.errorCount} 异常`
              : '全部运行正常'}
        </div>
      </div>
    </div>
  );
}
