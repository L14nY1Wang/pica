import { isoToLocalDateInput } from '../../lib/utils/index.ts';

export function isLoopbackHost(raw: string): boolean {
  const h = raw.trim().toLowerCase().replace(/^\[|\]$/g, '');
  return h === '127.0.0.1' || h === 'localhost' || h === '::1';
}

export function formatHostForUrl(raw: string): string {
  const h = raw.trim();
  if (h.includes(':') && !h.startsWith('[')) return `[${h}]`;
  return h;
}

export function usageBarTone(used: number, limit: number): 'ok' | 'warn' | 'danger' {
  if (!Number.isFinite(limit) || limit <= 0) return 'ok';
  const pct = (used / limit) * 100;
  if (pct >= 95) return 'danger';
  if (pct >= 80) return 'warn';
  return 'ok';
}

export interface KeyExpiryDescription {
  label: string;
  tone: 'neutral' | 'warn' | 'danger';
  expired: boolean;
  title?: string;
}

export function describeKeyExpiry(
  expiresAt: string | null | undefined
): KeyExpiryDescription {
  if (!expiresAt) return { label: '长期有效', tone: 'neutral', expired: false };
  const ts = Date.parse(expiresAt);
  if (!Number.isFinite(ts)) return { label: expiresAt, tone: 'neutral', expired: false };
  const diffMs = ts - Date.now();
  const datePart = isoToLocalDateInput(expiresAt) || expiresAt.slice(0, 10);
  if (diffMs <= 0) {
    return {
      label: '已过期',
      tone: 'danger',
      expired: true,
      title: `已于 ${datePart} 过期`,
    };
  }
  const days = Math.max(1, Math.ceil(diffMs / 86_400_000));
  return {
    label: `剩余 ${days} 天`,
    tone: days <= 3 ? 'warn' : 'neutral',
    expired: false,
    title: `有效期至 ${datePart}`,
  };
}
