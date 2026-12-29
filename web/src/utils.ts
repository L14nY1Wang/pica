import type {
  ProviderConfig,
  ProviderKeyEntry,
  ProviderPreset,
  ProxyMode,
  QuotaWindowCard,
  RedactMode,
  RoutingStrategy,
  SourceTotals,
  StickyMode,
  WireProtocol,
} from './types';

export const PRIMARY_AGENT_IDS = ['omp', 'agy-cli', 'agy'];

export const AGENT_PRIORITY_ORDER = [
  'omp',
  'agy-cli',
  'agy',
  'claude-code',
  'codex',
  'gemini-cli',
  'opencode',
];

export const CNY_RATE = 7.25;

export const PROTOCOL_LABELS: Record<WireProtocol, string> = {
  openai_chat: 'OpenAI Chat',
  openai_responses: 'OpenAI Responses',
  anthropic: 'Anthropic',
  gemini: 'Gemini',
};

export const PROTOCOL_SHORT: Record<WireProtocol, string> = {
  openai_chat: 'OpenAI',
  openai_responses: 'Responses',
  anthropic: 'Anthropic',
  gemini: 'Gemini',
};

export const PROTOCOL_OPTIONS: WireProtocol[] = [
  'openai_chat',
  'openai_responses',
  'anthropic',
  'gemini',
];

export const STRATEGY_META: Record<
  RoutingStrategy,
  { label: string; short: string; desc: string }
> = {
  smart: {
    label: '智能 · 最快重置优先',
    short: '智能',
    desc: '最快重置优先',
  },
  pace: {
    label: '均衡 · 速率平衡',
    short: '均衡',
    desc: '按节拍平衡消耗',
  },
  weighted: {
    label: '权重 · 按配置权重',
    short: '权重',
    desc: '按配置权重分发',
  },
  order: {
    label: '按顺序 · 主备切换',
    short: '按顺序',
    desc: '主备顺延',
  },
  rotate: {
    label: '轮询 · 均衡分发',
    short: '轮询',
    desc: '轮流分配',
  },
  usage: {
    label: '按用量 · 最少使用优先',
    short: '按用量',
    desc: '最少用量优先',
  },
};

export const STRATEGY_OPTIONS: RoutingStrategy[] = [
  'smart',
  'pace',
  'weighted',
  'order',
  'rotate',
  'usage',
];

export const STICKY_MODE_META: Record<
  StickyMode,
  { label: string; short: string; desc: string }
> = {
  auto: {
    label: '智能保持',
    short: '智能保持',
    desc: '健康时沿用，异常自动切换',
  },
  on: {
    label: '始终锁定',
    short: '始终锁定',
    desc: 'TTL 内严格锁定同一成员',
  },
  off: {
    label: '每轮重选',
    short: '每轮重选',
    desc: '每次请求重新评分',
  },
};

export const REDACT_MODE_META: Record<
  RedactMode,
  { label: string; short: string; desc: string; tone: 'neutral' | 'ok' | 'warn' | 'danger' }
> = {
  off: { label: '关闭', short: '关闭', desc: '原样透传', tone: 'neutral' },
  redact: {
    label: '脱敏还原',
    short: '脱敏',
    desc: '占位符替换并流式还原',
    tone: 'ok',
  },
  warn: { label: '仅告警', short: '告警', desc: '仅记录审计', tone: 'warn' },
  block: {
    label: '拦截阻断',
    short: '拦截',
    desc: '命中即阻断请求',
    tone: 'danger',
  },
};

