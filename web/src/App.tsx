import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { AgentsView } from './features/agents';
import { GatewayView } from './features/gateway';
import { PluginsView } from './features/plugins';
import { ProvidersView } from './features/providers';
import { QuotasView } from './features/quotas';
import { RedactView } from './features/redact';
import { RoutingView } from './features/routing';
import { SettingsModal } from './features/settings';
import { UsageView } from './features/usage';
import {
  ApiError,
  api,
  getStoredToken,
  isAbortError,
  setStoredToken,
  setUnauthorizedHandler,
} from './lib/api';
import { restartGatewayAndWait } from './lib/restart';
import type { GatewayInfo, OverviewResponse } from './lib/types';
import { parseTabFromHash } from './lib/utils/index.ts';
import { AuthGate } from './ui/AuthGate';
import { DesignShowcase } from './ui/DesignShowcase';
import { MoonIcon, PicaLogo, SunIcon } from './ui/icons';
import { StatusBannerStack, type StatusBannerItem } from './ui/StatusBanner';
import { ToastContainer, type ToastItem } from './ui/Toast';
import { TopBar, type NavCounts, type NavTab } from './ui/TopBar';

const THEME_KEY = 'pica_theme';
const PRIVACY_KEY = 'pica_privacy_blur';

const VALID_TABS: readonly NavTab[] = import.meta.env.DEV
  ? ['agent', 'providers', 'routing', 'gateway', 'quotas', 'usage', 'redact', 'plugins', 'design']
  : ['agent', 'providers', 'routing', 'gateway', 'quotas', 'usage', 'redact', 'plugins'];

function resolveInitialTheme(): 'dark' | 'light' {
  try {
    const saved = localStorage.getItem(THEME_KEY);
    if (saved === 'dark' || saved === 'light') return saved;
  } catch {
    // ignore
  }
  return 'dark';
}

function resolveInitialPrivacy(): boolean {
  try {
    return sessionStorage.getItem(PRIVACY_KEY) === 'on';
  } catch {
    return false;
  }
}

function resolveInitialTab(): NavTab {
  if (typeof window === 'undefined') return 'agent';
  return parseTabFromHash(window.location.hash, VALID_TABS, 'agent');
}

