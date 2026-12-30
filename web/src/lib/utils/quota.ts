import type { QuotaWindowCard } from '../types.ts';
import { formatFullLocalDateTime, formatNumber, formatTokens } from './format.ts';

export const MULTI_ACCOUNT_POOL_LABEL = '分账号明细';
export const MULTI_KEY_POOL_LABEL = '分 Key 明细';

export function isMemberBreakdownPool(pool: string | undefined | null): boolean {
  const trimmed = (pool || '').trim();
  return trimmed === MULTI_ACCOUNT_POOL_LABEL || trimmed === MULTI_KEY_POOL_LABEL;
}

/**
 * Semantic quota tone aligned with design spec:
 * emerald > 40%, amber 15-40%, coral < 15%.
 */
export function quotaTone(pct: number): 'ok' | 'warn' | 'danger' {
  if (!Number.isFinite(pct) || pct < 15) return 'danger';
  if (pct <= 40) return 'warn';
  return 'ok';
}

export function clampPct(pct: number): number {
  if (!Number.isFinite(pct)) return 0;
  return Math.max(0, Math.min(100, pct));
}

// ---------- Quota Pace-Tick Helpers ----------

export function quotaWindowDurationSecs(windowName: string): number | null {
  const w = (windowName || '').trim().toLowerCase();
  if (!w) return null;
  if (w === 'daily' || w === 'day' || w === '24h' || w === '1d') return 86_400;
  if (w === 'weekly' || w === 'week' || w === '7d') return 7 * 86_400;
  if (w === 'monthly' || w === 'month' || w === '30d') return 30 * 86_400;
  if (w === '5h' || w.includes('5h') || w.includes('5-hour') || w.includes('5小时')) {
    return 5 * 3_600;
  }
  const hm = w.match(/^(\d+(?:\.\d+)?)\s*h/);
  if (hm) return Number(hm[1]) * 3_600;
  const dm = w.match(/^(\d+(?:\.\d+)?)\s*d/);
  if (dm) return Number(dm[1]) * 86_400;
  const mm = w.match(/^(\d+(?:\.\d+)?)\s*m/);
  if (mm) return Number(mm[1]) * 60;
  return null;
}

/**
 * Computes the expected linear remaining percentage at `now` for a rolling quota window:
 * `remaining_time / total_window_duration * 100`.
 */
export function computeQuotaPacePct(
  windowName: string,
  resetsAt: string | undefined | null
): number | null {
  if (!resetsAt) return null;
  const dur = quotaWindowDurationSecs(windowName);
  if (!dur) return null;
  const t = Date.parse(resetsAt);
  if (!Number.isFinite(t)) return null;
  const remainingSec = Math.max(0, (t - Date.now()) / 1000);
  return clampPct((remainingSec / dur) * 100);
}

// ---------- Quota Card Helpers ----------

/**
 * Quota card remaining-percentage tone:
 * emerald >= 30%, amber 10%–30%, crimson < 10%.
 */
export function quotaRemainingTone(remainingPct: number): 'ok' | 'warn' | 'danger' {
  if (!Number.isFinite(remainingPct)) return 'danger';
  if (remainingPct < 10) return 'danger';
  if (remainingPct < 30) return 'warn';
  return 'ok';
}

export function formatQuotaPct(pct: number): string {
  const clamped = clampPct(pct);
  const rounded = Math.round(clamped);
  if (Math.abs(clamped - rounded) < 0.05) return String(rounded);
  return clamped.toFixed(1);
}

/**
 * Computes pace marker position on a remaining-% progress bar (`100 - elapsed_pct`)
 * when both `window_secs` and `resets_at` are available.
 */
