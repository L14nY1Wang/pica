import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../api';
import {
  type AnimatedNode,
  type CurveCoords,
  DIRECT_ROUTE_ID,
  type HoverFocus,
  type MeasuredEdge,
  PICA_HUB_ID,
  type TopologyScope,
  buildRoutingGraph,
  computeRoutingSpotlight,
  curvesEqual,
  findHealthForTarget,
  formatBalanceUsd,
  formatDecisionNote,
  isCooldownActive,
  latestTimestampMs,
  memberKeyOf,
  mergeAnimatedNodes,
  resolveDecisionGroupId,
  safeSvgId,
} from '../routingGraph';
import type {
  AgentStatus,
  GroupMember,
  OverviewResponse,
  ProviderWithStatus,
  QuotaSignal,
  RoutingDecisionRecord,
  RoutingGroup,
  UsageRecord,
} from '../types';
import {
  AgentBrandIcon,
  ChevronRightIcon,
  PicaLogo,
  PlusIcon,
  ProviderBrandIcon,
  RefreshIcon,
  TrashIcon,
} from '../icons';
import {
  STRATEGY_META,
  clampPct,
  computeQuotaPacePct,
  describeTargetModel,
  fmtCount,
  formatClockTime,
  formatCountdownCompact,
  formatDateTime,
  parseMemberKey,
  quotaTone,
} from '../utils';
import { GroupEditorModal } from './GroupEditorModal';
import { Modal } from './Modal';

interface RoutingViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
  gatewayHost?: string;
  gatewayPort?: number;
}

function useAnimatedNodes<T extends { id: string }>(
  items: T[],
  exitMs = 280,
  enterMs = 380
): AnimatedNode<T>[] {
  const [nodes, setNodes] = useState<AnimatedNode<T>[]>(() =>
    items.map((item) => ({ id: item.id, item, phase: 'present' }))
  );
  const exitTimersRef = useRef<Map<string, number>>(new Map());
  const enterTimersRef = useRef<Map<string, number>>(new Map());
  const mountedRef = useRef(false);

  useEffect(() => {
    if (!mountedRef.current) {
      mountedRef.current = true;
      setNodes(items.map((item) => ({ id: item.id, item, phase: 'present' })));
      return;
    }
    setNodes((prev) => mergeAnimatedNodes(prev, items));
  }, [items]);

  const phaseSignature = useMemo(
    () => nodes.map((n) => `${n.id}:${n.phase}`).join('|'),
    [nodes]
  );

  useEffect(() => {
    const activeIds = new Set(nodes.map((n) => n.id));

    for (const [id, tid] of exitTimersRef.current) {
      if (!activeIds.has(id)) {
        window.clearTimeout(tid);
        exitTimersRef.current.delete(id);
      }
    }
    for (const [id, tid] of enterTimersRef.current) {
      if (!activeIds.has(id)) {
        window.clearTimeout(tid);
        enterTimersRef.current.delete(id);
      }
    }

    for (const n of nodes) {
      if (n.phase === 'exiting') {
        const enterTid = enterTimersRef.current.get(n.id);
        if (enterTid !== undefined) {
          window.clearTimeout(enterTid);
          enterTimersRef.current.delete(n.id);
        }
        if (!exitTimersRef.current.has(n.id)) {
          const tid = window.setTimeout(() => {
            exitTimersRef.current.delete(n.id);
            setNodes((prev) =>
              prev.filter((x) => !(x.id === n.id && x.phase === 'exiting'))
            );
          }, exitMs);
          exitTimersRef.current.set(n.id, tid);
        }
      } else if (n.phase === 'entering') {
        const exitTid = exitTimersRef.current.get(n.id);
        if (exitTid !== undefined) {
          window.clearTimeout(exitTid);
          exitTimersRef.current.delete(n.id);
        }
        if (!enterTimersRef.current.has(n.id)) {
          const tid = window.setTimeout(() => {
            enterTimersRef.current.delete(n.id);
            setNodes((prev) =>
              prev.map((x) =>
                x.id === n.id && x.phase === 'entering' ? { ...x, phase: 'present' } : x
              )
            );
          }, enterMs);
          enterTimersRef.current.set(n.id, tid);
        }
      } else {
        const exitTid = exitTimersRef.current.get(n.id);
        if (exitTid !== undefined) {
          window.clearTimeout(exitTid);
          exitTimersRef.current.delete(n.id);
        }
        const enterTid = enterTimersRef.current.get(n.id);
        if (enterTid !== undefined) {
          window.clearTimeout(enterTid);
          enterTimersRef.current.delete(n.id);
        }
      }
    }
  }, [phaseSignature, exitMs, enterMs]);

  useEffect(() => {
    return () => {
      for (const tid of exitTimersRef.current.values()) window.clearTimeout(tid);
      for (const tid of enterTimersRef.current.values()) window.clearTimeout(tid);
      exitTimersRef.current.clear();
      enterTimersRef.current.clear();
    };
  }, []);

  return nodes;
}

