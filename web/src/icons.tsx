import { useEffect, useState } from 'preact/hooks';
import { api, ApiError } from './api';

export interface IconProps {
  size?: number;
  class?: string;
}

/**
 * Bespoke geometric magpie silhouette emblem for pica.
 */
export function PicaLogo({ size = 26, class: cls }: IconProps) {
  return (
    <img
      src="/pica-emblem.png"
      alt="pica"
      width={size}
      height={size}
      draggable={false}
      class={cls ? `pica-emblem-img ${cls}` : 'pica-emblem-img'}
    />
  );
}

// ---------- UI Icons ----------

export function RefreshIcon({ size = 15, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M21 12a9 9 0 1 1-2.64-6.36" />
      <path d="M21 3v6h-6" />
    </svg>
  );
}

export function PowerIcon({ size = 15, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M12 2v10" />
      <path d="M18.36 6.64a9 9 0 1 1-12.73 0" />
    </svg>
  );
}

export function SunIcon({ size = 15, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41" />
    </svg>
  );
}

export function MoonIcon({ size = 15, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M20.5 14.5A8.5 8.5 0 1 1 9.5 3.5a7 7 0 0 0 11 11z" />
    </svg>
  );
}

export function GearIcon({ size = 15, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.08a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51h.08a1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.08a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
    </svg>
  );
}

export function PlusIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" class={cls} aria-hidden="true">
      <path d="M12 5v14M5 12h14" />
    </svg>
  );
}

export function TrashIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M3 6h18M8 6V4h8v2M19 6l-1 14H6L5 6M10 11v6M14 11v6" />
    </svg>
  );
}

export function CopyIcon({ size = 13, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <rect x="9" y="9" width="11" height="11" rx="2" />
      <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
    </svg>
  );
}

export function CheckIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M20 6L9 17l-5-5" />
    </svg>
  );
}

export function ChevronDownIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M6 9l6 6 6-6" />
    </svg>
  );
}

export function ChevronRightIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M9 6l6 6-6 6" />
    </svg>
  );
}

export function SearchIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <circle cx="11" cy="11" r="7" />
      <path d="M20 20l-3.5-3.5" />
    </svg>
  );
}

export function GridIcon({ size = 16, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <rect x="3" y="3" width="7" height="7" rx="1.5" />
      <rect x="14" y="3" width="7" height="7" rx="1.5" />
      <rect x="3" y="14" width="7" height="7" rx="1.5" />
      <rect x="14" y="14" width="7" height="7" rx="1.5" />
    </svg>
  );
}

export function BoltIcon({ size = 16, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M13 2L4 14h7l-1 8 9-12h-7l1-8z" />
    </svg>
  );
}

export function LockIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <rect x="4" y="11" width="16" height="10" rx="2" />
      <path d="M8 11V7a4 4 0 0 1 8 0v4" />
    </svg>
  );
}

export function EyeIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M2 12s3.5-6.5 10-6.5S22 12 22 12s-3.5 6.5-10 6.5S2 12 2 12z" />
      <circle cx="12" cy="12" r="2.8" />
    </svg>
  );
}

export function EyeOffIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class={cls} aria-hidden="true">
      <path d="M3 3l18 18M10.6 6.2A10.5 10.5 0 0 1 12 6c6.5 0 10 6 10 6a17.6 17.6 0 0 1-3.4 4.1M6.3 7.8C3.7 9.5 2 12 2 12s3.5 6 10 6c1.5 0 2.9-.3 4.1-.8" />
    </svg>
  );
}

export function XIcon({ size = 14, class: cls }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" class={cls} aria-hidden="true">
      <path d="M18 6L6 18M6 6l12 12" />
    </svg>
  );
}

// ---------- Brand Icon Badges & Website Favicons ----------

interface BuiltinBrandMatch {
  file: string;
  mono: boolean;
  brand: string;
}

const COLOR_PROVIDER_BRANDS = new Set<string>([
  'anthropic',
  'gemini',
  'deepseek',
  'zhipu',
  'minimax',
  'qwen',
  'volcengine',
  'doubao',
  'mistral',
  'siliconflow',
  'together',
  'fireworks',
  'bedrock',
  'azure',
  'cloudflare',
  'cohere',
  'huggingface',
  'nvidia',
  'baidu',
  'tencent',
  'workbuddy',
  'stepfun',
  'deepinfra',
  'novita',
  'perplexity',
  'aihubmix',
  'copilot',
  'newapi',
  'vertexai',
]);

