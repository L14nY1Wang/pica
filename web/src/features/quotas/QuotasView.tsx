import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import { useMountedRef } from '../../lib/hooks';
import type { QuotaCard, QuotaCardsResponse } from '../../lib/types';
import { CNY_RATE, formatRelativeTime } from '../../lib/utils/index.ts';
import { EmptyState } from '../../ui/EmptyState';
import { RefreshIcon } from '../../ui/icons';
import { QuotaCardItem } from './QuotaCardItem';
import { QuotaKpiStrip } from './QuotaKpiStrip';
import styles from './quotas.module.css';

export interface QuotasViewProps {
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
  const [currency, setCurrency] = useState<'USD' | 'CNY'>('USD');
  const [nowMs, setNowMs] = useState<number>(() => Date.now());

  const mountedRef = useMountedRef();
  const prevRefreshSignalRef = useRef<number>(refreshSignal);
  const bgPollCountRef = useRef<number>(0);

  // Keep relative timestamps and live reset countdowns ticking smoothly
  useEffect(() => {
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 30_000);
    return () => window.clearInterval(timer);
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
    [onNotify, onRefreshingChange, mountedRef]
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
    [refreshingAll, onNotify, onRefreshingChange, mountedRef]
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
    [refreshingAll, refreshingCardIds, onNotify, mountedRef]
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

  return (
    <div class="page-stack">
      {/* Page Header */}
      <div class="page-head">
        <div class={styles.quotasHeadLeft}>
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
      <div class={styles.quotasFilterBar}>
        <div
          class={`seg-group ${styles.quotasFilterGroup}`}
          role="tablist"
          aria-label="额度分类筛选"
        >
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
                {count > 0 && (
                  <span class={`${styles.quotasTabCount} mono`}>{count}</span>
                )}
              </button>
            );
          })}
        </div>

        <div class="seg-group" role="group" aria-label="估值币种">
          <button
            type="button"
            class={currency === 'USD' ? 'seg-btn active' : 'seg-btn'}
            onClick={() => setCurrency('USD')}
          >
            USD
          </button>
          <button
            type="button"
            class={currency === 'CNY' ? 'seg-btn active' : 'seg-btn'}
            title={`CNY · 1 USD ≈ ${CNY_RATE} CNY`}
            onClick={() => setCurrency('CNY')}
          >
            CNY
          </button>
        </div>
      </div>

      <QuotaKpiStrip cards={cards} nowMs={nowMs} />

      {/* Main Content: Loading / Empty / Responsive 2-Column Card Grid */}
      {loading && !data ? (
        <div class="empty-state-art">
          <RefreshIcon size={20} class="spin" />
          <div class="empty-state-desc">正在读取已配置供应商额度…</div>
        </div>
      ) : cards.length === 0 ? (
        <EmptyState
          title="尚未检测到供应商额度信息"
          description="配置支持额度上报的供应商或配额插件后，即可在此统一追踪剩余余量、窗口重置倒计时与消耗节奏。"
          emblemSize={38}
          class={styles.quotasEmptyState}
          action={
            <div class={styles.quotasEmptyActions}>
              <button
                type="button"
                class="btn btn-primary btn-sm"
                disabled={refreshingAll}
                onClick={() => void handleRefreshAll(false)}
              >
                <RefreshIcon size={13} class={refreshingAll ? 'spin' : ''} />
                <span>刷新额度</span>
              </button>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                onClick={() => {
                  window.location.hash = '#/providers';
                }}
              >
                配置供应商
              </button>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                onClick={() => {
                  window.location.hash = '#/plugins';
                }}
              >
                管理插件
              </button>
            </div>
          }
        >
          <div class={styles.quotasEmptySources}>
            {EMPTY_DISCOVERABLE_SOURCES.map((src) => (
              <span key={src} class="tag-pill">
                {src}
              </span>
            ))}
          </div>
        </EmptyState>
      ) : filteredCards.length === 0 ? (
        <div class={`empty-state ${styles.quotasFilterEmpty}`}>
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
        <div class={styles.quotasGrid}>
          {filteredCards.map((card) => (
            <QuotaCardItem
              key={card.id}
              card={card}
              nowMs={nowMs}
              currency={currency}
              isCardRefreshing={refreshingCardIds.has(card.id)}
              refreshingAll={refreshingAll}
              onRefreshCard={(c) => void handleRefreshCard(c)}
            />
          ))}
        </div>
      )}
    </div>
  );
}
