import type { GatewayInfo } from './types.ts';
import type { StatusBannerItem } from '../ui/StatusBanner.tsx';
import type { NavTab } from '../ui/TopBar.tsx';

export interface BuildStatusBannersParams {
  gateway: GatewayInfo | null;
  liveGatewayHost?: string;
  liveGatewayPort?: number;
  restartingGateway: boolean;
  onRestart: () => void;
  driftedAgentsCount: number;
  dismissedDriftBanner: boolean;
  activeTab: NavTab;
  onNavigateToAgents: () => void;
  onDismissDrift: () => void;
}

export function buildStatusBanners({
  gateway,
  liveGatewayHost,
  liveGatewayPort,
  restartingGateway,
  onRestart,
  driftedAgentsCount,
  dismissedDriftBanner,
  activeTab,
  onNavigateToAgents,
  onDismissDrift,
}: BuildStatusBannersParams): StatusBannerItem[] {
  const items: StatusBannerItem[] = [];
  if (gateway?.restart_required) {
    const runtimeHost = liveGatewayHost ?? gateway.runtime_host ?? gateway.host;
    const runtimePort = liveGatewayPort ?? gateway.runtime_port ?? gateway.port;
    items.push({
      id: 'restart-required',
      tone: 'warn',
      title: '网关监听配置已修改，重启后生效',
      detail: `已保存 ${gateway.host}:${gateway.port}，当前仍运行在 ${runtimeHost}:${runtimePort}`,
      actionLabel: restartingGateway ? '重启中…' : '立即重启',
      actionDisabled: restartingGateway,
      onAction: onRestart,
    });
  }
  if (driftedAgentsCount > 0 && !dismissedDriftBanner && activeTab !== 'agent') {
    items.push({
      id: 'agent-port-drift',
      tone: 'warn',
      title: `${driftedAgentsCount} 个已接入 Agent 端口漂移`,
      detail: '本地配置文件仍指向旧网关地址，建议同步到当前监听端口。',
      actionLabel: '前往同步',
      onAction: onNavigateToAgents,
      onDismiss: onDismissDrift,
    });
  }
  return items;
}
