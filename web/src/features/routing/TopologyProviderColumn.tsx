import {
  clampPct,
  computeQuotaPacePct,
  formatCountdownCompact,
  quotaTone,
} from '../../lib/utils/index.ts';
import { ChevronRightIcon, ProviderBrandIcon } from '../../ui/icons';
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
  selectedProviderId?: string | null;
  onHoverFocus: (focus: HoverFocus | null) => void;
  onSelectProvider?: (prov: TopoProviderNode) => void;
}

export function ProviderColumn({
  animProviders,
  spotlight,
  burstKeys,
  selectedProviderId = null,
  onHoverFocus,
  onSelectProvider,
}: ProviderColumnProps) {
  return (
    <div class={styles.flowCol}>
      {animProviders.length === 0 ? (
        <div class={`${styles.flowNode} ${styles.empty}`}>
          <span>暂无上游供应商</span>
        </div>
      ) : (
        animProviders.map(({ item: prov, phase }) => {
          const isSelected = selectedProviderId === prov.id;
          const isDimmed = spotlight !== null && !spotlight.providers.has(prov.id);
          const isSpot = spotlight !== null && spotlight.providers.has(prov.id);
          const isBurst = burstKeys.has(`provider:${prov.id}`);
          const isDense = prov.candidates.length > 3;
          const isScrollable = prov.candidates.length > 6;

          const cardCls = [
            styles.topoProvCard,
            styles.topoInteractiveNode,
            prov.active ? styles.isActive : '',
            prov.edgeState === 'cooling' ? styles.isCooling : '',
            prov.edgeState === 'error' ? styles.isError : '',
            !prov.enabled ? styles.isDisabled : '',
            isDense ? styles.isDense : '',
            isSelected ? styles.isSelected : '',
            isDimmed ? styles.isDimmed : '',
            isSpot ? styles.isSpotlight : '',
            isBurst ? styles.topoLiveBurst : '',
          ]
            .filter(Boolean)
            .join(' ');

          const candListCls = [
            styles.topoCandList,
            isDense ? styles.isDense : '',
            isScrollable ? styles.isScrollable : '',
          ]
            .filter(Boolean)
            .join(' ');

          return (
            <div key={prov.id} class={slotClass(phase)}>
              <div class={styles.topoSlotInner}>
                <button
                  type="button"
                  class={cardCls}
                  data-topo-right={prov.id}
                  aria-label={`诊断供应商 ${prov.name}`}
                  title={`点击查看 ${prov.name} 健康、密钥、额度与决策诊断`}
                  onClick={() => phase !== 'exiting' && onSelectProvider?.(prov)}
                  onMouseEnter={() =>
                    phase !== 'exiting' &&
                    onHoverFocus({
                      kind: 'provider',
                      providerId: prov.id,
                    })
                  }
                  onMouseLeave={() => onHoverFocus(null)}
                  onFocus={() =>
                    phase !== 'exiting' &&
                    onHoverFocus({
                      kind: 'provider',
                      providerId: prov.id,
                    })
                  }
                  onBlur={() => onHoverFocus(null)}
                >
                  <div class={styles.topoProvHead}>
                    <ProviderBrandIcon
                      id={prov.iconId}
                      baseUrl={prov.baseUrl}
                      iconUrl={prov.iconUrl}
                      name={prov.name}
                      size={isDense ? 24 : 26}
                      allowWebFetch={prov.allowWebFetch}
                    />
                    <span class={styles.topoProvName} title={prov.name}>
                      {prov.name}
                    </span>
                    {isDense && (
                      <span
                        class={`${styles.topoCandCountBadge} mono`}
                        title={`${prov.candidates.length} 个候选模型`}
                      >
                        {prov.candidates.length}
                      </span>
                    )}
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
                    <ChevronRightIcon size={11} class={styles.topoNodeChev} />
                  </div>

                  {prov.candidates.length > 0 && (
                    <div class={candListCls}>
                      {prov.candidates.map((cand) => {
                        const cd = cand.quota
                          ? formatCountdownCompact(cand.quota.resets_at)
                          : null;
                        const resetExpired = Boolean(
                          cd?.expired ||
                            (cand.quota?.resets_at &&
                              Number.isFinite(Date.parse(cand.quota.resets_at)) &&
                              Date.parse(cand.quota.resets_at) <= Date.now())
                        );
                        const miniPacePct =
                          cand.quota && !resetExpired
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
                          cand.active && cand.enabled ? styles.isCandActive : '',
                          cand.cooling && cand.enabled ? styles.isCandCooling : '',
                          cand.failing && cand.enabled ? styles.isCandError : '',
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
                                  <span class="key-badge mono privacy-sensitive">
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
                </button>
              </div>
            </div>
          );
        })
      )}
    </div>
  );
}
