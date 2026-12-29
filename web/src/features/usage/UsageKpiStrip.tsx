import { useMemo } from 'preact/hooks';
import type { UsageSummary } from '../../lib/types';
import {
  formatNumber,
  formatPercent,
  formatTokens,
  formatTotalCost,
} from '../../lib/utils/index.ts';
import styles from './usage.module.css';

export interface UsageKpiStripProps {
  summary: UsageSummary | undefined;
  currency: 'USD' | 'CNY';
}

export function UsageKpiStrip({ summary, currency }: UsageKpiStripProps) {
  const cacheHitPct = useMemo(() => {
    if (!summary) return 0;
    const denom = summary.total_input_tokens + summary.total_cache_read_tokens;
    return denom > 0 ? (summary.total_cache_read_tokens / denom) * 100 : 0;
  }, [summary]);

  const totalCacheWrite = summary?.total_cache_write_tokens ?? 0;
  const totalReasoning = summary?.total_reasoning_tokens ?? 0;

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
    return '';
  }, [summary, totalCacheWrite, totalReasoning, totalTokens]);

  const medianTtftMs =
    summary?.median_ttft_ms && summary.median_ttft_ms > 0 ? summary.median_ttft_ms : null;
  const avgTtftMs =
    summary?.avg_ttft_ms && summary.avg_ttft_ms > 0 ? summary.avg_ttft_ms : null;
  const displayTtftMs = medianTtftMs ?? avgTtftMs;
  const medianTps =
    summary?.median_tps && summary.median_tps > 0 ? summary.median_tps : null;

  return (
    <div class={`kpi-strip ${styles.cols5}`}>
      <div class="kpi-cell">
        <div class="kpi-label">费用</div>
        <div class="kpi-value">
          {formatTotalCost(summary?.total_cost_usd || 0, currency)}
        </div>
        {summary && summary.total_requests > 0 && (
          <div class="kpi-sub">
            {formatNumber(summary.total_requests)} 次请求
            {summary.error_requests > 0 ? ` · ${formatNumber(summary.error_requests)} 失败` : ''}
          </div>
        )}
      </div>

      <div class="kpi-cell">
        <div class="kpi-label">TOKEN</div>
        <div class="kpi-value">{formatTokens(totalTokens)}</div>
        {tokenSubLabel && <div class="kpi-sub mono">{tokenSubLabel}</div>}
      </div>

      <div class="kpi-cell">
        <div class="kpi-label">缓存命中</div>
        <div class="kpi-value">{formatPercent(cacheHitPct, 1)}</div>
        {summary && summary.total_cache_read_tokens > 0 && (
          <div class="kpi-sub mono">读 {formatTokens(summary.total_cache_read_tokens)}</div>
        )}
      </div>

      <div class="kpi-cell">
        <div class="kpi-label">
          {medianTtftMs != null
            ? '中位首字 (TTFT)'
            : avgTtftMs != null
              ? '平均首字 (TTFT)'
              : '中位首字 (TTFT)'}
        </div>
        <div class="kpi-value">
          {displayTtftMs != null ? `${Math.round(displayTtftMs)}ms` : '—'}
        </div>
        {medianTtftMs != null && avgTtftMs != null && (
          <div class="kpi-sub mono">均 {Math.round(avgTtftMs)}ms</div>
        )}
      </div>

      <div class="kpi-cell">
        <div class="kpi-label">解码速度 (TPS)</div>
        <div class="kpi-value">
          {medianTps != null ? (
            <>
              {medianTps.toFixed(1)}
              <span class={`${styles.kpiUnit} mono`}>tok/s</span>
            </>
          ) : (
            '—'
          )}
        </div>
        <div class="kpi-sub mono">{medianTps != null ? '流式中位速率' : '暂无流式样本'}</div>
      </div>
    </div>
  );
}
