import {
  clampPct,
  computeQuotaPacePct,
  formatCountdownCompact,
  quotaTone,
} from '../../lib/utils/index.ts';
import { ProviderBrandIcon } from '../../ui/icons';
import {
  type AnimatedNode,
  type HoverFocus,
  type NodePhase,
  type RoutingSpotlight,
  type TopoProviderNode,
  formatBalanceUsd,
} from './routingGraph';
import styles from './routing.module.css';

function slotClass(phase: NodePhase): string {
  if (phase === 'entering') return `${styles.topoSlot} ${styles.isEntering}`;
  if (phase === 'exiting') return `${styles.topoSlot} ${styles.isExiting}`;
  return styles.topoSlot;
}

export interface ProviderColumnProps {
  animProviders: AnimatedNode<TopoProviderNode>[];
  spotlight: RoutingSpotlight | null;
  burstKeys: Set<string>;
  onHoverFocus: (focus: HoverFocus | null) => void;
}

export function ProviderColumn({
  animProviders,
  spotlight,
  burstKeys,
  onHoverFocus,
}: ProviderColumnProps) {
  return (
    <div class={styles.flowCol}>
      {animProviders.length === 0 ? (
        <div class={`${styles.flowNode} ${styles.empty}`}>
          <span>暂无上游供应商</span>
        </div>
      ) : (
        animProviders.map(({ item: prov, phase }) => {
          const isDimmed = spotlight !== null && !spotlight.providers.has(prov.id);
          const isSpot = spotlight !== null && spotlight.providers.has(prov.id);
          const isBurst = burstKeys.has(`provider:${prov.id}`);

          const cardCls = [
            styles.topoProvCard,
            prov.active ? styles.isActive : '',
            !prov.enabled ? styles.isDisabled : '',
            isDimmed ? styles.isDimmed : '',
            isSpot ? styles.isSpotlight : '',
            isBurst ? styles.topoLiveBurst : '',
          ]
            .filter(Boolean)
            .join(' ');

          return (
            <div key={prov.id} class={slotClass(phase)}>
              <div class={styles.topoSlotInner}>
                <div
                  class={cardCls}
                  data-topo-right={prov.id}
                  onMouseEnter={() =>
                    phase !== 'exiting' &&
                    onHoverFocus({
                      kind: 'provider',
                      providerId: prov.id,
                    })
                  }
                  onMouseLeave={() => onHoverFocus(null)}
                >
                  <div class={styles.topoProvHead}>
                    <ProviderBrandIcon
                      id={prov.iconId}
                      baseUrl={prov.baseUrl}
                      iconUrl={prov.iconUrl}
                      name={prov.name}
                      size={26}
                      allowWebFetch={prov.allowWebFetch}
                    />
                    <span class={styles.topoProvName} title={prov.name}>
                      {prov.name}
                    </span>
                    <span
                      class={`${styles.topoProvStatus} mono nowrap`}
                      style={{ color: prov.statusColor }}
                    >
                      <span class={`status-dot ${prov.dotTone}`} />
                      {prov.remainingUsd != null ? (
                        <>
                          <span
                            class={styles.topoUsdBadge}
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
                    <div class={styles.topoCandList}>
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
                          styles.topoCandRow,
                          !cand.enabled ? styles.isDisabled : '',
                          isCandDimmed ? styles.isDimmed : '',
                        ]
                          .filter(Boolean)
                          .join(' ');

                        return (
                          <div key={cand.id} class={candCls}>
                            <div class={styles.topoCandLine1}>
                              <div class={styles.topoCandModelWrap}>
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
                                  class={`${styles.topoCandModel} mono`}
                                  title={cand.modelId}
                                >
                                  {cand.modelId}
                                </span>
                              </div>
                              <div class={styles.topoCandBadges}>
                                {cand.keyLabel && (
                                  <span class={`${styles.keyBadge} mono privacy-sensitive`}>
                                    {cand.keyLabel}
                                  </span>
                                )}
                                {cand.recentHits > 0 ? (
                                  <span
                                    class={`${styles.topoHitPill} mono`}
                                    title={`24h 命中 ${cand.recentHits} 次`}
                                  >
                                    {cand.recentHits}次
                                  </span>
                                ) : (
                                  groupTag && (
                                    <span
                                      class={styles.topoCandGroupTag}
                                      title={cand.groupNames.join(' / ')}
                                    >
                                      {groupTag}
                                    </span>
                                  )
                                )}
                              </div>
                            </div>

                            {cand.quota && (
                              <div class={`quota-bar-row ${styles.topoCandQuota}`}>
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
                                    <span class={`${styles.topoCandUsd} mono nowrap`}>
                                      {formatBalanceUsd(cand.quota.remaining_usd)}
                                    </span>
                                  )}
                                {prov.candidates.length > 1 && (
                                  <span class={`${styles.topoCandPct} mono nowrap`}>
                                    {Math.round(cand.quota.remaining_pct)}%
                                  </span>
                                )}
                                {cd && !cd.expired && (
                                  <span class={`${styles.topoCandReset} mono nowrap`}>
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
  );
}
