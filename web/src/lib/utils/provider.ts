import type { ProviderConfig, ProviderKeyEntry, ProxyMode } from '../types.ts';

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