const MONO_PROVIDER_BRANDS = new Set<string>([
  'openai',
  'moonshot',
  'xai',
  'grok',
  'groq',
  'openrouter',
  'ollama',
  'lmstudio',
  'vercel',
  'yi',
  'cerebras',
  'replicate',
  'github',
  'anthropic-mono',
]);

const PROVIDER_ALIAS_RULES: Array<{ alias: string; brand: string }> = [
  // Compound / protocol-compatible IDs first
  { alias: 'workbuddy-ai', brand: 'workbuddy' },
  { alias: 'workbuddyai', brand: 'workbuddy' },
  { alias: 'workbuddy', brand: 'workbuddy' },
  { alias: 'codebuddy', brand: 'workbuddy' },
  { alias: 'openai-compat', brand: 'openai' },
  { alias: 'anthropic-compat', brand: 'anthropic-mono' },
  { alias: 'azure-openai', brand: 'azure' },
  { alias: 'azureopenai', brand: 'azure' },
  { alias: 'github-copilot', brand: 'copilot' },
  { alias: 'gh-copilot', brand: 'copilot' },
  { alias: 'github-models', brand: 'github' },
  { alias: 'google-vertex', brand: 'vertexai' },
  { alias: 'vertex-ai', brand: 'vertexai' },
  { alias: 'bytedance-doubao', brand: 'doubao' },
  { alias: 'aws-bedrock', brand: 'bedrock' },
  { alias: 'amazon-bedrock', brand: 'bedrock' },
  { alias: 'cloudflare-workers-ai', brand: 'cloudflare' },
  { alias: 'workers-ai', brand: 'cloudflare' },
  { alias: 'workersai', brand: 'cloudflare' },
  { alias: 'one-api', brand: 'newapi' },
  { alias: 'new-api', brand: 'newapi' },
  { alias: 'lm-studio', brand: 'lmstudio' },
  { alias: 'lm_studio', brand: 'lmstudio' },
  { alias: 'silicon-cloud', brand: 'siliconflow' },
  { alias: 'siliconcloud', brand: 'siliconflow' },
  { alias: 'ai-hub-mix', brand: 'aihubmix' },
  { alias: 'hugging-face', brand: 'huggingface' },
  { alias: 'deep-infra', brand: 'deepinfra' },
  { alias: 'novita-ai', brand: 'novita' },
  { alias: 'novitaai', brand: 'novita' },
  { alias: 'moonshot-ai', brand: 'moonshot' },
  { alias: 'moonshotai', brand: 'moonshot' },
  { alias: 'step-ai', brand: 'stepfun' },
  { alias: 'fireworks-ai', brand: 'fireworks' },
  { alias: 'fireworksai', brand: 'fireworks' },
  { alias: 'together-ai', brand: 'together' },
  { alias: 'togetherai', brand: 'together' },
  { alias: 'mistralai', brand: 'mistral' },
  { alias: 'open-router', brand: 'openrouter' },
  { alias: 'x-ai', brand: 'xai' },
  { alias: 'z-ai', brand: 'zhipu' },
  { alias: '01-ai', brand: 'yi' },
  { alias: 'deep-seek', brand: 'deepseek' },
  { alias: 'mini-max', brand: 'minimax' },
  { alias: 'cohere-ai', brand: 'cohere' },
  { alias: 'groq-cloud', brand: 'groq' },
  { alias: 'groqcloud', brand: 'groq' },
  { alias: 'vercel-ai', brand: 'vercel' },
  { alias: 'ai-gateway', brand: 'vercel' },
  { alias: 'nvidia-nim', brand: 'nvidia' },
  { alias: 'claude-code', brand: 'anthropic' },
  { alias: 'claude-api', brand: 'anthropic' },
  { alias: 'claude-ai', brand: 'anthropic' },
  { alias: 'gemini-api', brand: 'gemini' },
  { alias: 'google-gemini', brand: 'gemini' },
  { alias: 'google-cloud', brand: 'vertexai' },
  // Specific brands that may co-occur in compound IDs
  { alias: 'doubao', brand: 'doubao' },
  { alias: 'grok', brand: 'grok' },
  { alias: 'kimi', brand: 'moonshot' },
  { alias: 'moonshot', brand: 'moonshot' },
  { alias: 'anthropic', brand: 'anthropic' },
  { alias: 'anthropic-mono', brand: 'anthropic-mono' },
  { alias: 'claude', brand: 'anthropic' },
  { alias: 'azure', brand: 'azure' },
  { alias: 'aoai', brand: 'azure' },
  { alias: 'microsoft', brand: 'azure' },
  { alias: 'vertexai', brand: 'vertexai' },
  { alias: 'vertex', brand: 'vertexai' },
  { alias: 'gcp', brand: 'vertexai' },
  { alias: 'copilot', brand: 'copilot' },
  // Core provider brands & aliases
  { alias: 'openai', brand: 'openai' },
  { alias: 'gpt', brand: 'openai' },
  { alias: 'chatgpt', brand: 'openai' },
  { alias: 'gemini', brand: 'gemini' },
  { alias: 'google', brand: 'gemini' },
  { alias: 'googleai', brand: 'gemini' },
  { alias: 'bard', brand: 'gemini' },
  { alias: 'deepseek', brand: 'deepseek' },
  { alias: 'zhipu', brand: 'zhipu' },
  { alias: 'zhipuai', brand: 'zhipu' },
  { alias: 'glm', brand: 'zhipu' },
  { alias: 'chatglm', brand: 'zhipu' },
  { alias: 'bigmodel', brand: 'zhipu' },
  { alias: 'zai', brand: 'zhipu' },
  { alias: 'minimax', brand: 'minimax' },
  { alias: 'hailuo', brand: 'minimax' },
  { alias: 'qwen', brand: 'qwen' },
  { alias: 'dashscope', brand: 'qwen' },
  { alias: 'tongyi', brand: 'qwen' },
  { alias: 'aliyun', brand: 'qwen' },
  { alias: 'alibaba', brand: 'qwen' },
  { alias: 'qianwen', brand: 'qwen' },
  { alias: 'volcengine', brand: 'volcengine' },
  { alias: 'volc', brand: 'volcengine' },
  { alias: 'volces', brand: 'volcengine' },
  { alias: 'ark', brand: 'volcengine' },
  { alias: 'bytedance', brand: 'volcengine' },
  { alias: 'mistral', brand: 'mistral' },
  { alias: 'mixtral', brand: 'mistral' },
  { alias: 'codestral', brand: 'mistral' },
  { alias: 'siliconflow', brand: 'siliconflow' },
  { alias: 'silicon', brand: 'siliconflow' },
  { alias: 'together', brand: 'together' },
  { alias: 'fireworks', brand: 'fireworks' },
  { alias: 'bedrock', brand: 'bedrock' },
  { alias: 'aws', brand: 'bedrock' },
  { alias: 'amazon', brand: 'bedrock' },
  { alias: 'cloudflare', brand: 'cloudflare' },
  { alias: 'cf', brand: 'cloudflare' },
  { alias: 'cohere', brand: 'cohere' },
  { alias: 'huggingface', brand: 'huggingface' },
  { alias: 'hf', brand: 'huggingface' },
  { alias: 'nvidia', brand: 'nvidia' },
  { alias: 'nim', brand: 'nvidia' },
  { alias: 'nemotron', brand: 'nvidia' },
  { alias: 'baidu', brand: 'baidu' },
  { alias: 'qianfan', brand: 'baidu' },
  { alias: 'ernie', brand: 'baidu' },
  { alias: 'wenxin', brand: 'baidu' },
  { alias: 'tencent', brand: 'tencent' },
  { alias: 'hunyuan', brand: 'tencent' },
  { alias: 'stepfun', brand: 'stepfun' },
  { alias: 'step', brand: 'stepfun' },
  { alias: 'step1', brand: 'stepfun' },
  { alias: 'deepinfra', brand: 'deepinfra' },
  { alias: 'novita', brand: 'novita' },
  { alias: 'perplexity', brand: 'perplexity' },
  { alias: 'pplx', brand: 'perplexity' },
  { alias: 'sonar', brand: 'perplexity' },
  { alias: 'aihubmix', brand: 'aihubmix' },
  { alias: 'hubmix', brand: 'aihubmix' },
  { alias: 'newapi', brand: 'newapi' },
  { alias: 'oneapi', brand: 'newapi' },
  { alias: 'xai', brand: 'xai' },
  { alias: 'groq', brand: 'groq' },
  { alias: 'openrouter', brand: 'openrouter' },
  { alias: 'ollama', brand: 'ollama' },
  { alias: 'lmstudio', brand: 'lmstudio' },
  { alias: 'vercel', brand: 'vercel' },
  { alias: 'aigateway', brand: 'vercel' },
  { alias: 'yi', brand: 'yi' },
  { alias: '01ai', brand: 'yi' },
  { alias: 'lingyiwanwu', brand: 'yi' },
  { alias: 'cerebras', brand: 'cerebras' },
  { alias: 'replicate', brand: 'replicate' },
  { alias: 'github', brand: 'github' },
  { alias: 'gh', brand: 'github' },
  // Chinese aliases
  { alias: '智谱', brand: 'zhipu' },
  { alias: '通义', brand: 'qwen' },
  { alias: '千问', brand: 'qwen' },
  { alias: '火山', brand: 'volcengine' },
  { alias: '方舟', brand: 'volcengine' },
  { alias: '豆包', brand: 'doubao' },
  { alias: '硅基流动', brand: 'siliconflow' },
  { alias: '月之暗面', brand: 'moonshot' },
  { alias: '文心', brand: 'baidu' },
  { alias: '混元', brand: 'tencent' },
  { alias: '阶跃', brand: 'stepfun' },
  { alias: '零一万物', brand: 'yi' },
];

