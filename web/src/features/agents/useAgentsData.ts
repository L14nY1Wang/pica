import { useCallback, useEffect, useMemo, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type {
  AgentStatus,
  DeclarativeAgentManifest,
  Profile,
  ProviderWithStatus,
  RoutingGroup,
} from '../../lib/types';
import { agentSortRank, isAgentDrifted } from './helpers';

export interface UseAgentsDataOptions {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
  onDriftedCountChange?: (count: number) => void;
  gatewayHost?: string;
  gatewayPort?: number;
}

export function useAgentsData({
  onNotify,
  refreshSignal,
  onRefreshingChange,
  onCountChange,
  onDriftedCountChange,
  gatewayHost,
  gatewayPort,
}: UseAgentsDataOptions) {
  const [agents, setAgents] = useState<AgentStatus[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [groups, setGroups] = useState<RoutingGroup[]>([]);
  const [providers, setProviders] = useState<ProviderWithStatus[]>([]);
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [declaratives, setDeclaratives] = useState<DeclarativeAgentManifest[]>([]);
  const [loading, setLoading] = useState(true);

  const [selectedModels, setSelectedModels] = useState<Record<string, string>>({});
  const [selectedModelLists, setSelectedModelLists] = useState<Record<string, string[]>>({});
  const [busyAgent, setBusyAgent] = useState<Record<string, string | null>>({});
  const [syncingCatalog, setSyncingCatalog] = useState(false);

  const loadAll = useCallback(
    async (silent = false, signal?: AbortSignal) => {
      if (!silent) setLoading(true);
      onRefreshingChange?.(true);
      try {
        const [a, g, p, pr, dec] = await Promise.all([
          api.agents(signal),
          api.groups(signal),
          api.providers(signal),
          api.profiles(signal),
          api.declarativeAgents(signal).catch((err) => {
            if (signal?.aborted || isAbortError(err)) throw err;
            return [] as DeclarativeAgentManifest[];
          }),
        ]);
        if (signal?.aborted) return;
        setAgents(a);
        setGroups(g);
        setProviders(p);
        setProfiles(pr);
        setDeclaratives(dec);
        setLoaded(true);
        setSelectedModels((prev) => {
          const next: Record<string, string> = { ...prev };
          for (const ag of a) {
            if (ag.current_model) {
              next[ag.id] = ag.current_model;
            } else if (ag.wired && !isAgentDrifted(ag, gatewayHost, gatewayPort)) {
              next[ag.id] = '';
            }
          }
          return next;
        });
        setSelectedModelLists((prev) => {
          const next: Record<string, string[]> = { ...prev };
          for (const ag of a) {
            if (ag.supports_multi_model) {
              next[ag.id] = Array.isArray(ag.current_models) ? ag.current_models : [];
            }
          }
          return next;
        });
      } catch (err) {
        if (signal?.aborted || isAbortError(err)) return;
        onNotify(err instanceof Error ? err.message : '加载失败', 'danger');
      } finally {
        if (!signal?.aborted) {
          setLoading(false);
          onRefreshingChange?.(false);
        }
      }
    },
    [onNotify, onRefreshingChange, gatewayHost, gatewayPort]
  );

  const reloadSilent = useCallback(() => loadAll(true), [loadAll]);

  useEffect(() => {
    const ac = new AbortController();
    void loadAll(refreshSignal > 0, ac.signal);
    return () => ac.abort();
  }, [loadAll, refreshSignal]);

  const declarativeById = useMemo(() => {
    const map = new Map<string, DeclarativeAgentManifest>();
    for (const d of declaratives) map.set(d.id, d);
    return map;
  }, [declaratives]);

  const defaultModelRef = useMemo(() => {
    const enabledGroup = groups.find((g) => g.enabled && g.members.length > 0);
    if (enabledGroup) return `group/${enabledGroup.id}`;
    for (const p of providers) {
      if (p.enabled && p.models.length > 0) return `${p.id}/${p.models[0].id}`;
    }
    return '';
  }, [groups, providers]);

  const { activeAgents, disconnectedAgents, uninstalledAgents, installedCount } = useMemo(() => {
    const cmp = (a: AgentStatus, b: AgentStatus) => {
      const diff = agentSortRank(a) - agentSortRank(b);
      return diff !== 0 ? diff : a.name.localeCompare(b.name);
    };
    const active: AgentStatus[] = [];
    const disconnected: AgentStatus[] = [];
    const uninstalled: AgentStatus[] = [];
    let installed = 0;
    for (const a of agents) {
      if (a.installed) installed += 1;
      if (a.wired || isAgentDrifted(a, gatewayHost, gatewayPort)) {
        active.push(a);
      } else if (a.installed) {
        disconnected.push(a);
      } else {
        uninstalled.push(a);
      }
    }
    return {
      activeAgents: active.sort(cmp),
      disconnectedAgents: disconnected.sort(cmp),
      uninstalledAgents: uninstalled.sort(cmp),
      installedCount: installed,
    };
  }, [agents, gatewayHost, gatewayPort]);

  const { wiredCount, driftedCount } = useMemo(() => {
    let wired = 0;
    let drifted = 0;
    for (const ag of agents) {
      if (isAgentDrifted(ag, gatewayHost, gatewayPort)) drifted += 1;
      else if (ag.wired) wired += 1;
    }
    return { wiredCount: wired, driftedCount: drifted };
  }, [agents, gatewayHost, gatewayPort]);

  useEffect(() => {
    if (loaded) onCountChange?.(wiredCount);
  }, [loaded, wiredCount, onCountChange]);

  useEffect(() => {
    if (loaded) onDriftedCountChange?.(driftedCount);
  }, [loaded, driftedCount, onDriftedCountChange]);

  function effectiveModel(agent: AgentStatus): string {
    const sel = (selectedModels[agent.id] || '').trim();
    if (sel) return sel;
    if (agent.current_model) return agent.current_model;
    return defaultModelRef;
  }

  function effectiveModelList(agent: AgentStatus): string[] {
    if (agent.id in selectedModelLists) return selectedModelLists[agent.id];
    return Array.isArray(agent.current_models) ? agent.current_models : [];
  }

  async function performWire(agent: AgentStatus, modelRef: string, silentSwitch = false) {
    if (!modelRef) {
      onNotify('请先选择模型', 'danger');
      return;
    }
    setBusyAgent((prev) => ({ ...prev, [agent.id]: 'wire' }));
    try {
      await api.wireAgent(agent.id, modelRef);
      setSelectedModels((prev) => ({ ...prev, [agent.id]: modelRef }));
      onNotify(silentSwitch ? `已切换至 ${modelRef}` : `已接入 ${agent.name}`, 'ok');
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '接入失败', 'danger');
    } finally {
      setBusyAgent((prev) => ({ ...prev, [agent.id]: null }));
    }
  }

  async function performWireModels(agent: AgentStatus, modelRefs: string[], silentSwitch = false) {
    const clean = Array.from(new Set(modelRefs.map((m) => m.trim()).filter(Boolean)));
    setBusyAgent((prev) => ({ ...prev, [agent.id]: 'wire' }));
    try {
      await api.wireAgent(agent.id, clean[0] || '', clean);
      setSelectedModelLists((prev) => ({ ...prev, [agent.id]: clean }));
      setSelectedModels((prev) => ({ ...prev, [agent.id]: clean[0] || '' }));
      const msg = silentSwitch
        ? clean.length > 0
          ? `已更新 ${agent.name} 注入模型（${clean.length} 个）`
          : `已清空 ${agent.name} 注入模型`
        : clean.length > 0
          ? `已接入 ${agent.name}（${clean.length} 个模型）`
          : `已接入 ${agent.name}（尚未选择注入模型）`;
      onNotify(msg, 'ok');
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '接入失败', 'danger');
    } finally {
      setBusyAgent((prev) => ({ ...prev, [agent.id]: null }));
    }
  }

  async function performDisconnect(agent: AgentStatus) {
    setBusyAgent((prev) => ({ ...prev, [agent.id]: 'disconnect' }));
    try {
      await api.disconnectAgent(agent.id);
      onNotify(`已断开 ${agent.name}`, 'ok');
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '断开失败', 'danger');
    } finally {
      setBusyAgent((prev) => ({ ...prev, [agent.id]: null }));
    }
  }

  async function handleSyncAgents() {
    if (syncingCatalog) return;
    setSyncingCatalog(true);
    try {
      const res = await api.syncAgents();
      const synced = res?.synced || [];
      onNotify(
        synced.length > 0 ? `已同步 ${synced.join('、')} 目录` : '暂无已接入 Agent 需要同步',
        synced.length > 0 ? 'ok' : 'info'
      );
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '同步目录失败', 'danger');
    } finally {
      setSyncingCatalog(false);
    }
  }

  return {
    agents,
    groups,
    providers,
    profiles,
    loading,
    busyAgent,
    syncingCatalog,
    declarativeById,
    activeAgents,
    disconnectedAgents,
    uninstalledAgents,
    installedCount,
    wiredCount,
    driftedCount,
    setSelectedModels,
    setSelectedModelLists,
    effectiveModel,
    effectiveModelList,
    performWire,
    performWireModels,
    performDisconnect,
    handleSyncAgents,
    reloadSilent,
  };
}
