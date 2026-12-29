import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import {
  ApiError,
  api,
  getStoredToken,
  isAbortError,
  setStoredToken,
  setUnauthorizedHandler,
} from './api';
import { AgentsView } from './components/AgentsView';
import { AuthGate } from './components/AuthGate';
import { GatewayView } from './components/GatewayView';
import { PluginsView } from './components/PluginsView';
import { ProvidersView } from './components/ProvidersView';
import { QuotasView } from './components/QuotasView';
import { RedactView } from './components/RedactView';
import { RoutingView } from './components/RoutingView';
import { SettingsModal } from './components/SettingsModal';
import { ToastContainer, type ToastItem } from './components/Toast';
import { TopBar, type NavCounts, type NavTab } from './components/TopBar';
import { UsageView } from './components/UsageView';
import { MoonIcon, PicaLogo, SunIcon } from './icons';
import type { GatewayInfo, OverviewResponse } from './types';
import { parseTabFromHash } from './utils';

const THEME_KEY = 'pica_theme';
const PRIVACY_KEY = 'pica_privacy_blur';

const VALID_TABS: readonly NavTab[] = [
  'agent',
  'providers',
  'routing',
  'gateway',
  'quotas',
  'usage',
  'redact',
  'plugins',
];

/**
 * Defaults to Obsidian Studio Dark Mode, respecting explicit saved preference.
 */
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

  // Sync tab with browser Back/Forward hash navigation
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

  // Apply theme attribute on <html>
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  // Apply privacy blur attribute on <html>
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

  // Register global 401 handler
  useEffect(() => {
    setUnauthorizedHandler(() => {
      setHasToken(false);
      overviewLoadedRef.current = false;
      setLocked(true);
      setAuthError('本地密钥无效或已过期，请重新解锁');
    });
    return () => setUnauthorizedHandler(null);
  }, []);

  // Probe health and decide lock/connection state (hash token already bootstrapped in main.tsx)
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
            // Preserve stored token on transient network/restart errors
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

  // Refresh overview & sidebar counts on manual refresh or unlock without preloaded overview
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

  // Tab-scoped stable refreshing callbacks so unmounting/switching tabs never clobbers the active tab's spinner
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