const PROVIDER_EXACT_ALIAS: Record<string, string> = {};
const PROVIDER_SUBSTRING_RULES: Array<{ alias: string; brand: string }> = [];
for (const rule of PROVIDER_ALIAS_RULES) {
  if (!(rule.alias in PROVIDER_EXACT_ALIAS)) {
    PROVIDER_EXACT_ALIAS[rule.alias] = rule.brand;
  }
  const isCjk = /[\u3400-\u9fff]/.test(rule.alias);
  if (isCjk || rule.alias.length >= 4) {
    if (!PROVIDER_SUBSTRING_RULES.some((r) => r.alias === rule.alias)) {
      PROVIDER_SUBSTRING_RULES.push(rule);
    }
  }
}
PROVIDER_SUBSTRING_RULES.sort((a, b) => b.alias.length - a.alias.length);

function toBuiltinProviderMatch(brand: string | null): BuiltinBrandMatch | null {
  if (!brand) return null;
  if (COLOR_PROVIDER_BRANDS.has(brand)) {
    return { file: brand, mono: false, brand };
  }
  if (MONO_PROVIDER_BRANDS.has(brand)) {
    return { file: brand, mono: true, brand };
  }
  return null;
}

function matchProviderId(input: string): string | null {
  const raw = (input || '').trim().toLowerCase();
  if (!raw) return null;

  const exact = PROVIDER_EXACT_ALIAS[raw];
  if (exact) return exact;

  const compact = raw.replace(/[\s_-]+/g, '');
  if (compact && compact !== raw) {
    const compactExact = PROVIDER_EXACT_ALIAS[compact];
    if (compactExact) return compactExact;
  }

  const tokens = raw.split(/[^a-z0-9\u3400-\u9fff]+/).filter(Boolean);
  if (tokens.length > 1) {
    for (const rule of PROVIDER_ALIAS_RULES) {
      if (tokens.includes(rule.alias)) return rule.brand;
    }
  }

  for (const rule of PROVIDER_SUBSTRING_RULES) {
    if (raw.includes(rule.alias)) return rule.brand;
  }
  return null;
}

