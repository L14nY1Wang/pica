import type {
  ProviderWithStatus,
  RoutingDecisionRecord,
  RoutingGroup,
} from '../../lib/types';
import {
  describeTargetModel,
  formatClockTime,
  formatDateTime,
  parseMemberKey,
} from '../../lib/utils/index.ts';
import { TrashIcon } from '../../ui/icons';
import {
  type HoverFocus,
  type TopoHubRoute,
  formatDecisionNote,
} from './routingGraph';
import styles from './routing.module.css';

export interface RoutingGroupsFooterProps {
  groups: RoutingGroup[];
  liveGroupIds: Set<string>;
  hubRoutes: TopoHubRoute[];
  onHoverFocus: (focus: HoverFocus | null) => void;
  onEditGroup: (g: RoutingGroup) => void;
  onDeleteGroup: (g: RoutingGroup) => void;
}

export function RoutingGroupsFooter({
  groups,
  liveGroupIds,
  hubRoutes,
  onHoverFocus,
  onEditGroup,
  onDeleteGroup,
}: RoutingGroupsFooterProps) {
  if (groups.length === 0) return null;

  return (
    <div class={styles.topoGroupsFooter}>
      <span class={styles.topoFooterLabel}>路由组</span>
      <div class={styles.topoGroupChips}>
        {groups.map((g) => {
          const isLiveOnCanvas = liveGroupIds.has(g.id);
          const isVisibleOnCanvas = hubRoutes.some(
            (r) => r.id === `group:${g.id}`
          );
          return (
            <div
              key={g.id}
              class={
                g.enabled
                  ? styles.topoGroupChip
                  : `${styles.topoGroupChip} ${styles.isDisabled}`
              }
              onMouseEnter={
                isVisibleOnCanvas
                  ? () =>
                      onHoverFocus({
                        kind: 'route',
                        routeId: `group:${g.id}`,
                      })
                  : undefined
              }
              onMouseLeave={
                isVisibleOnCanvas ? () => onHoverFocus(null) : undefined
              }
            >
              <button
                type="button"
                class={styles.topoGroupChipMain}
                title={`点击编辑 · group/${g.id}`}
                onClick={() => onEditGroup(g)}
              >
                <span
                  class={`status-dot ${isLiveOnCanvas ? 'ok' : 'muted'}`}
                />
                <span class={styles.topoGroupChipName}>{g.name}</span>
                <span class="dot-sep">·</span>
                <span class={`${styles.topoGroupChipStrat} mono`}>
                  {g.strategy}
                </span>
                {!g.enabled && (
                  <span class={styles.topoGroupChipOff}>停用</span>
                )}
              </button>
              <button
                type="button"
                class={styles.topoGroupChipDel}
                title={`删除 ${g.name}`}
                aria-label={`删除 ${g.name}`}
                onClick={() => onDeleteGroup(g)}
              >
                <TrashIcon size={11} />
              </button>
            </div>
          );
        })}
      </div>
    </div>
  );
}

export interface DecisionLedgerProps {
  decisions: RoutingDecisionRecord[];
  groups: RoutingGroup[];
  providers: ProviderWithStatus[];
}

export function DecisionLedger({
  decisions,
  groups,
  providers,
}: DecisionLedgerProps) {
  return (
    <section class="ledger-card">
      <div class="ledger-card-head">
        <h3 class="section-title">路由决策</h3>
        <span class="mono tiny-text">{decisions.length}</span>
      </div>

      {decisions.length === 0 ? (
        <div class={styles.ledgerEmpty}>暂无路由决策记录</div>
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
                          <span class={`${styles.keyBadge} mono privacy-sensitive`}>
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
  );
}
