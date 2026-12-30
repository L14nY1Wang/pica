import { AgentsView } from './features/agents';
import { GatewayView } from './features/gateway';
import { PluginsView } from './features/plugins';
import { ProvidersView } from './features/providers';
import { QuotasView } from './features/quotas';
import { RedactView } from './features/redact';
import { RoutingView } from './features/routing';
import { SettingsModal } from './features/settings';
import { UsageView } from './features/usage';
import { useAppController } from './lib/useAppController';
import { ConnectionGate } from './ui/ConnectionGate';
import { DesignShowcase } from './ui/DesignShowcase';
import { StatusBannerStack } from './ui/StatusBanner';
import { ToastContainer } from './ui/Toast';
import { TopBar } from './ui/TopBar';

export function App() {
  const c = useAppController();

  if (!c.healthChecked || c.connectionError || c.locked) {
    return (
      <ConnectionGate
        healthChecked={c.healthChecked}
        connectionError={c.connectionError}
        locked={c.locked}
        version={c.version}
        gatewayAddress={
          c.gateway ? `${c.liveGatewayHost}:${c.liveGatewayPort}` : undefined
        }
        authError={c.authError}
        authRequired={c.authRequired}
        theme={c.theme}
        onToggleTheme={c.toggleTheme}
        onRetryInit={c.handleRetryInit}
        onUnlock={c.handleUnlock}
        onSkipAuth={c.handleSkipAuth}
        toasts={c.toasts}
        onDismissToast={c.dismissToast}
      />
    );
  }

  return (
    <div class="app-shell">
      <TopBar
        active={c.tab}
        onChange={c.setTab}
        theme={c.theme}
        onToggleTheme={c.toggleTheme}
        privacyBlur={c.privacyBlur}
        onTogglePrivacy={c.togglePrivacy}
        onRefresh={c.handleRefresh}
        refreshing={c.refreshing}
        onOpenSettings={() => c.setShowSettings(true)}
        gateway={c.gateway}
        gatewayHost={c.liveGatewayHost}
        gatewayPort={c.liveGatewayPort}
        counts={c.navCounts}
        onNotify={c.notify}
      />

      <main class="workspace">
        <StatusBannerStack items={c.statusBanners} />

        {c.tab === 'agent' && (
          <AgentsView
            onNotify={c.notify}
            refreshSignal={c.refreshSignal}
            onRefreshingChange={c.refreshHandlers.agent}
            onCountChange={c.handleAgentCountChange}
            onDriftedCountChange={c.handleDriftedCountChange}
            gatewayHost={c.liveGatewayHost}
            gatewayPort={c.liveGatewayPort}
          />
        )}
        {c.tab === 'providers' && (
          <ProvidersView
            onNotify={c.notify}
            refreshSignal={c.refreshSignal}
            onRefreshingChange={c.refreshHandlers.providers}
            onCountChange={c.handleProvidersCountChange}
          />
        )}
        {c.tab === 'routing' && (
          <RoutingView
            onNotify={c.notify}
            refreshSignal={c.refreshSignal}
            onRefreshingChange={c.refreshHandlers.routing}
            onCountChange={c.handleRoutingCountChange}
            gatewayHost={c.liveGatewayHost}
            gatewayPort={c.liveGatewayPort}
          />
        )}
        {c.tab === 'gateway' && (
          <GatewayView
            gateway={c.gateway}
            secretBackend={c.secretBackend}
            onGatewayUpdated={(info) => c.setGateway(info)}
            onNotify={c.notify}
            refreshSignal={c.refreshSignal}
            onRefreshingChange={c.refreshHandlers.gateway}
            onRefresh={c.handleRefresh}
            onClientKeysCountChange={c.handleClientKeysCountChange}
          />
        )}
        {c.tab === 'quotas' && (
          <QuotasView
            onNotify={c.notify}
            refreshSignal={c.refreshSignal}
            onRefreshingChange={c.refreshHandlers.quotas}
            onCountChange={c.handleQuotasCountChange}
          />
        )}
        {c.tab === 'redact' && (
          <RedactView
            onNotify={c.notify}
            refreshSignal={c.refreshSignal}
            onRefreshingChange={c.refreshHandlers.redact}
          />
        )}
        {c.tab === 'usage' && (
          <UsageView
            onNotify={c.notify}
            refreshSignal={c.refreshSignal}
            onRefreshingChange={c.refreshHandlers.usage}
            onOpenQuotas={() => c.setTab('quotas')}
          />
        )}
        {c.tab === 'plugins' && (
          <PluginsView
            onNotify={c.notify}
            refreshSignal={c.refreshSignal}
            onRefreshingChange={c.refreshHandlers.plugins}
            onCountChange={c.handlePluginsCountChange}
          />
        )}
        {import.meta.env.DEV && c.tab === 'design' && (
          <DesignShowcase
            theme={c.theme}
            onToggleTheme={c.toggleTheme}
            onNotify={c.notify}
          />
        )}
      </main>

      {c.showSettings && (
        <SettingsModal
          onClose={() => c.setShowSettings(false)}
          onNotify={c.notify}
          gateway={c.gateway}
          secretBackend={c.secretBackend}
          version={c.version}
          hasToken={c.hasToken}
          authRequired={c.authRequired}
          onLock={c.lockConsole}
          onGatewayUpdated={(info) => c.setGateway(info)}
          onRefresh={c.handleRefresh}
          onOpenGateway={() => c.setTab('gateway')}
        />
      )}

      <ToastContainer items={c.toasts} onDismiss={c.dismissToast} />
    </div>
  );
}