function inferBrandFromBaseUrl(baseUrl?: string | null): string | null {
  if (!baseUrl) return null;
  const trimmed = baseUrl.trim();
  if (!trimmed) return null;

  let host = '';
  let port = '';
  try {
    const u = new URL(trimmed.includes('://') ? trimmed : `https://${trimmed}`);
    host = u.hostname.toLowerCase();
    port = u.port;
  } catch {
    const lower = trimmed.toLowerCase();
    const m = lower.match(/(?:^|[/@])([a-z0-9.-]+)(?::(\d+))?/);
    if (m) {
      host = m[1];
      port = m[2] || '';
    }
  }

  if (port === '11434') return 'ollama';
  if (port === '1234') return 'lmstudio';
  if (!host) return null;

  if (host.includes('deepseek')) return 'deepseek';
  if (host.includes('anthropic')) return 'anthropic';
  if (host.includes('openrouter')) return 'openrouter';
  if (host.includes('dashscope') || host.includes('aliyuncs')) return 'qwen';
  if (host.includes('volces') || host.includes('volcengine')) return 'volcengine';
  if (host.includes('siliconflow')) return 'siliconflow';
  if (host.includes('moonshot')) return 'moonshot';
  if (host.includes('bigmodel')) return 'zhipu';
  if (host.includes('minimax') || host.includes('minimaxi')) return 'minimax';
  if (host === 'x.ai' || host.endsWith('.x.ai')) return 'xai';
  if (host.includes('groq')) return 'groq';
  if (host.includes('mistral')) return 'mistral';
  if (host.includes('together.xyz') || host.includes('together.ai')) return 'together';
  if (host.includes('fireworks')) return 'fireworks';
  if (host.includes('generativelanguage.googleapis.com')) return 'gemini';
  if (host.includes('vertexai') || host.includes('aiplatform.googleapis.com')) return 'vertexai';
  if (host.includes('azure') || host.includes('cognitiveservices')) return 'azure';
  if (host.includes('openai')) return 'openai';
  if (host.includes('bedrock') || host.includes('amazonaws')) return 'bedrock';
  if (host.includes('cloudflare') || host.includes('workers.dev')) return 'cloudflare';
  if (host.includes('cohere')) return 'cohere';
  if (host.includes('huggingface')) return 'huggingface';
  if (host.includes('nvidia')) return 'nvidia';
  if (host.includes('qianfan') || host.includes('baidubce')) return 'baidu';
  if (host.includes('hunyuan') || host.includes('tencentcloud')) return 'tencent';
  if (host.includes('workbuddy') || host.includes('codebuddy')) return 'workbuddy';
  if (host.includes('stepfun')) return 'stepfun';
  if (host.includes('deepinfra')) return 'deepinfra';
  if (host.includes('novita')) return 'novita';
  if (host.includes('perplexity')) return 'perplexity';
  if (host.includes('aihubmix')) return 'aihubmix';
  if (host.includes('githubcopilot') || host.includes('copilot')) return 'copilot';
  if (host.includes('vercel')) return 'vercel';
  if (host.includes('cerebras')) return 'cerebras';
  if (host.includes('replicate')) return 'replicate';
  if (host.includes('github')) return 'github';
  if (host.includes('lingyiwanwu') || host.includes('01.ai')) return 'yi';
  if (host.includes('ollama')) return 'ollama';
  if (host.includes('lmstudio') || host.includes('lm-studio')) return 'lmstudio';
  if (host.includes('oneapi') || host.includes('newapi')) return 'newapi';
  if (host.includes('googleapis.com')) return 'gemini';
  return null;
}

