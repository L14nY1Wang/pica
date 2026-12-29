import { useProviderWebIcon } from '../../lib/providerIcons';
import {
  BrandSvgTile,
  GroupRouteTile,
  MonogramTile,
  WebIconTile,
  type BuiltinBrandMatch,
} from './tile';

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
