import { useMemo } from 'preact/hooks';
import type {
  ClientKeyWithUsage,
  ProviderWithStatus,
  RoutingGroup,
  UsageFilterParams,
  UsageSummary,
} from '../../lib/types';
import {
  formatCostValue,
  formatNumber,
  formatPercent,
  formatTokens,
} from '../../lib/utils/index.ts';
import { AgentBrandIcon, ProviderBrandIcon } from '../../ui/icons';
import styles from './usage.module.css';

export type BreakdownDim = 'provider' | 'model' | 'group' | 'client_key' | 'agent';

interface BreakdownRow {
  key: string;
  filterValue: string;
  label: string;
  subLabel?: string;
  providerId?: string;
  agentId?: string;
  request_count: number;
  error_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  cost_usd: number;
  avg_latency_ms: number;
  tokens: number;
  hit: number;
  pct: number;
}

const BREAKDOWN_TABS: Array<{ id: BreakdownDim; label: string }> = [
  { id: 'provider', label: '按供应商' },
  { id: 'model', label: '按模型' },
  { id: 'group', label: '按路由组' },
  { id: 'client_key', label: '按客户端 Key' },
  { id: 'agent', label: '按 Agent' },
];

export interface UsageBreakdownPanelProps {
  summary: UsageSummary;
  breakdownDim: BreakdownDim;
  metric: 'cost' | 'tokens';
  currency: 'USD' | 'CNY';
  filter: UsageFilterParams;
  providersById: Map<string, ProviderWithStatus>;
  groupsById: Map<string, RoutingGroup>;
  clientKeysById: Map<string, ClientKeyWithUsage>;
  onBreakdownDimChange: (next: BreakdownDim) => void;
  onToggleFilter: (dim: BreakdownDim, value: string) => void;
}

