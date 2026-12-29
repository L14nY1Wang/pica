import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../api';
import type {
  AgentStatus,
  DeclarativeAgentManifest,
  Profile,
  ProviderWithStatus,
  RoutingGroup,
} from '../types';
import {
  AgentBrandIcon,
  ChevronDownIcon,
  CopyIcon,
  PicaLogo,
  PlusIcon,
  ProviderBrandIcon,
  RefreshIcon,
  TrashIcon,
  XIcon,
} from '../icons';
import {
  AGENT_PRIORITY_ORDER,
  PRIMARY_AGENT_IDS,
  copyTextToClipboard,
  describeTargetModel,
  fmtCount,
  shortenHomePath,
} from '../utils';
import { CopyButton } from './CopyButton';
import { Modal } from './Modal';
import { ModelPicker } from './ModelPicker';

interface AgentsViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
  gatewayHost?: string;
  gatewayPort?: number;
}

const YAML_TEMPLATE = `id: custom-agent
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

function agentSortRank(agent: AgentStatus): number {
  const idx = AGENT_PRIORITY_ORDER.indexOf(agent.id);
  if (idx >= 0) return idx;
  if (agent.source === 'declarative_yaml') return 90;
  return 100;
}

function isAgentDrifted(agent: AgentStatus, gatewayHost?: string, gatewayPort?: number): boolean {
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

export function AgentsView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onCountChange,
  gatewayHost,
  gatewayPort,
}: AgentsViewProps) {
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
  const [expandedDetails, setExpandedDetails] = useState<Record<string, boolean>>({});
  const [showUninstalled, setShowUninstalled] = useState(false);

  const [pickerAgentId, setPickerAgentId] = useState<string | null>(null);
  const [pickerRect, setPickerRect] = useState<{
    top: number;
    bottom: number;
    left: number;
    right: number;
    width: number;
  } | null>(null);

  const [showCapture, setShowCapture] = useState(false);
  const [captureName, setCaptureName] = useState('');
  const [capturing, setCapturing] = useState(false);
  const [busyProfile, setBusyProfile] = useState<string | null>(null);
  const captureInputRef = useRef<HTMLInputElement>(null);

  const [showYamlModal, setShowYamlModal] = useState(false);
  const [editingYamlId, setEditingYamlId] = useState<string | null>(null);
  const [yamlDraft, setYamlDraft] = useState(YAML_TEMPLATE);
  const [savingYaml, setSavingYaml] = useState(false);
  const [syncingCatalog, setSyncingCatalog] = useState(false);
  const [deleteYamlTarget, setDeleteYamlTarget] = useState<{ id: string; name: string } | null>(
    null
  );

  const loadAll = useCallback(
    async (silent = false, signal?: AbortSignal) => {
      if (!silent) {
        setLoading(true);
      }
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

  useEffect(() => {
    const ac = new AbortController();
    void loadAll(refreshSignal > 0, ac.signal);
    return () => ac.abort();
  }, [loadAll, refreshSignal]);

  useEffect(() => {
    if (!showCapture) return;
    const timer = window.setTimeout(() => captureInputRef.current?.focus(), 30);
    return () => window.clearTimeout(timer);
  }, [showCapture]);

  const declarativeById = useMemo(() => {
    const map = new Map<string, DeclarativeAgentManifest>();
    for (const d of declaratives) map.set(d.id, d);
    return map;
  }, [declaratives]);

  const defaultModelRef = useMemo(() => {
    const enabledGroup = groups.find((g) => g.enabled && g.members.length > 0);
    if (enabledGroup) return `group/${enabledGroup.id}`;
    for (const p of providers) {
      if (p.enabled && p.models.length > 0) {
        return `${p.id}/${p.models[0].id}`;
      }
    }
    return '';
  }, [groups, providers]);

  const installedAgents = useMemo(() => {
    return agents
      .filter((a) => a.installed)
      .slice()
      .sort((a, b) => {
        const ra = agentSortRank(a);
        const rb = agentSortRank(b);
        if (ra !== rb) return ra - rb;
        return a.name.localeCompare(b.name);
      });
  }, [agents]);

  const uninstalledAgents = useMemo(() => {
    return agents
      .filter((a) => !a.installed)
      .slice()
      .sort((a, b) => {
        const ra = agentSortRank(a);
        const rb = agentSortRank(b);
        if (ra !== rb) return ra - rb;
        return a.name.localeCompare(b.name);
      });
  }, [agents]);

  const { wiredCount, driftedCount } = useMemo(() => {
    let wired = 0;
    let drifted = 0;
    for (const ag of agents) {
      if (isAgentDrifted(ag, gatewayHost, gatewayPort)) {
        drifted += 1;
      } else if (ag.wired) {
        wired += 1;
      }
    }
    return { wiredCount: wired, driftedCount: drifted };
  }, [agents, gatewayHost, gatewayPort]);

  useEffect(() => {
    if (loaded) onCountChange?.(wiredCount);
  }, [loaded, wiredCount, onCountChange]);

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
      if (silentSwitch) {
        onNotify(
          clean.length > 0 ? `已更新 ${agent.name} 注入模型（${clean.length} 个）` : `已清空 ${agent.name} 注入模型`,
          'ok'
        );
      } else {
        onNotify(
          clean.length > 0
            ? `已接入 ${agent.name}（${clean.length} 个模型）`
            : `已接入 ${agent.name}（尚未选择注入模型）`,
          'ok'
        );
      }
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

  function handleConnect(agent: AgentStatus) {
    if (busyAgent[agent.id]) return;
    if (agent.supports_multi_model) {
      const list = effectiveModelList(agent);
      void performWireModels(agent, list, false);
      return;
    }
    const target = effectiveModel(agent);
    if (!target) {
      onNotify('请先选择模型', 'info');
      openPickerFor(agent);
      return;
    }
    void performWire(agent, target, false);
  }

  function openPickerFor(agent: AgentStatus, e?: MouseEvent) {
    const btn = e?.currentTarget as HTMLElement | null;
    if (btn) {
      const r = btn.getBoundingClientRect();
      setPickerRect({
        top: r.top,
        bottom: r.bottom,
        left: r.left,
        right: r.right,
        width: r.width,
      });
    } else {
      setPickerRect(null);
    }
    setPickerAgentId(agent.id);
  }

  function handlePickerSelect(modelRef: string) {
    const agentId = pickerAgentId;
    setPickerAgentId(null);
    if (!agentId) return;
    setSelectedModels((prev) => ({ ...prev, [agentId]: modelRef }));
    const ag = agents.find((a) => a.id === agentId);
    if (!ag) return;
    const drifted = isAgentDrifted(ag, gatewayHost, gatewayPort);
    if (ag.wired && !drifted) {
      void performWire(ag, modelRef, true);
    } else {
      onNotify(`已选模型 ${modelRef}`, 'info');
    }
  }

  function handlePickerConfirmMulti(modelRefs: string[]) {
    const agentId = pickerAgentId;
    setPickerAgentId(null);
    if (!agentId) return;
    const clean = Array.from(new Set(modelRefs.map((m) => m.trim()).filter(Boolean)));
    setSelectedModelLists((prev) => ({ ...prev, [agentId]: clean }));
    setSelectedModels((prev) => ({ ...prev, [agentId]: clean[0] || '' }));
    const ag = agents.find((a) => a.id === agentId);
    if (!ag) return;
    const drifted = isAgentDrifted(ag, gatewayHost, gatewayPort);
    if (ag.wired && !drifted) {
      void performWireModels(ag, clean, true);
    } else {
      onNotify(
        clean.length > 0 ? `已选 ${clean.length} 个模型，点击「接入」生效` : '已清空模型选择',
        'info'
      );
    }
  }

  async function handleCaptureProfile(e?: Event) {
    e?.preventDefault();
    const name = captureName.trim();
    if (!name) return;
    setCapturing(true);
    try {
      await api.captureProfile(name);
      onNotify(`已保存方案「${name}」`, 'ok');
      setCaptureName('');
      setShowCapture(false);
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '保存失败', 'danger');
    } finally {
      setCapturing(false);
    }
  }

  async function handleApplyProfile(pr: Profile) {
    setBusyProfile(pr.name);
    try {
      await api.applyProfile(pr.name);
      onNotify(`已应用「${pr.name}」`, 'ok');
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '应用失败', 'danger');
    } finally {
      setBusyProfile(null);
    }
  }

  async function handleDeleteProfile(pr: Profile) {
    setBusyProfile(pr.name);
    try {
      await api.deleteProfile(pr.name);
      onNotify(`已删除「${pr.name}」`, 'ok');
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '删除失败', 'danger');
    } finally {
      setBusyProfile(null);
    }
  }

  async function handleSyncAgents() {
    if (syncingCatalog) return;
    setSyncingCatalog(true);
    try {
      const res = await api.syncAgents();
      const synced = res?.synced || [];
      if (synced.length > 0) {
        onNotify(`已同步 ${synced.join('、')} 目录`, 'ok');
      } else {
        onNotify('暂无已接入 Agent 需要同步', 'info');
      }
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '同步目录失败', 'danger');
    } finally {
      setSyncingCatalog(false);
    }
  }

  async function handleSaveYaml(e: Event) {
    e.preventDefault();
    if (!yamlDraft.trim()) return;
    setSavingYaml(true);
    try {
      if (editingYamlId) {
        const updated = await api.updateDeclarativeAgent(editingYamlId, yamlDraft);
        onNotify(`已更新「${updated.name}」`, 'ok');
      } else {
        const created = await api.createDeclarativeAgent(yamlDraft);
        onNotify(`已创建「${created.name}」`, 'ok');
      }
      setShowYamlModal(false);
      setEditingYamlId(null);
      setYamlDraft(YAML_TEMPLATE);
      await loadAll(true);
    } catch (err) {
      onNotify(
        err instanceof Error ? err.message : editingYamlId ? '保存失败' : '创建失败',
        'danger'
      );
    } finally {
      setSavingYaml(false);
    }
  }

  async function handleConfirmDeleteYaml() {
    if (!deleteYamlTarget) return;
    const target = deleteYamlTarget;
    try {
      await api.deleteDeclarativeAgent(target.id);
      onNotify(`已删除「${target.name}」`, 'ok');
      setDeleteYamlTarget(null);
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '删除失败', 'danger');
    }
  }

  function renderAgentRow(agent: AgentStatus) {
    const drifted = isAgentDrifted(agent, gatewayHost, gatewayPort);
    const isWired = agent.wired && !drifted;
    const isPrimary = PRIMARY_AGENT_IDS.includes(agent.id);
    const isYaml = agent.source === 'declarative_yaml';
    const busy = busyAgent[agent.id];
    const isMulti = Boolean(agent.supports_multi_model);
    const multiList = isMulti ? effectiveModelList(agent) : [];
    const effective = isMulti ? multiList[0] || '' : effectiveModel(agent);
    const desc = describeTargetModel(effective, groups, providers);
    const pillTitle = isMulti
      ? multiList.length === 0
        ? '未选模型'
        : multiList.length === 1
          ? desc.title
          : `已选 ${multiList.length} 个模型`
      : desc.title;
    const pillTooltip = isMulti
      ? multiList.length > 0
        ? `已选模型 (${multiList.length})：\n${multiList.join('\n')}`
        : '点击勾选要注入的模型（默认不注入）'
      : desc.raw
        ? `模型：${desc.raw}`
        : '选择模型';
    const yamlManifest = isYaml ? declarativeById.get(agent.id) : undefined;
    const hasDrawer =
      Boolean(agent.launch_hint) ||
      agent.config_paths.length > 0 ||
      Boolean(yamlManifest) ||
      Boolean(drifted && agent.wired_gateway_url);
    const drawerOpen = !!expandedDetails[agent.id];
    const drawerLabel =
      agent.launch_hint && agent.config_paths.length === 0 ? '启动命令' : '配置路径';
    const pillProv =
      desc.kind === 'provider'
        ? providers.find((p) => p.id === desc.brandId)
        : undefined;

    return (
      <div key={agent.id} class={isWired ? 'agent-row wired' : 'agent-row'}>
        <div class="agent-row-main">
          <div class="agent-left">
            <div class="brand-tile">
              <AgentBrandIcon id={agent.id} name={agent.name} size={30} />
            </div>
            <div class="agent-info">
              <div class="agent-title-line">
                <span class="agent-name">{agent.name}</span>
                {isYaml && <span class="tag-pill yaml">YAML</span>}
                {isPrimary && !agent.installed && <span class="tag-pill muted">未安装</span>}
              </div>

              <div class="agent-status-line">
                {drifted ? (
                  <>
                    <span class="status-dot warn" />
                    <span class="status-text warn">端口漂移</span>
                    {agent.wired_gateway_url && (
                      <span
                        class="agent-drift-url mono"
                        title={`当前配置指向旧网关地址：${agent.wired_gateway_url}`}
                      >
                        {agent.wired_gateway_url}
                      </span>
                    )}
                  </>
                ) : isWired ? (
                  <>
                    <span class="status-dot ok" />
                    <span class="status-text ok">已接入</span>
                    {agent.launch_hint && (
                      <button
                        type="button"
                        class="launch-chip mono"
                        title={`复制命令：${agent.launch_hint}`}
                        onClick={async (e) => {
                          e.stopPropagation();
                          const ok = await copyTextToClipboard(agent.launch_hint || '');
                          if (ok) onNotify(`已复制 ${agent.launch_hint}`, 'ok');
                        }}
                      >
                        <span>{agent.launch_hint}</span>
                        <CopyIcon size={10} />
                      </button>
                    )}
                  </>
                ) : (
                  <>
                    <span class="status-dot muted" />
                    <span class="status-text muted">未接入</span>
                  </>
                )}
              </div>
            </div>
          </div>

          <div class="agent-right">
            <div class="agent-picker-group">
              <button
                type="button"
                class={isWired ? 'model-pill active' : 'model-pill'}
                title={pillTooltip}
                onClick={(e) => openPickerFor(agent, e)}
              >
                <ProviderBrandIcon
                  id={desc.brandId}
                  baseUrl={pillProv?.base_url}
                  iconUrl={pillProv?.icon_url}
                  name={pillProv?.name}
                  size={16}
                  allowWebFetch={desc.kind !== 'none' && desc.kind !== 'custom'}
                />
                <span class="model-pill-text">
                  <span class="model-pill-title">{pillTitle}</span>
                </span>
                <ChevronDownIcon size={12} class="model-pill-chev" />
              </button>
            </div>

            <div class="row-wrap" style={{ gap: '4px' }}>
              {hasDrawer && (
                <button
                  type="button"
                  class="btn btn-ghost btn-xs"
                  onClick={() =>
                    setExpandedDetails((prev) => ({ ...prev, [agent.id]: !prev[agent.id] }))
                  }
                >
                  <span>{drawerLabel}</span>
                  <ChevronDownIcon size={11} class={drawerOpen ? 'flip' : ''} />
                </button>
              )}

              {isWired ? (
                <button
                  type="button"
                  class="btn btn-ghost btn-xs"
                  disabled={!!busy}
                  onClick={() => void performDisconnect(agent)}
                >
                  {busy === 'disconnect' ? '断开中…' : '断开'}
                </button>
              ) : (
                <button
                  type="button"
                  class="btn btn-secondary btn-xs"
                  disabled={!!busy}
                  onClick={() => handleConnect(agent)}
                >
                  {busy === 'wire' ? (drifted ? '同步中…' : '接入中…') : drifted ? '同步' : '接入'}
                </button>
              )}

              {isYaml && yamlManifest && (
                <button
                  type="button"
                  class="btn btn-ghost btn-xs"
                  onClick={() => {
                    setEditingYamlId(yamlManifest.id);
                    setYamlDraft(yamlManifest.yaml);
                    setShowYamlModal(true);
                  }}
                >
                  编辑 YAML
                </button>
              )}

              {isYaml && (
                <button
                  type="button"
                  class="icon-btn danger"
                  title="删除 YAML"
                  aria-label="删除 YAML"
                  onClick={() => setDeleteYamlTarget({ id: agent.id, name: agent.name })}
                >
                  <TrashIcon size={13} />
                </button>
              )}
            </div>
          </div>
        </div>

        {drawerOpen && hasDrawer && (
          <div class="agent-paths-detail">
            {drifted && agent.wired_gateway_url && (
              <div class="path-bullet" title={agent.wired_gateway_url}>
                <span class="tiny-text nowrap status-text warn">旧网关地址</span>
                <code class="mono path-short">{agent.wired_gateway_url}</code>
                <CopyButton text={agent.wired_gateway_url} label="复制旧地址" iconOnly />
              </div>
            )}
            {agent.launch_hint && (
              <div class="path-bullet" title={agent.launch_hint}>
                <span class="tiny-text nowrap">启动命令</span>
                <code class="mono path-short">{agent.launch_hint}</code>
                <CopyButton text={agent.launch_hint} label="复制命令" iconOnly />
              </div>
            )}
            {agent.config_paths.map((cp) => (
              <div key={cp} class="path-bullet" title={cp}>
                <span class="path-dot">•</span>
                <code class="mono path-short privacy-sensitive">{shortenHomePath(cp)}</code>
                <CopyButton text={cp} label="复制路径" iconOnly />
              </div>
            ))}
            {yamlManifest && <pre class="yaml-pre mono">{yamlManifest.yaml}</pre>}
          </div>
        )}
      </div>
    );
  }

  const pickerAgent = pickerAgentId ? agents.find((a) => a.id === pickerAgentId) : null;

  return (
    <div class="page-stack">
      <header class="page-head">
        <h1 class="page-title">Agent</h1>
        <div class="page-head-actions">
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            disabled={syncingCatalog}
            onClick={() => void handleSyncAgents()}
          >
            <RefreshIcon size={12} class={syncingCatalog ? 'spin' : ''} />
            <span>{syncingCatalog ? '同步中…' : '同步目录'}</span>
          </button>
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            onClick={() => {
              setEditingYamlId(null);
              setYamlDraft(YAML_TEMPLATE);
              setShowYamlModal(true);
            }}
          >
            <PlusIcon size={12} />
            <span>自定义 YAML</span>
          </button>
          <button
            type="button"
            class="btn btn-primary btn-sm"
            onClick={() => setShowCapture((v) => !v)}
          >
            <span>保存方案</span>
          </button>
        </div>
      </header>

      <div class="kpi-strip">
        <div class="kpi-cell">
          <div class="kpi-label">已接入</div>
          <div class="kpi-value">{fmtCount(wiredCount)}</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-label">已检测</div>
          <div class="kpi-value">{fmtCount(installedAgents.length)}</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-label">端口漂移</div>
          <div
            class="kpi-value"
            style={driftedCount > 0 ? { color: 'var(--warn)' } : undefined}
          >
            {fmtCount(driftedCount)}
          </div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-label">配置方案</div>
          <div class="kpi-value">{fmtCount(profiles.length)}</div>
        </div>
      </div>

      {(profiles.length > 0 || showCapture) && (
        <section class="panel-flat">
          <div class="profiles-bar" style={{ borderTop: 'none' }}>
            <div class="profiles-bar-left">
              <span class="profiles-label">配置方案</span>
              <div class="profile-chips">
                {profiles.length === 0 ? (
                  <span class="profiles-empty">无</span>
                ) : (
                  profiles.map((pr) => {
                    const summary =
                      Object.keys(pr.agent_models).length === 0
                        ? '无已接入 Agent'
                        : Object.entries(pr.agent_models)
                            .map(([aid, mref]) => `${aid} → ${mref}`)
                            .join('\n');
                    const applying = busyProfile === pr.name;
                    return (
                      <span key={pr.name} class="profile-chip-wrap">
                        <button
                          type="button"
                          class="profile-chip"
                          title={`应用「${pr.name}」\n${summary}`}
                          disabled={applying}
                          onClick={() => void handleApplyProfile(pr)}
                        >
                          {applying ? '应用中…' : pr.name}
                        </button>
                        <button
                          type="button"
                          class="profile-chip-del"
                          title={`删除 ${pr.name}`}
                          aria-label={`删除 ${pr.name}`}
                          disabled={applying}
                          onClick={() => void handleDeleteProfile(pr)}
                        >
                          <XIcon size={10} />
                        </button>
                      </span>
                    );
                  })
                )}
              </div>
            </div>

            {showCapture && (
              <div class="profiles-bar-right">
                <form class="profile-capture-form" onSubmit={handleCaptureProfile}>
                  <input
                    ref={captureInputRef}
                    type="text"
                    class="input profile-capture-input"
                    placeholder="方案名称"
                    value={captureName}
                    onInput={(e) => setCaptureName((e.currentTarget as HTMLInputElement).value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Escape') {
                        setShowCapture(false);
                        setCaptureName('');
                      }
                    }}
                  />
                  <button
                    type="submit"
                    class="btn btn-primary btn-sm"
                    disabled={capturing || !captureName.trim()}
                  >
                    {capturing ? '保存中…' : '保存'}
                  </button>
                  <button
                    type="button"
                    class="btn btn-ghost btn-sm"
                    onClick={() => {
                      setShowCapture(false);
                      setCaptureName('');
                    }}
                  >
                    取消
                  </button>
                </form>
              </div>
            )}
          </div>
        </section>
      )}

      {agents.length === 0 && !loading ? (
        <div class="empty-state-art">
          <PicaLogo size={42} />
          <p class="empty-state-title">暂无 Agent</p>
        </div>
      ) : (
        <section class="ledger-card">
          {installedAgents.length > 0 ? (
            <div class="agent-rows">
              {installedAgents.map((a) => renderAgentRow(a))}
            </div>
          ) : (
            <div class="empty-state" style={{ border: 'none', borderRadius: 0 }}>
              未检测到已安装 Agent
            </div>
          )}

          {uninstalledAgents.length > 0 && (
            <div class="uninstalled-section">
              <button
                type="button"
                class="uninstalled-toggle"
                onClick={() => setShowUninstalled((v) => !v)}
              >
                <span>
                  {showUninstalled
                    ? '收起未安装 ▴'
                    : `未安装 ${uninstalledAgents.length} ▾`}
                </span>
              </button>
              {showUninstalled && (
                <div class="agent-rows">
                  {uninstalledAgents.map((a) => renderAgentRow(a))}
                </div>
              )}
            </div>
          )}
        </section>
      )}

      {pickerAgentId && (
        <ModelPicker
          anchorRect={pickerRect}
          groups={groups}
          providers={providers}
          currentValue={pickerAgent ? effectiveModel(pickerAgent) : ''}
          onSelect={handlePickerSelect}
          multi={Boolean(pickerAgent?.supports_multi_model)}
          selectedValues={pickerAgent ? effectiveModelList(pickerAgent) : []}
          onConfirmMulti={handlePickerConfirmMulti}
          onClose={() => setPickerAgentId(null)}
        />
      )}

      {showYamlModal && (
        <Modal
          title={editingYamlId ? `编辑 YAML 适配器 · ${editingYamlId}` : '自定义 YAML 适配器'}
          wide
          onClose={() => {
            setShowYamlModal(false);
            setEditingYamlId(null);
          }}
          footer={
            <>
              <button
                type="button"
                class="btn"
                onClick={() => {
                  setShowYamlModal(false);
                  setEditingYamlId(null);
                }}
                disabled={savingYaml}
              >
                取消
              </button>
              <button
                type="submit"
                form="add-yaml-form"
                class="btn btn-primary"
                disabled={savingYaml || !yamlDraft.trim()}
              >
                {editingYamlId
                  ? savingYaml
                    ? '保存中…'
                    : '保存'
                  : savingYaml
                    ? '创建中…'
                    : '创建'}
              </button>
            </>
          }
        >
          <form id="add-yaml-form" class="stack" onSubmit={handleSaveYaml}>
            <div class="field">
              <label class="field-label" for="yaml-editor">
                YAML
              </label>
              <textarea
                id="yaml-editor"
                class="textarea mono"
                style={{ minHeight: '260px' }}
                value={yamlDraft}
                onInput={(e) => setYamlDraft((e.currentTarget as HTMLTextAreaElement).value)}
              />
              <span class="tiny-text mono">
                {'{{gateway_url}}'} · {'{{api_key}}'} · {'{{model}}'} · {'{{models}}'}
              </span>
            </div>
          </form>
        </Modal>
      )}

      {deleteYamlTarget && (
        <Modal
          title="删除自定义适配器"
          small
          onClose={() => setDeleteYamlTarget(null)}
          footer={
            <>
              <button
                type="button"
                class="btn"
                onClick={() => setDeleteYamlTarget(null)}
              >
                取消
              </button>
              <button
                type="button"
                class="btn btn-danger"
                onClick={() => void handleConfirmDeleteYaml()}
              >
                删除
              </button>
            </>
          }
        >
          <p style={{ margin: 0 }}>
            删除 <strong>{deleteYamlTarget.name}</strong>（<code class="mono">{deleteYamlTarget.id}</code>）？
          </p>
        </Modal>
      )}
    </div>
  );
}