export function computeWindowPaceRemainingPct(
  windowSecs: number | undefined | null,
  resetsAt: string | undefined | null,
  nowMs: number = Date.now()
): { remainingPacePct: number; elapsedPct: number } | null {
  if (!windowSecs || !Number.isFinite(windowSecs) || windowSecs <= 0) return null;
  if (!resetsAt) return null;
  const targetMs = Date.parse(resetsAt);
  if (!Number.isFinite(targetMs)) return null;
  const remainingSec = (targetMs - nowMs) / 1000;
  if (remainingSec <= 0) return null;
  const remainingRatio = Math.max(0, Math.min(1, remainingSec / windowSecs));
  const elapsedPct = clampPct((1 - remainingRatio) * 100);
  const remainingPacePct = clampPct(100 - elapsedPct);
  return { remainingPacePct, elapsedPct };
}

export function formatResetCountdown(
  resetsAt: string | undefined | null,
  nowMs: number = Date.now()
): {
  text: string;
  fullTitle: string | null;
  expired: boolean;
  remainingSec: number | null;
} {
  if (!resetsAt) {
    return { text: '未开始计时', fullTitle: null, expired: false, remainingSec: null };
  }
  const targetMs = Date.parse(resetsAt);
  if (!Number.isFinite(targetMs)) {
    return { text: resetsAt, fullTitle: resetsAt, expired: false, remainingSec: null };
  }
  const fullTitle = formatFullLocalDateTime(resetsAt);
  const diffSec = Math.floor((targetMs - nowMs) / 1000);
  if (diffSec <= 0) {
    return { text: '已重置', fullTitle, expired: true, remainingSec: 0 };
  }
  if (diffSec < 60) {
    return { text: `${diffSec} 秒后重置`, fullTitle, expired: false, remainingSec: diffSec };
  }
  if (diffSec < 3600) {
    const mins = Math.floor(diffSec / 60);
    return { text: `${mins} 分钟后重置`, fullTitle, expired: false, remainingSec: diffSec };
  }
  if (diffSec < 86400) {
    const hrs = Math.floor(diffSec / 3600);
    const mins = Math.floor((diffSec % 3600) / 60);
    const text = mins > 0 ? `${hrs} 小时 ${mins} 分钟后重置` : `${hrs} 小时后重置`;
    return { text, fullTitle, expired: false, remainingSec: diffSec };
  }

  const nowDate = new Date(nowMs);
  const targetDate = new Date(targetMs);
  const tomorrow = new Date(nowDate.getFullYear(), nowDate.getMonth(), nowDate.getDate() + 1);
  const pad = (x: number) => String(x).padStart(2, '0');
  const hhmm = `${pad(targetDate.getHours())}:${pad(targetDate.getMinutes())}`;

  if (
    targetDate.getFullYear() === tomorrow.getFullYear() &&
    targetDate.getMonth() === tomorrow.getMonth() &&
    targetDate.getDate() === tomorrow.getDate()
  ) {
    return { text: `明天 ${hhmm} 重置`, fullTitle, expired: false, remainingSec: diffSec };
  }

  const days = Math.floor(diffSec / 86400);
  const remHours = Math.floor((diffSec % 86400) / 3600);
  if (days < 7) {
    const text = remHours > 0 ? `${days} 天 ${remHours} 小时后重置` : `${days} 天后重置`;
    return { text, fullTitle, expired: false, remainingSec: diffSec };
  }

  return {
    text: `${targetDate.getMonth() + 1}月${targetDate.getDate()}日 ${hhmm} 重置`,
    fullTitle,
    expired: false,
    remainingSec: diffSec,
  };
}

function formatCompactAmountValue(v: number): string {
  if (!Number.isFinite(v)) return '0';
  if (Math.abs(v - Math.round(v)) < 0.005) return formatNumber(Math.round(v));
  return Number(v.toFixed(2)).toString();
}

function formatScaledAmount(v: number, scaleRef: number, unit: string): string {
  const safe = Number.isFinite(v) ? Math.max(0, v) : 0;
  if (unit === 'USD' || unit === '$') return `$${formatCompactAmountValue(safe)}`;
  if (unit === 'CNY' || unit === '¥') return `¥${formatCompactAmountValue(safe)}`;
  if (scaleRef >= 10_000) return formatTokens(safe);
  return formatCompactAmountValue(safe);
}