function renderTopoEdge(
  c: MeasuredEdge,
  idx: number,
  side: 'left' | 'right',
  highlightedIds: Set<string> | null
) {
  const dx = Math.max(28, (c.x2 - c.x1) * 0.48);
  const d = `M ${c.x1.toFixed(1)} ${c.y1.toFixed(1)} C ${(c.x1 + dx).toFixed(1)} ${c.y1.toFixed(1)}, ${(c.x2 - dx).toFixed(1)} ${c.y2.toFixed(1)}, ${c.x2.toFixed(1)} ${c.y2.toFixed(1)}`;
  const prefix = side === 'left' ? 'topo-l' : 'topo-r';
  const pathId = safeSvgId(prefix, c.id);
  const isSolidActive = c.state === 'active';
  const isCooling = c.state === 'cooling';
  const isError = c.state === 'error';
  const isDimmed = highlightedIds !== null && !highlightedIds.has(c.id);
  const isHighlighted = highlightedIds !== null && highlightedIds.has(c.id);
  const showPulse = isSolidActive && c.pulsing && c.phase !== 'exiting';
  const baseBegin = side === 'left' ? 0 : 1.25;
  const beginOffset = `${(baseBegin + (idx % 5) * 0.25).toFixed(2)}s`;

  const strokeColor = isSolidActive
    ? 'var(--text)'
    : isCooling
      ? 'var(--warn)'
      : isError
        ? 'var(--danger)'
        : 'var(--border-strong)';

  const groupCls = [
    'topo-edge-group',
    c.phase === 'exiting' ? 'is-exiting' : '',
    isDimmed ? 'is-dimmed' : '',
  ]
    .filter(Boolean)
    .join(' ');

  const pathCls = [
    'topo-edge-path',
    c.phase === 'entering'
      ? isSolidActive
        ? 'is-entering-draw'
        : 'is-entering-fade'
      : '',
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <g key={`${side}-${c.id}`} class={groupCls}>
      <path
        id={pathId}
        class={pathCls}
        d={d}
        pathLength={c.phase === 'entering' && isSolidActive ? 1 : undefined}
        fill="none"
        stroke={strokeColor}
        stroke-opacity={isCooling || isError ? 0.78 : 1}
        stroke-width={
          isSolidActive
            ? isHighlighted
              ? 2.0
              : 1.6
            : isHighlighted
              ? 1.45
              : 1.1
        }
        stroke-dasharray={
          isCooling || isError ? '3 4' : !isSolidActive ? '4 4' : undefined
        }
        stroke-linecap="round"
      />
      {showPulse && (
        <g class="topo-signal-pulse" opacity={0} aria-hidden="true">
          <circle cx={0} cy={0} r={7} fill="var(--ok)" fill-opacity={0.16} />
          <circle cx={0} cy={0} r={2.8} fill="var(--ok)" />
          <animateMotion
            dur="2.8s"
            repeatCount="indefinite"
            begin={beginOffset}
            calcMode="spline"
            keyTimes="0;1"
            keySplines="0.42 0 0.2 1"
          >
            <mpath href={`#${pathId}`} />
          </animateMotion>
          <animate
            attributeName="opacity"
            values="0;1;1;0"
            keyTimes="0;0.1;0.9;1"
            dur="2.8s"
            begin={beginOffset}
            repeatCount="indefinite"
          />
        </g>
      )}
    </g>
  );
}