export function getPresetBaseUrl(preset: ProviderPreset): string {
  return preset.base_url || preset.default_base_url || '';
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
 * Extracts `token=<key>` from a URL hash while preserving route fragments such as `#/usage`.
 * Supports `#token=k`, `#/usage&token=k`, `#token=k&/usage`, `#/usage?token=k`.
 */
export function parseHashTokenAndRest(hash: string): {
  token: string | null;
  remainingHash: string;
} {
  if (!hash || hash === '#') return { token: null, remainingHash: '' };
  const raw = hash.startsWith('#') ? hash.slice(1) : hash;
  if (!raw) return { token: null, remainingHash: '' };

  let extracted: string | null = null;
  const decodeToken = (val: string): string | null => {
    const trimmed = val.trim();
    if (!trimmed) return null;
    try {
      return decodeURIComponent(trimmed);
    } catch {
      return trimmed;
    }
  };

  // Handle route with query string inside hash, e.g. `#/usage?token=abc&foo=1`
  const qIdx = raw.indexOf('?');
  if (qIdx >= 0 && raw.startsWith('/')) {
    const routePart = raw.slice(0, qIdx);
    const queryPart = raw.slice(qIdx + 1);
    const keptQuery: string[] = [];
    for (const pair of queryPart.split('&')) {
      if (!pair) continue;
      const eq = pair.indexOf('=');
      const k = eq >= 0 ? pair.slice(0, eq) : pair;
      const v = eq >= 0 ? pair.slice(eq + 1) : '';
      if (k.trim().toLowerCase() === 'token') {
        if (extracted === null) extracted = decodeToken(v);
      } else {
        keptQuery.push(pair);
      }
    }
    const rebuilt = keptQuery.length > 0 ? `${routePart}?${keptQuery.join('&')}` : routePart;
    return {
      token: extracted,
      remainingHash: rebuilt ? `#${rebuilt}` : '',
    };
  }

  const kept: string[] = [];
  for (const pair of raw.split('&')) {
    if (!pair) continue;
    const eq = pair.indexOf('=');
    const k = eq >= 0 ? pair.slice(0, eq) : pair;
    const v = eq >= 0 ? pair.slice(eq + 1) : '';
    if (k.trim().toLowerCase() === 'token') {
      if (extracted === null) extracted = decodeToken(v);
    } else {
      kept.push(pair);
    }
  }
  return {
    token: extracted,
    remainingHash: kept.length > 0 ? `#${kept.join('&')}` : '',
  };
}

/**
 * Computes the destination URL when a gateway restart changes the listening port;
 * returns `null` when the port is unchanged and a same-origin reload suffices.
 */
export function buildRestartRedirectUrl(
  currentHref: string,
  targetPort: number | null | undefined,
  token: string | null
): string | null {
  if (!targetPort || !Number.isInteger(targetPort) || targetPort < 1 || targetPort > 65535) {
    return null;
  }
  let url: URL;
  try {
    url = new URL(currentHref);
  } catch {
    return null;
  }
  const currentPort = url.port
    ? Number(url.port)
    : url.protocol === 'https:'
      ? 443
      : 80;
  if (currentPort === targetPort) {
    return null;
  }
  url.port = String(targetPort);

  const cleanToken = token?.trim() || null;
  if (cleanToken) {
    const { remainingHash } = parseHashTokenAndRest(url.hash);
    const encoded = encodeURIComponent(cleanToken);
    if (remainingHash.startsWith('#/')) {
      const sep = remainingHash.includes('?') ? '&' : '?';
      url.hash = `${remainingHash}${sep}token=${encoded}`;
    } else {
      url.hash = `#token=${encoded}`;
    }
  }
  return url.toString();
}

/**
 * Resolves a tab ID from a URL hash like `#/usage` or `#/quotas?foo=1`.
 */
export function parseTabFromHash<T extends string>(
  hash: string,
  validTabs: readonly T[],
  fallback: T
): T {
  const raw = (hash || '').replace(/^#/, '').trim();
  if (!raw) return fallback;
  const cleaned = raw.replace(/^\/+/, '').split(/[?&/]/)[0]?.trim().toLowerCase();
  if (!cleaned) return fallback;
  for (const t of validTabs) {
    if (t === cleaned) return t;
  }
  return fallback;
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

export interface ParsedMemberKey {
  raw: string;
  providerId: string;
  modelId: string;
  keyLabel: string | null;
  groupId: string | null;
  displayModel: string;
}

/**
 * Parses backend `member_key` strings cleanly into structured fields without
 * ever rendering raw colon-delimited strings wrapping mid-word.
 *
 * Examples:
 * - `anthropic:claude-sonnet-4-20250514:provider:anthropic:default`
 * - `deepseek:deepseek-chat`
 * - `daily-coding:anthropic:claude-sonnet-4:provider:anthropic:key2`
 * - `group/daily-coding`
 */
export function parseMemberKey(raw: string): ParsedMemberKey {
  const trimmed = (raw || '').trim();
  if (!trimmed) {
    return {
      raw: '',
      providerId: 'custom',
      modelId: '',
      keyLabel: null,
      groupId: null,
      displayModel: '未知成员',
    };
  }

  // 1. Pattern with explicit `:provider:<providerId>:<keyLabel>` suffix
  const provSuffix = trimmed.match(/^(.*):provider:([^:]+):(.+)$/);
  if (provSuffix) {
    const prefix = provSuffix[1];
    const providerId = provSuffix[2];
    const keyLabel = provSuffix[3];
    const leadingProv = `${providerId}:`;
    if (prefix.startsWith(leadingProv)) {
      const modelId = prefix.slice(leadingProv.length) || providerId;
      return {
        raw: trimmed,
        providerId,
        modelId,
        keyLabel,
        groupId: null,
        displayModel: modelId,
      };
    }
    const groupProvMarker = `:${providerId}:`;
    const markerIdx = prefix.indexOf(groupProvMarker);
    if (markerIdx >= 0) {
      const groupId = prefix.slice(0, markerIdx) || null;
      const modelId = prefix.slice(markerIdx + groupProvMarker.length) || providerId;
      return {
        raw: trimmed,
        providerId,
        modelId,
        keyLabel,
        groupId,
        displayModel: modelId,
      };
    }
    const modelId = prefix || providerId;
    return {
      raw: trimmed,
      providerId,
      modelId,
      keyLabel,
      groupId: null,
      displayModel: modelId,
    };
  }

  // 2. Pattern with `group/<id>`
  if (trimmed.startsWith('group/')) {
    const gid = trimmed.slice('group/'.length);
    return {
      raw: trimmed,
      providerId: 'group',
      modelId: trimmed,
      keyLabel: null,
      groupId: gid,
      displayModel: gid || '路由组',
    };
  }

  // 3. Plain `provider:model` (split at first colon only; modelId may contain `:`)
  const firstColon = trimmed.indexOf(':');
  if (firstColon < 0) {
    return {
      raw: trimmed,
      providerId: trimmed,
      modelId: trimmed,
      keyLabel: null,
      groupId: null,
      displayModel: trimmed,
    };
  }
  const providerId = trimmed.slice(0, firstColon) || trimmed;
  const modelId = trimmed.slice(firstColon + 1) || providerId;
  return {
    raw: trimmed,
    providerId,
    modelId,
    keyLabel: null,
    groupId: null,
    displayModel: modelId,
  };
}

const EFFORT_LEVEL_SUFFIXES = new Set([
  'minimal',
  'low',
  'medium',
  'med',
  'high',
  'xhigh',
  'max',
  'none',
  'off',
  'auto',
  'persistent',
]);

/**
 * Splits a trailing reasoning/thinking effort suffix (`:max`, `:high`, `:low`, etc.)
 * while preserving non-effort colons such as Ollama tags (`:latest`) or `:free`.
 */
export function stripEffortLevelSuffix(model: string): { base: string; level: string | null } {
  const trimmed = (model || '').trim();
  const idx = trimmed.lastIndexOf(':');
  if (idx > 0 && idx < trimmed.length - 1) {
    const suffix = trimmed.slice(idx + 1).trim();
    if (EFFORT_LEVEL_SUFFIXES.has(suffix.toLowerCase())) {
      return { base: trimmed.slice(0, idx).trim(), level: suffix.toLowerCase() };
    }
  }
  return { base: trimmed, level: null };
}

/**
 * Formats a target model reference (`group/<id>` or `provider/model`) for a clean pill/short label.
 */
export function describeTargetModel(
  model: string | undefined | null,
  groups: Array<{ id: string; name: string }>,
  providers: Array<{ id: string; name: string; models: Array<{ id: string; display_name: string }> }>
): {
  kind: 'group' | 'provider' | 'custom' | 'none';
  brandId: string;
  title: string;
  subtitle: string;
  raw: string;
} {
  const raw = (model || '').trim();
  if (!raw) {
    return { kind: 'none', brandId: 'custom', title: '选择模型', subtitle: '', raw: '' };
  }
  const strippedPrefix = raw.startsWith('pica/') ? raw.slice(5) : raw;
  const { base: normalized, level } = stripEffortLevelSuffix(strippedPrefix);
  const levelTag = level ? ` · ${level}` : '';
  if (normalized.startsWith('group/')) {
    const gid = normalized.slice(6);
    const grp = groups.find((g) => g.id === gid);
    return {
      kind: 'group',
      brandId: 'group',
      title: grp ? grp.name : gid,
      subtitle: `路由组 · group/${gid}${levelTag}`,
      raw,
    };
  }
  const slash = normalized.indexOf('/');
  if (slash > 0) {
    const pid = normalized.slice(0, slash);
    const mid = normalized.slice(slash + 1);
    const prov = providers.find((p) => p.id === pid);
    const mod = prov?.models.find((m) => m.id === mid);
    return {
      kind: 'provider',
      brandId: prov ? prov.id : pid,
      title: mod?.display_name || mid,
      subtitle: `${prov?.name || pid}${levelTag}`,
      raw,
    };
  }
  return {
    kind: 'custom',
    brandId: 'custom',
    title: normalized,
    subtitle: level ? `自定义模型 ID${levelTag}` : '自定义模型 ID',
    raw,
  };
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

// ---------- Proxy & Per-Key Helpers ----------

export function normalizeProviderKeys(
  p: Pick<ProviderConfig, 'key_refs' | 'keys'>
): ProviderKeyEntry[] {
  if (p.keys && p.keys.length > 0) {
    return p.keys.map((k) => {
      const fallbackLabel = (k.key_ref || '').split(':').pop() || k.key_ref || '';
      return {
        key_ref: k.key_ref,
        label: k.label && k.label.trim() ? k.label : fallbackLabel === 'default' ? '默认 Key' : fallbackLabel,
        enabled: k.enabled !== false,
        proxy_mode: normalizeProxyMode(k.proxy_mode),
        weight: Number.isFinite(k.weight) && k.weight >= 1 ? k.weight : 1,
        max_rpm: k.max_rpm ?? null,
        cooldown_secs: k.cooldown_secs ?? null,
      };
    });
  }
  const refs = p.key_refs || [];
  if (refs.length === 0) return [];
  return refs.map((ref) => {
    const tail = ref.split(':').pop() || ref;
    return {
      key_ref: ref,
      label: tail === 'default' ? '默认 Key' : tail,
      enabled: true,
      proxy_mode: { mode: 'inherit' },
      weight: 1,
      max_rpm: null,
      cooldown_secs: null,
    };
  });
}

export function normalizeProxyMode(pm: ProxyMode | undefined | null): ProxyMode {
  if (!pm || !pm.mode) return { mode: 'inherit' };
  if (pm.mode === 'custom') return { mode: 'custom', url: pm.url || '' };
  if (pm.mode === 'direct') return { mode: 'direct' };
  return { mode: 'inherit' };
}

export function resolveProviderProxyMode(
  p: Pick<ProviderConfig, 'proxy' | 'proxy_mode'>
): ProxyMode {
  if (p.proxy_mode && p.proxy_mode.mode) {
    return normalizeProxyMode(p.proxy_mode);
  }
  const legacy = (p.proxy || '').trim();
  if (legacy) return { mode: 'custom', url: legacy };
  return { mode: 'inherit' };
}

export interface ProxySummary {
  label: string;
  tone: 'info' | 'ok' | 'warn' | 'neutral';
  title: string;
  customUrl?: string;
}

export function summarizeProviderProxy(
  p: Pick<ProviderConfig, 'proxy' | 'proxy_mode' | 'keys' | 'key_refs'>
): ProxySummary {
  const keys = normalizeProviderKeys(p);
  const pm = resolveProviderProxyMode(p);
  const customKeys = keys.filter((k) => k.proxy_mode?.mode === 'custom');
  const directKeys = keys.filter((k) => k.proxy_mode?.mode === 'direct');
  const inheritKeys = keys.filter((k) => (k.proxy_mode?.mode ?? 'inherit') === 'inherit');

  const customK = customKeys.length;
  const directK = directKeys.length;
  const inheritK = inheritKeys.length;

  if (customK > 0 || directK > 0) {
    const parts: string[] = [];
    let effectiveDirect = directK;
    if (inheritK > 0 && pm.mode === 'direct') effectiveDirect += inheritK;

    if (customK > 0) parts.push(`独立代理 ×${customK}`);
    if (effectiveDirect > 0) parts.push(`直连 ×${effectiveDirect}`);
    if (inheritK > 0 && pm.mode === 'custom') parts.push(`供应商代理 ×${inheritK}`);
    if (inheritK > 0 && pm.mode === 'inherit') parts.push(`继承全局 ×${inheritK}`);

    let firstCustomUrl: string | undefined;
    for (const k of customKeys) {
      if (k.proxy_mode.mode === 'custom' && k.proxy_mode.url) {
        firstCustomUrl = k.proxy_mode.url;
        break;
      }
    }
    if (!firstCustomUrl && pm.mode === 'custom' && pm.url) {
      firstCustomUrl = pm.url;
    }

    const detailLines = keys.map((k) => {
      const m = k.proxy_mode.mode;
      const modeDesc =
        m === 'custom'
          ? `独立代理 (${k.proxy_mode.mode === 'custom' ? k.proxy_mode.url || '未填 URL' : ''})`
          : m === 'direct'
            ? '强制直连'
            : pm.mode === 'custom'
              ? `继承供应商 (${pm.url || '未填 URL'})`
              : pm.mode === 'direct'
                ? '继承供应商 (强制直连)'
                : '继承全局代理';
      return `${k.label} [${k.key_ref}]: ${modeDesc}`;
    });

    return {
      label: parts.length > 0 ? parts.join(' · ') : '按密钥代理',
      tone: customK > 0 ? 'info' : 'warn',
      title: detailLines.join('\n'),
      customUrl: firstCustomUrl,
    };
  }

  if (pm.mode === 'direct') {
    return {
      label: '强制直连',
      tone: 'warn',
      title: '供应商级强制直连（不走任何代理）',
    };
  }
  if (pm.mode === 'custom') {
    return {
      label: '自定义代理',
      tone: 'info',
      title: `供应商自定义代理：${pm.url || '未填 URL'}`,
      customUrl: pm.url,
    };
  }
  return {
    label: '继承全局代理',
    tone: 'neutral',
    title: '继承全局默认代理（未配置全局默认代理时直连）',
  };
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

// ---------- Usage Scope & Quota Card Helpers ----------

export function sourceTotalTokens(totals: SourceTotals): number {
  return (
    (totals.input_tokens || 0) +
    (totals.output_tokens || 0) +
    (totals.cache_read_tokens || 0) +
    (totals.cache_write_tokens || 0)
  );
}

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

export function formatFullLocalDateTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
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

export function formatSubscriptionDate(iso: string | undefined | null): string {
  if (!iso) return '—';
  const trimmed = iso.trim();
  if (/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) return trimmed;
  const d = new Date(trimmed);
  if (Number.isNaN(d.getTime())) return trimmed;
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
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
