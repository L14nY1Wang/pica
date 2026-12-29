import type { ModelInfo, ProviderTestResult } from './types.ts';
import { proxyResolvedLabel } from './utils/index.ts';

export type ModelTestState =
  | { state: 'testing' }
  | { state: 'done'; result: ProviderTestResult };

export const REASONING_LEVEL_OPTIONS = [
  'none',
  'minimal',
  'low',
  'medium',
  'high',
  'xhigh',
  'max',
] as const;

export const DEFAULT_REASONING_LEVELS = ['low', 'medium', 'high'] as const;

const CANONICAL_REASONING_SET = new Set<string>(REASONING_LEVEL_OPTIONS);

export const CONTEXT_PRESETS = [
  { label: '128K', value: 128_000 },
  { label: '200K', value: 200_000 },
  { label: '1M', value: 1_000_000 },
] as const;

export const MAX_OUT_PRESETS = [
  { label: '8K', value: 8_192 },
  { label: '32K', value: 32_768 },
  { label: '64K', value: 65_536 },
] as const;

export function normalizeModelForEdit(m: ModelInfo): ModelInfo {
  return {
    ...m,
    display_name: m.display_name || m.id,
    upstream_id: m.upstream_id ?? null,
    user_modified: Boolean(m.user_modified),
    context_window:
      Number.isFinite(m.context_window) && m.context_window > 0 ? m.context_window : 128_000,
    max_output_tokens:
      Number.isFinite(m.max_output_tokens) && m.max_output_tokens > 0
        ? m.max_output_tokens
        : 8_192,
    input_price_per_m:
      Number.isFinite(m.input_price_per_m) && m.input_price_per_m >= 0 ? m.input_price_per_m : 0,
    output_price_per_m:
      Number.isFinite(m.output_price_per_m) && m.output_price_per_m >= 0
        ? m.output_price_per_m
        : 0,
    cached_input_price_per_m:
      Number.isFinite(m.cached_input_price_per_m) && m.cached_input_price_per_m >= 0
        ? m.cached_input_price_per_m
        : 0,
    cache_write_price_per_m:
      Number.isFinite(m.cache_write_price_per_m) && (m.cache_write_price_per_m ?? 0) >= 0
        ? m.cache_write_price_per_m!
        : 0,
    supports_vision: !!m.supports_vision,
    supports_reasoning: !!m.supports_reasoning,
    supports_tools: m.supports_tools !== false,
    reasoning_levels: Array.isArray(m.reasoning_levels) ? m.reasoning_levels : [],
    enabled: m.enabled !== false,
  };
}

export function formatCompactPrice(v: number | undefined): string {
  if (!v || !Number.isFinite(v) || v <= 0) return '$0';
  return `$${+v.toFixed(4)}`;
}

export function hasAnyPricing(m: ModelInfo): boolean {
  return (
    (m.input_price_per_m || 0) > 0 ||
    (m.output_price_per_m || 0) > 0 ||
    (m.cached_input_price_per_m || 0) > 0 ||
    (m.cache_write_price_per_m || 0) > 0
  );
}

export function sameStringArray(
  a: readonly string[] | undefined,
  b: readonly string[] | undefined
): boolean {
  const la = Array.isArray(a) ? a : [];
  const lb = Array.isArray(b) ? b : [];
  if (la.length !== lb.length) return false;
  for (let i = 0; i < la.length; i++) {
    if (la[i] !== lb[i]) return false;
  }
  return true;
}

export function enrichModelFromCatalog(
  cur: ModelInfo,
  matched: ModelInfo
): { model: ModelInfo; changed: boolean } {
  const cat = normalizeModelForEdit({
    ...matched,
    id: cur.id,
    enabled: cur.enabled !== false,
  });
  const curLevels = Array.isArray(cur.reasoning_levels) ? cur.reasoning_levels : [];
  const catLevels = Array.isArray(cat.reasoning_levels) ? cat.reasoning_levels : [];
  const shouldUpdateReasoningLevels =
    catLevels.length > 0 &&
    (!cur.user_modified ||
      curLevels.length === 0 ||
      sameStringArray(curLevels, DEFAULT_REASONING_LEVELS));
  const catMaxOut =
    Number.isFinite(matched.max_output_tokens) && matched.max_output_tokens > 0
      ? matched.max_output_tokens
      : 0;

  let next: ModelInfo;
  if (!hasAnyPricing(cur)) {
    const nextDisplayName =
      matched.display_name && matched.display_name.trim()
        ? matched.display_name.trim()
        : cur.display_name;
    const nextContext =
      Number.isFinite(matched.context_window) && matched.context_window > 0
        ? matched.context_window
        : cur.context_window;

    next = {
      ...cur,
      display_name: nextDisplayName,
      context_window: nextContext,
      max_output_tokens: catMaxOut > 0 ? catMaxOut : cur.max_output_tokens,
      input_price_per_m: cat.input_price_per_m,
      output_price_per_m: cat.output_price_per_m,
      cached_input_price_per_m: cat.cached_input_price_per_m,
      cache_write_price_per_m: cat.cache_write_price_per_m,
      supports_vision: cat.supports_vision,
      supports_reasoning: cat.supports_reasoning,
      supports_tools: cat.supports_tools,
      reasoning_levels: shouldUpdateReasoningLevels
        ? catLevels
        : cat.supports_reasoning
          ? curLevels
          : catLevels,
    };
  } else {
    const needsMaxOut =
      !cur.max_output_tokens ||
      cur.max_output_tokens <= 0 ||
      (cur.max_output_tokens === 8_192 && catMaxOut > 8_192);
    next = {
      ...cur,
      max_output_tokens: needsMaxOut && catMaxOut > 0 ? catMaxOut : cur.max_output_tokens,
      reasoning_levels: shouldUpdateReasoningLevels ? catLevels : curLevels,
    };
  }

  const changed =
    next.display_name !== cur.display_name ||
    next.context_window !== cur.context_window ||
    next.max_output_tokens !== cur.max_output_tokens ||
    next.input_price_per_m !== cur.input_price_per_m ||
    next.output_price_per_m !== cur.output_price_per_m ||
    next.cached_input_price_per_m !== cur.cached_input_price_per_m ||
    (next.cache_write_price_per_m ?? 0) !== (cur.cache_write_price_per_m ?? 0) ||
    !!next.supports_vision !== !!cur.supports_vision ||
    !!next.supports_reasoning !== !!cur.supports_reasoning ||
    !!next.supports_tools !== !!cur.supports_tools ||
    !sameStringArray(next.reasoning_levels, cur.reasoning_levels);

  return { model: changed ? next : cur, changed };
}

