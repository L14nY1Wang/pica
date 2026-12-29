import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../api';
import { PicaLogo, ProviderBrandIcon, RefreshIcon } from '../icons';
import type { QuotaCard, QuotaCardsResponse, QuotaWindowCard } from '../types';
import {
  clampPct,
  computeWindowPaceRemainingPct,
  formatCountdownCompact,
  formatQuotaAmount,
  formatQuotaPct,
  formatRelativeTime,
  formatResetCountdown,
  formatSubscriptionDate,
  groupQuotaWindows,
  quotaRemainingTone,
} from '../utils';

interface QuotasViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
}

type QuotaCategoryFilter = 'all' | 'plan_plugin' | 'balance' | 'gateway';

const CATEGORY_TABS: Array<{ id: QuotaCategoryFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'plan_plugin', label: '套餐与插件' },
  { id: 'balance', label: '账号余额' },
  { id: 'gateway', label: '网关窗口' },
];

const KIND_LABELS: Record<string, string> = {
  plugin: '插件',
  plan: '套餐',
  balance: '余额',
  gateway: '网关',
};

const EMPTY_DISCOVERABLE_SOURCES = [
  'WorkBuddy 等配额插件',
  'GLM / Kimi / MiniMax / TokenCake',
  'DeepSeek / Moonshot / OpenRouter',
  '网关限流响应头',
];

function matchesCategory(card: QuotaCard, cat: QuotaCategoryFilter): boolean {
  if (cat === 'all') return true;
  if (cat === 'plan_plugin') return card.kind === 'plan' || card.kind === 'plugin';
  if (cat === 'balance') return card.kind === 'balance';
  if (cat === 'gateway') return card.kind === 'gateway';
  return true;
}

function mergeRefreshedResponse(
  prev: QuotaCardsResponse | null,
  incoming: QuotaCardsResponse,
  cardId?: string
): QuotaCardsResponse {
  if (
    cardId &&
    prev &&
    prev.cards.length > 1 &&
    incoming.cards.length === 1 &&
    incoming.cards[0]?.id === cardId
  ) {
    const updatedCard = incoming.cards[0];
    const replaced = prev.cards.some((c) => c.id === cardId)
      ? prev.cards.map((c) => (c.id === cardId ? updatedCard : c))
      : [...prev.cards, updatedCard];
    return {
      ...incoming,
      cards: replaced,
    };
  }
  return incoming;
}

