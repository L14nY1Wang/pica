import type { AgentStatus } from '../../lib/types';
import { AGENT_PRIORITY_ORDER } from '../../lib/utils/index.ts';

export const YAML_TEMPLATE = `id: custom-agent
name: 自定义 Agent
protocol: openai_chat
detect_paths:
  - ~/.custom-agent/config.yaml
files:
  - path: ~/.custom-agent/config.yaml
    format: yaml
    set:
      provider.base_url: "{{gateway_url}}"
      provider.api_key: "{{api_key}}"
      provider.model: "{{model}}"
launch_hint: custom-agent run
`;

export function agentSortRank(agent: AgentStatus): number {
  const idx = AGENT_PRIORITY_ORDER.indexOf(agent.id);
  if (idx >= 0) return idx;
  if (agent.source === 'declarative_yaml') return 90;
  return 100;
}

export function isAgentDrifted(
  agent: AgentStatus,
  gatewayHost?: string,
  gatewayPort?: number
): boolean {
  if (typeof agent.port_drifted === 'boolean') return agent.port_drifted;
  if (agent.wired && agent.wired_gateway_url && gatewayHost && gatewayPort) {
    try {
      const parsed = new URL(agent.wired_gateway_url);
      const hostMatch = parsed.hostname === gatewayHost || parsed.hostname === 'localhost';
      const portNum = parsed.port ? Number(parsed.port) : parsed.protocol === 'https:' ? 443 : 80;
      if (!hostMatch || portNum !== gatewayPort) return true;
    } catch {
      return false;
    }
  }
  return false;
}
