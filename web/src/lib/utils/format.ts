import type { NavTab } from '../../ui/TopBar.tsx';
import type { SourceTotals } from '../types.ts';
import { CNY_RATE } from './constants.ts';

export function navigateToTab(tab: NavTab): void {
  if (typeof window === 'undefined') return;
  const targetHash = `#/${tab}`;
  if (window.location.hash !== targetHash) {
    window.location.hash = targetHash;
  }
}

export function formatNumber(n: number | undefined | null): string {
  if (n === undefined || n === null || !Number.isFinite(n)) return '0';
  return Math.round(n).toLocaleString('en-US');
}

export function formatTokens(n: number | undefined | null): string {
  if (n === undefined || n === null || !Number.isFinite(n) || n <= 0) return '0';
  if (n >= 1_000_000_000) return `${(n / 1_000_000_000).toFixed(2)}B`;
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return String(Math.round(n));
}

const STANDARD_TOKEN_SIZES: Record<number, string> = {
  1_048_576: '1M',
  1_047_576: '1M',
  262_144: '256K',
  131_072: '128K',
  65_536: '64K',
  32_768: '32K',
  16_384: '16K',
  8_192: '8K',
  4_096: '4K',
};

export function parseTokenSize(raw: string): number | null {
  const cleaned = (raw || '').trim().replace(/,/g, '');
  if (!cleaned) return null;
  const match = cleaned.match(/^(\d+(?:\.\d+)?)\s*([km])?$/i);
  if (!match) return null;
  const num = Number(match[1]);
  if (!Number.isFinite(num) || num <= 0) return null;
  const unit = match[2]?.toLowerCase();
  const mult = unit === 'm' ? 1_000_000 : unit === 'k' ? 1_000 : 1;
  const result = Math.round(num * mult);
  return Number.isFinite(result) && result > 0 ? result : null;
}

export function formatTokenSize(n?: number | null): string {
  if (!n || !Number.isFinite(n) || n <= 0) return '';
  const rounded = Math.round(n);
  if (rounded <= 0) return '';
  const exact = STANDARD_TOKEN_SIZES[rounded];
  if (exact) return exact;
  if (n >= 1_000_000) return `${+(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `${+(n / 1_000).toFixed(1)}K`;
  return String(rounded);
}

export function formatContextWindow(n: number | undefined | null): string {
  return formatTokenSize(n);
}

export function formatUsd(v: number | undefined | null): string {
  if (v === undefined || v === null || !Number.isFinite(v)) return '$0.00';
  if (v >= 1) return `$${v.toFixed(2)}`;
  if (v > 0 && v < 0.0001) return '<$0.0001';
  if (v === 0) return '$0.00';
  return `$${v.toFixed(4)}`;
}

export function formatTotalCost(usd: number, currency: 'USD' | 'CNY'): string {
  const safe = Number.isFinite(usd) ? usd : 0;
  if (currency === 'CNY') {
    return `¥${(safe * CNY_RATE).toFixed(2)}`;
  }
  return `$${safe.toFixed(2)}`;
}

export function formatCostValue(usd: number | undefined | null, currency: 'USD' | 'CNY'): string {
  const safe = usd != null && Number.isFinite(usd) ? usd : 0;
  const val = currency === 'CNY' ? safe * CNY_RATE : safe;
  const sym = currency === 'CNY' ? '¥' : '$';
  if (val === 0) return `${sym}0.00`;
  if (val > 0 && val < 0.0001) return `<${sym}0.0001`;
  if (val >= 1) return `${sym}${val.toFixed(2)}`;
  if (val >= 0.01) return `${sym}${val.toFixed(3)}`;
  return `${sym}${val.toFixed(4)}`;
}

export function formatPercent(v: number, digits = 0): string {
  if (!Number.isFinite(v)) return '0%';
  return `${v.toFixed(digits)}%`;
}

export function formatRelativeTime(iso: string | undefined | null): string {
  if (!iso) return '—';
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return iso;
  const diffSec = Math.floor((Date.now() - t) / 1000);
  if (diffSec < 5) return '刚刚';
  if (diffSec < 60) return `${diffSec} 秒前`;
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin} 分钟前`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr} 小时前`;
  const diffDay = Math.floor(diffHr / 24);
  if (diffDay < 30) return `${diffDay} 天前`;
  return formatDateShort(iso);
}

export function formatDateShort(iso: string | undefined | null): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${d.getMonth() + 1}-${pad(d.getDate())}`;
}

export function formatDateTime(iso: string | undefined | null): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${d.getMonth() + 1}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function formatClockTime(iso: string | undefined | null): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function fmtCount(n: number): string {
  return String(Math.max(0, Math.floor(n))).padStart(2, '0');
}

export function actionDotTone(action: string): 'ok' | 'warn' | 'danger' | 'muted' {
  if (action === 'redact') return 'ok';
  if (action === 'warn') return 'warn';
  if (action === 'block') return 'danger';
  return 'muted';
}

export function proxyResolvedLabel(resolved?: 'direct' | 'custom' | 'system'): string {
  if (resolved === 'direct') return '直连';
  if (resolved === 'custom') return '代理';
  if (resolved === 'system') return '系统代理';
  return '';
}

/**
 * Converts a `YYYY-MM-DD` local date string to local end-of-day (23:59:59) ISO timestamp.
 * Returns `null` if invalid or not a real calendar date.
 */