export function QuotasView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onCountChange,
}: QuotasViewProps) {
  const [data, setData] = useState<QuotaCardsResponse | null>(null);
  const [loading, setLoading] = useState<boolean>(true);
  const [refreshingAll, setRefreshingAll] = useState<boolean>(false);
  const [refreshingCardIds, setRefreshingCardIds] = useState<Set<string>>(() => new Set());
  const [category, setCategory] = useState<QuotaCategoryFilter>('all');
  const [nowMs, setNowMs] = useState<number>(() => Date.now());

  const prevRefreshSignalRef = useRef<number>(refreshSignal);
  const bgPollCountRef = useRef<number>(0);

  // Keep relative timestamps and live reset countdowns ticking smoothly
  useEffect(() => {
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 30_000);
    return () => window.clearInterval(timer);
  }, []);

  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // Sync sidebar count via effect rather than inside state updaters
  useEffect(() => {
    if (data) onCountChange?.(data.cards.length);
  }, [data, onCountChange]);

  const loadCards = useCallback(
    async (silent = false, signal?: AbortSignal) => {
      if (!silent) setLoading(true);
      onRefreshingChange?.(true);
      try {
        const res = await api.quotaCards(signal);
        if (signal?.aborted || !mountedRef.current) return;
        setData(res);
        setNowMs(Date.now());
      } catch (err) {
        if (signal?.aborted || isAbortError(err) || !mountedRef.current) return;
        if (!silent) {
          onNotify(err instanceof Error ? err.message : '加载额度数据失败', 'danger');
        }
      } finally {
        if (!signal?.aborted && mountedRef.current) {
          setLoading(false);
          onRefreshingChange?.(false);
        }
      }
    },
    [onNotify, onRefreshingChange]
  );

  const handleRefreshAll = useCallback(
    async (silent = false) => {
      if (refreshingAll) return;
      setRefreshingAll(true);
      onRefreshingChange?.(true);
      try {
        const res = await api.refreshQuotaCards();
        if (!mountedRef.current) return;
        setData(res);
        setNowMs(Date.now());
        if (!silent) {
          onNotify(`已刷新 ${res.cards.length} 项额度快照`, 'ok');
        }
      } catch (err) {
        if (!mountedRef.current) return;
        onNotify(err instanceof Error ? err.message : '刷新额度失败', 'danger');
      } finally {
        if (mountedRef.current) {
          setRefreshingAll(false);
          onRefreshingChange?.(false);
        }
      }
    },
    [refreshingAll, onNotify, onRefreshingChange]
  );

  const handleRefreshCard = useCallback(
    async (card: QuotaCard) => {
      if (refreshingAll || refreshingCardIds.has(card.id)) return;
      setRefreshingCardIds((prev) => {
        const next = new Set(prev);
        next.add(card.id);
        return next;
      });
      try {
        const res = await api.refreshQuotaCards(card.id);
        if (!mountedRef.current) return;
        setData((prev) => mergeRefreshedResponse(prev, res, card.id));
        setNowMs(Date.now());
        onNotify(`已刷新 ${card.name}`, 'ok');
      } catch (err) {
        if (!mountedRef.current) return;
        onNotify(
          err instanceof Error ? err.message : `刷新 ${card.name} 失败`,
          'danger'
        );
      } finally {
        if (mountedRef.current) {
          setRefreshingCardIds((prev) => {
            const next = new Set(prev);
            next.delete(card.id);
            return next;
          });
        }
      }
    },
    [refreshingAll, refreshingCardIds, onNotify]
  );

  // Initial load on mount
  useEffect(() => {
    const ac = new AbortController();
    void loadCards(false, ac.signal);
    return () => ac.abort();
  }, [loadCards]);

  // Sidebar dock global refresh trigger
  useEffect(() => {
    if (refreshSignal !== prevRefreshSignalRef.current) {
      prevRefreshSignalRef.current = refreshSignal;
      if (refreshSignal > 0) {
        void handleRefreshAll(true);
      }
    }
  }, [refreshSignal, handleRefreshAll]);

  // Gentle follow-up poll if backend reports background refresh in flight
  useEffect(() => {
    if (!data?.refreshing || refreshingAll) {
      bgPollCountRef.current = 0;
      return;
    }
    if (bgPollCountRef.current >= 2) return;
    const ac = new AbortController();
    const timer = window.setTimeout(() => {
      bgPollCountRef.current += 1;
      void loadCards(true, ac.signal);
    }, 2500);
    return () => {
      window.clearTimeout(timer);
      ac.abort();
    };
  }, [data?.refreshing, refreshingAll, loadCards]);

  const cards = data?.cards || [];

  const categoryCounts = useMemo(() => {
    const counts: Record<QuotaCategoryFilter, number> = {
      all: cards.length,
      plan_plugin: 0,
      balance: 0,
      gateway: 0,
    };
    for (const c of cards) {
      if (c.kind === 'plan' || c.kind === 'plugin') counts.plan_plugin += 1;
      else if (c.kind === 'balance') counts.balance += 1;
      else if (c.kind === 'gateway') counts.gateway += 1;
    }
    return counts;
  }, [cards]);

  const filteredCards = useMemo(
    () => cards.filter((c) => matchesCategory(c, category)),
    [cards, category]
  );

  // Top KPI strip metrics across all cards
  const kpiMetrics = useMemo(() => {
    let healthyCount = 0;
    let errorCount = 0;
    let tightest: { card: QuotaCard; window: QuotaWindowCard } | null = null;
    let soonest: { card: QuotaCard; window: QuotaWindowCard; targetMs: number } | null = null;
    const balanceCards: QuotaCard[] = [];

    for (const card of cards) {
      if (card.error) errorCount += 1;
      else healthyCount += 1;

      if (card.balance && card.balance.trim()) {
        balanceCards.push(card);
      }

      for (const w of card.windows || []) {
        if (!w.aside && Number.isFinite(w.remaining_pct)) {
          if (!tightest || w.remaining_pct < tightest.window.remaining_pct) {
            tightest = { card, window: w };
          }
        }
        if (w.resets_at) {
          const targetMs = Date.parse(w.resets_at);
          if (Number.isFinite(targetMs) && targetMs > nowMs) {
            if (!soonest || targetMs < soonest.targetMs) {
              soonest = { card, window: w, targetMs };
            }
          }
        }
      }
    }

    return {
      totalCount: cards.length,
      healthyCount,
      errorCount,
      tightest,
      soonest,
      balanceCards,
    };
  }, [cards, nowMs]);

  const tightestTone = kpiMetrics.tightest
    ? quotaRemainingTone(kpiMetrics.tightest.window.remaining_pct)
    : null;
  const soonestCountdown = kpiMetrics.soonest
    ? formatCountdownCompact(kpiMetrics.soonest.window.resets_at)
    : null;
  const soonestResetInfo = kpiMetrics.soonest
    ? formatResetCountdown(kpiMetrics.soonest.window.resets_at, nowMs)
    : null;

  const balancePreview = useMemo(() => {
    if (kpiMetrics.balanceCards.length === 0) return null;
    return kpiMetrics.balanceCards
      .slice(0, 2)
      .map((c) => `${c.name} ${c.balance}`)
      .join(' · ');
  }, [kpiMetrics.balanceCards]);

  return (
    <div class="page-stack">
      {/* Page Header */}
      <div class="page-head">
        <div class="quotas-head-left">
          <h1 class="page-title">供应商额度</h1>
          {data?.refreshed_at && (
            <span class="page-head-meta mono">
              更新于 {formatRelativeTime(data.refreshed_at)}
            </span>
          )}
          {data?.cached && <span class="tag-pill">缓存</span>}
          {data?.refreshing && !refreshingAll && (
            <span class="tag-pill">后台刷新中</span>
          )}
        </div>
        <div class="page-head-actions">
          <button
            type="button"
            class="btn btn-primary btn-sm"
            disabled={refreshingAll || loading}
            onClick={() => void handleRefreshAll(false)}
          >
            <RefreshIcon size={13} class={refreshingAll ? 'spin' : ''} />
            <span>{refreshingAll ? '刷新中…' : '全部刷新'}</span>
          </button>
        </div>
      </div>

      {/* Category Filter Bar */}
      <div class="quotas-filter-bar">
        <div class="seg-group quotas-filter-group" role="tablist" aria-label="额度分类筛选">
          {CATEGORY_TABS.map((tab) => {
            const count = categoryCounts[tab.id];
            const isActive = category === tab.id;
            return (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={isActive}
                class={isActive ? 'seg-btn active' : 'seg-btn'}
                onClick={() => setCategory(tab.id)}
              >
                <span>{tab.label}</span>
                {count > 0 && <span class="quotas-tab-count mono">{count}</span>}
              </button>
            );
          })}
        </div>
      </div>

      {/* Compact 4-Column Top KPI Strip */}
      <div class="kpi-strip quotas-kpi-strip">
        <div class="kpi-cell">
          <div class="kpi-label">已配置额度源</div>
          <div class="kpi-value">
            {kpiMetrics.healthyCount}
            {kpiMetrics.errorCount > 0 && (
              <span class="kpi-unit mono">/ {kpiMetrics.totalCount}</span>
            )}
          </div>
          <div
            class={
              kpiMetrics.errorCount > 0
                ? 'kpi-sub warn'
                : kpiMetrics.totalCount > 0
                  ? 'kpi-sub ok'
                  : 'kpi-sub'
            }
          >
            {kpiMetrics.totalCount === 0
              ? '暂无已配置额度源'
              : kpiMetrics.errorCount > 0
                ? `${kpiMetrics.healthyCount} 正常 · ${kpiMetrics.errorCount} 异常`
                : '全部运行正常'}
          </div>
        </div>

        <div class="kpi-cell">
          <div class="kpi-label">最紧缺窗口</div>
          <div class={tightestTone ? `kpi-value tone-${tightestTone}` : 'kpi-value'}>
            {kpiMetrics.tightest
              ? `${formatQuotaPct(kpiMetrics.tightest.window.remaining_pct)}%`
              : '—'}
          </div>
          <div
            class="kpi-sub"
            title={
              kpiMetrics.tightest
                ? `${kpiMetrics.tightest.card.name} · ${kpiMetrics.tightest.window.label || kpiMetrics.tightest.window.name}`
                : undefined
            }
          >
            {kpiMetrics.tightest
              ? `${kpiMetrics.tightest.card.name} · ${kpiMetrics.tightest.window.label || kpiMetrics.tightest.window.name}`
              : '暂无活跃窗口'}
          </div>
        </div>

        <div class="kpi-cell">
          <div class="kpi-label">最早重置</div>
          <div
            class="kpi-value"
            title={soonestResetInfo?.fullTitle || undefined}
          >
            {soonestCountdown ? soonestCountdown.compact : '—'}
          </div>
          <div
            class="kpi-sub"
            title={
              kpiMetrics.soonest
                ? `${kpiMetrics.soonest.card.name} · ${kpiMetrics.soonest.window.label || kpiMetrics.soonest.window.name}`
                : undefined
            }
          >
            {kpiMetrics.soonest
              ? `${kpiMetrics.soonest.card.name} · ${kpiMetrics.soonest.window.label || kpiMetrics.soonest.window.name}`
              : '暂无倒计时'}
          </div>
        </div>

        <div class="kpi-cell">
          <div class="kpi-label">可用余额项</div>
          <div class="kpi-value">
            {kpiMetrics.balanceCards.length === 1
              ? kpiMetrics.balanceCards[0].balance
              : kpiMetrics.balanceCards.length}
            {kpiMetrics.balanceCards.length > 1 && (
              <span class="kpi-unit">项</span>
            )}
          </div>
          <div class="kpi-sub mono" title={balancePreview || undefined}>
            {kpiMetrics.balanceCards.length === 0
              ? '暂无余额上报'
              : kpiMetrics.balanceCards.length === 1
                ? kpiMetrics.balanceCards[0].name
                : balancePreview}
          </div>
        </div>
      </div>

      {/* Main Content: Loading / Empty / Responsive 2-Column Card Grid */}
      {loading && !data ? (
        <div class="empty-state-art">
          <RefreshIcon size={20} class="spin" />
          <div class="empty-state-desc">正在读取已配置供应商额度…</div>
        </div>
      ) : cards.length === 0 ? (
        <div class="empty-state-art quotas-empty-state">
          <PicaLogo size={38} />
          <h3 class="empty-state-title">当前已配置供应商暂无额度信息</h3>
          <div class="quotas-empty-sources">
            {EMPTY_DISCOVERABLE_SOURCES.map((src) => (
              <span key={src} class="tag-pill">
                {src}
              </span>
            ))}
          </div>
          <button
            type="button"
            class="btn btn-primary btn-sm"
            disabled={refreshingAll}
            onClick={() => void handleRefreshAll(false)}
          >
            <RefreshIcon size={13} class={refreshingAll ? 'spin' : ''} />
            <span>刷新额度</span>
          </button>
        </div>
      ) : filteredCards.length === 0 ? (
        <div class="empty-state quotas-filter-empty">
          <span>当前分类下暂无额度项</span>
          <button
            type="button"
            class="btn btn-ghost btn-xs"
            onClick={() => setCategory('all')}
          >
            查看全部
          </button>
        </div>
      ) : (
        <div class="quotas-grid">
          {filteredCards.map((card) => {
            const isCardRefreshing = refreshingCardIds.has(card.id);
            const hasBalance = Boolean(card.balance && card.balance.trim());
            const hasWindows = (card.windows || []).length > 0;
            const hasData = hasBalance || hasWindows;
            const windowGroups = hasWindows ? groupQuotaWindows(card.windows) : [];
            const kindText = KIND_LABELS[card.kind] || card.kind;

            return (
              <article
                key={card.id}
                class={
                  card.error && !hasData
                    ? 'quota-card qc-card is-error'
                    : card.stale
                      ? 'quota-card qc-card is-stale'
                      : 'quota-card qc-card'
                }
              >
                {/* Card Header */}
                <div class="qc-head">
                  <div class="qc-identity">
                    <ProviderBrandIcon
                      id={card.provider_id || card.source}
                      name={card.name}
                      size={28}
                    />
                    <div class="qc-title-block">
                      <div class="qc-title-row">
                        <h3 class="qc-name" title={card.name}>
                          {card.name}
                        </h3>
                        {card.plan && (
                          <span class="qc-plan-pill" title={card.plan}>
                            {card.plan}
                          </span>
                        )}
                        <span class="qc-kind-tag">{kindText}</span>
                      </div>
                    </div>
                  </div>

                  <div class="qc-head-right">
                    {card.account && (
                      <span
                        class="qc-account mono privacy-sensitive"
                        title={card.account}
                      >
                        {card.account}
                      </span>
                    )}
                    <button
                      type="button"
                      class="icon-btn qc-refresh-btn"
                      title={`刷新 ${card.name}`}
                      aria-label={`刷新 ${card.name}`}
                      disabled={isCardRefreshing || refreshingAll}
                      onClick={() => void handleRefreshCard(card)}
                    >
                      <RefreshIcon
                        size={13}
                        class={isCardRefreshing ? 'spin' : ''}
                      />
                    </button>
                  </div>
                </div>

                {/* Balance Hero Section */}
                {hasBalance && (
                  <div class="qc-balance-hero">
                    <div class="qc-balance-val mono tabular">{card.balance}</div>
                    {card.balance_parts && card.balance_parts.length > 0 && (
                      <div class="qc-balance-parts">
                        {card.balance_parts.map((part, idx) => (
                          <span key={`${part.label}-${idx}`} class="qc-balance-part">
                            <span class="qc-bp-label">{part.label}</span>
                            <span class="qc-bp-amt mono tabular">{part.amount}</span>
                          </span>
                        ))}
                      </div>
                    )}
                  </div>
                )}

                {/* Quota Windows (grouped by pool if present) */}
                {windowGroups.length > 0 && (
                  <div class="qc-windows">
                    {windowGroups.map((grp, gIdx) => (
                      <div
                        key={grp.pool || `default-${gIdx}`}
                        class="qc-window-group"
                      >
                        {grp.pool && (
                          <div class="qc-pool-header">{grp.pool}</div>
                        )}
                        {grp.windows.map((w, wIdx) => {
                          const remPct = clampPct(w.remaining_pct);
                          const tone = quotaRemainingTone(remPct);
                          const amountText = formatQuotaAmount(w);
                          const pace = computeWindowPaceRemainingPct(
                            w.window_secs,
                            w.resets_at,
                            nowMs
                          );
                          const resetInfo = formatResetCountdown(w.resets_at, nowMs);

                          return (
                            <div
                              key={`${w.name}-${wIdx}`}
                              class={w.aside ? 'qc-window is-aside' : 'qc-window'}
                            >
                              <div class="qc-win-top">
                                <div class="qc-win-label-wrap">
                                  <span
                                    class="qc-win-label"
                                    title={w.label || w.name}
                                  >
                                    {w.label || w.name}
                                  </span>
                                  {w.aside && (
                                    <span class="qc-aside-pill">附加</span>
                                  )}
                                </div>
                                <div class="qc-win-stats">
                                  {amountText && (
                                    <span
                                      class="qc-win-amount mono tabular"
                                      title={amountText}
                                    >
                                      {amountText}
                                    </span>
                                  )}
                                  <span
                                    class={`qc-win-pct mono tabular tone-${tone}`}
                                  >
                                    剩余 {formatQuotaPct(remPct)}%
                                  </span>
                                </div>
                              </div>

                              <div class="qc-meter-track">
                                <div class="qc-meter-bar">
                                  <div
                                    class={`qc-meter-fill tone-${tone}`}
                                    style={{ width: `${remPct}%` }}
                                  />
                                </div>
                                {pace && (
                                  <span
                                    class="qc-pace-marker"
                                    style={{ left: `${pace.remainingPacePct}%` }}
                                    title={`时间进度参考线：窗口已过 ${Math.round(pace.elapsedPct)}%`}
                                    aria-label={`时间进度参考线：窗口已过 ${Math.round(pace.elapsedPct)}%`}
                                  />
                                )}
                              </div>

                              <div class="qc-win-sub">
                                <span
                                  class={
                                    resetInfo.expired
                                      ? 'qc-reset-text is-expired'
                                      : 'qc-reset-text'
                                  }
                                  title={resetInfo.fullTitle || undefined}
                                >
                                  {resetInfo.text}
                                </span>
                                <span class="qc-used-hint mono tabular">
                                  已用 {formatQuotaPct(w.used_pct)}%
                                </span>
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    ))}
                  </div>
                )}

                {/* Error Banner */}
                {card.error && (
                  <div
                    class={
                      hasData
                        ? 'qc-error-banner is-warn'
                        : 'qc-error-banner is-danger'
                    }
                  >
                    {card.error}
                  </div>
                )}

                {/* Card Footer */}
                <div class="qc-foot">
                  <div class="qc-foot-left">
                    <span class="mono">
                      {card.updated_at
                        ? `更新于 ${formatRelativeTime(card.updated_at)}`
                        : '暂无更新时间'}
                    </span>
                    {card.stale && (
                      <span class="qc-stale-badge">缓存快照</span>
                    )}
                  </div>
                  {card.subscription_until && (
                    <span class="qc-foot-right mono">
                      订阅到期 {formatSubscriptionDate(card.subscription_until)}
                    </span>
                  )}
                </div>
              </article>
            );
          })}
        </div>
      )}
    </div>
  );
}
