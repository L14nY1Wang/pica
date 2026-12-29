import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../api';
import type {
  ClientKeyWithUsage,
  ProviderWithStatus,
  RoutingGroup,
  UsageFilterParams,
  UsageRecord,
  UsageResponse,
  UsageScope,
} from '../types';
import {
  AgentBrandIcon,
  ProviderBrandIcon,
  RefreshIcon,
  TrashIcon,
} from '../icons';
import {
  CNY_RATE,
  formatClockTime,
  formatCostValue,
  formatDateTime,
  formatNumber,
  formatPercent,
  formatRelativeTime,
  formatTokens,
  formatTotalCost,
  sourceTotalTokens,
} from '../utils';
import { Modal } from './Modal';
import { RequestDetailModal } from './RequestDetailModal';
import { UsageChart } from './UsageChart';

interface UsageViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onOpenQuotas?: () => void;
}

const USAGE_SCOPE_KEY = 'pica_usage_scope';

function resolveInitialUsageScope(): UsageScope {
  try {
    const saved = sessionStorage.getItem(USAGE_SCOPE_KEY);
    if (saved === 'all' || saved === 'gateway' || saved === 'local') return saved;
  } catch {
    // ignore storage restrictions
  }
  return 'all';
}

const SOURCE_SCOPE_OPTIONS: Array<{ id: UsageScope; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'gateway', label: '经 pica 网关' },
  { id: 'local', label: '本地直连会话' },
];

type BreakdownDim = 'provider' | 'model' | 'group' | 'client_key' | 'agent';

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

interface FilterOptionsCache {
  providers: string[];
  models: string[];
  groups: string[];
  clientKeys: string[];
  agents: string[];
}

const RANGE_OPTIONS = [
  { hours: 24, label: '24H' },
  { hours: 168, label: '7D' },
  { hours: 720, label: '30D' },
  { hours: 0, label: 'ALL' },
];

const BREAKDOWN_TABS: Array<{ id: BreakdownDim; label: string }> = [
  { id: 'provider', label: '按供应商' },
  { id: 'model', label: '按模型' },
  { id: 'group', label: '按路由组' },
  { id: 'client_key', label: '按客户端 Key' },
  { id: 'agent', label: '按 Agent' },
];

const PRUNE_DAY_OPTIONS = [30, 90, 180] as const;

function mergeUniqueSorted(prev: string[], incoming: string[]): string[] {
  const set = new Set<string>(prev);
  for (const item of incoming) {
    const trimmed = (item || '').trim();
    if (trimmed) set.add(trimmed);
  }
  return Array.from(set).sort((a, b) => a.localeCompare(b));
}