function unitSuffix(unit: string): string {
  if (!unit || unit === 'USD' || unit === '$' || unit === 'CNY' || unit === '¥') {
    return '';
  }
  return ` ${unit}`;
}

export function formatQuotaAmount(
  w: Pick<QuotaWindowCard, 'display' | 'amount_used' | 'amount_limit' | 'unit'>
): string | null {
  if (w.display && w.display.trim()) return w.display.trim();
  const unit = (w.unit || '').trim();
  if (w.amount_used != null && w.amount_limit != null) {
    const usedStr = formatScaledAmount(w.amount_used, w.amount_limit, unit);
    const limitStr = formatScaledAmount(w.amount_limit, w.amount_limit, unit);
    return `${usedStr} / ${limitStr}${unitSuffix(unit)}`;
  }
  if (w.amount_used != null) {
    const usedStr = formatScaledAmount(w.amount_used, w.amount_used, unit);
    return `${usedStr}${unitSuffix(unit)}`;
  }
  return null;
}

export function formatQuotaRemainingAmount(
  w: Pick<QuotaWindowCard, 'amount_used' | 'amount_limit' | 'unit'>
): string | null {
  if (
    w.amount_used == null ||
    w.amount_limit == null ||
    !Number.isFinite(w.amount_used) ||
    !Number.isFinite(w.amount_limit) ||
    w.amount_limit <= 0
  ) {
    return null;
  }
  const unit = (w.unit || '').trim();
  const remaining = Math.max(0, w.amount_limit - w.amount_used);
  const remStr = formatScaledAmount(remaining, w.amount_limit, unit);
  const limStr = formatScaledAmount(w.amount_limit, w.amount_limit, unit);
  return `余 ${remStr} / ${limStr}${unitSuffix(unit)}`;
}

// ---------- Full-Window Quota Forecast ----------

export type QuotaForecastStatus =
  | 'exhausted'
  | 'idle'
  | 'warming'
  | 'safe'
  | 'tight'
  | 'overrun';

export interface QuotaWindowForecast {
  status: QuotaForecastStatus;
  tone: 'ok' | 'warn' | 'danger' | 'muted';
  elapsedPct: number;
  remainingSec: number;
  elapsedSec: number;
  projectedUsedPct: number;
  projectedRemainingPct: number;
  projectedUsedAmount: number | null;
  projectedRemainingAmount: number | null;
  secsUntilExhaust: number | null;
  headline: string;
  detail: string;
  shortBadge: string;
  title: string;
}

function formatForecastDuration(secs: number): string {
  if (!Number.isFinite(secs) || secs <= 0) return '<1 分钟';
  if (secs < 60) return '<1 分钟';
  if (secs < 3600) {
    return `${Math.max(1, Math.round(secs / 60))} 分钟`;
  }
  if (secs < 86_400) {
    const hrs = Math.floor(secs / 3600);
    const mins = Math.floor((secs % 3600) / 60);
    return mins > 0 ? `${hrs} 小时 ${mins} 分钟` : `${hrs} 小时`;
  }
  const days = Math.floor(secs / 86_400);
  const remHrs = Math.floor((secs % 86_400) / 3600);
  return remHrs > 0 ? `${days} 天 ${remHrs} 小时` : `${days} 天`;
}

/**
 * Projects end-of-window quota consumption and surplus (or time-to-exhaustion)
 * linearly from elapsed window fraction and current consumption.
 */
