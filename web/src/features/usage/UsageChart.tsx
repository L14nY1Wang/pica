import { useMemo, useState } from 'preact/hooks';
import type { UsageScope, UsageSeriesPoint } from '../../lib/types';
import { CNY_RATE, formatCostValue, formatNumber, formatTokens } from '../../lib/utils/index.ts';
import { EmptyState } from '../../ui/EmptyState';
import { RefreshIcon } from '../../ui/icons';
import styles from './usage.module.css';

export interface UsageChartProps {
  series: UsageSeriesPoint[];
  metric: 'cost' | 'tokens';
  currency: 'USD' | 'CNY';
  source: UsageScope;
  syncingLocal: boolean;
  onMetricChange: (next: 'cost' | 'tokens') => void;
  onSyncLocal: () => void;
}

function formatAxisCost(usd: number, currency: 'USD' | 'CNY'): string {
  const val = currency === 'CNY' ? usd * CNY_RATE : usd;
  const sym = currency === 'CNY' ? '¥' : '$';
  if (val === 0) return `${sym}0`;
  if (val >= 10) return `${sym}${val.toFixed(0)}`;
  if (val >= 1) return `${sym}${val.toFixed(1)}`;
  return `${sym}${val.toFixed(2)}`;
}

export function UsageChart({
  series,
  metric,
  currency,
  source,
  syncingLocal,
  onMetricChange,
  onSyncLocal,
}: UsageChartProps) {
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);

  const chartW = 820;
  const chartH = 204;
  const padL = 52;
  const padR = 14;
  const padT = 18;
  const padB = 28;
  const plotW = chartW - padL - padR;
  const plotH = chartH - padT - padB;

  const maxSeriesVal = useMemo(() => {
    if (metric === 'cost') {
      const vals = series.map((p) => p.cost_usd);
      return Math.max(0.0001, ...vals);
    }
    const vals = series.map(
      (p) => p.input_tokens + p.output_tokens + p.cache_read_tokens
    );
    return Math.max(1, ...vals);
  }, [series, metric]);

  const hovered =
    hoverIdx != null && hoverIdx >= 0 && hoverIdx < series.length ? series[hoverIdx] : null;

  return (
    <section class={`panel-flat ${styles.usageChartCard}`}>
      <div class="panel-head">
        <h3 class="section-title">用量趋势</h3>
        <div class="row-wrap" style={{ gap: '16px' }}>
          <div class={styles.chartLegend}>
            <span class={styles.legendItem}>
              <span class={`${styles.legendDot} ${styles.normal}`} />
              {metric === 'cost' ? '费用' : '总量'}
            </span>
            {metric === 'tokens' && (
              <span class={styles.legendItem}>
                <span class={`${styles.legendDot} ${styles.cache}`} />
                缓存命中
              </span>
            )}
          </div>
          <div class="seg-group" aria-label="指标切换">
            <button
              type="button"
              class={metric === 'cost' ? 'seg-btn active' : 'seg-btn'}
              onClick={() => onMetricChange('cost')}
            >
              按费用
            </button>
            <button
              type="button"
              class={metric === 'tokens' ? 'seg-btn active' : 'seg-btn'}
              onClick={() => onMetricChange('tokens')}
            >
              按 Token
            </button>
          </div>
        </div>
      </div>

      {series.length === 0 ? (
        <EmptyState
          variant="art"
          borderless
          emblemSize={38}
          title={source === 'local' ? '暂无本地直连会话记录' : '尚未记录到模型用量'}
          description={
            source === 'local'
              ? '扫描本机编码 Agent（如 Claude Code、Codex、OpenCode）历史会话日志，或通过网关接入 Agent。'
              : '添加供应商并接入编码 Agent 发起首条请求，或立即同步本地已有会话日志。'
          }
          action={
            <div class={styles.usageEmptyActions}>
              {source !== 'local' && (
                <button
                  type="button"
                  class="btn btn-primary btn-sm"
                  onClick={() => {
                    window.location.hash = '#/providers';
                  }}
                >
                  添加供应商
                </button>
              )}
              <button
                type="button"
                class={source === 'local' ? 'btn btn-primary btn-sm' : 'btn btn-secondary btn-sm'}
                onClick={() => {
                  window.location.hash = '#/agent';
                }}
              >
                接入 Agent
              </button>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                disabled={syncingLocal}
                onClick={onSyncLocal}
              >
                <RefreshIcon size={12} class={syncingLocal ? 'spin' : ''} />
                <span>{syncingLocal ? '同步中…' : '同步本地会话'}</span>
              </button>
            </div>
          }
        />
      ) : (
        <div
          class={`panel-body ${styles.chartStage}`}
          onMouseLeave={() => setHoverIdx(null)}
        >
          <svg
            class={styles.usageSvg}
            viewBox={`0 0 ${chartW} ${chartH}`}
            role="img"
            aria-label="用量趋势柱状图"
          >
            {[0, 1 / 3, 2 / 3, 1].map((frac, idx) => {
              const y = padT + plotH * (1 - frac);
              const axisLabel =
                metric === 'cost'
                  ? formatAxisCost(maxSeriesVal * frac, currency)
                  : formatTokens(maxSeriesVal * frac);
              return (
                <g key={idx}>
                  <line
                    x1={padL}
                    y1={y}
                    x2={chartW - padR}
                    y2={y}
                    stroke="var(--border)"
                    stroke-width="1"
                  />
                  <text
                    x={padL - 10}
                    y={y + 3.5}
                    text-anchor="end"
                    fill="var(--text-muted)"
                    fontSize="10.5"
                    fontFamily="var(--font-mono)"
                  >
                    {axisLabel}
                  </text>
                </g>
              );
            })}

            {series.map((pt, i) => {
              const slotW = plotW / series.length;
              const barW = Math.max(4, Math.min(18, slotW * 0.42));
              const x = padL + i * slotW + (slotW - barW) / 2;
              const baseY = padT + plotH;
              const isHover = hoverIdx === i;

              const normalTok = pt.input_tokens + pt.output_tokens;
              const cacheTok = pt.cache_read_tokens;
              const totalTok = normalTok + cacheTok;

              const primaryH =
                metric === 'cost'
                  ? (pt.cost_usd / maxSeriesVal) * plotH
                  : (normalTok / maxSeriesVal) * plotH;
              const secondaryH =
                metric === 'cost' ? 0 : (cacheTok / maxSeriesVal) * plotH;
              const isEmpty = metric === 'cost' ? pt.cost_usd <= 0 : totalTok <= 0;

              const labelStep = Math.max(1, Math.ceil(series.length / 6));
              const showLabel =
                i === 0 || i === series.length - 1 || i % labelStep === 0;

              return (
                <g
                  key={`${pt.start_ts}-${i}`}
                  onMouseEnter={() => setHoverIdx(i)}
                  style={{ cursor: 'pointer' }}
                >
                  <rect
                    x={padL + i * slotW}
                    y={padT}
                    width={Math.max(2, slotW)}
                    height={plotH}
                    fill={isHover ? 'var(--accent-soft)' : 'transparent'}
                  />
                  {secondaryH > 0.5 && (
                    <rect
                      x={x}
                      y={baseY - primaryH - secondaryH}
                      width={barW}
                      height={secondaryH}
                      rx="0.5"
                      fill="var(--bar-secondary)"
                      opacity={isHover ? '1' : '0.88'}
                    />
                  )}
                  {primaryH > 0.5 && (
                    <rect
                      x={x}
                      y={baseY - primaryH}
                      width={barW}
                      height={primaryH}
                      rx="0.5"
                      fill="var(--ink-solid)"
                      opacity={isHover ? '1' : '0.92'}
                    />
                  )}
                  {isEmpty && (
                    <rect
                      x={x}
                      y={baseY - 1.5}
                      width={barW}
                      height={1.5}
                      fill="var(--border)"
                    />
                  )}
                  {showLabel && (
                    <text
                      x={x + barW / 2}
                      y={chartH - 7}
                      text-anchor="middle"
                      fill="var(--text-muted)"
                      fontSize="10.5"
                      fontFamily="var(--font-mono)"
                    >
                      {pt.label.length > 7 ? pt.label.slice(-5) : pt.label}
                    </text>
                  )}
                </g>
              );
            })}
          </svg>

          {hovered && (
            <div class={styles.chartTooltip}>
              <div class={`${styles.tooltipTitle} mono`}>{hovered.label}</div>
              <div class={styles.tooltipRow}>
                <span>请求</span>
                <strong class="mono">{formatNumber(hovered.requests)}</strong>
              </div>
              <div class={styles.tooltipRow}>
                <span>总量</span>
                <strong class="mono">
                  {formatTokens(
                    hovered.input_tokens + hovered.output_tokens + hovered.cache_read_tokens
                  )}
                </strong>
              </div>
              <div class={styles.tooltipRow}>
                <span>缓存命中</span>
                <strong class="mono">{formatTokens(hovered.cache_read_tokens)}</strong>
              </div>
              {hovered.reasoning_tokens > 0 && (
                <div class={styles.tooltipRow}>
                  <span>思考</span>
                  <strong class="mono">{formatTokens(hovered.reasoning_tokens)}</strong>
                </div>
              )}
              <div class={styles.tooltipRow}>
                <span>费用</span>
                <strong class="mono">{formatCostValue(hovered.cost_usd, currency)}</strong>
              </div>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
