import type { GatewayInfo } from '../lib/types';
import {
  EyeIcon,
  EyeOffIcon,
  GearIcon,
  MoonIcon,
  PicaLogo,
  RefreshIcon,
  SunIcon,
} from './icons';
import { copyTextToClipboard } from '../lib/utils/index.ts';

export type NavTab =
  | 'agent'
  | 'providers'
  | 'routing'
  | 'gateway'
  | 'quotas'
  | 'usage'
  | 'redact'
  | 'plugins'
  | 'design';

export interface NavCounts {
  agent?: number;
  providers?: number;
  routing?: number;
  gateway?: number;
  quotas?: number;
  usage?: number;
  redact?: number;
  plugins?: number;
  design?: number;
}

export interface TopBarProps {
  active: NavTab;
  onChange: (tab: NavTab) => void;
  theme: 'dark' | 'light';
  onToggleTheme: () => void;
  privacyBlur: boolean;
  onTogglePrivacy: () => void;
  onRefresh: () => void;
  refreshing: boolean;
  onOpenSettings: () => void;
  gateway?: GatewayInfo | null;
  gatewayHost?: string;
  gatewayPort?: number;
  counts?: NavCounts;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  showDesignTab?: boolean;
  showDesignLink?: boolean;
}

const CORE_NAV_TABS: Array<{ id: NavTab; label: string }> = [
  { id: 'agent', label: 'Agent' },
  { id: 'providers', label: '供应商' },
  { id: 'routing', label: '路由' },
  { id: 'gateway', label: '网关' },
  { id: 'quotas', label: '额度' },
  { id: 'usage', label: '用量' },
  { id: 'redact', label: '脱敏' },
  { id: 'plugins', label: '插件' },
];

const DESIGN_TAB: { id: NavTab; label: string } = {
  id: 'design',
  label: '设计系统',
};

function formatNavCount(value?: number): string | null {
  if (typeof value !== 'number' || value <= 0) return null;
  return String(value).padStart(2, '0');
}

export function TopBar({
  active,
  onChange,
  theme,
  onToggleTheme,
  privacyBlur,
  onTogglePrivacy,
  onRefresh,
  refreshing,
  onOpenSettings,
  gateway,
  gatewayHost = '127.0.0.1',
  gatewayPort = 3426,
  counts,
  onNotify,
  showDesignTab,
  showDesignLink,
}: TopBarProps) {
  const includeDesign = showDesignTab ?? showDesignLink ?? Boolean(import.meta.env.DEV);
  const navTabs = includeDesign ? [...CORE_NAV_TABS, DESIGN_TAB] : CORE_NAV_TABS;

  const displayHost = gateway?.runtime_host || gateway?.host || gatewayHost;
  const displayPort = gateway?.runtime_port ?? gateway?.port ?? gatewayPort;
  const addr = `${displayHost}:${displayPort}`;
  const isWildcard = displayHost === '0.0.0.0' || displayHost === '::' || displayHost === '[::]';
  const copyHost = isWildcard
    ? gateway?.lan_addresses?.[0] || '127.0.0.1'
    : displayHost;
  const copyUrl = `http://${copyHost}:${displayPort}`;
  const lanEnabled = Boolean(gateway?.lan_enabled);
  const restartRequired = Boolean(gateway?.restart_required);
  const lanTooltip = gateway?.lan_addresses?.length
    ? `局域网共享已启用：${gateway.lan_addresses.map((ip) => `http://${ip}:${displayPort}`).join(', ')}`
    : '局域网共享已启用';
  const restartTooltip = restartRequired && gateway
    ? `当前监听 ${addr}，已保存 ${gateway.host}:${gateway.port}，重启 pica 后生效`
    : undefined;

  async function copyAddr() {
    const ok = await copyTextToClipboard(copyUrl);
    if (ok) onNotify(`已复制 ${copyUrl}`, 'ok');
  }

  return (
    <aside class="sidebar" aria-label="主导航侧栏">
      {/* Brand + live gateway address */}
      <div class="sidebar-brand">
        <div class="sidebar-brand-row">
          <PicaLogo size={26} />
          <span class="brand-word">pica</span>
          {lanEnabled && (
            <span class="sidebar-lan-pill mono" title={lanTooltip}>
              LAN
            </span>
          )}
        </div>
        <button
          type="button"
          class="sidebar-addr-btn"
          title={restartTooltip ? `${restartTooltip} · 点击复制 ${copyUrl}` : `点击复制 ${copyUrl}`}
          aria-label={`网关地址 ${addr}，点击复制`}
          onClick={() => void copyAddr()}
        >
          <span class={restartRequired ? 'live-dot warn' : 'live-dot'} />
          <span class="mono sidebar-addr-text">{addr}</span>
          {restartRequired && (
            <span class="sidebar-restart-tag" title={restartTooltip}>
              需重启
            </span>
          )}
        </button>
      </div>

      {/* Architectural vertical navigation rail */}
      <nav class="sidebar-nav" aria-label="主导航">
        {navTabs.map((t) => {
          const countText = formatNavCount(counts?.[t.id]);
          const isActive = active === t.id;
          const showLanBadge = t.id === 'gateway' && lanEnabled;
          const devTag = t.id === 'design' && !countText ? 'DEV' : null;
          return (
            <button
              key={t.id}
              type="button"
              class={isActive ? 'sidebar-nav-item active' : 'sidebar-nav-item'}
              aria-current={isActive ? 'page' : undefined}
              onClick={() => onChange(t.id)}
            >
              <span class="sidebar-nav-label">{t.label}</span>
              {(showLanBadge || countText || devTag) && (
                <span class="sidebar-nav-meta">
                  {showLanBadge && (
                    <span class="sidebar-nav-lan mono" title={lanTooltip}>
                      <span class="sidebar-nav-lan-dot" />
                      LAN
                    </span>
                  )}
                  {(countText || devTag) && (
                    <span class="sidebar-nav-count mono">{countText ?? devTag}</span>
                  )}
                </span>
              )}
            </button>
          );
        })}
      </nav>

      {/* Bottom utility dock */}
      <div class="sidebar-dock" role="toolbar" aria-label="控制台工具">
        <button
          type="button"
          class={privacyBlur ? 'sidebar-dock-btn active' : 'sidebar-dock-btn'}
          title={privacyBlur ? '隐私打码已开启（悬停可查看）' : '隐私打码'}
          aria-label="隐私打码"
          aria-pressed={privacyBlur}
          onClick={onTogglePrivacy}
        >
          {privacyBlur ? <EyeOffIcon size={15} /> : <EyeIcon size={15} />}
        </button>
        <button
          type="button"
          class="sidebar-dock-btn"
          title="刷新"
          aria-label="刷新"
          onClick={onRefresh}
        >
          <RefreshIcon size={15} class={refreshing ? 'spin' : ''} />
        </button>
        <button
          type="button"
          class="sidebar-dock-btn"
          title={theme === 'dark' ? '浅色外观' : '深色外观'}
          aria-label="切换外观"
          onClick={onToggleTheme}
        >
          {theme === 'dark' ? <SunIcon size={15} /> : <MoonIcon size={15} />}
        </button>
        <button
          type="button"
          class="sidebar-dock-btn"
          title="设置"
          aria-label="设置"
          onClick={onOpenSettings}
        >
          <GearIcon size={15} />
        </button>
      </div>
    </aside>
  );
}
