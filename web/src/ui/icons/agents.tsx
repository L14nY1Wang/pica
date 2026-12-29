import { BrandSvgTile, MonogramTile, type BuiltinBrandMatch } from './tile';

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

export interface AgentBrandIconProps {
  id: string;
  name?: string | null;
  size?: number;
}

export function AgentBrandIcon({ id, name, size = 32 }: AgentBrandIconProps) {
  const match = resolveBuiltinAgentIcon(id, name);
  if (match) {
    return <BrandSvgTile match={match} size={size} />;
  }
  const label = (name || id || '?').trim();
  return <MonogramTile label={label} seed={id || label} size={size} />;
}