export function computeWindowQuotaForecast(
  w: Pick<
    QuotaWindowCard,
    'used_pct' | 'remaining_pct' | 'window_secs' | 'resets_at' | 'amount_used' | 'amount_limit' | 'unit'
  >,
  nowMs: number = Date.now()
): QuotaWindowForecast | null {
  if (!w.window_secs || !Number.isFinite(w.window_secs) || w.window_secs <= 0) {
    return null;
  }
  if (!w.resets_at) return null;
  const targetMs = Date.parse(w.resets_at);
  if (!Number.isFinite(targetMs)) return null;

  const remainingSec = (targetMs - nowMs) / 1000;
  if (remainingSec <= 0) return null;

  const remainingRatio = Math.max(0, Math.min(1, remainingSec / w.window_secs));
  const elapsedRatio = Math.max(0, Math.min(1, 1 - remainingRatio));
  const elapsedSec = elapsedRatio * w.window_secs;
  const elapsedPct = clampPct(elapsedRatio * 100);

  const usedPct = clampPct(
    Number.isFinite(w.used_pct) ? w.used_pct : 100 - clampPct(w.remaining_pct)
  );
  const remPct = clampPct(100 - usedPct);

  const limit =
    w.amount_limit != null && Number.isFinite(w.amount_limit) && w.amount_limit > 0
      ? w.amount_limit
      : null;
  const unit = (w.unit || '').trim();
  const fmtAmt = (val: number) =>
    limit != null ? `${formatScaledAmount(val, limit, unit)}${unitSuffix(unit)}` : '';

  if (usedPct >= 99.95) {
    return {
      status: 'exhausted',
      tone: 'danger',
      elapsedPct,
      remainingSec,
      elapsedSec,
      projectedUsedPct: 100,
      projectedRemainingPct: 0,
      projectedUsedAmount: limit,
      projectedRemainingAmount: limit != null ? 0 : null,
      secsUntilExhaust: 0,
      headline: '本窗口已耗尽',
      detail: `${formatForecastDuration(remainingSec)}后重置恢复`,
      shortBadge: '已耗尽',
      title: `当前窗口额度已用尽，预计 ${formatForecastDuration(remainingSec)} 后重置。`,
    };
  }

  if (usedPct <= 0.01) {
    const surplusAmt = limit != null ? `（${fmtAmt(limit)}）` : '';
    return {
      status: 'idle',
      tone: 'ok',
      elapsedPct,
      remainingSec,
      elapsedSec,
      projectedUsedPct: 0,
      projectedRemainingPct: 100,
      projectedUsedAmount: limit != null ? 0 : null,
      projectedRemainingAmount: limit,
      secsUntilExhaust: null,
      headline: '整窗暂无消耗',
      detail: `预计结余 100%${surplusAmt}`,
      shortBadge: '预计结余 100%',
      title: `窗口已走过 ${formatQuotaPct(elapsedPct)}%，尚无额度消耗，按当前速率重置前预计结余 100%${surplusAmt}。`,
    };
  }

  if (elapsedPct < 3) {
    return {
      status: 'warming',
      tone: 'muted',
      elapsedPct,
      remainingSec,
      elapsedSec,
      projectedUsedPct: usedPct,
      projectedRemainingPct: remPct,
      projectedUsedAmount: limit != null ? (limit * usedPct) / 100 : null,
      projectedRemainingAmount: limit != null ? (limit * remPct) / 100 : null,
      secsUntilExhaust: null,
      headline: '窗口初期 · 采样中',
      detail: `已过 ${elapsedPct.toFixed(1)}%，稍后推算整窗用量`,
      shortBadge: '采样中',
      title: `当前窗口仅走过 ${elapsedPct.toFixed(1)}%，样本时间过短，避免线性放大误差。`,
    };
  }

  const projectedUsedPct = usedPct / elapsedRatio;
  if (projectedUsedPct <= 100) {
    const projectedRemainingPct = clampPct(100 - projectedUsedPct);
    const projectedUsedAmount = limit != null ? (limit * projectedUsedPct) / 100 : null;
    const projectedRemainingAmount =
      limit != null && projectedUsedAmount != null
        ? Math.max(0, limit - projectedUsedAmount)
        : null;
    const status: QuotaForecastStatus = projectedUsedPct >= 85 ? 'tight' : 'safe';
    const tone: 'ok' | 'warn' = status === 'tight' ? 'warn' : 'ok';
    const usedAmtText =
      projectedUsedAmount != null ? `（约 ${fmtAmt(projectedUsedAmount)}）` : '';
    const remAmtText =
      projectedRemainingAmount != null ? `（约 ${fmtAmt(projectedRemainingAmount)}）` : '';

    return {
      status,
      tone,
      elapsedPct,
      remainingSec,
      elapsedSec,
      projectedUsedPct,
      projectedRemainingPct,
      projectedUsedAmount,
      projectedRemainingAmount,
      secsUntilExhaust: null,
      headline: `预计整窗消耗 ${formatQuotaPct(projectedUsedPct)}%${usedAmtText}`,
      detail: `预计结余 ${formatQuotaPct(projectedRemainingPct)}%${remAmtText}`,
      shortBadge: `整窗预计用 ${formatQuotaPct(projectedUsedPct)}%`,
      title: `窗口已走过 ${formatQuotaPct(elapsedPct)}%（当前已用 ${formatQuotaPct(usedPct)}%），按当前平均速率线性推算：至重置时预计累计消耗 ${formatQuotaPct(projectedUsedPct)}%${usedAmtText}，结余 ${formatQuotaPct(projectedRemainingPct)}%${remAmtText}。`,
    };
  }

  // Overrun: current burn pace will exhaust the window before reset.
  const burnPctPerSec = usedPct / elapsedSec;
  const secsUntilExhaust = Math.max(1, remPct / burnPctPerSec);
  const projectedUsedAmount = limit != null ? (limit * projectedUsedPct) / 100 : null;
  const tone: 'warn' | 'danger' =
    projectedUsedPct >= 120 || secsUntilExhaust < 6 * 3600 ? 'danger' : 'warn';
  const durationText = formatForecastDuration(secsUntilExhaust);
  const demandAmtText =
    projectedUsedAmount != null ? `（约 ${fmtAmt(projectedUsedAmount)}）` : '';
  const demandPctInt = Math.round(projectedUsedPct);

  return {
    status: 'overrun',
    tone,
    elapsedPct,
    remainingSec,
    elapsedSec,
    projectedUsedPct,
    projectedRemainingPct: 0,
    projectedUsedAmount,
    projectedRemainingAmount: limit != null ? 0 : null,
    secsUntilExhaust,
    headline: `预计约 ${durationText} 后耗尽`,
    detail: `按当前速率整窗需 ${demandPctInt}%${demandAmtText}`,
    shortBadge: `约 ${durationText} 耗尽`,
    title: `消耗速率超过时间进度（窗口已走过 ${formatQuotaPct(elapsedPct)}%，已用 ${formatQuotaPct(usedPct)}%），按当前平均速率约 ${durationText} 后将耗尽本窗口，完整周期预计需求 ${demandPctInt}%${demandAmtText}。`,
  };
}

export function groupQuotaWindows(
  windows: QuotaWindowCard[]
): Array<{ pool: string | null; windows: QuotaWindowCard[] }> {
  if (windows.length === 0) return [];
  const hasAnyPool = windows.some((w) => Boolean(w.pool && w.pool.trim()));
  if (!hasAnyPool) return [{ pool: null, windows }];

  const groups: Array<{ pool: string | null; windows: QuotaWindowCard[] }> = [];
  const byPool = new Map<string, { pool: string | null; windows: QuotaWindowCard[] }>();

  for (const w of windows) {
    const rawPool = (w.pool || '').trim();
    const key = rawPool || '__none__';
    let bucket = byPool.get(key);
    if (!bucket) {
      bucket = { pool: rawPool || null, windows: [] };
      byPool.set(key, bucket);
      groups.push(bucket);
    }
    bucket.windows.push(w);
  }
  return groups;
}