export function localDateEndOfDayIso(dateStr: string): string | null {
  const trimmed = (dateStr || '').trim();
  const m = trimmed.match(/^(\d{4})-(\d{2})-(\d{2})$/);
  if (!m) return null;
  const year = Number(m[1]);
  const month = Number(m[2]);
  const day = Number(m[3]);
  const d = new Date(year, month - 1, day, 23, 59, 59);
  if (
    Number.isNaN(d.getTime()) ||
    d.getFullYear() !== year ||
    d.getMonth() !== month - 1 ||
    d.getDate() !== day
  ) {
    return null;
  }
  return d.toISOString();
}

/**
 * Formats an ISO timestamp into a local `YYYY-MM-DD` string for `<input type="date">`.
 */
export function isoToLocalDateInput(iso: string | null | undefined): string {
  if (!iso) return '';
  const trimmed = iso.trim();
  if (/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) return trimmed;
  const d = new Date(trimmed);
  if (Number.isNaN(d.getTime())) return '';
  const yyyy = d.getFullYear();
  const mm = String(d.getMonth() + 1).padStart(2, '0');
  const dd = String(d.getDate()).padStart(2, '0');
  return `${yyyy}-${mm}-${dd}`;
}

export function addDaysDateStr(days: number, nowMs: number = Date.now()): string {
  const d = new Date(nowMs + days * 86_400_000);
  const yyyy = d.getFullYear();
  const mm = String(d.getMonth() + 1).padStart(2, '0');
  const dd = String(d.getDate()).padStart(2, '0');
  return `${yyyy}-${mm}-${dd}`;
}

export function parseOptionalNonNegativeDecimal(raw: string): number | null | undefined {
  const s = raw.trim();
  if (!s) return null;
  const v = Number(s);
  return Number.isFinite(v) && v >= 0 ? v : undefined;
}

export function parseOptionalPositiveInt(raw: string): number | null | undefined {
  const s = raw.trim();
  if (!s) return null;
  const v = Number(s);
  return Number.isInteger(v) && v > 0 ? v : undefined;
}

export function parseOptionalTokenLimit(raw: string): number | null | undefined {
  const s = raw.trim();
  if (!s) return null;
  const parsed = parseTokenSize(s);
  return parsed === null ? undefined : parsed;
}

/**
 * Compact unified countdown formatting: `42m` / `2h 18m` / `3d 5h`.
 */
export function formatCountdownCompact(iso: string | undefined | null): {
  text: string;
  compact: string;
  expired: boolean;
  totalSec: number;
} {
  if (!iso) return { text: '无重置时间', compact: '—', expired: false, totalSec: 0 };
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return { text: iso, compact: iso, expired: false, totalSec: 0 };
  const diffSec = Math.floor((t - Date.now()) / 1000);
  if (diffSec <= 0) return { text: '已重置', compact: '已重置', expired: true, totalSec: 0 };
  const days = Math.floor(diffSec / 86400);
  const hours = Math.floor((diffSec % 86400) / 3600);
  const mins = Math.floor((diffSec % 3600) / 60);
  const secs = diffSec % 60;
  if (days > 0) {
    const c = hours > 0 ? `${days}d ${hours}h` : `${days}d`;
    return { text: `剩 ${c}`, compact: c, expired: false, totalSec: diffSec };
  }
  if (hours > 0) {
    const c = mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
    return { text: `剩 ${c}`, compact: c, expired: false, totalSec: diffSec };
  }
  if (mins > 0) {
    return { text: `剩 ${mins}m`, compact: `${mins}m`, expired: false, totalSec: diffSec };
  }
  return { text: `剩 ${secs}s`, compact: `${secs}s`, expired: false, totalSec: diffSec };
}

/**
 * Shortens Unix/macOS/Windows home directory prefixes to `~`:
 * `/Users/alice/.omp/agent/config.yml` -> `~/.omp/agent/config.yml`
 */
export function shortenHomePath(path: string): string {
  if (!path) return '';
  const unix = path.replace(/^\/(?:Users|home)\/[^/]+\//, '~/');
  if (unix !== path) return unix;
  if (path === '/Users' || path === '/home') return path;
  return path.replace(/^[A-Za-z]:\\Users\\[^\\]+\\/, '~\\');
}

export function extractDomain(url: string): string {
  const s = (url || '').trim();
  try {
    const u = new URL(s);
    return u.host || s;
  } catch {
    return s.replace(/^https?:\/\//, '').replace(/\/.*$/, '');
  }
}

export function copyTextToClipboard(text: string): Promise<boolean> {
  return (async () => {
    try {
      if (navigator.clipboard && window.isSecureContext) {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch {
      // fallback below
    }
    try {
      const ta = document.createElement('textarea');
      ta.value = text;
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand('copy');
      document.body.removeChild(ta);
      return ok;
    } catch {
      return false;
    }
  })();
}

export function truncateMiddle(s: string, maxLen = 32): string {
  if (s.length <= maxLen) return s;
  const head = Math.ceil((maxLen - 1) / 2);
  const tail = Math.floor((maxLen - 1) / 2);
  return `${s.slice(0, head)}…${s.slice(s.length - tail)}`;
}

export function sourceTotalTokens(totals: SourceTotals): number {
  return (
    (totals.input_tokens || 0) +
    (totals.output_tokens || 0) +
    (totals.cache_read_tokens || 0) +
    (totals.cache_write_tokens || 0)
  );
}

export function formatFullLocalDateTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function formatSubscriptionDate(iso: string | undefined | null): string {
  if (!iso) return '—';
  const trimmed = iso.trim();
  if (/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) return trimmed;
  const d = new Date(trimmed);
  if (Number.isNaN(d.getTime())) return trimmed;
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}
