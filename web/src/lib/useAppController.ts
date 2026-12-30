import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import {
  ApiError,
  api,
  getStoredToken,
  isAbortError,
  setStoredToken,
  setUnauthorizedHandler,
} from './api';
import { restartGatewayAndWait } from './restart';
import { buildStatusBanners } from './statusBanners.ts';
import type { GatewayInfo, OverviewResponse } from './types';
import { parseTabFromHash } from './utils/index.ts';
import type { ToastItem } from '../ui/Toast';
import type { NavCounts, NavTab } from '../ui/TopBar';

const THEME_KEY = 'pica_theme';
const PRIVACY_KEY = 'pica_privacy_blur';

export const VALID_TABS: readonly NavTab[] = import.meta.env.DEV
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

export function useAppController() {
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
    const drifted = ov.drifted_agents_count ?? 0;
    setDriftedAgentsCount(drifted);
    if (drifted === 0) setDismissedDriftBanner(false);
  }, []);

  const loadAuxCounts = useCallback((signal?: AbortSignal) => {
    if (activeTabRef.current !== 'plugins') {
      api
        .plugins(signal)
        .then((list) => {
          if (signal?.aborted) return;
          setNavCounts((prev) => ({ ...prev, plugins: list.length }));
        })
        .catch(() => {
          // ignore plugin count fetch failures
        });
    }
    if (activeTabRef.current !== 'gateway') {
      api
        .clientKeys(signal)
        .then((list) => {
          if (signal?.aborted) return;
          setNavCounts((prev) => ({ ...prev, gateway: list.length }));
        })
        .catch(() => {
          // ignore client key count fetch failures
        });
    }
    if (activeTabRef.current !== 'quotas') {
      api
        .quotaCards(signal)
        .then((res) => {
          if (signal?.aborted) return;
          setNavCounts((prev) => ({ ...prev, quotas: res.cards.length }));
        })
        .catch(() => {
          // ignore quota card count fetch failures
        });
    }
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

  const handleDriftedCountChange = useCallback((count: number) => {
    setDriftedAgentsCount(count);
    if (count === 0) setDismissedDriftBanner(false);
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

  const statusBanners = useMemo(
    () =>
      buildStatusBanners({
        gateway,
        liveGatewayHost,
        liveGatewayPort,
        restartingGateway,
        onRestart: () => {
          void handleBannerRestart();
        },
        driftedAgentsCount,
        dismissedDriftBanner,
        activeTab: tab,
        onNavigateToAgents: () => setTab('agent'),
        onDismissDrift: () => setDismissedDriftBanner(true),
      }),
    [
      gateway,
      liveGatewayHost,
      liveGatewayPort,
      restartingGateway,
      handleBannerRestart,
      driftedAgentsCount,
      dismissedDriftBanner,
      tab,
      setTab,
    ]
  );

  return {
    tab,
    setTab,
    theme,
    toggleTheme,
    privacyBlur,
    togglePrivacy,
    version,
    authRequired,
    healthChecked,
    locked,
    authError,
    connectionError,
    hasToken,
    gateway,
    setGateway,
    secretBackend,
    navCounts,
    refreshSignal,
    refreshing,
    showSettings,
    setShowSettings,
    toasts,
    dismissToast,
    notify,
    handleRetryInit,
    handleUnlock,
    handleSkipAuth,
    handleRefresh,
    lockConsole,
    refreshHandlers,
    handleAgentCountChange,
    handleDriftedCountChange,
    handleProvidersCountChange,
    handleRoutingCountChange,
    handleClientKeysCountChange,
    handleQuotasCountChange,
    handlePluginsCountChange,
    liveGatewayHost,
    liveGatewayPort,
    statusBanners,
  };
}
