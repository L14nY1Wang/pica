import type { QuotaCard } from '../../lib/types';
import {
  clampPct,
  formatQuotaPct,
  formatRelativeTime,
  formatSubscriptionDate,
  quotaRemainingTone,
} from '../../lib/utils/index.ts';
import { ProviderBrandIcon, RefreshIcon } from '../../ui/icons';
import { QuotaWindowList } from './QuotaWindowList';
import styles from './quotas.module.css';

const KIND_LABELS: Record<string, string> = {
  plugin: '插件',
  plan: '套餐',
  balance: '余额',
  gateway: '网关',
};

export interface QuotaCardItemProps {
  card: QuotaCard;
  nowMs: number;
  isCardRefreshing: boolean;
  refreshingAll: boolean;
  onRefreshCard: (card: QuotaCard) => void;
}

export function QuotaCardItem({
  card,
  nowMs,
  isCardRefreshing,
  refreshingAll,
  onRefreshCard,
}: QuotaCardItemProps) {
  const hasBalance = Boolean(card.balance && card.balance.trim());
  const windows = card.windows || [];
  const hasWindows = windows.length > 0;
  const hasData = hasBalance || hasWindows;
  const kindText = KIND_LABELS[card.kind] || card.kind;

  // Highlight lowest primary remaining percentage when card has no USD/CNY balance hero
  const primaryWindow = !hasBalance
    ? windows
        .filter((w) => !w.aside && Number.isFinite(w.remaining_pct))
        .sort((a, b) => a.remaining_pct - b.remaining_pct)[0]
    : undefined;
  const primaryRem = primaryWindow ? clampPct(primaryWindow.remaining_pct) : null;
  const primaryTone = primaryRem !== null ? quotaRemainingTone(primaryRem) : null;

  const cardCls = [
    styles.quotaCard,
    styles.qcCard,
    card.error && !hasData ? styles.isError : '',
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <article class={cardCls} data-stale={card.stale ? 'true' : undefined}>
      {/* Card Header */}
      <div class={styles.qcHead}>
        <div class={styles.qcIdentity}>
          <ProviderBrandIcon
            id={card.provider_id || card.source}
            name={card.name}
            size={28}
          />
          <div class={styles.qcTitleBlock}>
            <div class={styles.qcTitleRow}>
              <h3 class={styles.qcName} title={card.name}>
                {card.name}
              </h3>
              {card.plan && (
                <span class={styles.qcPlanPill} title={card.plan}>
                  {card.plan}
                </span>
              )}
              <span class={styles.qcKindTag}>{kindText}</span>
            </div>
          </div>
        </div>

        <div class={styles.qcHeadRight}>
          {card.account && (
            <span
              class={`${styles.qcAccount} mono privacy-sensitive`}
              title={card.account}
            >
              {card.account}
            </span>
          )}
          <button
            type="button"
            class={`icon-btn ${styles.qcRefreshBtn}`}
            title={`刷新 ${card.name}`}
            aria-label={`刷新 ${card.name}`}
            disabled={isCardRefreshing || refreshingAll}
            onClick={() => onRefreshCard(card)}
          >
            <RefreshIcon size={13} class={isCardRefreshing ? 'spin' : ''} />
          </button>
        </div>
      </div>

      {/* Primary Hero: Balance or Tightest Remaining % Summary */}
      {hasBalance ? (
        <div class={styles.qcBalanceHero}>
          <div class={styles.qcHeroLabel}>可用余额</div>
          <div class={`${styles.qcBalanceVal} mono tabular`}>{card.balance}</div>
          {card.balance_parts && card.balance_parts.length > 0 && (
            <div class={styles.qcBalanceParts}>
              {card.balance_parts.map((part, idx) => (
                <span
                  key={`${part.label}-${idx}`}
                  class={styles.qcBalancePart}
                >
                  <span class={styles.qcBpLabel}>{part.label}</span>
                  <span class={`${styles.qcBpAmt} mono tabular`}>
                    {part.amount}
                  </span>
                </span>
              ))}
            </div>
          )}
        </div>
      ) : (
        primaryWindow &&
        primaryRem !== null && (
          <div class={styles.qcHeroSummary}>
            <div class={styles.qcHeroLabel}>
              主窗口余量 · {primaryWindow.label || primaryWindow.name}
            </div>
            <div
              class={
                primaryTone
                  ? `${styles.qcBalanceVal} mono tabular ${
                      primaryTone === 'ok'
                        ? styles.toneOk
                        : primaryTone === 'warn'
                          ? styles.toneWarn
                          : styles.toneDanger
                    }`
                  : `${styles.qcBalanceVal} mono tabular`
              }
            >
              {formatQuotaPct(primaryRem)}%
            </div>
          </div>
        )
      )}

      {/* Quota Windows */}
      {hasWindows && <QuotaWindowList windows={windows} nowMs={nowMs} />}

      {/* Error Banner */}
      {card.error && (
        <div
          class={
            hasData
              ? `${styles.qcErrorBanner} ${styles.isWarn}`
              : `${styles.qcErrorBanner} ${styles.isDanger}`
          }
        >
          {card.error}
        </div>
      )}

      {/* Card Footer (Secondary Metadata) */}
      <div class={styles.qcFoot}>
        <div class={styles.qcFootLeft}>
          <span class="mono">
            {card.updated_at
              ? `更新于 ${formatRelativeTime(card.updated_at)}`
              : '暂无更新时间'}
          </span>
          {card.stale && <span class={styles.qcStaleBadge}>缓存快照</span>}
        </div>
        {card.subscription_until && (
          <span class={`${styles.qcFootRight} mono`}>
            订阅到期 {formatSubscriptionDate(card.subscription_until)}
          </span>
        )}
      </div>
    </article>
  );
}
