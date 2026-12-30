import { useMemo } from 'preact/hooks';
import type { UsageSummary } from '../../lib/types';
import {
  formatNumber,
  formatPercent,
  formatQuotaPct,
  formatTokens,
  formatTotalCost,
  quotaRemainingTone,
} from '../../lib/utils/index.ts';
import type { UsageQuotasState } from './useUsageQuotas';
import styles from './usage.module.css';

export interface UsageKpiStripProps {
  summary: UsageSummary | undefined;
  currency: 'USD' | 'CNY';
  quotas?: UsageQuotasState;
  onOpenQuotas?: () => void;
}

function quotaToneClass(tone: 'ok' | 'warn' | 'danger'): string {
  if (tone === 'ok') return styles.toneOk;
  if (tone === 'warn') return styles.toneWarn;
  return styles.toneDanger;
}

function paceBadgeClass(kind: 'ahead' | 'steady' | 'tail', deltaPct: number): string {
  if (kind === 'ahead') {
    return deltaPct > 15 ? `${styles.pacePill} ${styles.isDanger}` : `${styles.pacePill} ${styles.isWarn}`;
  }
  if (kind === 'tail') return `${styles.pacePill} ${styles.isTail}`;
  return `${styles.pacePill} ${styles.isOk}`;
}

export function UsageKpiStrip({
  summary,
  currency,
  quotas,
  onOpenQuotas,
}: UsageKpiStripProps) {
  const cacheHitPct = useMemo(() => {
    if (!summary) return 0;
    const denom = summary.total_input_tokens + summary.total_cache_read_tokens;
    return denom > 0 ? (summary.total_cache_read_tokens / denom) * 100 : 0;
  }, [summary]);

  const totalCacheWrite = summary?.total_cache_write_tokens ?? 0;
  const totalReasoning = summary?.total_reasoning_tokens ?? 0;
  const totalCacheRead = summary?.total_cache_read_tokens ?? 0;

  const totalTokens = useMemo(() => {
    if (!summary) return 0;
    return (
      summary.total_input_tokens +
      summary.total_output_tokens +
      summary.total_cache_read_tokens +
      (summary.total_cache_write_tokens ?? 0)
    );
  }, [summary]);

  const tokenSubLabel = useMemo(() => {
    const parts: string[] = [];
    if (totalCacheWrite > 0) parts.push(`缓存写 ${formatTokens(totalCacheWrite)}`);
    if (totalReasoning > 0) parts.push(`思考 ${formatTokens(totalReasoning)}`);
    if (parts.length > 0) return parts.join(' · ');
    if (summary && totalTokens > 0) {
      return `入 ${formatTokens(summary.total_input_tokens)} · 出 ${formatTokens(summary.total_output_tokens)}`;
    }
    return '暂无 Token 消耗';
  }, [summary, totalCacheWrite, totalReasoning, totalTokens]);

  const cacheSubLabel = useMemo(() => {
    const parts: string[] = [];
    if (totalCacheRead > 0) parts.push(`读 ${formatTokens(totalCacheRead)}`);
    if (totalCacheWrite > 0) parts.push(`写 ${formatTokens(totalCacheWrite)}`);
    if (parts.length > 0) return parts.join(' · ');
    return summary && summary.total_requests > 0 ? '暂无缓存命中' : '等待请求样本';
  }, [summary, totalCacheRead, totalCacheWrite]);

  const medianTtftMs =
    summary?.median_ttft_ms && summary.median_ttft_ms > 0 ? summary.median_ttft_ms : null;
  const avgTtftMs =
    summary?.avg_ttft_ms && summary.avg_ttft_ms > 0 ? summary.avg_ttft_ms : null;
  const displayTtftMs = medianTtftMs ?? avgTtftMs;
  const medianTps =
    summary?.median_tps && summary.median_tps > 0 ? summary.median_tps : null;

  const totalReqs = summary?.total_requests ?? 0;
  const errorReqs = summary?.error_requests ?? 0;
  const okReqs = Math.max(0, totalReqs - errorReqs);
  const successRatePct = totalReqs > 0 ? (okReqs / totalReqs) * 100 : null;

  const tightest = quotas?.tightest ?? null;
  const balanceCard = quotas?.balanceCard ?? null;
  const tightestTone = tightest ? quotaRemainingTone(tightest.remainingPct) : null;

  const handleJumpQuotas = () => {
    if (onOpenQuotas) {
      onOpenQuotas();
      return;
    }
    window.location.hash = '#/quotas';
  };

  return (
    <div class={styles.usageKpiStack}>
      {/* Tier 1: Hero KPI Row */}
      <div class={`kpi-strip ${styles.usageKpiHero}`}>
        <div class={`kpi-cell ${styles.heroCell}`}>
          <div class="kpi-label">累计费用</div>
          <div class={`kpi-value ${styles.heroValue}`}>
            {formatTotalCost(summary?.total_cost_usd || 0, currency)}
          </div>
          <div class="kpi-sub">
            {totalReqs > 0
              ? `${formatNumber(totalReqs)} 次请求${errorReqs > 0 ? ` · ${formatNumber(errorReqs)} 失败` : ' · 全部成功'}`
              : '当前时间范围暂无请求'}
          </div>
        </div>

        <div class={`kpi-cell ${styles.heroCell}`}>
          <div class="kpi-label">缓存命中率</div>
          <div class={`kpi-value ${styles.heroValue}`}>
            {formatPercent(cacheHitPct, 1)}
          </div>
          <div class="kpi-sub mono">{cacheSubLabel}</div>
        </div>

        <button
          type="button"
          class={`kpi-cell ${styles.heroCell} ${styles.heroLinkCell}`}
          onClick={handleJumpQuotas}
          title="查看供应商额度与消耗节奏"
        >
          <div class={styles.heroCellHead}>
            <span class="kpi-label">当前最紧额度 / 消耗节奏</span>
            <span class={styles.heroLinkArrow} aria-hidden="true">
              额度 →
            </span>
          </div>
          <div class={styles.heroQuotaRow}>
            <span
              class={
                tightestTone
                  ? `kpi-value ${styles.heroValue} ${quotaToneClass(tightestTone)}`
                  : `kpi-value ${styles.heroValue}`
              }
            >
              {tightest
                ? `${formatQuotaPct(tightest.remainingPct)}%`
                : balanceCard?.balance
                  ? balanceCard.balance
                  : '—'}
            </span>
            {tightest?.pace && (
              <span class={paceBadgeClass(tightest.pace.kind, tightest.pace.deltaPct)}>
                {tightest.pace.label}
              </span>
            )}
          </div>
          <div class="kpi-sub">
            {tightest
              ? `${tightest.card.name} · ${tightest.window.label || tightest.window.name}`
              : balanceCard
                ? `${balanceCard.name} · 账户余额`
                : quotas?.loaded
                  ? '暂无活跃限额窗口 · 点击查看额度'
                  : '正在同步额度快照…'}
          </div>
        </button>
      </div>

      {/* Tier 2: Compact Secondary Telemetry Strip */}
      <div class={styles.usageKpiSecondary}>
        <div class={styles.secondaryCell}>
          <div class={styles.secondaryLabel}>总 Token</div>
          <div class={`${styles.secondaryValue} mono tabular`}>
            {formatTokens(totalTokens)}
          </div>
          <div class={`${styles.secondarySub} mono`}>{tokenSubLabel}</div>
        </div>

        <div class={styles.secondaryCell}>
          <div class={styles.secondaryLabel}>
            {medianTtftMs != null
              ? '中位首字 (TTFT)'
              : avgTtftMs != null
                ? '平均首字 (TTFT)'
                : '中位首字 (TTFT)'}
          </div>
          <div class={`${styles.secondaryValue} mono tabular`}>
            {displayTtftMs != null ? `${Math.round(displayTtftMs)}ms` : '—'}
          </div>
          <div class={`${styles.secondarySub} mono`}>
            {medianTtftMs != null && avgTtftMs != null
              ? `均值 ${Math.round(avgTtftMs)}ms`
              : displayTtftMs != null
                ? '首字节延迟'
                : '暂无延迟样本'}
          </div>
        </div>

        <div class={styles.secondaryCell}>
          <div class={styles.secondaryLabel}>解码速度 (TPS)</div>
          <div class={`${styles.secondaryValue} mono tabular`}>
            {medianTps != null ? (
              <>
                {medianTps.toFixed(1)}
                <span class={styles.secondaryUnit}>tok/s</span>
              </>
            ) : (
              '—'
            )}
          </div>
          <div class={`${styles.secondarySub} mono`}>
            {medianTps != null ? '流式中位速率' : '暂无流式样本'}
          </div>
        </div>

        <div class={styles.secondaryCell}>
          <div class={styles.secondaryLabel}>成功 / 失败</div>
          <div
            class={
              errorReqs > 0
                ? `${styles.secondaryValue} mono tabular ${styles.toneWarn}`
                : `${styles.secondaryValue} mono tabular`
            }
          >
            {successRatePct != null ? formatPercent(successRatePct, 1) : '—'}
          </div>
          <div class={`${styles.secondarySub} mono`}>
            {totalReqs > 0
              ? `${formatNumber(okReqs)} 成功 · ${formatNumber(errorReqs)} 失败`
              : '暂无状态记录'}
          </div>
        </div>
      </div>
    </div>
  );
}
