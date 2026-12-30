import { useEffect, useMemo, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type { QuotaCard, QuotaWindowCard } from '../../lib/types';
import {
  type QuotaPaceSummary,
  clampPct,
  classifyQuotaPace,
} from '../../lib/utils/index.ts';

export interface TightestQuotaSnapshot {
  card: QuotaCard;
  window: QuotaWindowCard;
  remainingPct: number;
  pace: QuotaPaceSummary | null;
}

export interface UsageQuotasState {
  cards: QuotaCard[];
  tightest: TightestQuotaSnapshot | null;
  balanceCard: QuotaCard | null;
  loaded: boolean;
}

export function useUsageQuotas(refreshSignal = 0): UsageQuotasState {
  const [cards, setCards] = useState<QuotaCard[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [nowMs, setNowMs] = useState<number>(() => Date.now());

  useEffect(() => {
    if (cards.length === 0) return;
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 30_000);
    return () => window.clearInterval(timer);
  }, [cards.length]);

  useEffect(() => {
    const ac = new AbortController();
    api
      .quotaCards(ac.signal)
      .then((res) => {
        if (ac.signal.aborted) return;
        setCards(res.cards || []);
        setNowMs(Date.now());
        setLoaded(true);
      })
      .catch((err) => {
        if (ac.signal.aborted || isAbortError(err)) return;
        // Non-blocking silent fallback on Usage page
        setLoaded(true);
      });
    return () => ac.abort();
  }, [refreshSignal]);

  return useMemo(() => {
    let best: { card: QuotaCard; window: QuotaWindowCard; remainingPct: number } | null =
      null;
    let firstBalance: QuotaCard | null = null;

    for (const card of cards) {
      if (!firstBalance && card.balance && card.balance.trim()) {
        firstBalance = card;
      }
      for (const w of card.windows || []) {
        if (w.aside || !Number.isFinite(w.remaining_pct)) continue;
        const rem = clampPct(w.remaining_pct);
        if (!best || rem < best.remainingPct) {
          best = { card, window: w, remainingPct: rem };
        }
      }
    }

    const tightest: TightestQuotaSnapshot | null = best
      ? {
          card: best.card,
          window: best.window,
          remainingPct: best.remainingPct,
          pace: classifyQuotaPace(
            best.remainingPct,
            best.window.window_secs,
            best.window.resets_at,
            nowMs
          ),
        }
      : null;

    return {
      cards,
      tightest,
      balanceCard: firstBalance,
      loaded,
    };
  }, [cards, loaded, nowMs]);
}