export function UsageView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onOpenQuotas,
}: UsageViewProps) {
  const [hours, setHours] = useState<number>(24);
  const [source, setSource] = useState<UsageScope>(resolveInitialUsageScope);
  const [currency, setCurrency] = useState<'USD' | 'CNY'>('USD');
  const [metric, setMetric] = useState<'cost' | 'tokens'>('tokens');
  const [breakdownDim, setBreakdownDim] = useState<BreakdownDim>('provider');
  const [filter, setFilter] = useState<UsageFilterParams>({});

  const [usage, setUsage] = useState<UsageResponse | null>(null);
  const [providersById, setProvidersById] = useState<Map<string, ProviderWithStatus>>(
    () => new Map()
  );
  const [groupsById, setGroupsById] = useState<Map<string, RoutingGroup>>(() => new Map());
  const [clientKeysById, setClientKeysById] = useState<Map<string, ClientKeyWithUsage>>(
    () => new Map()
  );
  const [knownOptions, setKnownOptions] = useState<FilterOptionsCache>({
    providers: [],
    models: [],
    groups: [],
    clientKeys: [],
    agents: [],
  });

  const [loading, setLoading] = useState(true);
  const [syncingLocal, setSyncingLocal] = useState(false);
  const [exporting, setExporting] = useState<'csv' | 'json' | null>(null);

  const [showPruneModal, setShowPruneModal] = useState(false);
  const [pruneDays, setPruneDays] = useState<number>(90);
  const [pruning, setPruning] = useState(false);

  const [selectedRequest, setSelectedRequest] = useState<UsageRecord | null>(null);
  const activeUsageAbortRef = useRef<AbortController | null>(null);

  const hasActiveFilter = Boolean(
    filter.provider || filter.model || filter.group || filter.client_key || filter.agent
  );

  const selectSource = useCallback((next: UsageScope) => {
    setSource(next);
    try {
      sessionStorage.setItem(USAGE_SCOPE_KEY, next);
    } catch {
      // ignore
    }
  }, []);

  const toggleSourcePill = useCallback(
    (target: 'gateway' | 'local') => {
      selectSource(source === target ? 'all' : target);
    },
    [source, selectSource]
  );

  // Load static reference catalogs only on mount / global refresh
  useEffect(() => {
    const ac = new AbortController();
    Promise.all([
      api.providers(ac.signal).catch(() => [] as ProviderWithStatus[]),
      api.groups(ac.signal).catch(() => [] as RoutingGroup[]),
      api.clientKeys(ac.signal).catch(() => [] as ClientKeyWithUsage[]),
    ])
      .then(([provList, grpList, keyList]) => {
        if (ac.signal.aborted) return;
        const pMap = new Map<string, ProviderWithStatus>();
        for (const p of provList) pMap.set(p.id, p);
        setProvidersById(pMap);

        const gMap = new Map<string, RoutingGroup>();
        for (const g of grpList) gMap.set(g.id, g);
        setGroupsById(gMap);

        const kMap = new Map<string, ClientKeyWithUsage>();
        for (const k of keyList) kMap.set(k.id, k);
        setClientKeysById(kMap);
      })
      .catch(() => {
        // ignore catalog errors
      });
    return () => ac.abort();
  }, [refreshSignal]);

  const loadUsage = useCallback(
    async (
      h: number,
      activeFilter: UsageFilterParams,
      activeSource: UsageScope,
      silent = false,
      signal?: AbortSignal
    ) => {
      let ownAc: AbortController | null = null;
      let effectiveSignal = signal;
      if (!effectiveSignal) {
        activeUsageAbortRef.current?.abort();
        ownAc = new AbortController();
        activeUsageAbortRef.current = ownAc;
        effectiveSignal = ownAc.signal;
      }

      if (!silent) {
        setLoading(true);
      }
      onRefreshingChange?.(true);
      try {
        const res = await api.usage(h, activeFilter, activeSource, effectiveSignal);
        if (effectiveSignal.aborted) return;
        setUsage(res);

        const s = res.summary;
        const unfiltered = !(
          activeFilter.provider ||
          activeFilter.model ||
          activeFilter.group ||
          activeFilter.client_key ||
          activeFilter.agent
        );

        const sumProviders = s.by_provider.map((x) => x.provider_id);
        const sumModels = (s.by_model || []).map((x) => x.model_id);
        const sumGroups = (s.by_group || []).map((x) => x.group_id);
        const sumKeys = (s.by_client_key || []).map((x) => x.client_key_id);
        const sumAgents = (s.by_agent || []).map((x) => x.agent_id);

        setKnownOptions((prev) => ({
          providers: mergeUniqueSorted(unfiltered ? [] : prev.providers, sumProviders),
          models: mergeUniqueSorted(unfiltered ? [] : prev.models, sumModels),
          groups: mergeUniqueSorted(unfiltered ? [] : prev.groups, sumGroups),
          clientKeys: mergeUniqueSorted(unfiltered ? [] : prev.clientKeys, sumKeys),
          agents: mergeUniqueSorted(unfiltered ? [] : prev.agents, sumAgents),
        }));
      } catch (err) {
        if (effectiveSignal.aborted || isAbortError(err)) return;
        onNotify(err instanceof Error ? err.message : '加载失败', 'danger');
      } finally {
        if (!effectiveSignal.aborted) {
          setLoading(false);
          onRefreshingChange?.(false);
        }
        if (ownAc && activeUsageAbortRef.current === ownAc) {
          activeUsageAbortRef.current = null;
        }
      }
    },
    [onNotify, onRefreshingChange]
  );

  useEffect(() => {
    activeUsageAbortRef.current?.abort();
    const ac = new AbortController();
    activeUsageAbortRef.current = ac;
    void loadUsage(hours, filter, source, refreshSignal > 0, ac.signal);
    return () => {
      ac.abort();
      if (activeUsageAbortRef.current === ac) {
        activeUsageAbortRef.current = null;
      }
    };
  }, [loadUsage, hours, filter, source, refreshSignal]);

  function updateFilter<K extends keyof UsageFilterParams>(
    key: K,
    value: string | undefined
  ) {
    const trimmed = (value || '').trim();
    setFilter((prev) => {
      const next = { ...prev };
      if (trimmed) next[key] = trimmed;
      else delete next[key];
      return next;
    });
  }

  function toggleBreakdownFilter(dim: BreakdownDim, value: string) {
    const trimmed = (value || '').trim();
    if (!trimmed) return;
    setFilter((prev) => {
      const next = { ...prev };
      if (next[dim] === trimmed) delete next[dim];
      else next[dim] = trimmed;
      return next;
    });
  }

  async function handleSyncLocal() {
    if (syncingLocal) return;
    setSyncingLocal(true);
    try {
      const res = await api.syncLocalUsage();
      const rep = res.report;
      if (rep.scanned_files > 0 || rep.calls_upserted > 0 || rep.deleted_files > 0) {
        onNotify(
          `已扫描 ${formatNumber(rep.scanned_files)} 个本地会话文件，更新 ${formatNumber(rep.calls_upserted)} 条调用`,
          'ok'
        );
      } else {
        const totalFiles = res.scanned_files || rep.discovered_files;
        onNotify(`本地会话已是最新（${formatNumber(totalFiles)} 个文件）`, 'info');
      }
      await loadUsage(hours, filter, source, true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '同步本地会话失败', 'danger');
    } finally {
      setSyncingLocal(false);
    }
  }

  async function handleExport(format: 'csv' | 'json') {
    if (exporting) return;
    setExporting(format);
    try {
      const blob = await api.exportUsage(format, hours, filter, source);
      const filename = format === 'csv' ? 'pica-usage.csv' : 'pica-usage.json';
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = filename;
      document.body.appendChild(a);
      a.click();
      document.body.removeChild(a);
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);
      onNotify(`已导出 ${filename}`, 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '导出失败', 'danger');
    } finally {
      setExporting(null);
    }
  }

  async function handlePrune() {
    if (pruning) return;
    setPruning(true);
    try {
      const res = await api.pruneUsage(pruneDays);
      const deleted = res?.deleted ?? 0;
      onNotify(
        deleted > 0 ? `已清理 ${formatNumber(deleted)} 条历史记录` : '无可清理的历史记录',
        'ok'
      );
      setShowPruneModal(false);
      await loadUsage(hours, filter, source, true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '清理失败', 'danger');
    } finally {
      setPruning(false);
    }
  }

  const summary = usage?.summary;
  const series = usage?.series || [];
  const recent = usage?.recent_requests || [];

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

  const medianTtftMs = summary?.median_ttft_ms && summary.median_ttft_ms > 0 ? summary.median_ttft_ms : null;
  const avgTtftMs = summary?.avg_ttft_ms && summary.avg_ttft_ms > 0 ? summary.avg_ttft_ms : null;
  const displayTtftMs = medianTtftMs ?? avgTtftMs;
  const medianTps = summary?.median_tps && summary.median_tps > 0 ? summary.median_tps : null;

  const breakdownRows = useMemo((): BreakdownRow[] => {
    if (!summary) return [];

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

  const providerOptions = useMemo(
    () =>
      mergeUniqueSorted(knownOptions.providers, [
        ...providersById.keys(),
        ...(filter.provider ? [filter.provider] : []),
      ]),
    [knownOptions.providers, providersById, filter.provider]
  );
  const modelOptions = useMemo(
    () => mergeUniqueSorted(knownOptions.models, filter.model ? [filter.model] : []),
    [knownOptions.models, filter.model]
  );
  const groupOptions = useMemo(
    () =>
      mergeUniqueSorted(knownOptions.groups, [
        ...groupsById.keys(),
        ...(filter.group ? [filter.group] : []),
      ]),
    [knownOptions.groups, groupsById, filter.group]
  );
  const clientKeyOptions = useMemo(
    () =>
      mergeUniqueSorted(knownOptions.clientKeys, [
        ...clientKeysById.keys(),
        ...(filter.client_key ? [filter.client_key] : []),
      ]),
    [knownOptions.clientKeys, clientKeysById, filter.client_key]
  );
  const agentOptions = useMemo(
    () => mergeUniqueSorted(knownOptions.agents, filter.agent ? [filter.agent] : []),
    [knownOptions.agents, filter.agent]
  );

  const sourceBreakdown = summary?.source_breakdown;
  const gatewayTokens = sourceBreakdown ? sourceTotalTokens(sourceBreakdown.gateway) : 0;
  const localTokens = sourceBreakdown ? sourceTotalTokens(sourceBreakdown.local) : 0;
  const showSourceMeta = Boolean(
    sourceBreakdown &&
      (sourceBreakdown.agents_detected.length > 0 ||
        sourceBreakdown.scanned_files > 0 ||
        sourceBreakdown.last_scan_at)
  );

  return (
    <div class="page-stack">
      {/* Minimal Architectural Page Header */}
      <div class="page-head">
        <div class="row-wrap" style={{ gap: '10px' }}>
          <h1 class="page-title">用量</h1>
          {onOpenQuotas && (
            <button
              type="button"
              class="btn btn-ghost btn-sm usage-quotas-link"
              onClick={onOpenQuotas}
            >
              供应商额度 →
            </button>
          )}
        </div>
        <div class="page-head-actions">
          <div class="seg-group" aria-label="货币单位">
            <button
              type="button"
              class={currency === 'USD' ? 'seg-btn active' : 'seg-btn'}
              title="USD"
              onClick={() => setCurrency('USD')}
            >
              $
            </button>
            <button
              type="button"
              class={currency === 'CNY' ? 'seg-btn active' : 'seg-btn'}
              title={`CNY · 1 USD ≈ ${CNY_RATE} CNY`}
              onClick={() => setCurrency('CNY')}
            >
              ¥
            </button>
          </div>
          <div class="seg-group" role="tablist" aria-label="时间范围">
            {RANGE_OPTIONS.map((opt) => (
              <button
                key={opt.hours}
                type="button"
                role="tab"
                aria-selected={hours === opt.hours}
                class={hours === opt.hours ? 'seg-btn active mono' : 'seg-btn mono'}
                onClick={() => setHours(opt.hours)}
              >
                {opt.label}
              </button>
            ))}
          </div>
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            disabled={syncingLocal}
            onClick={() => void handleSyncLocal()}
          >
            <RefreshIcon size={12} class={syncingLocal ? 'spin' : ''} />
            <span>{syncingLocal ? '同步中…' : '同步本地会话'}</span>
          </button>
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            disabled={exporting !== null}
            onClick={() => void handleExport('csv')}
          >
            {exporting === 'csv' ? '导出中…' : '导出 CSV'}
          </button>
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            disabled={exporting !== null}
            onClick={() => void handleExport('json')}
          >
            {exporting === 'json' ? '导出中…' : '导出 JSON'}
          </button>
          <button
            type="button"
            class="btn btn-ghost btn-sm"
            onClick={() => setShowPruneModal(true)}
          >
            <TrashIcon size={12} />
            <span>清理历史</span>
          </button>
          <button
            type="button"
            class="icon-btn"
            title="刷新"
            aria-label="刷新"
            onClick={() => void loadUsage(hours, filter, source, false)}
            disabled={loading}
          >
            <RefreshIcon size={14} class={loading ? 'spin' : ''} />
          </button>
        </div>
      </div>

      {/* Source Switcher + Through vs Direct Overview Bar */}
      <div class="usage-source-bar" role="region" aria-label="流量来源切换与对比">
        <div class="usage-source-top">
          <div class="seg-group" role="tablist" aria-label="流量来源">
            {SOURCE_SCOPE_OPTIONS.map((opt) => (
              <button
                key={opt.id}
                type="button"
                role="tab"
                aria-selected={source === opt.id}
                class={source === opt.id ? 'seg-btn active' : 'seg-btn'}
                onClick={() => selectSource(opt.id)}
              >
                {opt.label}
              </button>
            ))}
          </div>

          {sourceBreakdown && (
            <div class="usage-source-pills">
              <button
                type="button"
                class={
                  source === 'gateway'
                    ? 'usage-source-pill is-active'
                    : 'usage-source-pill'
                }
                aria-pressed={source === 'gateway'}
                title={
                  source === 'gateway'
                    ? '点击恢复查看全部来源'
                    : '点击仅查看经 pica 网关流量'
                }
                onClick={() => toggleSourcePill('gateway')}
              >
                <span class="usage-source-dot gateway" />
                <span class="usage-source-pill-label">经 pica 网关</span>
                <span class="usage-source-pill-stat mono tabular">
                  {formatNumber(sourceBreakdown.gateway.requests)} 次 ·{' '}
                  {formatTokens(gatewayTokens)} tok ·{' '}
                  {formatCostValue(sourceBreakdown.gateway.cost_usd, currency)}
                </span>
              </button>

              <button
                type="button"
                class={
                  source === 'local'
                    ? 'usage-source-pill is-active'
                    : 'usage-source-pill'
                }
                aria-pressed={source === 'local'}
                title={
                  source === 'local'
                    ? '点击恢复查看全部来源'
                    : '点击仅查看本地直连会话流量'
                }
                onClick={() => toggleSourcePill('local')}
              >
                <span class="usage-source-dot local" />
                <span class="usage-source-pill-label">本地直连会话</span>
                <span class="usage-source-pill-stat mono tabular">
                  {formatNumber(sourceBreakdown.local.requests)} 次 ·{' '}
                  {formatTokens(localTokens)} tok ·{' '}
                  {formatCostValue(sourceBreakdown.local.cost_usd, currency)}
                </span>
              </button>
            </div>
          )}
        </div>

        {showSourceMeta && sourceBreakdown && (
          <div class="usage-source-meta">
            <div class="usage-source-agents">
              {sourceBreakdown.agents_detected.map((agentId) => (
                <span key={agentId} class="usage-agent-chip mono">
                  <AgentBrandIcon id={agentId} name={agentId} size={12} />
                  <span>{agentId}</span>
                </span>
              ))}
            </div>
            <div class="usage-source-index mono">
              <span>已索引 {formatNumber(sourceBreakdown.scanned_files)} 文件</span>
              {sourceBreakdown.last_scan_at && (
                <span> · 上次 {formatRelativeTime(sourceBreakdown.last_scan_at)}</span>
              )}
            </div>
          </div>
        )}
      </div>

      {/* Compact Multi-Dimension Filter Bar */}
      <div class="usage-filter-bar" role="region" aria-label="多维筛选">
        <select
          class={filter.provider ? 'select usage-filter-select is-active' : 'select usage-filter-select'}
          aria-label="按供应商筛选"
          value={filter.provider || ''}
          onChange={(e) => updateFilter('provider', (e.currentTarget as HTMLSelectElement).value)}
        >
          <option value="">供应商：全部</option>
          {providerOptions.map((id) => (
            <option key={id} value={id}>
              {providersById.get(id)?.name || id}
            </option>
          ))}
        </select>

        <select
          class={filter.model ? 'select usage-filter-select is-active mono' : 'select usage-filter-select'}
          aria-label="按模型筛选"
          value={filter.model || ''}
          onChange={(e) => updateFilter('model', (e.currentTarget as HTMLSelectElement).value)}
        >
          <option value="">模型：全部</option>
          {modelOptions.map((m) => (
            <option key={m} value={m}>
              {m}
            </option>
          ))}
        </select>

        <select
          class={filter.group ? 'select usage-filter-select is-active' : 'select usage-filter-select'}
          aria-label="按路由组筛选"
          value={filter.group || ''}
          onChange={(e) => updateFilter('group', (e.currentTarget as HTMLSelectElement).value)}
        >
          <option value="">路由组：全部</option>
          {groupOptions.map((gid) => (
            <option key={gid} value={gid}>
              {groupsById.get(gid)?.name || gid}
            </option>
          ))}
        </select>

        <select
          class={filter.client_key ? 'select usage-filter-select is-active' : 'select usage-filter-select'}
          aria-label="按客户端 Key 筛选"
          value={filter.client_key || ''}
          onChange={(e) => updateFilter('client_key', (e.currentTarget as HTMLSelectElement).value)}
        >
          <option value="">客户端 Key：全部</option>
          {clientKeyOptions.map((kid) => (
            <option key={kid} value={kid}>
              {clientKeysById.get(kid)?.name || kid}
            </option>
          ))}
        </select>

        <select
          class={filter.agent ? 'select usage-filter-select is-active' : 'select usage-filter-select'}
          aria-label="按 Agent 筛选"
          value={filter.agent || ''}
          onChange={(e) => updateFilter('agent', (e.currentTarget as HTMLSelectElement).value)}
        >
          <option value="">Agent：全部</option>
          {agentOptions.map((aid) => (
            <option key={aid} value={aid}>
              {aid}
            </option>
          ))}
        </select>

        {hasActiveFilter && (
          <button
            type="button"
            class="btn btn-ghost btn-xs usage-filter-reset"
            onClick={() => setFilter({})}
          >
            重置筛选
          </button>
        )}
      </div>

      {/* Seamless 5-Column Hairline KPI Strip */}
      <div class="kpi-strip cols-5">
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
            {medianTtftMs != null ? '中位首字 (TTFT)' : avgTtftMs != null ? '平均首字 (TTFT)' : '中位首字 (TTFT)'}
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
                <span class="kpi-unit mono">tok/s</span>
              </>
            ) : (
              '—'
            )}
          </div>
          <div class="kpi-sub mono">{medianTps != null ? '流式中位速率' : '暂无流式样本'}</div>
        </div>
      </div>

      {/* Monochrome Stacked Bar Chart */}
      <UsageChart
        series={series}
        metric={metric}
        currency={currency}
        source={source}
        syncingLocal={syncingLocal}
        onMetricChange={setMetric}
        onSyncLocal={() => void handleSyncLocal()}
      />

      {/* Multi-Dimension Breakdown Panel */}
      {summary && (
        <section class="panel-flat">
          <div class="panel-head usage-breakdown-head">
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
                  onClick={() => setBreakdownDim(tab.id)}
                >
                  {tab.label}
                </button>
              ))}
            </div>
          </div>

          {breakdownRows.length === 0 ? (
            <div class="usage-breakdown-empty">当前时间与筛选条件下暂无该维度数据</div>
          ) : (
            <div class="provider-stat-list">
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
                        ? 'provider-stat-row breakdown-row is-filtered'
                        : 'provider-stat-row breakdown-row'
                    }
                    title={`${isFiltered ? '点击清除筛选' : '点击按此项筛选'} · ${extraTitleParts.join(' · ')}`}
                    onClick={() => toggleBreakdownFilter(breakdownDim, row.filterValue)}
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
                    <div class="provider-stat-sub mono">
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
      )}

      {/* Recent Request Ledger */}
      <section class="ledger-card">
        <div class="ledger-card-head">
          <h3 class="section-title">最近请求</h3>
          <span class="mono tiny-text">{recent.length}</span>
        </div>

        {recent.length === 0 ? (
          <div style={{ padding: '28px 20px', textAlign: 'center', color: 'var(--text-muted)', fontSize: '12.5px' }}>
            暂无请求记录
          </div>
        ) : (
          <div class="ledger-scroll">
            <table class="ledger-table">
              <thead>
                <tr>
                  <th class="nowrap">时间</th>
                  <th class="nowrap">来源</th>
                  <th>模型</th>
                  <th class="nowrap">供应商</th>
                  <th class="nowrap col-right">Token</th>
                  <th class="nowrap col-right">费用</th>
                  <th class="nowrap col-right">延迟</th>
                  <th class="nowrap col-right">状态</th>
                </tr>
              </thead>
              <tbody>
                {recent.slice(0, 50).map((req) => {
                  const prov = providersById.get(req.provider_id);
                  const isLocal = req.source === 'local';
                  const rowTokens =
                    req.input_tokens +
                    req.output_tokens +
                    req.cache_read_tokens +
                    (req.cache_write_tokens || 0);
                  const isErr = req.status_code >= 400 || !!req.error_kind;
                  const breakdownParts = [
                    `入 ${formatNumber(req.input_tokens)}`,
                    `出 ${formatNumber(req.output_tokens)}`,
                    `缓 ${formatNumber(req.cache_read_tokens)}`,
                  ];
                  if (req.cache_write_tokens > 0) {
                    breakdownParts.push(`写 ${formatNumber(req.cache_write_tokens)}`);
                  }
                  if (req.reasoning_tokens > 0) {
                    breakdownParts.push(`思 ${formatNumber(req.reasoning_tokens)}`);
                  }
                  const tokenBreakdown = breakdownParts.join(' · ');
                  return (
                    <tr
                      key={req.id}
                      class="ledger-row-clickable"
                      tabIndex={0}
                      onClick={() => setSelectedRequest(req)}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          setSelectedRequest(req);
                        }
                      }}
                    >
                      <td class="mono nowrap muted-text" title={formatDateTime(req.ts)}>
                        {formatClockTime(req.ts)}
                      </td>
                      <td class="nowrap">
                        <span
                          class={
                            isLocal
                              ? 'usage-row-source-pill is-local'
                              : 'usage-row-source-pill is-gateway'
                          }
                          title={isLocal ? '本地直连会话' : '经 pica 网关'}
                        >
                          {isLocal ? '本地' : '网关'}
                        </span>
                      </td>
                      <td>
                        <div class="row-wrap" style={{ gap: '6px' }}>
                          <span class="mono" title={req.model_id}>
                            {req.model_id}
                          </span>
                          {req.group_id && (
                            <span class="key-badge mono">{req.group_id}</span>
                          )}
                          {req.agent_id && (
                            <span class="key-badge mono">{req.agent_id}</span>
                          )}
                          {req.redacted_count > 0 && (
                            <span class="key-badge mono" title={`脱敏 ${req.redacted_count} 处`}>
                              ×{req.redacted_count}
                            </span>
                          )}
                        </div>
                      </td>
                      <td class="nowrap">
                        <div class="row-wrap" style={{ gap: '7px', flexWrap: 'nowrap' }}>
                          <ProviderBrandIcon
                            id={req.provider_id}
                            baseUrl={prov?.base_url}
                            iconUrl={prov?.icon_url}
                            name={prov?.name || req.provider_id}
                            size={16}
                          />
                          <span class="mono muted-text">{req.provider_id}</span>
                        </div>
                      </td>
                      <td class="mono nowrap col-right" title={tokenBreakdown}>
                        {formatNumber(rowTokens)}
                      </td>
                      <td class="mono nowrap col-right">
                        {formatCostValue(req.cost_usd, currency)}
                      </td>
                      <td
                        class="mono nowrap col-right"
                        title={req.ttft_ms != null ? `首字 ${req.ttft_ms}ms` : undefined}
                      >
                        {req.latency_ms}ms
                      </td>
                      <td
                        class="mono nowrap col-right"
                        title={req.error_kind || `HTTP ${req.status_code}`}
                      >
                        <span class="status-inline">
                          <span class={isErr ? 'status-dot danger' : 'status-dot ok'} />
                          <span class={isErr ? 'status-text danger' : ''}>
                            {req.status_code}
                          </span>
                        </span>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>

      {/* Request Detail Modal */}
      {selectedRequest && (
        <RequestDetailModal
          request={selectedRequest}
          currency={currency}
          clientKeyName={
            selectedRequest.client_key_id
              ? clientKeysById.get(selectedRequest.client_key_id)?.name
              : undefined
          }
          onClose={() => setSelectedRequest(null)}
        />
      )}

      {/* Prune Usage History Modal */}
      {showPruneModal && (
        <Modal
          title="清理历史用量"
          small
          onClose={() => !pruning && setShowPruneModal(false)}
          footer={
            <>
              <button
                type="button"
                class="btn"
                disabled={pruning}
                onClick={() => setShowPruneModal(false)}
              >
                取消
              </button>
              <button
                type="button"
                class="btn btn-danger"
                disabled={pruning}
                onClick={() => void handlePrune()}
              >
                {pruning ? '清理中…' : `清理 ${pruneDays} 天前记录`}
              </button>
            </>
          }
        >
          <div class="stack">
            <div class="field">
              <span class="field-label">保留期限</span>
              <div class="seg-group full prune-days-group">
                {PRUNE_DAY_OPTIONS.map((d) => (
                  <button
                    key={d}
                    type="button"
                    class={pruneDays === d ? 'seg-btn active mono' : 'seg-btn mono'}
                    onClick={() => setPruneDays(d)}
                  >
                    {d} 天前
                  </button>
                ))}
              </div>
            </div>
            <p class="tiny-text" style={{ margin: 0 }}>
              将永久删除超过 {pruneDays} 天的历史请求用量与关联审计统计，此操作不可撤销。
            </p>
          </div>
        </Modal>
      )}
    </div>
  );
}
