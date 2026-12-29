import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { RoutingGroup } from '../../lib/types';
import {
  type AnimatedNode,
  type CurveCoords,
  type HoverFocus,
  type MeasuredEdge,
  type RoutingGraphData,
  type RoutingSpotlight,
  type TopoEdge,
  type TopoProviderNode,
  type TopoSourceNode,
  type TopologyScope,
  curvesEqual,
  safeSvgId,
} from './routingGraph';
import { PicaHubColumn, SourceColumn } from './TopologyCards';
import { ProviderColumn } from './TopologyProviderColumn';
import styles from './routing.module.css';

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
    styles.topoEdgeGroup,
    c.phase === 'exiting' ? styles.isExiting : '',
    isDimmed ? styles.isDimmed : '',
  ]
    .filter(Boolean)
    .join(' ');

  const pathCls = [
    styles.topoEdgePath,
    c.phase === 'entering'
      ? isSolidActive
        ? styles.isEnteringDraw
        : styles.isEnteringFade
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
        <g class={styles.topoSignalPulse} opacity={0} aria-hidden="true">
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

export interface TopologyCanvasProps {
  graph: RoutingGraphData;
  scope: TopologyScope;
  groupsCount: number;
  quotasCount: number;
  healthCount: number;
  autoRefresh: boolean;
  gatewayHost: string;
  gatewayPort: number;
  animSources: AnimatedNode<TopoSourceNode>[];
  animProviders: AnimatedNode<TopoProviderNode>[];
  animLeftEdges: AnimatedNode<TopoEdge>[];
  animRightEdges: AnimatedNode<TopoEdge>[];
  spotlight: RoutingSpotlight | null;
  burstKeys: Set<string>;
  onHoverFocus: (focus: HoverFocus | null) => void;
  onEditGroup: (g: RoutingGroup) => void;
  onShowAllScope: () => void;
}

export function TopologyCanvas({
  graph,
  scope,
  groupsCount,
  quotasCount,
  healthCount,
  autoRefresh,
  gatewayHost,
  gatewayPort,
  animSources,
  animProviders,
  animLeftEdges,
  animRightEdges,
  spotlight,
  burstKeys,
  onHoverFocus,
  onEditGroup,
  onShowAllScope,
}: TopologyCanvasProps) {
  const canvasRef = useRef<HTMLDivElement>(null);
  const lastCoordsRef = useRef<
    Map<string, { x1: number; y1: number; x2: number; y2: number }>
  >(new Map());
  const [curves, setCurves] = useState<CurveCoords>({
    left: [],
    right: [],
    width: 0,
    height: 0,
  });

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
        left.push({ ...e, phase: anim.phase, ...coords });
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
        right.push({ ...e, phase: anim.phase, ...coords });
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
      quotasCount,
      healthCount,
    ].join('|');
  }, [
    scope,
    animSources,
    graph.hubRoutes,
    graph.providers,
    animProviders,
    animLeftEdges,
    animRightEdges,
    quotasCount,
    healthCount,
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
  }, [hasVisibleGraph]);

  return (
    <div class={styles.flowCanvas} ref={canvasRef}>
      {!hasVisibleGraph ? (
        <div class={styles.topoCanvasEmpty}>
          <span class="muted-text">当前暂无活跃接入或实时请求</span>
          {groupsCount > 0 && scope === 'active' && (
            <button
              type="button"
              class="btn btn-sm"
              onClick={onShowAllScope}
            >
              查看全部编排 ({groupsCount})
            </button>
          )}
        </div>
      ) : (
        <>
          <svg
            class={styles.flowSvg}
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

          <div class={styles.topoColLabels} aria-hidden="true">
            <span class={styles.topoColLabel}>活跃来源</span>
            <span class={`${styles.topoColLabel} ${styles.topoColLabelCenter}`}>
              pica 网关中枢
            </span>
            <span class={styles.topoColLabel}>上游供应商</span>
          </div>

          <div class={styles.flowGrid}>
            <SourceColumn
              animSources={animSources}
              spotlight={spotlight}
              onHoverFocus={onHoverFocus}
            />
            <PicaHubColumn
              hubRoutes={graph.hubRoutes}
              activeEdgeCount={graph.activeEdgeCount}
              autoRefresh={autoRefresh}
              gatewayHost={gatewayHost}
              gatewayPort={gatewayPort}
              spotlight={spotlight}
              burstKeys={burstKeys}
              onHoverFocus={onHoverFocus}
              onEditGroup={onEditGroup}
            />
            <ProviderColumn
              animProviders={animProviders}
              spotlight={spotlight}
              burstKeys={burstKeys}
              onHoverFocus={onHoverFocus}
            />
          </div>
        </>
      )}
    </div>
  );
}