export function resolveBuiltinProviderIcon(
  id?: string | null,
  baseUrl?: string | null
): BuiltinBrandMatch | null {
  const fromId = matchProviderId(id || '');
  const brand = fromId || inferBrandFromBaseUrl(baseUrl);
  return toBuiltinProviderMatch(brand);
}

// ---------- Website Favicon Cache ----------

const webIconCache = new Map<string, string | null>();
const inFlight = new Map<string, Promise<void>>();
const listeners = new Set<() => void>();

function notifyWebIconListeners(): void {
  for (const fn of listeners) fn();
}

function ensureProviderWebIcon(providerId: string): void {
  if (!providerId) return;
  if (webIconCache.has(providerId)) return;
  if (inFlight.has(providerId)) return;

  const task = api
    .getProviderIcon(providerId)
    .then((res) => {
      const url = res && res.found && res.data_url ? res.data_url : null;
      webIconCache.set(providerId, url);
    })
    .catch((err) => {
      if (!(err instanceof ApiError && err.status === 401)) {
        webIconCache.set(providerId, null);
      }
    })
    .finally(() => {
      inFlight.delete(providerId);
      notifyWebIconListeners();
    });

  inFlight.set(providerId, task);
}

export function invalidateProviderWebIcon(
  providerId: string,
  dataUrl?: string | null
): void {
  const id = (providerId || '').trim();
  if (!id) return;
  if (dataUrl === undefined) {
    webIconCache.delete(id);
    inFlight.delete(id);
  } else {
    webIconCache.set(id, dataUrl || null);
    inFlight.delete(id);
  }
  notifyWebIconListeners();
}

