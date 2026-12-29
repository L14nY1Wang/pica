import { useEffect, useMemo, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type { QuotaCard, QuotaWindowCard } from '../../lib/types';
import { clampPct, computeWindowPaceRemainingPct } from '../../lib/utils/index.ts';

export type QuotaPaceKind = 'ahead' | 'steady' | 'tail';

export interface QuotaPaceSummary {
  kind: QuotaPaceKind;
  deltaPct: number;
  elapsedPct: number;
  label: string;
}

export function classifyQuotaPace(
  remainingPct: number,
  windowSecs: number | undefined | null,
  resetsAt: string | undefined | null,
  nowMs: number
): QuotaPaceSummary | null {
  const pace = computeWindowPaceRemainingPct(windowSecs, resetsAt, nowMs);
  if (!pace) return null;
  const rem = clampPct(remainingPct);
  const deltaPct = pace.remainingPacePct - rem;
  if (pace.elapsedPct >= 95) {
    return {
      kind: 'tail',
      deltaPct,
      elapsedPct: pace.elapsedPct,
      label: '末段释放',
    };
  }
  if (deltaPct > 2) {
    return {
      kind: 'ahead',
      deltaPct,
      elapsedPct: pace.elapsedPct,
      label: `节奏超前 +${Math.round(deltaPct)}%`,
    };
  }
  return {
    kind: 'steady',
    deltaPct,
    elapsedPct: pace.elapsedPct,
    label: '节拍稳健',
  };
}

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
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 30_000);
    return () => window.clearInterval(timer);
  }, []);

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