export function RoutingView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onCountChange,
  gatewayHost = '127.0.0.1',
  gatewayPort = 3426,
}: RoutingViewProps) {
  const [overview, setOverview] = useState<OverviewResponse | null>(null);
  const [groups, setGroups] = useState<RoutingGroup[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [providers, setProviders] = useState<ProviderWithStatus[]>([]);
  const [agents, setAgents] = useState<AgentStatus[]>([]);
  const [quotas, setQuotas] = useState<QuotaSignal[]>([]);
  const [usageRecent, setUsageRecent] = useState<UsageRecord[]>([]);
  const [loading, setLoading] = useState(true);

  const [scope, setScope] = useState<TopologyScope>('active');
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [liveNowMs, setLiveNowMs] = useState<number>(() => Date.now());
  const [hoverFocus, setHoverFocus] = useState<HoverFocus | null>(null);
  const [burstKeys, setBurstKeys] = useState<Set<string>>(() => new Set());

  const [showGroupModal, setShowGroupModal] = useState(false);
  const [editingGroup, setEditingGroup] = useState<RoutingGroup | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<RoutingGroup | null>(null);

  const canvasRef = useRef<HTMLDivElement>(null);
  const lastCoordsRef = useRef<
    Map<string, { x1: number; y1: number; x2: number; y2: number }>
  >(new Map());
  const lastDecisionMsRef = useRef<number | null>(null);
  const lastDirectUsageMsRef = useRef<number | null>(null);
  const burstTimerRef = useRef<number | null>(null);
  const groupsRef = useRef<RoutingGroup[]>(groups);
  groupsRef.current = groups;
  const mountedRef = useRef(true);
  const liveAbortRef = useRef<AbortController | null>(null);
  const loadAbortRef = useRef<AbortController | null>(null);
  const livePollInFlightRef = useRef(false);

  const [curves, setCurves] = useState<CurveCoords>({
    left: [],
    right: [],
    width: 0,
    height: 0,
  });

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      liveAbortRef.current?.abort();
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
    []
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
        setOverview(ov);
        setGroups(g);
        setLoaded(true);
        setProviders(p);
        setAgents(a);
        setQuotas(q.length > 0 ? q : ov.quotas || []);
        const recentReqs = (u?.recent_requests || []).filter((r) => r.source !== 'local');
        setUsageRecent(recentReqs);
        setLiveNowMs(Date.now());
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
    [onNotify, onRefreshingChange, applyBurstDetection]
  );

  const pollLive = useCallback(async () => {
    if (livePollInFlightRef.current || !mountedRef.current) return;
    livePollInFlightRef.current = true;
    liveAbortRef.current?.abort();
    const ac = new AbortController();
    liveAbortRef.current = ac;
    try {
      const live = await api.routingLive(ac.signal);
      if (ac.signal.aborted || !mountedRef.current) return;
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
    } finally {
      if (liveAbortRef.current === ac) {
        liveAbortRef.current = null;
      }
      livePollInFlightRef.current = false;
    }
  }, [applyBurstDetection]);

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

  useEffect(() => {
    if (!autoRefresh) return;
    let timer: number | null = null;
    const start = () => {
      if (timer !== null || document.visibilityState !== 'visible') return;
      timer = window.setInterval(() => {
        if (document.visibilityState === 'visible') {
          void pollLive();
        }
      }, 5000);
    };
    const stop = () => {
      if (timer !== null) {
        window.clearInterval(timer);
        timer = null;
      }
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible') {
        start();
      } else {
        stop();
      }
    };
    start();
    document.addEventListener('visibilitychange', onVisibilityChange);
    return () => {
      stop();
      liveAbortRef.current?.abort();
      document.removeEventListener('visibilitychange', onVisibilityChange);
    };
  }, [autoRefresh, pollLive]);

  const wiredAgents = useMemo(() => {
    return agents
      .filter((a) => a.wired && !a.port_drifted)
      .slice()
      .sort((a, b) => a.name.localeCompare(b.name));
  }, [agents]);

  const healthList = overview?.health || [];
  const decisions = overview?.recent_decisions || [];

  const graph = useMemo(
    () =>
      buildRoutingGraph({
        groups,
        providers,
        wiredAgents,
        decisions,
        usageRecent,
        healthList,
        quotas,
        scope,
        nowMs: liveNowMs,
      }),
    [groups, providers, wiredAgents, decisions, usageRecent, healthList, quotas, scope, liveNowMs]
  );

  const animSources = useAnimatedNodes(graph.sources, 280, 380);
  const animProviders = useAnimatedNodes(graph.providers, 280, 380);
  const animLeftEdges = useAnimatedNodes(graph.leftEdges, 240, 440);
  const animRightEdges = useAnimatedNodes(graph.rightEdges, 240, 440);

  useEffect(() => {
    if (!hoverFocus) return;
    const stillPresent =
      hoverFocus.kind === 'source'
        ? graph.sources.some((s) => s.id === hoverFocus.sourceId)
        : hoverFocus.kind === 'route'
          ? graph.hubRoutes.some((r) => r.id === hoverFocus.routeId)
          : graph.providers.some((p) => p.id === hoverFocus.providerId);
    if (!stillPresent) {
      setHoverFocus(null);
    }
  }, [hoverFocus, graph.sources, graph.hubRoutes, graph.providers]);

  const spotlight = useMemo(
    () => computeRoutingSpotlight(hoverFocus, graph),
    [hoverFocus, graph]
  );

  const measureCurves = useCallback(() => {
    const container = canvasRef.current;
    if (!container) return;
    const cRect = container.getBoundingClientRect();
    if (cRect.width <= 0 || cRect.height <= 0) return;

    const originX = cRect.left + container.clientLeft;
    const originY = cRect.top + container.clientTop;

    const leftRects = new Map<string, DOMRect>();
    const centerRects = new Map<string, DOMRect>();
    const rightRects = new Map<string, DOMRect>();

    container.querySelectorAll<HTMLElement>('[data-topo-left]').forEach((el) => {
      const id = el.dataset.topoLeft;
      if (id) leftRects.set(id, el.getBoundingClientRect());
    });
    container.querySelectorAll<HTMLElement>('[data-topo-center]').forEach((el) => {
      const id = el.dataset.topoCenter;
      if (id) centerRects.set(id, el.getBoundingClientRect());
    });
    container.querySelectorAll<HTMLElement>('[data-topo-right]').forEach((el) => {
      const id = el.dataset.topoRight;
      if (id) rightRects.set(id, el.getBoundingClientRect());
    });

    const left: MeasuredEdge[] = [];
    for (const anim of animLeftEdges) {
      const e = anim.item;
      const fromR = leftRects.get(e.fromId);
      const toR = centerRects.get(e.toId);
      const cacheKey = `L:${e.id}`;
      let coords: { x1: number; y1: number; x2: number; y2: number } | undefined;
      if (fromR && toR && fromR.height > 1 && toR.height > 1) {
        coords = {
          x1: fromR.right - originX,
          y1: fromR.top + fromR.height / 2 - originY,
          x2: toR.left - originX,
          y2: toR.top + toR.height / 2 - originY,
        };
        lastCoordsRef.current.set(cacheKey, coords);
      } else {
        coords = lastCoordsRef.current.get(cacheKey);
      }
      if (coords) {
        left.push({
          ...e,
          phase: anim.phase,
          ...coords,
        });
      }
    }

    const right: MeasuredEdge[] = [];
    for (const anim of animRightEdges) {
      const e = anim.item;
      const fromR = centerRects.get(e.fromId);
      const toR = rightRects.get(e.toId);
      const cacheKey = `R:${e.id}`;
      let coords: { x1: number; y1: number; x2: number; y2: number } | undefined;
      if (fromR && toR && fromR.height > 1 && toR.height > 1) {
        coords = {
          x1: fromR.right - originX,
          y1: fromR.top + fromR.height / 2 - originY,
          x2: toR.left - originX,
          y2: toR.top + toR.height / 2 - originY,
        };
        lastCoordsRef.current.set(cacheKey, coords);
      } else {
        coords = lastCoordsRef.current.get(cacheKey);
      }
      if (coords) {
        right.push({
          ...e,
          phase: anim.phase,
          ...coords,
        });
      }
    }

    const activeCacheKeys = new Set<string>([
      ...animLeftEdges.map((a) => `L:${a.item.id}`),
      ...animRightEdges.map((a) => `R:${a.item.id}`),
    ]);
    for (const k of lastCoordsRef.current.keys()) {
      if (!activeCacheKeys.has(k)) lastCoordsRef.current.delete(k);
    }

    const next: CurveCoords = {
      left,
      right,
      width: container.clientWidth,
      height: container.clientHeight,
    };

    setCurves((prev) => (curvesEqual(prev, next) ? prev : next));
  }, [animLeftEdges, animRightEdges]);

  const measureCurvesRef = useRef(measureCurves);
  measureCurvesRef.current = measureCurves;

  const topoLayoutSignature = useMemo(() => {
    const sig = <T extends { id: string }>(arr: AnimatedNode<T>[]) =>
      arr.map((n) => `${n.id}:${n.phase}`).join(',');
    const routeSig = graph.hubRoutes.map((r) => `${r.id}:${r.enabled}`).join(',');
    const candCount = graph.providers.reduce((sum, p) => sum + p.candidates.length, 0);
    return [
      scope,
      sig(animSources),
      routeSig,
      sig(animProviders),
      sig(animLeftEdges),
      sig(animRightEdges),
      candCount,
      quotas.length,
      healthList.length,
    ].join('|');
  }, [
    scope,
    animSources,
    graph.hubRoutes,
    graph.providers,
    animProviders,
    animLeftEdges,
    animRightEdges,
    quotas.length,
    healthList.length,
  ]);

  useEffect(() => {
    let rafId = 0;
    const startMs = performance.now();
    const durationMs = 440;

    const tick = (now: number) => {
      measureCurvesRef.current();
      if (now - startMs < durationMs) {
        rafId = window.requestAnimationFrame(tick);
      }
    };
    rafId = window.requestAnimationFrame(tick);

    return () => {
      if (rafId) window.cancelAnimationFrame(rafId);
    };
  }, [topoLayoutSignature]);

  const hasAnyRoutingData =
    groups.length > 0 || graph.hubRoutes.length > 0 || graph.sources.length > 0;
  const hasVisibleGraph =
    graph.hubRoutes.length > 0 ||
    animSources.length > 0 ||
    animProviders.length > 0;

  useEffect(() => {
    const container = canvasRef.current;
    if (!container || typeof ResizeObserver === 'undefined') return;
    let roRaf = 0;
    const scheduleMeasure = () => {
      if (roRaf) window.cancelAnimationFrame(roRaf);
      roRaf = window.requestAnimationFrame(() => {
        roRaf = 0;
        measureCurvesRef.current();
      });
    };
    const ro = new ResizeObserver(scheduleMeasure);
    ro.observe(container);
    window.addEventListener('resize', scheduleMeasure);
    return () => {
      if (roRaf) window.cancelAnimationFrame(roRaf);
      ro.disconnect();
      window.removeEventListener('resize', scheduleMeasure);
    };
  }, [hasAnyRoutingData, hasVisibleGraph]);

  const enabledGroupCount = useMemo(
    () => groups.filter((g) => g.enabled).length,
    [groups]
  );

  const memberHealthStats = useMemo(() => {
    const seen = new Map<string, GroupMember>();
    for (const g of groups) {
      if (!g.enabled) continue;
      for (const m of g.members) {
        if (!m.enabled) continue;
        const mk = memberKeyOf(m);
        if (!seen.has(mk)) seen.set(mk, m);
      }
    }
    if (seen.size > 0) {
      let healthy = 0;
      for (const [mk, m] of seen) {
        const h = findHealthForTarget(mk, m.provider_id, m.model_id, healthList);
        if (!isCooldownActive(h) && (h?.consecutive_failures ?? 0) === 0) {
          healthy += 1;
        }
      }
      return { healthy, total: seen.size };
    }
    const total = healthList.length;
    const healthy = healthList.filter(
      (h) => !isCooldownActive(h) && h.consecutive_failures === 0
    ).length;
    return { healthy, total };
  }, [groups, healthList]);

  const avgLatency24h = useMemo(() => {
    const byProv = overview?.usage_24h?.by_provider || [];
    const totalReqs = byProv.reduce((acc, p) => acc + p.request_count, 0);
    if (totalReqs <= 0) return 0;
    const weighted = byProv.reduce((acc, p) => acc + p.avg_latency_ms * p.request_count, 0);
    return Math.round(weighted / totalReqs);
  }, [overview]);

  function openNewGroup() {
    setEditingGroup(null);
    setShowGroupModal(true);
  }

  function openEditGroup(g: RoutingGroup) {
    setEditingGroup(g);
    setShowGroupModal(true);
  }

  async function handleDeleteGroup() {
    if (!deleteTarget) return;
    const target = deleteTarget;
    try {
      await api.deleteGroup(target.id);
      onNotify(`已删除「${target.name}」`, 'ok');
      setDeleteTarget(null);
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '删除失败', 'danger');
    }
  }

  return (
    <div class="page-stack">
      {/* Minimal Architectural Page Header */}
      <div class="page-head">
        <h1 class="page-title">路由</h1>
        <div class="page-head-actions">
          <button
            type="button"
            class="icon-btn"
            onClick={() => void loadAll(false)}
            disabled={loading}
            title="刷新"
            aria-label="刷新"
          >
            <RefreshIcon size={14} class={loading ? 'spin' : ''} />
          </button>
          <button type="button" class="btn btn-primary" onClick={openNewGroup}>
            <PlusIcon size={13} />
            <span>新建路由组</span>
          </button>
        </div>
      </div>

      {/* Seamless 4-Column Hairline KPI Strip */}
      <div class="kpi-strip">
        <div class="kpi-cell">
          <div class="kpi-value">{fmtCount(enabledGroupCount)}</div>
          <div class="kpi-label">活跃路由组</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-value">
            {memberHealthStats.total > 0
              ? `${memberHealthStats.healthy} / ${memberHealthStats.total}`
              : '0 / 0'}
          </div>
          <div class="kpi-label">健康成员</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-value">
            {avgLatency24h > 0 ? `${avgLatency24h}ms` : fmtCount(graph.activeEdgeCount)}
          </div>
          <div class="kpi-label">{avgLatency24h > 0 ? '24h 均延迟' : '活跃链路'}</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-value">{fmtCount(wiredAgents.length)}</div>
          <div class="kpi-label">接入 Agent</div>
        </div>
      </div>

      {/* Empty State OR Unified Live Routing Topology */}
      {!hasAnyRoutingData ? (
        <div class="empty-state-art">
          <PicaLogo size={42} />
          <h3 class="empty-state-title">暂无路由组</h3>
          <p class="empty-state-desc">
            创建路由组以编排多供应商模型、配额节拍调度与自动故障转移。
          </p>
          <button type="button" class="btn btn-primary btn-sm" onClick={openNewGroup}>
            <PlusIcon size={12} />
            <span>新建路由组</span>
          </button>
        </div>
      ) : (
        <section class="panel-flat">
          {/* Clean Single-Row Live Topology Header */}
          <div class="panel-head topo-panel-head">
            <div class="topo-head-left">
              <div class="topo-title-group">
                <span
                  class={autoRefresh ? 'topo-live-dot is-live' : 'topo-live-dot'}
                  aria-hidden="true"
                />
                <h2 class="section-title">实时拓扑</h2>
              </div>
              <div class="seg-group" role="tablist" aria-label="拓扑范围">
                <button
                  type="button"
                  role="tab"
                  aria-selected={scope === 'active'}
                  class={scope === 'active' ? 'seg-btn active' : 'seg-btn'}
                  onClick={() => setScope('active')}
                >
                  实际使用
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={scope === 'all'}
                  class={scope === 'all' ? 'seg-btn active' : 'seg-btn'}
                  onClick={() => setScope('all')}
                >
                  全部编排
                </button>
              </div>
            </div>

            <div class="topo-head-right">
              <span class="topo-summary mono">
                {graph.providers.length} 供应商 · {graph.activeEdgeCount} 条活跃链路
              </span>
              <label class="switch" title="标签页可见时每 5 秒自动轮询">
                <input
                  type="checkbox"
                  checked={autoRefresh}
                  onChange={(e) =>
                    setAutoRefresh((e.currentTarget as HTMLInputElement).checked)
                  }
                />
                <span class="switch-track" />
                <span class="switch-label mono">5s</span>
              </label>
            </div>
          </div>

          {/* Magpie-Style 3-Column Live Topology Canvas */}
          <div class="flow-canvas" ref={canvasRef}>
            {!hasVisibleGraph ? (
              <div class="topo-canvas-empty">
                <span class="muted-text">当前暂无活跃接入或实时请求</span>
                {groups.length > 0 && scope === 'active' && (
                  <button
                    type="button"
                    class="btn btn-sm"
                    onClick={() => setScope('all')}
                  >
                    查看全部编排 ({groups.length})
                  </button>
                )}
              </div>
            ) : (
              <>
                <svg
                  class="flow-svg"
                  width={curves.width}
                  height={curves.height}
                  viewBox={`0 0 ${Math.max(1, curves.width)} ${Math.max(1, curves.height)}`}
                  aria-hidden="true"
                >
                  {curves.left.map((c, idx) =>
                    renderTopoEdge(
                      c,
                      idx,
                      'left',
                      spotlight ? spotlight.leftEdgeIds : null
                    )
                  )}
                  {curves.right.map((c, idx) =>
                    renderTopoEdge(
                      c,
                      idx,
                      'right',
                      spotlight ? spotlight.rightEdgeIds : null
                    )
                  )}
                </svg>

                <div class="topo-col-labels" aria-hidden="true">
                  <span class="topo-col-label">活跃来源</span>
                  <span class="topo-col-label topo-col-label-center">pica 网关中枢</span>
                  <span class="topo-col-label">上游供应商</span>
                </div>

                <div class="flow-grid">
                  {/* Column 1: Active Source Agents with Brand Icons */}
                  <div class="flow-col flow-left">
                    {animSources.length === 0 ? (
                      <div class="flow-node empty">
                        <span>暂无已接入来源</span>
                      </div>
                    ) : (
                      animSources.map(({ item: src, phase }) => {
                        const isDimmed =
                          spotlight !== null && !spotlight.sources.has(src.id);
                        const isSpot =
                          spotlight !== null && spotlight.sources.has(src.id);
                        const cardCls = [
                          'flow-node',
                          'flow-source',
                          src.kind === 'api' ? 'is-virtual-api' : '',
                          isDimmed ? 'is-dimmed' : '',
                          isSpot ? 'is-spotlight' : '',
                        ]
                          .filter(Boolean)
                          .join(' ');
                        return (
                          <div key={src.id} class={`topo-slot is-${phase}`}>
                            <div class="topo-slot-inner">
                              <div
                                class={cardCls}
                                data-topo-left={src.id}
                                onMouseEnter={() =>
                                  phase !== 'exiting' &&
                                  setHoverFocus({ kind: 'source', sourceId: src.id })
                                }
                                onMouseLeave={() => setHoverFocus(null)}
                              >
                                {src.kind === 'agent' ? (
                                  <AgentBrandIcon
                                    id={src.agentId}
                                    name={src.title}
                                    size={28}
                                  />
                                ) : (
                                  <span
                                    class="topo-api-icon-tile"
                                    aria-hidden="true"
                                  >
                                    <svg
                                      width="14"
                                      height="14"
                                      viewBox="0 0 24 24"
                                      fill="none"
                                      stroke="currentColor"
                                      stroke-width="2"
                                      stroke-linecap="round"
                                      stroke-linejoin="round"
                                    >
                                      <path d="M4 17l6-6-6-6" />
                                      <path d="M12 19h8" />
                                    </svg>
                                  </span>
                                )}
                                <div class="flow-node-text">
                                  <div class="flow-node-title-row">
                                    <span
                                      class="flow-node-title"
                                      title={
                                        src.kind === 'agent'
                                          ? `${src.title} (${src.agentId})`
                                          : src.title
                                      }
                                    >
                                      {src.title}
                                    </span>
                                    <span
                                      class={`status-dot ${src.active ? 'ok' : 'muted'}`}
                                    />
                                  </div>
                                  {src.subtitle && (
                                    <div
                                      class="flow-node-sub mono"
                                      title={src.rawTarget || src.subtitle}
                                    >
                                      {src.subtitle}
                                    </div>
                                  )}
                                </div>
                              </div>
                            </div>
                          </div>
                        );
                      })
                    )}
                  </div>

                  {/* Column 2: Single Iconic pica Gateway Hub */}
                  <div class="flow-col flow-center">
                    <div
                      class={[
                        'pica-hub-card',
                        spotlight !== null ? 'is-spotlight' : '',
                        burstKeys.has('center:hub') ? 'topo-live-burst' : '',
                      ]
                        .filter(Boolean)
                        .join(' ')}
                      data-topo-center={PICA_HUB_ID}
                    >
                      <div class="pica-hub-brand">
                        <PicaLogo size={36} />
                        <div class="pica-hub-title-row">
                          <span class="pica-hub-name">pica</span>
                          <span
                            class={
                              autoRefresh || graph.activeEdgeCount > 0
                                ? 'topo-live-dot is-live'
                                : 'topo-live-dot'
                            }
                            aria-hidden="true"
                          />
                        </div>
                        <div
                          class="pica-hub-addr mono"
                          title={`网关监听地址 ${gatewayHost}:${gatewayPort}`}
                        >
                          {gatewayHost}:{gatewayPort}
                        </div>
                      </div>

                      <div class="pica-hub-divider" />

                      <div class="pica-hub-routes">
                        {graph.hubRoutes.length === 0 ? (
                          <div class="pica-hub-passthrough mono">直连透传</div>
                        ) : (
                          graph.hubRoutes.map((route) => {
                            const isGroup = route.kind === 'group' && !!route.group;
                            const isRouteDim =
                              spotlight !== null && !spotlight.routeIds.has(route.id);
                            const isRouteSpot =
                              spotlight !== null && spotlight.routeIds.has(route.id);
                            const isRouteBurst = burstKeys.has(`route:${route.id}`);
                            const dotTone = !route.enabled
                              ? 'muted'
                              : route.isLive
                                ? 'ok'
                                : 'muted';
                            const pillCls = [
                              'pica-hub-pill',
                              isGroup ? 'is-group' : 'is-direct',
                              !route.enabled ? 'is-disabled' : '',
                              isRouteDim ? 'is-dimmed' : '',
                              isRouteSpot ? 'is-spotlight' : '',
                              isRouteBurst ? 'topo-live-burst' : '',
                            ]
                              .filter(Boolean)
                              .join(' ');

                            if (isGroup) {
                              const g = route.group!;
                              const tip = `点击编辑 · group/${g.id} · ${STRATEGY_META[g.strategy]?.label || route.strategyLabel}`;
                              return (
                                <button
                                  key={route.id}
                                  type="button"
                                  class={pillCls}
                                  title={tip}
                                  onClick={() => openEditGroup(g)}
                                  onMouseEnter={() =>
                                    setHoverFocus({ kind: 'route', routeId: route.id })
                                  }
                                  onMouseLeave={() => setHoverFocus(null)}
                                >
                                  <span class={`status-dot ${dotTone}`} />
                                  <span class="pica-hub-pill-name">{route.title}</span>
                                  <span class="pica-hub-pill-strat mono">
                                    {route.strategyLabel}
                                  </span>
                                  <ChevronRightIcon
                                    size={11}
                                    class="pica-hub-pill-chev"
                                  />
                                </button>
                              );
                            }

                            return (
                              <div
                                key={route.id}
                                class={pillCls}
                                title="模型直连路由 · 直接转发至上游供应商"
                                onMouseEnter={() =>
                                  setHoverFocus({ kind: 'route', routeId: route.id })
                                }
                                onMouseLeave={() => setHoverFocus(null)}
                              >
                                <span class="status-dot ok" />
                                <span class="pica-hub-pill-name">直连路由</span>
                                <span class="pica-hub-pill-strat mono">direct</span>
                              </div>
                            );
                          })
                        )}
                      </div>
                    </div>
                  </div>

                  {/* Column 3: Grouped Provider Cards with Brand/Website Icons & Nested Candidate Rows */}
                  <div class="flow-col flow-right">
                    {animProviders.length === 0 ? (
                      <div class="flow-node empty">
                        <span>暂无上游供应商</span>
                      </div>
                    ) : (
                      animProviders.map(({ item: prov, phase }) => {
                        const isDimmed =
                          spotlight !== null && !spotlight.providers.has(prov.id);
                        const isSpot =
                          spotlight !== null && spotlight.providers.has(prov.id);
                        const isBurst = burstKeys.has(`provider:${prov.id}`);

                        const cardCls = [
                          'topo-prov-card',
                          prov.active ? 'is-active' : '',
                          !prov.enabled ? 'is-disabled' : '',
                          isDimmed ? 'is-dimmed' : '',
                          isSpot ? 'is-spotlight' : '',
                          isBurst ? 'topo-live-burst' : '',
                        ]
                          .filter(Boolean)
                          .join(' ');

                        return (
                          <div key={prov.id} class={`topo-slot is-${phase}`}>
                            <div class="topo-slot-inner">
                              <div
                                class={cardCls}
                                data-topo-right={prov.id}
                                onMouseEnter={() =>
                                  phase !== 'exiting' &&
                                  setHoverFocus({
                                    kind: 'provider',
                                    providerId: prov.id,
                                  })
                                }
                                onMouseLeave={() => setHoverFocus(null)}
                              >
                                <div class="topo-prov-head">
                                  <ProviderBrandIcon
                                    id={prov.iconId}
                                    baseUrl={prov.baseUrl}
                                    iconUrl={prov.iconUrl}
                                    name={prov.name}
                                    size={26}
                                    allowWebFetch={prov.allowWebFetch}
                                  />
                                  <span class="topo-prov-name" title={prov.name}>
                                    {prov.name}
                                  </span>
                                  <span
                                    class="topo-prov-status mono nowrap"
                                    style={{ color: prov.statusColor }}
                                  >
                                    <span class={`status-dot ${prov.dotTone}`} />
                                    {prov.remainingUsd != null ? (
                                      <>
                                        <span
                                          class="topo-usd-badge"
                                          title={`余额 ${formatBalanceUsd(prov.remainingUsd)}`}
                                        >
                                          {formatBalanceUsd(prov.remainingUsd)}
                                        </span>
                                        {prov.statusText !== '健康' && (
                                          <>
                                            <span class="dot-sep">·</span>
                                            <span>{prov.statusText}</span>
                                          </>
                                        )}
                                      </>
                                    ) : (
                                      <span>{prov.statusText}</span>
                                    )}
                                  </span>
                                </div>

                                {prov.candidates.length > 0 && (
                                  <div class="topo-cand-list">
                                    {prov.candidates.map((cand) => {
                                      const cd = cand.quota
                                        ? formatCountdownCompact(cand.quota.resets_at)
                                        : null;
                                      const miniPacePct = cand.quota
                                        ? computeQuotaPacePct(
                                            cand.quota.window_name,
                                            cand.quota.resets_at
                                          )
                                        : null;
                                      const paceTooltip = cand.quota
                                        ? `${cand.quota.remaining_usd != null ? `余额 ${formatBalanceUsd(cand.quota.remaining_usd)} · ` : ''}${
                                            miniPacePct != null
                                              ? `理想余量 ${Math.round(miniPacePct)}% · 当前 ${Math.round(cand.quota.remaining_pct)}%`
                                              : `余量 ${Math.round(cand.quota.remaining_pct)}%`
                                          }${cd && !cd.expired ? ` · ${cd.text}` : ''}`
                                        : undefined;

                                      const isCandDimmed =
                                        spotlight !== null &&
                                        spotlight.providers.has(prov.id) &&
                                        !spotlight.candidateKeys.has(cand.candidateKey);

                                      const candIssueTone = !cand.enabled
                                        ? 'muted'
                                        : cand.cooling
                                          ? 'warn'
                                          : cand.failing
                                            ? 'danger'
                                            : null;

                                      const groupTag =
                                        cand.groupNames.length === 1
                                          ? cand.groupNames[0]
                                          : cand.groupNames.length > 1
                                            ? `${cand.groupNames[0]} +${cand.groupNames.length - 1}`
                                            : null;

                                      const candCls = [
                                        'topo-cand-row',
                                        !cand.enabled ? 'is-disabled' : '',
                                        isCandDimmed ? 'is-dimmed' : '',
                                      ]
                                        .filter(Boolean)
                                        .join(' ');

                                      return (
                                        <div key={cand.id} class={candCls}>
                                          <div class="topo-cand-line1">
                                            <div class="topo-cand-model-wrap">
                                              {candIssueTone && (
                                                <span
                                                  class={`status-dot ${candIssueTone}`}
                                                  title={
                                                    !cand.enabled
                                                      ? '停用'
                                                      : cand.cooling
                                                        ? '冷却中'
                                                        : '请求异常'
                                                  }
                                                />
                                              )}
                                              <span
                                                class="topo-cand-model mono"
                                                title={cand.modelId}
                                              >
                                                {cand.modelId}
                                              </span>
                                            </div>
                                            <div class="topo-cand-badges">
                                              {cand.keyLabel && (
                                                <span class="key-badge mono privacy-sensitive">
                                                  {cand.keyLabel}
                                                </span>
                                              )}
                                              {cand.recentHits > 0 ? (
                                                <span
                                                  class="topo-hit-pill mono"
                                                  title={`24h 命中 ${cand.recentHits} 次`}
                                                >
                                                  {cand.recentHits}次
                                                </span>
                                              ) : (
                                                groupTag && (
                                                  <span
                                                    class="topo-cand-group-tag"
                                                    title={cand.groupNames.join(' / ')}
                                                  >
                                                    {groupTag}
                                                  </span>
                                                )
                                              )}
                                            </div>
                                          </div>

                                          {cand.quota && (
                                            <div class="quota-bar-row topo-cand-quota">
                                              <div
                                                class="quota-bar-track"
                                                title={paceTooltip}
                                              >
                                                <div
                                                  class={`quota-bar-fill ${quotaTone(cand.quota.remaining_pct)}`}
                                                  style={{
                                                    width: `${clampPct(cand.quota.remaining_pct)}%`,
                                                  }}
                                                />
                                                {miniPacePct != null && (
                                                  <span
                                                    class="quota-pace-tick"
                                                    style={{ left: `${miniPacePct}%` }}
                                                    title={paceTooltip}
                                                  />
                                                )}
                                              </div>
                                              {prov.candidates.length > 1 &&
                                                cand.quota.remaining_usd != null && (
                                                  <span class="topo-cand-usd mono nowrap">
                                                    {formatBalanceUsd(cand.quota.remaining_usd)}
                                                  </span>
                                                )}
                                              {prov.candidates.length > 1 && (
                                                <span class="topo-cand-pct mono nowrap">
                                                  {Math.round(cand.quota.remaining_pct)}%
                                                </span>
                                              )}
                                              {cd && !cd.expired && (
                                                <span class="topo-cand-reset mono nowrap">
                                                  {cd.compact}
                                                </span>
                                              )}
                                            </div>
                                          )}
                                        </div>
                                      );
                                    })}
                                  </div>
                                )}
                              </div>
                            </div>
                          </div>
                        );
                      })
                    )}
                  </div>
                </div>
              </>
            )}
          </div>

          {/* Compact All-Groups Management Footer Bar */}
          {groups.length > 0 && (
            <div class="topo-groups-footer">
              <span class="topo-footer-label">路由组</span>
              <div class="topo-group-chips">
                {groups.map((g) => {
                  const isLiveOnCanvas = graph.liveGroupIds.has(g.id);
                  const isVisibleOnCanvas = graph.hubRoutes.some(
                    (r) => r.id === `group:${g.id}`
                  );
                  return (
                    <div
                      key={g.id}
                      class={
                        g.enabled
                          ? 'topo-group-chip'
                          : 'topo-group-chip is-disabled'
                      }
                      onMouseEnter={
                        isVisibleOnCanvas
                          ? () =>
                              setHoverFocus({
                                kind: 'route',
                                routeId: `group:${g.id}`,
                              })
                          : undefined
                      }
                      onMouseLeave={
                        isVisibleOnCanvas ? () => setHoverFocus(null) : undefined
                      }
                    >
                      <button
                        type="button"
                        class="topo-group-chip-main"
                        title={`点击编辑 · group/${g.id}`}
                        onClick={() => openEditGroup(g)}
                      >
                        <span
                          class={`status-dot ${isLiveOnCanvas ? 'ok' : 'muted'}`}
                        />
                        <span class="topo-group-chip-name">{g.name}</span>
                        <span class="dot-sep">·</span>
                        <span class="topo-group-chip-strat mono">{g.strategy}</span>
                        {!g.enabled && (
                          <span class="topo-group-chip-off">停用</span>
                        )}
                      </button>
                      <button
                        type="button"
                        class="topo-group-chip-del"
                        title={`删除 ${g.name}`}
                        aria-label={`删除 ${g.name}`}
                        onClick={() => setDeleteTarget(g)}
                      >
                        <TrashIcon size={11} />
                      </button>
                    </div>
                  );
                })}
              </div>
            </div>
          )}
        </section>
      )}

      {/* Routing Decision Ledger */}
      <section class="ledger-card">
        <div class="ledger-card-head">
          <h3 class="section-title">路由决策</h3>
          <span class="mono tiny-text">{decisions.length}</span>
        </div>

        {decisions.length === 0 ? (
          <div style={{ padding: '28px 20px', textAlign: 'center', color: 'var(--text-muted)', fontSize: '12.5px' }}>
            暂无路由决策记录
          </div>
        ) : (
          <div class="ledger-scroll">
            <table class="ledger-table">
              <thead>
                <tr>
                  <th class="nowrap">时间</th>
                  <th class="nowrap">路由目标</th>
                  <th class="nowrap">方向</th>
                  <th>命中成员</th>
                  <th>策略与说明</th>
                </tr>
              </thead>
              <tbody>
                {decisions.slice(0, 15).map((rec, idx) => {
                  const chosen = parseMemberKey(rec.chosen_member);
                  const providerObj = providers.find((p) => p.id === chosen.providerId);
                  const targetDesc = describeTargetModel(rec.target, groups, providers);
                  const dotTone = rec.attempts > 1 ? 'warn' : 'ok';
                  return (
                    <tr key={`${rec.ts}-${idx}`}>
                      <td class="mono nowrap muted-text" title={formatDateTime(rec.ts)}>
                        {formatClockTime(rec.ts)}
                      </td>
                      <td class="mono nowrap" title={rec.target}>
                        {targetDesc.title}
                      </td>
                      <td class="nowrap muted-text" aria-hidden="true">
                        →
                      </td>
                      <td>
                        <div class="row-wrap" style={{ gap: '6px' }}>
                          <span class="mono">
                            {providerObj?.name || chosen.providerId}
                            <span class="dot-sep">·</span>
                            {chosen.displayModel}
                          </span>
                          {chosen.keyLabel && (
                            <span class="key-badge mono privacy-sensitive">
                              {chosen.keyLabel}
                            </span>
                          )}
                        </div>
                      </td>
                      <td>
                        <span class="status-inline">
                          <span class={`status-dot ${dotTone}`} />
                          <span>{formatDecisionNote(rec)}</span>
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

      {/* Create / Edit Group Modal */}
      {showGroupModal && (
        <GroupEditorModal
          key={editingGroup ? editingGroup.id : '__new__'}
          editingGroup={editingGroup}
          groups={groups}
          providers={providers}
          onClose={() => setShowGroupModal(false)}
          onSaved={() => loadAll(true)}
          onNotify={onNotify}
        />
      )}

      {deleteTarget && (
        <Modal
          title="删除路由组"
          small
          onClose={() => setDeleteTarget(null)}
          footer={
            <>
              <button type="button" class="btn" onClick={() => setDeleteTarget(null)}>
                取消
              </button>
              <button type="button" class="btn btn-danger" onClick={() => void handleDeleteGroup()}>
                删除
              </button>
            </>
          }
        >
          <p style={{ margin: 0 }}>
            删除 <strong>{deleteTarget.name}</strong>（<code class="mono">group/{deleteTarget.id}</code>）？
          </p>
        </Modal>
      )}
    </div>
  );
}