export function useProviderWebIcon(providerId: string, enabled = true): string | null {
  const [, setTick] = useState(0);
  const id = (providerId || '').trim();

  useEffect(() => {
    if (!enabled || !id) return;
    let active = true;
    const onChange = () => {
      if (active) setTick((t) => t + 1);
    };
    listeners.add(onChange);
    if (!webIconCache.has(id)) {
      ensureProviderWebIcon(id);
    }
    return () => {
      active = false;
      listeners.delete(onChange);
    };
  }, [id, enabled]);

  if (!enabled || !id) return null;
  return webIconCache.get(id) ?? null;
}

// ---------- Shared Tile Renderers & Monogram ----------

const MONOGRAM_TINTS: Array<{ bg: string; fg: string }> = [
  { bg: '#18181B', fg: '#F4F3EF' },
  { bg: '#27272A', fg: '#F4F3EF' },
  { bg: '#323230', fg: '#F4F3EF' },
  { bg: '#3F3F46', fg: '#F4F3EF' },
  { bg: '#454440', fg: '#F4F3EF' },
  { bg: '#52525B', fg: '#F4F3EF' },
  { bg: '#232326', fg: '#F4F3EF' },
  { bg: '#2E2D2A', fg: '#F4F3EF' },
];

function hashLabel(str: string): number {
  let h = 0;
  for (let i = 0; i < str.length; i++) {
    h = (h * 31 + str.charCodeAt(i)) >>> 0;
  }
  return h;
}

function getMonogramText(label: string): string {
  const cleaned = (label || '').trim();
  if (!cleaned) return '?';
  const first = cleaned[0];
  if (/[\u3400-\u9fff]/.test(first)) return first;
  const alnum = cleaned.replace(/[^A-Za-z0-9]/g, '');
  if (!alnum) return first.toUpperCase();
  return alnum.slice(0, 2).toUpperCase();
}

function MonogramTile({
  label,
  seed,
  size,
}: {
  label: string;
  seed: string;
  size: number;
}) {
  const text = getMonogramText(label);
  const tint = MONOGRAM_TINTS[hashLabel(seed || label) % MONOGRAM_TINTS.length];
  const fontSize = Math.round(size * (text.length > 1 ? 0.39 : 0.45));
  return (
    <span
      class="brand-icon-tile brand-tile-monogram"
      style={{
        width: `${size}px`,
        height: `${size}px`,
        background: tint.bg,
        color: tint.fg,
        fontSize: `${fontSize}px`,
      }}
      aria-hidden="true"
    >
      {text}
    </span>
  );
}

function GroupRouteTile({ size }: { size: number }) {
  return (
    <span
      class="brand-icon-tile brand-tile-group"
      style={{ width: `${size}px`, height: `${size}px` }}
      aria-hidden="true"
    >
      <svg
        width={Math.round(size * 0.56)}
        height={Math.round(size * 0.56)}
        viewBox="0 0 24 24"
        fill="none"
        aria-hidden="true"
      >
        <path
          d="M13 2.5L5.2 13.2h5.4L9.6 21.5 17.8 10.8h-5.4L13 2.5z"
          fill="currentColor"
        />
      </svg>
    </span>
  );
}

function BrandSvgTile({ match, size }: { match: BuiltinBrandMatch; size: number }) {
  return (
    <span
      class={
        match.mono
          ? 'brand-icon-tile brand-tile-mono'
          : 'brand-icon-tile brand-tile-color'
      }
      style={{ width: `${size}px`, height: `${size}px` }}
      aria-hidden="true"
    >
      <img
        src={`/icons/${match.file}.svg`}
        alt=""
        class={match.mono ? 'brand-svg-mono' : 'brand-svg-color'}
        draggable={false}
      />
    </span>
  );
}