export function UsageBreakdownPanel({
  summary,
  breakdownDim,
  metric,
  currency,
  filter,
  providersById,
  groupsById,
  clientKeysById,
  onBreakdownDimChange,
  onToggleFilter,
}: UsageBreakdownPanelProps) {
  const breakdownRows = useMemo((): BreakdownRow[] => {
    let rawRows: Array<Omit<BreakdownRow, 'tokens' | 'hit' | 'pct'>> = [];

    if (breakdownDim === 'provider') {
      rawRows = (summary.by_provider || []).map((p) => {
        const prov = providersById.get(p.provider_id);
        return {
          key: p.provider_id,
          filterValue: p.provider_id,
          label: prov?.name || p.provider_id,
          subLabel: prov?.name && prov.name !== p.provider_id ? p.provider_id : undefined,
          providerId: p.provider_id,
          request_count: p.request_count,
          error_count: p.error_count,
          input_tokens: p.input_tokens,
          output_tokens: p.output_tokens,
          cache_read_tokens: p.cache_read_tokens,
          cache_write_tokens: 0,
          reasoning_tokens: 0,
          cost_usd: p.cost_usd,
          avg_latency_ms: p.avg_latency_ms,
        };
      });
    } else if (breakdownDim === 'model') {
      rawRows = (summary.by_model || []).map((m) => ({
        key: `${m.provider_id}:${m.model_id}`,
        filterValue: m.model_id,
        label: m.model_id,
        subLabel: providersById.get(m.provider_id)?.name || m.provider_id,
        providerId: m.provider_id,
        request_count: m.request_count,
        error_count: m.error_count,
        input_tokens: m.input_tokens,
        output_tokens: m.output_tokens,
        cache_read_tokens: m.cache_read_tokens,
        cache_write_tokens: m.cache_write_tokens || 0,
        reasoning_tokens: m.reasoning_tokens || 0,
        cost_usd: m.cost_usd,
        avg_latency_ms: m.avg_latency_ms,
      }));
    } else if (breakdownDim === 'group') {
      rawRows = (summary.by_group || []).map((g) => {
        const grp = groupsById.get(g.group_id);
        return {
          key: g.group_id,
          filterValue: g.group_id,
          label: grp?.name || g.group_id,
          subLabel: grp?.name && grp.name !== g.group_id ? `group/${g.group_id}` : undefined,
          request_count: g.request_count,
          error_count: g.error_count,
          input_tokens: g.input_tokens,
          output_tokens: g.output_tokens,
          cache_read_tokens: g.cache_read_tokens,
          cache_write_tokens: g.cache_write_tokens || 0,
          reasoning_tokens: g.reasoning_tokens || 0,
          cost_usd: g.cost_usd,
          avg_latency_ms: g.avg_latency_ms,
        };
      });
    } else if (breakdownDim === 'client_key') {
      rawRows = (summary.by_client_key || []).map((k) => {
        const ck = clientKeysById.get(k.client_key_id);
        return {
          key: k.client_key_id,
          filterValue: k.client_key_id,
          label: ck?.name || k.client_key_id,
          subLabel: ck?.prefix || (ck?.name ? k.client_key_id : undefined),
          request_count: k.request_count,
          error_count: k.error_count,
          input_tokens: k.input_tokens,
          output_tokens: k.output_tokens,
          cache_read_tokens: k.cache_read_tokens,
          cache_write_tokens: k.cache_write_tokens || 0,
          reasoning_tokens: k.reasoning_tokens || 0,
          cost_usd: k.cost_usd,
          avg_latency_ms: k.avg_latency_ms,
        };
      });
    } else {
      rawRows = (summary.by_agent || []).map((a) => ({
        key: a.agent_id,
        filterValue: a.agent_id,
        label: a.agent_id,
        agentId: a.agent_id,
        request_count: a.request_count,
        error_count: a.error_count,
        input_tokens: a.input_tokens,
        output_tokens: a.output_tokens,
        cache_read_tokens: a.cache_read_tokens,
        cache_write_tokens: a.cache_write_tokens || 0,
        reasoning_tokens: a.reasoning_tokens || 0,
        cost_usd: a.cost_usd,
        avg_latency_ms: a.avg_latency_ms,
      }));
    }

    const withTotals = rawRows.map((r) => {
      const tokens =
        r.input_tokens + r.output_tokens + r.cache_read_tokens + r.cache_write_tokens;
      const cacheDenom = r.input_tokens + r.cache_read_tokens;
      const hit = cacheDenom > 0 ? (r.cache_read_tokens / cacheDenom) * 100 : 0;
      return { ...r, tokens, hit };
    });

    const total = withTotals.reduce(
      (acc, r) => acc + (metric === 'cost' ? r.cost_usd : r.tokens),
      0
    );

    return withTotals
      .map((r) => {
        const val = metric === 'cost' ? r.cost_usd : r.tokens;
        const pct = total > 0 ? (val / total) * 100 : 0;
        return { ...r, pct };
      })
      .sort((a, b) => (metric === 'cost' ? b.cost_usd - a.cost_usd : b.tokens - a.tokens));
  }, [summary, breakdownDim, metric, providersById, groupsById, clientKeysById]);

  return (
    <section class="panel-flat">
      <div class={`panel-head ${styles.usageBreakdownHead}`}>
        <div class="row-wrap" style={{ gap: '8px' }}>
          <h3 class="section-title">多维分布</h3>
          <span class="mono tiny-text">{breakdownRows.length}</span>
        </div>
        <div class="seg-group" role="tablist" aria-label="统计维度">
          {BREAKDOWN_TABS.map((tab) => (
            <button
              key={tab.id}
              type="button"
              role="tab"
              aria-selected={breakdownDim === tab.id}
              class={breakdownDim === tab.id ? 'seg-btn active' : 'seg-btn'}
              onClick={() => onBreakdownDimChange(tab.id)}
            >
              {tab.label}
            </button>
          ))}
        </div>
      </div>

      {breakdownRows.length === 0 ? (
        <div class={styles.usageBreakdownEmpty}>当前时间与筛选条件下暂无该维度数据</div>
      ) : (
        <div class={styles.providerStatList}>
          {breakdownRows.map((row) => {
            const prov = row.providerId ? providersById.get(row.providerId) : undefined;
            const isFiltered = filter[breakdownDim] === row.filterValue;
            const extraTitleParts = [
              `入 ${formatNumber(row.input_tokens)}`,
              `出 ${formatNumber(row.output_tokens)}`,
              `缓读 ${formatNumber(row.cache_read_tokens)}`,
            ];
            if (row.cache_write_tokens > 0) {
              extraTitleParts.push(`缓写 ${formatNumber(row.cache_write_tokens)}`);
            }
            if (row.reasoning_tokens > 0) {
              extraTitleParts.push(`思考 ${formatNumber(row.reasoning_tokens)}`);
            }

            return (
              <button
                key={row.key}
                type="button"
                class={
                  isFiltered
                    ? `${styles.providerStatRow} ${styles.breakdownRow} ${styles.isFiltered}`
                    : `${styles.providerStatRow} ${styles.breakdownRow}`
                }
                title={`${isFiltered ? '点击清除筛选' : '点击按此项筛选'} · ${extraTitleParts.join(' · ')}`}
                onClick={() => onToggleFilter(breakdownDim, row.filterValue)}
              >
                <div class="row-between">
                  <div class="row-wrap" style={{ gap: '8px' }}>
                    {row.providerId && (
                      <ProviderBrandIcon
                        id={row.providerId}
                        baseUrl={prov?.base_url}
                        iconUrl={prov?.icon_url}
                        name={prov?.name || row.providerId}
                        size={18}
                      />
                    )}
                    {row.agentId && (
                      <AgentBrandIcon id={row.agentId} name={row.label} size={18} />
                    )}
                    <strong class="mono">{row.label}</strong>
                    {row.subLabel && <span class="tiny-text mono">{row.subLabel}</span>}
                    {isFiltered && <span class="tag-pill primary">已筛选</span>}
                    <span class="tiny-text">
                      {formatNumber(row.request_count)} 次 · 均延{' '}
                      {Math.round(row.avg_latency_ms)}ms · 缓存 {formatPercent(row.hit, 1)}
                      {row.error_count > 0 ? ` · 失败 ${formatNumber(row.error_count)}` : ''}
                    </span>
                  </div>
                  <span class="mono" style={{ fontWeight: 550, fontSize: '12.5px' }}>
                    {formatPercent(row.pct, 1)}
                    <span class="muted-text" style={{ fontWeight: 400 }}>
                      {' · '}
                      {metric === 'cost'
                        ? formatCostValue(row.cost_usd, currency)
                        : formatTokens(row.tokens)}
                    </span>
                  </span>
                </div>
                <div class="progress-track">
                  <div
                    class="progress-fill"
                    style={{ width: `${Math.max(row.pct > 0 ? 1.5 : 0, row.pct)}%` }}
                  />
                </div>
                <div class={`${styles.providerStatSub} mono`}>
                  <span>入 {formatTokens(row.input_tokens)}</span>
                  <span>出 {formatTokens(row.output_tokens)}</span>
                  <span>缓 {formatTokens(row.cache_read_tokens)}</span>
                  {row.cache_write_tokens > 0 && (
                    <span>写 {formatTokens(row.cache_write_tokens)}</span>
                  )}
                  {row.reasoning_tokens > 0 && (
                    <span>思 {formatTokens(row.reasoning_tokens)}</span>
                  )}
                  <span>{formatCostValue(row.cost_usd, currency)}</span>
                </div>
              </button>
            );
          })}
        </div>
      )}
    </section>
  );
}