export function App() {
  const [tab, setTabState] = useState<NavTab>(resolveInitialTab);
  const [theme, setTheme] = useState<'dark' | 'light'>(resolveInitialTheme);
  const [privacyBlur, setPrivacyBlur] = useState<boolean>(resolveInitialPrivacy);
  const [version, setVersion] = useState<string>('');
  const [authRequired, setAuthRequired] = useState<boolean>(true);
  const [healthChecked, setHealthChecked] = useState<boolean>(false);
  const [locked, setLocked] = useState<boolean>(true);
  const [authError, setAuthError] = useState<string | undefined>(undefined);
  const [connectionError, setConnectionError] = useState<string | null>(null);
  const [initRetrySeq, setInitRetrySeq] = useState<number>(0);
  const [hasToken, setHasToken] = useState<boolean>(Boolean(getStoredToken()));

  const [gateway, setGateway] = useState<GatewayInfo | null>(null);
  const [secretBackend, setSecretBackend] = useState<string>('');
  const [navCounts, setNavCounts] = useState<NavCounts>({});
  const [driftedAgentsCount, setDriftedAgentsCount] = useState<number>(0);
  const [dismissedDriftBanner, setDismissedDriftBanner] = useState<boolean>(false);
  const [restartingGateway, setRestartingGateway] = useState<boolean>(false);

  const [refreshSignal, setRefreshSignal] = useState<number>(0);
  const [refreshing, setRefreshing] = useState<boolean>(false);
  const [showSettings, setShowSettings] = useState<boolean>(false);

  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const toastSeq = useRef(0);
  const overviewLoadedRef = useRef(false);
  const activeTabRef = useRef<NavTab>(tab);
  activeTabRef.current = tab;

  const setTab = useCallback((next: NavTab) => {
    setTabState((prev) => {
      if (prev !== next) setRefreshing(false);
      return next;
    });
    const targetHash = `#/${next}`;
    if (window.location.hash !== targetHash) {
      window.location.hash = targetHash;
    }
  }, []);

  useEffect(() => {
    const onHashChange = () => {
      const next = parseTabFromHash(window.location.hash, VALID_TABS, 'agent');
      setTabState((prev) => {
        if (prev !== next) setRefreshing(false);
        return next;
      });
    };
    window.addEventListener('hashchange', onHashChange);
    return () => window.removeEventListener('hashchange', onHashChange);
  }, []);

  const dismissToast = useCallback((id: number) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  const notify = useCallback(
    (message: string, kind: 'ok' | 'danger' | 'info' = 'info') => {
      const id = ++toastSeq.current;
      setToasts((prev) => [...prev.slice(-3), { id, kind, message }]);
      window.setTimeout(() => {
        setToasts((prev) => prev.filter((t) => t.id !== id));
      }, 4200);
    },
    []
  );

  const applyOverview = useCallback((ov: OverviewResponse) => {
    setGateway(ov.gateway);
    setSecretBackend(ov.secret_backend);
    setNavCounts((prev) => ({
      ...prev,
      agent: ov.wired_agents_count,
      providers: ov.providers_count,
      routing: ov.groups_count,
    }));
  }, []);

  const loadAuxCounts = useCallback((signal?: AbortSignal) => {
    api
      .agents(signal)
      .then((list) => {
        if (signal?.aborted) return;
        const drifted = list.filter((a) => a.wired && a.port_drifted).length;
        setDriftedAgentsCount(drifted);
        if (drifted === 0) setDismissedDriftBanner(false);
      })
      .catch(() => {
        // ignore agent drift fetch failures
      });
    api
      .plugins(signal)
      .then((list) => {
        if (signal?.aborted) return;
        setNavCounts((prev) => ({ ...prev, plugins: list.length }));
      })
      .catch(() => {
        // ignore plugin count fetch failures
      });
    api
      .clientKeys(signal)
      .then((list) => {
        if (signal?.aborted) return;
        setNavCounts((prev) => ({ ...prev, gateway: list.length }));
      })
      .catch(() => {
        // ignore client key count fetch failures
      });
    api
      .quotaCards(signal)
      .then((res) => {
        if (signal?.aborted) return;
        setNavCounts((prev) => ({ ...prev, quotas: res.cards.length }));
      })
      .catch(() => {
        // ignore quota card count fetch failures
      });
  }, []);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  useEffect(() => {
    if (privacyBlur) {
      document.documentElement.dataset.privacyBlur = 'on';
    } else {
      delete document.documentElement.dataset.privacyBlur;
    }
  }, [privacyBlur]);

  const toggleTheme = useCallback(() => {
    setTheme((prev) => {
      const next = prev === 'dark' ? 'light' : 'dark';
      try {
        localStorage.setItem(THEME_KEY, next);
      } catch {
        // ignore
      }
      return next;
    });
  }, []);

  const togglePrivacy = useCallback(() => {
    setPrivacyBlur((prev) => {
      const next = !prev;
      try {
        if (next) sessionStorage.setItem(PRIVACY_KEY, 'on');
        else sessionStorage.removeItem(PRIVACY_KEY);
      } catch {
        // ignore
      }
      return next;
    });
  }, []);

  const lockConsole = useCallback(() => {
    setStoredToken(null);
    setHasToken(false);
    overviewLoadedRef.current = false;
    setLocked(true);
    setAuthError(undefined);
    setShowSettings(false);
  }, []);

  useEffect(() => {
    setUnauthorizedHandler(() => {
      setHasToken(false);
      overviewLoadedRef.current = false;
      setLocked(true);
      setAuthError('本地密钥无效或已过期，请重新解锁');
    });
    return () => setUnauthorizedHandler(null);
  }, []);

  useEffect(() => {
    const ac = new AbortController();

    async function init() {
      let needAuth = true;
      try {
        const h = await api.health(ac.signal);
        needAuth = Boolean(h.auth_required);
        if (!ac.signal.aborted) {
          setVersion(h.version || '');
          setAuthRequired(needAuth);
          setConnectionError(null);
        }
      } catch (err) {
        if (ac.signal.aborted || isAbortError(err)) return;
        if (err instanceof ApiError && err.status === 0) {
          setConnectionError(err.message);
          setHealthChecked(true);
          return;
        }
        notify(err instanceof Error ? err.message : '无法读取 /api/health', 'danger');
      }

      if (ac.signal.aborted) return;

      const token = getStoredToken();
      if (!needAuth) {
        try {
          const ov = await api.overview(ac.signal);
          if (!ac.signal.aborted) {
            applyOverview(ov);
            overviewLoadedRef.current = true;
          }
        } catch (err) {
          if (ac.signal.aborted || isAbortError(err)) return;
          if (err instanceof ApiError && err.status === 0) {
            setConnectionError(err.message);
            setHealthChecked(true);
            return;
          }
        }
        if (!ac.signal.aborted) {
          loadAuxCounts(ac.signal);
          setLocked(false);
          setAuthError(undefined);
          setConnectionError(null);
        }
      } else if (token) {
        try {
          const ov = await api.overview(ac.signal);
          if (!ac.signal.aborted) {
            applyOverview(ov);
            overviewLoadedRef.current = true;
            loadAuxCounts(ac.signal);
            setHasToken(true);
            setLocked(false);
            setAuthError(undefined);
            setConnectionError(null);
          }
        } catch (err) {
          if (ac.signal.aborted || isAbortError(err)) return;
          if (err instanceof ApiError && err.status === 0) {
            setConnectionError(err.message);
            setHealthChecked(true);
            return;
          }
          overviewLoadedRef.current = false;
          setLocked(true);
          setHasToken(false);
          setAuthError(
            err instanceof Error ? err.message : '本地密钥验证失败，请重新解锁'
          );
        }
      } else {
        overviewLoadedRef.current = false;
        setLocked(true);
        setAuthError(undefined);
        setConnectionError(null);
      }

      if (!ac.signal.aborted) {
        setHealthChecked(true);
      }
    }

    void init();
    return () => {
      ac.abort();
    };
  }, [applyOverview, loadAuxCounts, notify, initRetrySeq]);

  useEffect(() => {
    if (locked || connectionError) return;
    if (refreshSignal === 0 && overviewLoadedRef.current) return;

    const ac = new AbortController();
    api
      .overview(ac.signal)
      .then((ov) => {
        if (!ac.signal.aborted) {
          applyOverview(ov);
          overviewLoadedRef.current = true;
        }
      })
      .catch(() => {
        // ignore
      });
    loadAuxCounts(ac.signal);

    return () => {
      ac.abort();
    };
  }, [locked, connectionError, refreshSignal, applyOverview, loadAuxCounts]);

  const handleRetryInit = useCallback(() => {
    setConnectionError(null);
    setHealthChecked(false);
    setInitRetrySeq((v) => v + 1);
  }, []);

  const handleUnlock = useCallback(
    async (token: string) => {
      const trimmed = token.trim();
      if (!trimmed) return;
      setStoredToken(trimmed);
      try {
        const ov = await api.overview();
        applyOverview(ov);
        overviewLoadedRef.current = true;
        loadAuxCounts();
        setHasToken(true);
        setLocked(false);
        setAuthError(undefined);
        setConnectionError(null);
      } catch (err) {
        if (!(err instanceof ApiError && err.status === 0)) {
          setStoredToken(null);
          setHasToken(false);
        }
        overviewLoadedRef.current = false;
        throw err instanceof Error ? err : new Error('解锁失败');
      }
    },
    [applyOverview, loadAuxCounts]
  );

  const handleSkipAuth = useCallback(() => {
    overviewLoadedRef.current = false;
    setLocked(false);
    setAuthError(undefined);
  }, []);

  const handleRefresh = useCallback(() => {
    setRefreshSignal((v) => v + 1);
  }, []);

  const handleBannerRestart = useCallback(async () => {
    if (restartingGateway) return;
    setRestartingGateway(true);
    try {
      await restartGatewayAndWait({ onStatus: notify });
    } catch (err) {
      notify(err instanceof Error ? err.message : '重启网关失败', 'danger');
      setRestartingGateway(false);
    }
  }, [restartingGateway, notify]);

  const refreshHandlers = useMemo(() => {
    const map = {} as Record<NavTab, (busy: boolean) => void>;
    for (const t of VALID_TABS) {
      map[t] = (busy: boolean) => {
        if (activeTabRef.current === t) {
          setRefreshing(busy);
        }
      };
    }
    return map;
  }, []);

  const handleAgentCountChange = useCallback((count: number) => {
    setNavCounts((prev) => (prev.agent === count ? prev : { ...prev, agent: count }));
  }, []);

  const handleProvidersCountChange = useCallback((count: number) => {
    setNavCounts((prev) => (prev.providers === count ? prev : { ...prev, providers: count }));
  }, []);

  const handleRoutingCountChange = useCallback((count: number) => {
    setNavCounts((prev) => (prev.routing === count ? prev : { ...prev, routing: count }));
  }, []);

  const handleClientKeysCountChange = useCallback((count: number) => {
    setNavCounts((prev) => (prev.gateway === count ? prev : { ...prev, gateway: count }));
  }, []);

  const handleQuotasCountChange = useCallback((count: number) => {
    setNavCounts((prev) => (prev.quotas === count ? prev : { ...prev, quotas: count }));
  }, []);

  const handlePluginsCountChange = useCallback((count: number) => {
    setNavCounts((prev) => (prev.plugins === count ? prev : { ...prev, plugins: count }));
  }, []);

  const liveGatewayHost = gateway?.runtime_host || gateway?.host;
  const liveGatewayPort = gateway?.runtime_port ?? gateway?.port;

  const statusBanners = useMemo<StatusBannerItem[]>(() => {
    const items: StatusBannerItem[] = [];
    if (gateway?.restart_required) {
      items.push({
        id: 'restart-required',
        tone: 'warn',
        title: '网关监听配置已修改，重启后生效',
        detail: `已保存 ${gateway.host}:${gateway.port}，当前仍运行在 ${liveGatewayHost}:${liveGatewayPort}`,
        actionLabel: restartingGateway ? '重启中…' : '立即重启',
        actionDisabled: restartingGateway,
        onAction: () => {
          void handleBannerRestart();
        },
      });
    }
    if (driftedAgentsCount > 0 && !dismissedDriftBanner && tab !== 'agent') {
      items.push({
        id: 'agent-port-drift',
        tone: 'warn',
        title: `${driftedAgentsCount} 个已接入 Agent 端口漂移`,
        detail: '本地配置文件仍指向旧网关地址，建议同步到当前监听端口。',
        actionLabel: '前往同步',
        onAction: () => setTab('agent'),
        onDismiss: () => setDismissedDriftBanner(true),
      });
    }
    return items;
  }, [
    gateway,
    liveGatewayHost,
    liveGatewayPort,
    restartingGateway,
    handleBannerRestart,
    driftedAgentsCount,
    dismissedDriftBanner,
    tab,
    setTab,
  ]);

  if (!healthChecked) {
    return (
      <div class="auth-gate">
        <div class="auth-stage">
          <PicaLogo size={56} class="auth-emblem" />
          <div class="auth-meta mono">正在连接…</div>
        </div>
      </div>
    );
  }

  if (connectionError) {
    return (
      <>
        <div class="auth-gate">
          <button
            type="button"
            class="auth-theme-toggle"
            title={theme === 'dark' ? '浅色外观' : '深色外观'}
            aria-label="切换外观"
            onClick={toggleTheme}
          >
            {theme === 'dark' ? <SunIcon size={15} /> : <MoonIcon size={15} />}
          </button>
          <div class="auth-stage">
            <PicaLogo size={64} class="auth-emblem" />
            <h1 class="auth-title">pica</h1>
            <div class="callout callout-danger auth-error" role="alert">
              {connectionError}
            </div>
            <button type="button" class="btn btn-primary" onClick={handleRetryInit}>
              重试
            </button>
          </div>
        </div>
        <ToastContainer items={toasts} onDismiss={dismissToast} />
      </>
    );
  }

  if (locked) {
    return (
      <>
        <AuthGate
          version={version}
          gatewayAddress={gateway ? `${liveGatewayHost}:${liveGatewayPort}` : undefined}
          error={authError}
          theme={theme}
          onToggleTheme={toggleTheme}
          onSubmit={handleUnlock}
          canSkipAuth={!authRequired}
          onUseNoAuth={handleSkipAuth}
        />
        <ToastContainer items={toasts} onDismiss={dismissToast} />
      </>
    );
  }

  return (
    <div class="app-shell">
      <TopBar
        active={tab}
        onChange={setTab}
        theme={theme}
        onToggleTheme={toggleTheme}
        privacyBlur={privacyBlur}
        onTogglePrivacy={togglePrivacy}
        onRefresh={handleRefresh}
        refreshing={refreshing}
        onOpenSettings={() => setShowSettings(true)}
        gateway={gateway}
        gatewayHost={liveGatewayHost}
        gatewayPort={liveGatewayPort}
        counts={navCounts}
        onNotify={notify}
      />

      <main class="workspace">
        <StatusBannerStack items={statusBanners} />

        {tab === 'agent' && (
          <AgentsView
            onNotify={notify}
            refreshSignal={refreshSignal}
            onRefreshingChange={refreshHandlers.agent}
            onCountChange={handleAgentCountChange}
            gatewayHost={liveGatewayHost}
            gatewayPort={liveGatewayPort}
          />
        )}
        {tab === 'providers' && (
          <ProvidersView
            onNotify={notify}
            refreshSignal={refreshSignal}
            onRefreshingChange={refreshHandlers.providers}
            onCountChange={handleProvidersCountChange}
          />
        )}
        {tab === 'routing' && (
          <RoutingView
            onNotify={notify}
            refreshSignal={refreshSignal}
            onRefreshingChange={refreshHandlers.routing}
            onCountChange={handleRoutingCountChange}
            gatewayHost={liveGatewayHost}
            gatewayPort={liveGatewayPort}
          />
        )}
        {tab === 'gateway' && (
          <GatewayView
            gateway={gateway}
            secretBackend={secretBackend}
            onGatewayUpdated={(info) => setGateway(info)}
            onNotify={notify}
            refreshSignal={refreshSignal}
            onRefreshingChange={refreshHandlers.gateway}
            onRefresh={handleRefresh}
            onClientKeysCountChange={handleClientKeysCountChange}
          />
        )}
        {tab === 'quotas' && (
          <QuotasView
            onNotify={notify}
            refreshSignal={refreshSignal}
            onRefreshingChange={refreshHandlers.quotas}
            onCountChange={handleQuotasCountChange}
          />
        )}
        {tab === 'redact' && (
          <RedactView
            onNotify={notify}
            refreshSignal={refreshSignal}
            onRefreshingChange={refreshHandlers.redact}
          />
        )}
        {tab === 'usage' && (
          <UsageView
            onNotify={notify}
            refreshSignal={refreshSignal}
            onRefreshingChange={refreshHandlers.usage}
            onOpenQuotas={() => setTab('quotas')}
          />
        )}
        {tab === 'plugins' && (
          <PluginsView
            onNotify={notify}
            refreshSignal={refreshSignal}
            onRefreshingChange={refreshHandlers.plugins}
            onCountChange={handlePluginsCountChange}
          />
        )}
        {import.meta.env.DEV && tab === 'design' && (
          <DesignShowcase
            theme={theme}
            onToggleTheme={toggleTheme}
            onNotify={notify}
          />
        )}
      </main>

      {showSettings && (
        <SettingsModal
          onClose={() => setShowSettings(false)}
          onNotify={notify}
          gateway={gateway}
          secretBackend={secretBackend}
          version={version}
          hasToken={hasToken}
          authRequired={authRequired}
          onLock={lockConsole}
          onGatewayUpdated={(info) => setGateway(info)}
          onRefresh={handleRefresh}
          onOpenGateway={() => setTab('gateway')}
        />
      )}

      <ToastContainer items={toasts} onDismiss={dismissToast} />
    </div>
  );
}
