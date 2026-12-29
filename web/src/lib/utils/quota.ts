import type { QuotaWindowCard } from '../types.ts';
import { formatFullLocalDateTime, formatNumber, formatTokens } from './format.ts';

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

export function formatQuotaAmount(
  w: Pick<QuotaWindowCard, 'display' | 'amount_used' | 'amount_limit' | 'unit'>
): string | null {
  if (w.display && w.display.trim()) return w.display.trim();
  const unit = (w.unit || '').trim();
  if (w.amount_used != null && w.amount_limit != null) {
    if (unit === 'USD' || unit === '$') {
      return `$${formatCompactAmountValue(w.amount_used)} / $${formatCompactAmountValue(w.amount_limit)}`;
    }
    if (unit === 'CNY' || unit === '¥') {
      return `¥${formatCompactAmountValue(w.amount_used)} / ¥${formatCompactAmountValue(w.amount_limit)}`;
    }
    if (w.amount_limit >= 10_000) {
      return `${formatTokens(w.amount_used)} / ${formatTokens(w.amount_limit)}${unit ? ` ${unit}` : ''}`;
    }
    return `${formatCompactAmountValue(w.amount_used)} / ${formatCompactAmountValue(w.amount_limit)}${unit ? ` ${unit}` : ''}`;
  }
  if (w.amount_used != null) {
    if (unit === 'USD' || unit === '$') return `$${formatCompactAmountValue(w.amount_used)}`;
    if (unit === 'CNY' || unit === '¥') return `¥${formatCompactAmountValue(w.amount_used)}`;
    return `${formatCompactAmountValue(w.amount_used)}${unit ? ` ${unit}` : ''}`;
  }
  return null;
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