function WebIconTile({
  dataUrl,
  label,
  size,
}: {
  dataUrl: string;
  label: string;
  size: number;
}) {
  return (
    <span
      class="brand-icon-tile brand-tile-web"
      style={{ width: `${size}px`, height: `${size}px` }}
    >
      <img
        src={dataUrl}
        alt={label}
        class="brand-web-img"
        draggable={false}
      />
    </span>
  );
}

const PRESET_PLACEHOLDER_IDS = new Set<string>([
  'openai-compat',
  'anthropic-compat',
]);

export interface ProviderBrandIconProps {
  id: string;
  baseUrl?: string | null;
  iconUrl?: string | null;
  name?: string | null;
  size?: number;
  allowWebFetch?: boolean;
}

export function ProviderBrandIcon({
  id,
  baseUrl,
  iconUrl,
  name,
  size = 20,
  allowWebFetch = true,
}: ProviderBrandIconProps) {
  const rawId = (id || '').trim();
  const lowerId = rawId.toLowerCase();
  const isGroup = lowerId === 'group' || lowerId.startsWith('group/');
  const builtin = isGroup
    ? null
    : resolveBuiltinProviderIcon(rawId, baseUrl) ||
      (name ? resolveBuiltinProviderIcon(name, null) : null);

  const trimmedIconUrl = (iconUrl || '').trim();
  const hasIconUrl = trimmedIconUrl.length > 0;
  const inlineDataUrl =
    hasIconUrl && trimmedIconUrl.startsWith('data:') ? trimmedIconUrl : null;
  const isPlaceholder = PRESET_PLACEHOLDER_IDS.has(lowerId);

  const shouldFetchWeb =
    !isGroup &&
    allowWebFetch &&
    rawId.length > 0 &&
    !inlineDataUrl &&
    (hasIconUrl || (!builtin && !isPlaceholder));

  const cachedDataUrl = useProviderWebIcon(rawId, shouldFetchWeb);

  if (isGroup) {
    return <GroupRouteTile size={size} />;
  }

  const dataUrl = inlineDataUrl || cachedDataUrl;
  const label = (name || rawId || '?').trim();

  if (dataUrl) {
    return <WebIconTile dataUrl={dataUrl} label={label} size={size} />;
  }

  if (builtin) {
    return <BrandSvgTile match={builtin} size={size} />;
  }

  return <MonogramTile label={label} seed={rawId || label} size={size} />;
}

// ---------- Built-in Agent Brand Matching ----------

