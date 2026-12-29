import type {
  ProviderPreset,
  RedactMode,
  RoutingStrategy,
  StickyMode,
  WireProtocol,
} from '../types.ts';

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
