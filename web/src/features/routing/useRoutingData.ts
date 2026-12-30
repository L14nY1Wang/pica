import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import { useMountedRef, usePolling } from '../../lib/hooks';
import type {
  AgentStatus,
  OverviewResponse,
  ProviderWithStatus,
  QuotaSignal,
  RoutingDecisionRecord,
  RoutingGroup,
  UsageRecord,
} from '../../lib/types';
import { parseMemberKey } from '../../lib/utils/index.ts';
import {
  DIRECT_ROUTE_ID,
  latestTimestampMs,
  resolveDecisionGroupId,
} from './routingGraph';

export interface UseRoutingDataOptions {
  refreshSignal: number;
  autoRefresh: boolean;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
}

export function useRoutingData({
  refreshSignal,
  autoRefresh,
  onNotify,
  onRefreshingChange,
  onCountChange,
}: UseRoutingDataOptions) {
  const [overview, setOverview] = useState<OverviewResponse | null>(null);
  const [groups, setGroups] = useState<RoutingGroup[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [providers, setProviders] = useState<ProviderWithStatus[]>([]);
  const [agents, setAgents] = useState<AgentStatus[]>([]);
  const [quotas, setQuotas] = useState<QuotaSignal[]>([]);
  const [usageRecent, setUsageRecent] = useState<UsageRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [liveNowMs, setLiveNowMs] = useState<number>(() => Date.now());
  const [providersLoadedAtMs, setProvidersLoadedAtMs] = useState<number>(() => Date.now());
  const [burstKeys, setBurstKeys] = useState<Set<string>>(() => new Set());

  const mountedRef = useMountedRef();
  const lastDecisionMsRef = useRef<number | null>(null);
  const lastDirectUsageMsRef = useRef<number | null>(null);
  const burstTimerRef = useRef<number | null>(null);
  const groupsRef = useRef<RoutingGroup[]>(groups);
  groupsRef.current = groups;
  const loadAbortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    return () => {
      loadAbortRef.current?.abort();
      if (burstTimerRef.current !== null) {
        window.clearTimeout(burstTimerRef.current);
        burstTimerRef.current = null;
      }
    };
  }, []);

  const applyBurstDetection = useCallback(
    (
      decList: RoutingDecisionRecord[],
      recentReqs: UsageRecord[],
      currentGroups: RoutingGroup[]
    ) => {
      if (!mountedRef.current) return;
      const newestDecMs = latestTimestampMs(decList);
      const directReqs = recentReqs.filter((r) => !(r.group_id && r.group_id.trim()));
      const newestDirectMs = latestTimestampMs(directReqs);
      const fresh = new Set<string>();

      if (lastDecisionMsRef.current === null) {
        lastDecisionMsRef.current = newestDecMs;
      } else if (newestDecMs > lastDecisionMsRef.current) {
        const prevMs = lastDecisionMsRef.current;
        lastDecisionMsRef.current = newestDecMs;
        for (const rec of decList) {
          const ts = Date.parse(rec.ts);
          if (!Number.isFinite(ts) || ts <= prevMs) continue;
          fresh.add('center:hub');
          const gid = resolveDecisionGroupId(rec.target, currentGroups);
          if (gid) {
            fresh.add(`route:group:${gid}`);
          } else if (!rec.target.trim().startsWith('group/')) {
            fresh.add(`route:${DIRECT_ROUTE_ID}`);
          }
          if (rec.chosen_member) {
            const parsed = parseMemberKey(rec.chosen_member);
            if (parsed.providerId) {
              fresh.add(`provider:${parsed.providerId}`);
            }
          }
        }
      }

      if (lastDirectUsageMsRef.current === null) {
        lastDirectUsageMsRef.current = newestDirectMs;
      } else if (newestDirectMs > lastDirectUsageMsRef.current) {
        const prevMs = lastDirectUsageMsRef.current;
        lastDirectUsageMsRef.current = newestDirectMs;
        for (const rec of directReqs) {
          const ts = Date.parse(rec.ts);
          if (!Number.isFinite(ts) || ts <= prevMs) continue;
          fresh.add('center:hub');
          fresh.add(`route:${DIRECT_ROUTE_ID}`);
          if (rec.provider_id) {
            fresh.add(`provider:${rec.provider_id}`);
          }
        }
      }

      if (fresh.size > 0 && mountedRef.current) {
        setBurstKeys(fresh);
        if (burstTimerRef.current !== null) {
          window.clearTimeout(burstTimerRef.current);
        }
        burstTimerRef.current = window.setTimeout(() => {
          burstTimerRef.current = null;
          if (mountedRef.current) {
            setBurstKeys(new Set());
          }
        }, 900);
      }
    },
    [mountedRef]
  );

  const loadAll = useCallback(
    async (silent = false, signal?: AbortSignal) => {
      let ownAc: AbortController | null = null;
      let effectiveSignal = signal;
      if (!effectiveSignal) {
        loadAbortRef.current?.abort();
        ownAc = new AbortController();
        loadAbortRef.current = ownAc;
        effectiveSignal = ownAc.signal;
      }

      if (!silent) {
        setLoading(true);
      }
      onRefreshingChange?.(true);
      try {
        const [ov, g, p, a, q, u] = await Promise.all([
          api.overview(effectiveSignal),
          api.groups(effectiveSignal),
          api.providers(effectiveSignal),
          api.agents(effectiveSignal),
          api.quotas(effectiveSignal),
          api.usage(24, undefined, 'gateway', effectiveSignal).catch((err) => {
            if (effectiveSignal?.aborted || isAbortError(err)) throw err;
            return null;
          }),
        ]);
        if (effectiveSignal.aborted || !mountedRef.current) return;
        const loadedAt = Date.now();
        setOverview(ov);
        setGroups(g);
        setLoaded(true);
        setProviders(p);
        setProvidersLoadedAtMs(loadedAt);
        setAgents(a);
        setQuotas(q.length > 0 ? q : ov.quotas || []);
        const recentReqs = (u?.recent_requests || []).filter((r) => r.source !== 'local');
        setUsageRecent(recentReqs);
        setLiveNowMs(loadedAt);
        applyBurstDetection(ov.recent_decisions || [], recentReqs, g);
      } catch (err) {
        if (effectiveSignal.aborted || isAbortError(err) || !mountedRef.current) return;
        onNotify(err instanceof Error ? err.message : '加载失败', 'danger');
      } finally {
        if (!effectiveSignal.aborted && mountedRef.current) {
          setLoading(false);
          onRefreshingChange?.(false);
        }
        if (ownAc && loadAbortRef.current === ownAc) {
          loadAbortRef.current = null;
        }
      }
    },
    [onNotify, onRefreshingChange, applyBurstDetection, mountedRef]
  );

  const pollLive = useCallback(
    async (signal: AbortSignal) => {
      if (!mountedRef.current) return;
      try {
        const live = await api.routingLive(signal);
        if (signal.aborted || !mountedRef.current) return;
        const nextDecisions = live.recent_decisions || [];
        const nextQuotas = live.quotas || [];
        const nextUsage = live.usage_recent || [];
        setOverview((prev) =>
          prev
            ? {
                ...prev,
                recent_decisions: nextDecisions,
                quotas: nextQuotas,
              }
            : prev
        );
        setQuotas(nextQuotas);
        setUsageRecent(nextUsage);
        setLiveNowMs(Date.now());
        applyBurstDetection(nextDecisions, nextUsage, groupsRef.current);
      } catch {
        // Keep 5s live background polling quiet on transient errors or abort
      }
    },
    [applyBurstDetection, mountedRef]
  );

  useEffect(() => {
    loadAbortRef.current?.abort();
    const ac = new AbortController();
    loadAbortRef.current = ac;
    void loadAll(refreshSignal > 0, ac.signal);
    return () => {
      ac.abort();
      if (loadAbortRef.current === ac) {
        loadAbortRef.current = null;
      }
    };
  }, [loadAll, refreshSignal]);

  useEffect(() => {
    if (loaded) onCountChange?.(groups.length);
  }, [loaded, groups.length, onCountChange]);

  usePolling(pollLive, 5000, autoRefresh);

  return {
    overview,
    groups,
    providers,
    providersLoadedAtMs,
    agents,
    quotas,
    usageRecent,
    loading,
    liveNowMs,
    burstKeys,
    loadAll,
  };
}
