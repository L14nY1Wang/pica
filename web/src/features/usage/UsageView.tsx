import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type {
  ClientKeyWithUsage,
  ProviderWithStatus,
  RoutingGroup,
  UsageFilterParams,
  UsageRecord,
  UsageResponse,
  UsageScope,
} from '../../lib/types';
import { formatNumber } from '../../lib/utils/index.ts';
import { PruneUsageModal } from './PruneUsageModal';
import { RecentRequestsTable } from './RecentRequestsTable';
import { RequestDetailModal } from './RequestDetailModal';
import { UsageBreakdownPanel } from './UsageBreakdownPanel';
import type { BreakdownDim } from './UsageBreakdownPanel';
import { UsageChart } from './UsageChart';
import { UsageFilterBar } from './UsageFilterBar';
import { UsageHeader } from './UsageHeader';
import { UsageKpiStrip } from './UsageKpiStrip';

export interface UsageViewProps {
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

interface FilterOptionsCache {
  providers: string[];
  models: string[];
  groups: string[];
  clientKeys: string[];
  agents: string[];
}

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

  return (
    <div class="page-stack">
      <UsageHeader
        currency={currency}
        hours={hours}
        loading={loading}
        syncingLocal={syncingLocal}
        exporting={exporting}
        onOpenQuotas={onOpenQuotas}
        onCurrencyChange={setCurrency}
        onHoursChange={setHours}
        onSyncLocal={() => void handleSyncLocal()}
        onExport={(fmt) => void handleExport(fmt)}
        onOpenPrune={() => setShowPruneModal(true)}
        onRefresh={() => void loadUsage(hours, filter, source, false)}
      />

      <UsageFilterBar
        source={source}
        currency={currency}
        sourceBreakdown={summary?.source_breakdown}
        filter={filter}
        hasActiveFilter={hasActiveFilter}
        providerOptions={providerOptions}
        modelOptions={modelOptions}
        groupOptions={groupOptions}
        clientKeyOptions={clientKeyOptions}
        agentOptions={agentOptions}
        providersById={providersById}
        groupsById={groupsById}
        clientKeysById={clientKeysById}
        onSelectSource={selectSource}
        onToggleSourcePill={toggleSourcePill}
        onUpdateFilter={updateFilter}
        onResetFilter={() => setFilter({})}
      />

      <UsageKpiStrip summary={summary} currency={currency} />

      <UsageChart
        series={series}
        metric={metric}
        currency={currency}
        source={source}
        syncingLocal={syncingLocal}
        onMetricChange={setMetric}
        onSyncLocal={() => void handleSyncLocal()}
      />

      {summary && (
        <UsageBreakdownPanel
          summary={summary}
          breakdownDim={breakdownDim}
          metric={metric}
          currency={currency}
          filter={filter}
          providersById={providersById}
          groupsById={groupsById}
          clientKeysById={clientKeysById}
          onBreakdownDimChange={setBreakdownDim}
          onToggleFilter={toggleBreakdownFilter}
        />
      )}

      <RecentRequestsTable
        recent={recent}
        currency={currency}
        providersById={providersById}
        onSelectRequest={setSelectedRequest}
      />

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

      {showPruneModal && (
        <PruneUsageModal
          pruneDays={pruneDays}
          pruning={pruning}
          onPruneDaysChange={setPruneDays}
          onClose={() => setShowPruneModal(false)}
          onConfirm={() => void handlePrune()}
        />
      )}
    </div>
  );
}
