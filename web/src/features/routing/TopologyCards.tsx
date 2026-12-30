import type { RoutingGroup } from '../../lib/types';
import { STRATEGY_META } from '../../lib/utils/index.ts';
import { AgentBrandIcon, ChevronRightIcon, PicaLogo } from '../../ui/icons';
import {
  type AnimatedNode,
  type HoverFocus,
  type NodePhase,
  PICA_HUB_ID,
  type RoutingSpotlight,
  type TopoHubRoute,
  type TopoSourceNode,
} from './routingGraph';
import styles from './routing.module.css';

function slotClass(phase: NodePhase): string {
  if (phase === 'entering') return `${styles.topoSlot} ${styles.isEntering}`;
  if (phase === 'exiting') return `${styles.topoSlot} ${styles.isExiting}`;
  return styles.topoSlot;
}

export interface SourceColumnProps {
  animSources: AnimatedNode<TopoSourceNode>[];
  spotlight: RoutingSpotlight | null;
  selectedSourceId?: string | null;
  onHoverFocus: (focus: HoverFocus | null) => void;
  onSelectSource?: (src: TopoSourceNode) => void;
}

export function SourceColumn({
  animSources,
  spotlight,
  selectedSourceId = null,
  onHoverFocus,
  onSelectSource,
}: SourceColumnProps) {
  return (
    <div class={styles.flowCol}>
      {animSources.length === 0 ? (
        <div class={`${styles.flowNode} ${styles.empty}`}>
          <span>暂无已接入来源</span>
        </div>
      ) : (
        animSources.map(({ item: src, phase }) => {
          const isSelected = selectedSourceId === src.id;
          const isDimmed = spotlight !== null && !spotlight.sources.has(src.id);
          const isSpot = spotlight !== null && spotlight.sources.has(src.id);
          const cardCls = [
            styles.flowNode,
            styles.flowSource,
            styles.topoInteractiveNode,
            src.kind === 'api' ? styles.isVirtualApi : '',
            isSelected ? styles.isSelected : '',
            isDimmed ? styles.isDimmed : '',
            isSpot ? styles.isSpotlight : '',
          ]
            .filter(Boolean)
            .join(' ');
          return (
            <div key={src.id} class={slotClass(phase)}>
              <div class={styles.topoSlotInner}>
                <button
                  type="button"
                  class={cardCls}
                  data-topo-left={src.id}
                  aria-label={`诊断来源 ${src.title}`}
                  title={`点击查看 ${src.title} 接线与流量诊断`}
                  onClick={() => phase !== 'exiting' && onSelectSource?.(src)}
                  onMouseEnter={() =>
                    phase !== 'exiting' &&
                    onHoverFocus({ kind: 'source', sourceId: src.id })
                  }
                  onMouseLeave={() => onHoverFocus(null)}
                  onFocus={() =>
                    phase !== 'exiting' &&
                    onHoverFocus({ kind: 'source', sourceId: src.id })
                  }
                  onBlur={() => onHoverFocus(null)}
                >
                  {src.kind === 'agent' ? (
                    <AgentBrandIcon
                      id={src.agentId}
                      name={src.title}
                      size={28}
                    />
                  ) : (
                    <span class={styles.topoApiIconTile} aria-hidden="true">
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
                  <div class={styles.flowNodeText}>
                    <div class={styles.flowNodeTitleRow}>
                      <span
                        class={styles.flowNodeTitle}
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
                      <ChevronRightIcon
                        size={11}
                        class={styles.topoNodeChev}
                      />
                    </div>
                    {src.subtitle && (
                      <div
                        class={`${styles.flowNodeSub} mono`}
                        title={src.rawTarget || src.subtitle}
                      >
                        {src.subtitle}
                      </div>
                    )}
                  </div>
                </button>
              </div>
            </div>
          );
        })
      )}
    </div>
  );
}

export interface PicaHubColumnProps {
  hubRoutes: TopoHubRoute[];
  activeEdgeCount: number;
  autoRefresh: boolean;
  gatewayHost: string;
  gatewayPort: number;
  spotlight: RoutingSpotlight | null;
  burstKeys: Set<string>;
  onHoverFocus: (focus: HoverFocus | null) => void;
  onEditGroup: (g: RoutingGroup) => void;
}

export function PicaHubColumn({
  hubRoutes,
  activeEdgeCount,
  autoRefresh,
  gatewayHost,
  gatewayPort,
  spotlight,
  burstKeys,
  onHoverFocus,
  onEditGroup,
}: PicaHubColumnProps) {
  const hubCardCls = [
    styles.picaHubCard,
    spotlight !== null ? styles.isSpotlight : '',
    burstKeys.has('center:hub') ? styles.topoLiveBurst : '',
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <div class={styles.flowCol}>
      <div class={hubCardCls} data-topo-center={PICA_HUB_ID}>
        <div class={styles.picaHubBrand}>
          <PicaLogo size={36} />
          <div class={styles.picaHubTitleRow}>
            <span class={styles.picaHubName}>pica</span>
            <span
              class={
                autoRefresh || activeEdgeCount > 0
                  ? `${styles.topoLiveDot} ${styles.isLive}`
                  : styles.topoLiveDot
              }
              aria-hidden="true"
            />
          </div>
          <div
            class={`${styles.picaHubAddr} mono`}
            title={`网关监听地址 ${gatewayHost}:${gatewayPort}`}
          >
            {gatewayHost}:{gatewayPort}
          </div>
        </div>

        <div class={styles.picaHubDivider} />

        <div class={styles.picaHubRoutes}>
          {hubRoutes.length === 0 ? (
            <div class={`${styles.picaHubPassthrough} mono`}>直连透传</div>
          ) : (
            hubRoutes.map((route) => {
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
                styles.picaHubPill,
                isGroup ? styles.isGroup : styles.isDirect,
                !route.enabled ? styles.isDisabled : '',
                isRouteDim ? styles.isDimmed : '',
                isRouteSpot ? styles.isSpotlight : '',
                isRouteBurst ? styles.topoLiveBurst : '',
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
                    onClick={() => onEditGroup(g)}
                    onMouseEnter={() =>
                      onHoverFocus({ kind: 'route', routeId: route.id })
                    }
                    onMouseLeave={() => onHoverFocus(null)}
                  >
                    <span class={`status-dot ${dotTone}`} />
                    <span class={styles.picaHubPillName}>{route.title}</span>
                    <span class={`${styles.picaHubPillStrat} mono`}>
                      {route.strategyLabel}
                    </span>
                    <ChevronRightIcon size={11} class={styles.picaHubPillChev} />
                  </button>
                );
              }

              return (
                <div
                  key={route.id}
                  class={pillCls}
                  title="模型直连路由 · 直接转发至上游供应商"
                  onMouseEnter={() =>
                    onHoverFocus({ kind: 'route', routeId: route.id })
                  }
                  onMouseLeave={() => onHoverFocus(null)}
                >
                  <span class="status-dot ok" />
                  <span class={styles.picaHubPillName}>直连路由</span>
                  <span class={`${styles.picaHubPillStrat} mono`}>direct</span>
                </div>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
}
