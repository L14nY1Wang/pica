import type { QuotaWindowApiValue, QuotaWindowCard } from '../types.ts';
import {
  formatCostValue,
  formatFullLocalDateTime,
  formatNumber,
  formatTokens,
} from './format.ts';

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

export type QuotaPaceKind = 'ahead' | 'steady' | 'tail';
export type QuotaPaceTone = 'ok' | 'warn' | 'danger' | 'tail';

export interface QuotaPaceSummary {
  kind: QuotaPaceKind;
  tone: QuotaPaceTone;
  remainingPacePct: number;
  deltaPct: number;
  elapsedPct: number;
  label: string;
  shortLabel: string;
}

export function classifyQuotaPace(
  remainingPct: number,
  windowSecs: number | undefined | null,
  resetsAt: string | undefined | null,
  nowMs: number = Date.now()
): QuotaPaceSummary | null {
  const pace = computeWindowPaceRemainingPct(windowSecs, resetsAt, nowMs);
  if (!pace) return null;
  const rem = clampPct(remainingPct);
  const deltaPct = pace.remainingPacePct - rem;
  if (pace.elapsedPct >= 95) {
    return {
      kind: 'tail',
      tone: 'tail',
      remainingPacePct: pace.remainingPacePct,
      deltaPct,
      elapsedPct: pace.elapsedPct,
      label: '末段释放',
      shortLabel: '末段释放',
    };
  }
  if (deltaPct > 2) {
    const deltaRounded = Math.round(deltaPct);
    return {
      kind: 'ahead',
      tone: deltaPct > 15 ? 'danger' : 'warn',
      remainingPacePct: pace.remainingPacePct,
      deltaPct,
      elapsedPct: pace.elapsedPct,
      label: `节奏超前 +${deltaRounded}%`,
      shortLabel: `超前 +${deltaRounded}%`,
    };
  }
  return {
    kind: 'steady',
    tone: 'ok',
    remainingPacePct: pace.remainingPacePct,
    deltaPct,
    elapsedPct: pace.elapsedPct,
    label: '节拍稳健',
    shortLabel: '节拍稳健',
  };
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

// ---------- Full-Window Standard API Price Valuation ----------

export interface QuotaWindowApiPriceSummary {
  primaryText: string;
  secondaryCurrencyText: string;
  remainingText: string;
  metaText: string;
  shortBadge: string;
  memberBadge: string;
  isPeerEstimate: boolean;
  title: string;
}

function formatApiPriceAmount(usd: number, currency: 'USD' | 'CNY'): string {
  if (!Number.isFinite(usd) || usd <= 0) {
    return currency === 'CNY' ? '¥0.00' : '$0.00';
  }
  return formatCostValue(usd, currency);
}

/**
 * Formats a backend-computed standard-API window valuation (`QuotaWindowApiValue`)
 * into concise primary/secondary currency strings and transparent tooltip copy.
 */
export function formatWindowApiPriceEstimate(
  val: QuotaWindowApiValue | undefined | null,
  currency: 'USD' | 'CNY' = 'USD'
): QuotaWindowApiPriceSummary | null {
  if (!val || !Number.isFinite(val.full_window_usd) || val.full_window_usd <= 0) {
    return null;
  }
  const otherCurrency: 'USD' | 'CNY' = currency === 'USD' ? 'CNY' : 'USD';
  const fullPrimary = formatApiPriceAmount(val.full_window_usd, currency);
  const fullOther = formatApiPriceAmount(val.full_window_usd, otherCurrency);
  const remPrimary = formatApiPriceAmount(Math.max(0, val.remaining_usd), currency);
  const usedPrimary = formatApiPriceAmount(Math.max(0, val.observed_used_usd), currency);

  const fullUsd = formatApiPriceAmount(val.full_window_usd, 'USD');
  const fullCny = formatApiPriceAmount(val.full_window_usd, 'CNY');
  const remUsd = formatApiPriceAmount(Math.max(0, val.remaining_usd), 'USD');
  const remCny = formatApiPriceAmount(Math.max(0, val.remaining_usd), 'CNY');
  const usedUsd = formatApiPriceAmount(Math.max(0, val.observed_used_usd), 'USD');
  const usedCny = formatApiPriceAmount(Math.max(0, val.observed_used_usd), 'CNY');

  const isPeerEstimate = val.basis === 'plugin_peer';
  const modelHint = val.top_model ? `（主力模型 ${val.top_model}）` : '';

  const metaText = isPeerEstimate
    ? val.basis_provider
      ? `参考 ${val.basis_provider} 费率`
      : '参考同插件费率'
    : val.observed_used_usd > 0
      ? `已耗 ${usedPrimary} · ${val.sample_requests} 次样本`
      : `${val.sample_requests} 次样本`;

  const title = isPeerEstimate
    ? `参考同插件${val.basis_provider ? `「${val.basis_provider}」` : ''}的实测单位积分 API 费率（${val.sample_requests} 次调用${modelHint}）：整窗约值 ${fullUsd}（${fullCny}），剩余额度约值 ${remUsd}（${remCny}）。`
    : `按模型标准 API 价格预估整窗价值：本窗口经 Pica 转发 ${val.sample_requests} 次调用${modelHint}，按标准 API 价折合 ${usedUsd}（${usedCny}），结合当前窗口消耗比例折算：整窗约值 ${fullUsd}（${fullCny}），剩余额度约值 ${remUsd}（${remCny}）。若窗口内有部分额度在 Pica 外消耗，实际整窗价值将高于此估值。`;

  return {
    primaryText: `≈ ${fullPrimary}`,
    secondaryCurrencyText: fullOther,
    remainingText: `余值 ${remPrimary}`,
    metaText,
    shortBadge: `整窗 ≈ ${fullPrimary}`,
    memberBadge: `≈ ${fullPrimary}`,
    isPeerEstimate,
    title,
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