export function formatPriceTooltip(m: ModelInfo): string {
  return (
    [
      `输入 ${formatCompactPrice(m.input_price_per_m)}`,
      `输出 ${formatCompactPrice(m.output_price_per_m)}`,
      `缓存读 ${formatCompactPrice(m.cached_input_price_per_m)}`,
      `缓存写 ${formatCompactPrice(m.cache_write_price_per_m)}`,
    ].join(' · ') + ' ($/1M Tokens)'
  );
}

export function formatModelTestOkTooltip(res: ProviderTestResult): string {
  const proxy = proxyResolvedLabel(res.resolved_proxy);
  const parts = ['通过', `HTTP ${res.status}`, `${res.latency_ms}ms`];
  if (proxy) parts.push(proxy);
  return parts.join(' · ');
}

export function orderReasoningLevels(levels: string[] | undefined): string[] {
  const raw = Array.isArray(levels) ? levels : [];
  const canonicalHit = new Set<string>();
  const extras: string[] = [];
  const seenExtra = new Set<string>();

  for (const entry of raw) {
    const trimmed = entry.trim();
    if (!trimmed) continue;
    const lower = trimmed.toLowerCase();
    if (CANONICAL_REASONING_SET.has(lower)) {
      canonicalHit.add(lower);
    } else if (!seenExtra.has(lower)) {
      seenExtra.add(lower);
      extras.push(trimmed);
    }
  }

  const ordered: string[] = [];
  for (const opt of REASONING_LEVEL_OPTIONS) {
    if (canonicalHit.has(opt)) ordered.push(opt);
  }
  for (const extra of extras) ordered.push(extra);
  return ordered;
}

export function toggleReasoningLevel(levels: string[] | undefined, level: string): string[] {
  const target = level.trim().toLowerCase();
  if (!target) return orderReasoningLevels(levels);
  const cur = orderReasoningLevels(levels);
  if (cur.some((l) => l.toLowerCase() === target)) {
    return cur.filter((l) => l.toLowerCase() !== target);
  }
  return orderReasoningLevels([
    ...cur,
    CANONICAL_REASONING_SET.has(target) ? target : level.trim(),
  ]);
}

export function addCustomReasoningLevel(levels: string[] | undefined, raw: string): string[] {
  const next = raw.trim().toLowerCase();
  if (!next) return orderReasoningLevels(levels);
  const cur = orderReasoningLevels(levels);
  if (cur.some((l) => l.toLowerCase() === next)) return cur;
  return orderReasoningLevels([...cur, next]);
}

export function getReasoningLevelChips(
  levels: string[] | undefined
): Array<{ value: string; active: boolean; custom: boolean }> {
  const ordered = orderReasoningLevels(levels);
  const activeLower = new Set(ordered.map((l) => l.toLowerCase()));
  const chips: Array<{ value: string; active: boolean; custom: boolean }> =
    REASONING_LEVEL_OPTIONS.map((opt) => ({
      value: opt,
      active: activeLower.has(opt),
      custom: false,
    }));

  for (const lvl of ordered) {
    if (!CANONICAL_REASONING_SET.has(lvl.toLowerCase())) {
      chips.push({ value: lvl, active: true, custom: true });
    }
  }
  return chips;
}

/**
 * Resolves `icon_url` for `PUT /api/providers/{id}`.
 * Rust backend preserves the existing icon on `null`/`None` and clears it on `""`,
 * so an empty/cleared URL MUST be sent as `""` rather than `null`.
 */
export function resolveProviderIconUrlForSave(
  iconUrlInput: string,
  inlineStoredIconUrl: string | null,
  iconCleared: boolean
): string {
  const trimmed = iconUrlInput.trim();
  if (trimmed) return trimmed;
  if (!iconCleared && inlineStoredIconUrl) return inlineStoredIconUrl;
  return '';
}