const AGENT_ALIAS_RULES: Array<{ alias: string; match: BuiltinBrandMatch }> = [
  {
    alias: 'claude-code',
    match: { file: 'agent-claude-code', mono: false, brand: 'claude-code' },
  },
  {
    alias: 'claudecode',
    match: { file: 'agent-claude-code', mono: false, brand: 'claude-code' },
  },
  {
    alias: 'claude',
    match: { file: 'agent-claude-code', mono: false, brand: 'claude-code' },
  },
  {
    alias: 'gemini-cli',
    match: { file: 'agent-gemini-cli', mono: false, brand: 'gemini-cli' },
  },
  {
    alias: 'geminicli',
    match: { file: 'agent-gemini-cli', mono: false, brand: 'gemini-cli' },
  },
  {
    alias: 'gemini',
    match: { file: 'agent-gemini-cli', mono: false, brand: 'gemini-cli' },
  },
  {
    alias: 'openai-codex',
    match: { file: 'agent-codex', mono: false, brand: 'codex' },
  },
  { alias: 'codex', match: { file: 'agent-codex', mono: false, brand: 'codex' } },
  { alias: 'agy-cli', match: { file: 'agent-agy', mono: false, brand: 'agy' } },
  { alias: 'agy', match: { file: 'agent-agy', mono: false, brand: 'agy' } },
  { alias: 'antigravity', match: { file: 'agent-agy', mono: false, brand: 'agy' } },
  {
    alias: 'opencode',
    match: { file: 'agent-opencode', mono: true, brand: 'opencode' },
  },
  {
    alias: 'open-code',
    match: { file: 'agent-opencode', mono: true, brand: 'opencode' },
  },
  { alias: 'oh-my-pi', match: { file: 'agent-omp', mono: true, brand: 'omp' } },
  { alias: 'ohmy-pi', match: { file: 'agent-omp', mono: true, brand: 'omp' } },
  { alias: 'omp', match: { file: 'agent-omp', mono: true, brand: 'omp' } },
  { alias: 'cursor-cli', match: { file: 'agent-cursor', mono: true, brand: 'cursor' } },
  { alias: 'cursor', match: { file: 'agent-cursor', mono: true, brand: 'cursor' } },
  { alias: 'zed-editor', match: { file: 'agent-zed', mono: true, brand: 'zed' } },
  { alias: 'zed', match: { file: 'agent-zed', mono: true, brand: 'zed' } },
  { alias: 'vs-code', match: { file: 'agent-vscode', mono: true, brand: 'vscode' } },
  {
    alias: 'visual-studio-code',
    match: { file: 'agent-vscode', mono: true, brand: 'vscode' },
  },
  { alias: 'vscode', match: { file: 'agent-vscode', mono: true, brand: 'vscode' } },
  { alias: 'cline', match: { file: 'agent-cline', mono: true, brand: 'cline' } },
  { alias: 'block-goose', match: { file: 'agent-goose', mono: true, brand: 'goose' } },
  { alias: 'goose', match: { file: 'agent-goose', mono: true, brand: 'goose' } },
  { alias: 'windsurf', match: { file: 'agent-windsurf', mono: true, brand: 'windsurf' } },
  { alias: 'codeium', match: { file: 'agent-windsurf', mono: true, brand: 'windsurf' } },
  { alias: 'kimi', match: { file: 'moonshot', mono: true, brand: 'kimi' } },
  { alias: 'pi', match: { file: 'agent-pi', mono: true, brand: 'pi' } },
];

const AGENT_EXACT_MAP: Record<string, BuiltinBrandMatch> = {};
const AGENT_SUBSTRING_RULES: Array<{ alias: string; match: BuiltinBrandMatch }> = [];
for (const rule of AGENT_ALIAS_RULES) {
  if (!(rule.alias in AGENT_EXACT_MAP)) {
    AGENT_EXACT_MAP[rule.alias] = rule.match;
  }
  if (rule.alias.length >= 4 && !AGENT_SUBSTRING_RULES.some((r) => r.alias === rule.alias)) {
    AGENT_SUBSTRING_RULES.push(rule);
  }
}
AGENT_SUBSTRING_RULES.sort((a, b) => b.alias.length - a.alias.length);

function matchAgentCandidate(input: string): BuiltinBrandMatch | null {
  const raw = (input || '').trim().toLowerCase();
  if (!raw || raw === 'custom-yaml' || raw === 'declarative' || raw === 'custom') {
    return null;
  }

  const exact = AGENT_EXACT_MAP[raw];
  if (exact) return exact;

  const compact = raw.replace(/[\s_-]+/g, '');
  if (compact && compact !== raw) {
    const compactExact = AGENT_EXACT_MAP[compact];
    if (compactExact) return compactExact;
  }

  const tokens = raw.split(/[^a-z0-9\u3400-\u9fff]+/).filter(Boolean);
  if (tokens.length > 1) {
    for (const rule of AGENT_ALIAS_RULES) {
      if (tokens.includes(rule.alias)) return rule.match;
    }
  }

  for (const rule of AGENT_SUBSTRING_RULES) {
    if (raw.includes(rule.alias)) return rule.match;
  }
  return null;
}

function resolveBuiltinAgentIcon(
  id?: string | null,
  name?: string | null
): BuiltinBrandMatch | null {
  const fromId = matchAgentCandidate(id || '');
  if (fromId) return fromId;
  return matchAgentCandidate(name || '');
}

export function AgentBrandIcon({
  id,
  name,
  size = 32,
}: {
  id: string;
  name?: string | null;
  size?: number;
}) {
  const match = resolveBuiltinAgentIcon(id, name);
  if (match) {
    return <BrandSvgTile match={match} size={size} />;
  }
  const label = (name || id || '?').trim();
  return <MonogramTile label={label} seed={id || label} size={size} />;
}
