import { useEffect, useMemo, useState } from 'preact/hooks';
import { api } from '../../lib/api';
import type { GroupMember, RoutingGroup } from '../../lib/types';
import { fmtCount } from '../../lib/utils/index.ts';
import { EmptyState } from '../../ui/EmptyState';
import { Modal } from '../../ui/Modal';
import { PlusIcon, RefreshIcon } from '../../ui/icons';
import { GroupEditorModal } from './GroupEditorModal';
import { DecisionLedger, RoutingGroupsFooter } from './GroupSummarySection';
import { TopologyCanvas } from './TopologyCanvas';
import { TopologyNodeDrawer } from './TopologyNodeDrawer';
import {
  type HoverFocus,
  type TopologyScope,
  type TopologySelectedNode,
  buildRoutingGraph,
  computeRoutingSpotlight,
  findHealthForTarget,
  isCooldownActive,
  memberKeyOf,
} from './routingGraph';
import { useAnimatedNodes } from './useAnimatedNodes';
import { useRoutingData } from './useRoutingData';
import styles from './routing.module.css';

export interface RoutingViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
  gatewayHost?: string;
  gatewayPort?: number;
}

export function RoutingView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onCountChange,
  gatewayHost = '127.0.0.1',
  gatewayPort = 3426,
}: RoutingViewProps) {
  const [scope, setScope] = useState<TopologyScope>('active');
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [hoverFocus, setHoverFocus] = useState<HoverFocus | null>(null);
  const [selectedNode, setSelectedNode] = useState<TopologySelectedNode | null>(null);
  const [drawerNowMs, setDrawerNowMs] = useState<number>(() => Date.now());

  const [showGroupModal, setShowGroupModal] = useState(false);
  const [editingGroup, setEditingGroup] = useState<RoutingGroup | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<RoutingGroup | null>(null);

  const {
    overview,
    groups,
    providers,
    agents,
    quotas,
    usageRecent,
    loading,
    liveNowMs,
    burstKeys,
    loadAll,
  } = useRoutingData({
    refreshSignal,
    autoRefresh,
    onNotify,
    onRefreshingChange,
    onCountChange,
  });

  const wiredAgents = useMemo(() => {
    return agents
      .filter((a) => a.wired && !a.port_drifted)
      .slice()
      .sort((a, b) => a.name.localeCompare(b.name));
  }, [agents]);

  const healthList = overview?.health || [];
  const decisions = overview?.recent_decisions || [];

  const graph = useMemo(
    () =>
      buildRoutingGraph({
        groups,
        providers,
        wiredAgents,
        decisions,
        usageRecent,
        healthList,
        quotas,
        scope,
        nowMs: liveNowMs,
      }),
    [groups, providers, wiredAgents, decisions, usageRecent, healthList, quotas, scope, liveNowMs]
  );

  const animSources = useAnimatedNodes(graph.sources, 280, 380);
  const animProviders = useAnimatedNodes(graph.providers, 280, 380);
  const animLeftEdges = useAnimatedNodes(graph.leftEdges, 240, 440);
  const animRightEdges = useAnimatedNodes(graph.rightEdges, 240, 440);

  useEffect(() => {
    if (!hoverFocus) return;
    const stillPresent =
      hoverFocus.kind === 'source'
        ? graph.sources.some((s) => s.id === hoverFocus.sourceId)
        : hoverFocus.kind === 'route'
          ? graph.hubRoutes.some((r) => r.id === hoverFocus.routeId)
          : graph.providers.some((p) => p.id === hoverFocus.providerId);
    if (!stillPresent) setHoverFocus(null);
  }, [hoverFocus, graph.sources, graph.hubRoutes, graph.providers]);

  useEffect(() => {
    if (!selectedNode) return;
    const stillPresent =
      selectedNode.kind === 'source'
        ? graph.sources.some((s) => s.id === selectedNode.sourceId)
        : graph.providers.some((p) => p.id === selectedNode.providerId);
    if (!stillPresent) setSelectedNode(null);
  }, [selectedNode, graph.sources, graph.providers]);

  useEffect(() => {
    if (!selectedNode) return;
    setDrawerNowMs(Date.now());
    const id = window.setInterval(() => setDrawerNowMs(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [selectedNode]);

  const effectiveFocus = useMemo<HoverFocus | null>(() => {
    if (hoverFocus) return hoverFocus;
    if (!selectedNode) return null;
    return selectedNode.kind === 'source'
      ? { kind: 'source', sourceId: selectedNode.sourceId }
      : { kind: 'provider', providerId: selectedNode.providerId };
  }, [hoverFocus, selectedNode]);

  const spotlight = useMemo(() => computeRoutingSpotlight(effectiveFocus, graph), [effectiveFocus, graph]);

  const needsOnboarding = providers.length === 0 && groups.length === 0;
  const hasAnyRoutingData =
    !needsOnboarding && (groups.length > 0 || graph.hubRoutes.length > 0 || graph.sources.length > 0);
  const enabledGroupCount = useMemo(() => groups.filter((g) => g.enabled).length, [groups]);

  const memberHealthStats = useMemo(() => {
    const seen = new Map<string, GroupMember>();
    for (const g of groups) {
      if (!g.enabled) continue;
      for (const m of g.members) {
        if (!m.enabled) continue;
        const mk = memberKeyOf(m);
        if (!seen.has(mk)) seen.set(mk, m);
      }
    }
    if (seen.size > 0) {
      let healthy = 0;
      for (const [mk, m] of seen) {
        const h = findHealthForTarget(mk, m.provider_id, m.model_id, healthList);
        if (!isCooldownActive(h) && (h?.consecutive_failures ?? 0) === 0) {
          healthy += 1;
        }
      }
      return { healthy, total: seen.size };
    }
    const total = healthList.length;
    const healthy = healthList.filter(
      (h) => !isCooldownActive(h) && h.consecutive_failures === 0
    ).length;
    return { healthy, total };
  }, [groups, healthList]);

  const avgLatency24h = useMemo(() => {
    const byProv = overview?.usage_24h?.by_provider || [];
    const totalReqs = byProv.reduce((acc, p) => acc + p.request_count, 0);
    if (totalReqs <= 0) return 0;
    const weighted = byProv.reduce((acc, p) => acc + p.avg_latency_ms * p.request_count, 0);
    return Math.round(weighted / totalReqs);
  }, [overview]);

  function openNewGroup() {
    setEditingGroup(null);
    setShowGroupModal(true);
  }

  function openEditGroup(g: RoutingGroup) {
    setEditingGroup(g);
    setShowGroupModal(true);
  }

  async function handleDeleteGroup() {
    if (!deleteTarget) return;
    const target = deleteTarget;
    try {
      await api.deleteGroup(target.id);
      onNotify(`已删除「${target.name}」`, 'ok');
      setDeleteTarget(null);
      await loadAll(true);
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '删除失败', 'danger');
    }
  }

  return (
    <div class="page-stack">
      {/* Minimal Architectural Page Header */}
      <div class="page-head">
        <h1 class="page-title">路由</h1>
        <div class="page-head-actions">
          <button
            type="button"
            class="icon-btn"
            onClick={() => void loadAll(false)}
            disabled={loading}
            title="刷新"
            aria-label="刷新"
          >
            <RefreshIcon size={14} class={loading ? 'spin' : ''} />
          </button>
          <button type="button" class="btn btn-primary" onClick={openNewGroup}>
            <PlusIcon size={13} />
            <span>新建路由组</span>
          </button>
        </div>
      </div>

      {/* Seamless 4-Column Hairline KPI Strip */}
      <div class="kpi-strip">
        <div class="kpi-cell">
          <div class="kpi-value">{fmtCount(enabledGroupCount)}</div>
          <div class="kpi-label">活跃路由组</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-value">
            {memberHealthStats.total > 0
              ? `${memberHealthStats.healthy} / ${memberHealthStats.total}`
              : '0 / 0'}
          </div>
          <div class="kpi-label">健康成员</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-value">
            {avgLatency24h > 0 ? `${avgLatency24h}ms` : fmtCount(graph.activeEdgeCount)}
          </div>
          <div class="kpi-label">{avgLatency24h > 0 ? '24h 均延迟' : '活跃链路'}</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-value">{fmtCount(wiredAgents.length)}</div>
          <div class="kpi-label">接入 Agent</div>
        </div>
      </div>

      {/* Empty State OR Unified Live Routing Topology */}
      {needsOnboarding ? (
        <EmptyState
          title="暂无供应商与路由组"
          description="先添加上游供应商并配置密钥，再创建路由组以启用多模型调度、配额节拍保持与自动故障转移。"
          action={
            <div class="row-wrap" style={{ justifyContent: 'center', gap: '8px' }}>
              <button type="button" class="btn btn-primary btn-sm" onClick={() => { window.location.hash = '#/providers'; }}>
                <span>添加供应商</span>
              </button>
              <button type="button" class="btn btn-sm" onClick={openNewGroup}>
                <PlusIcon size={12} />
                <span>新建路由组</span>
              </button>
            </div>
          }
        />
      ) : !hasAnyRoutingData ? (
        <EmptyState
          title="暂无路由组"
          description="创建路由组以编排多供应商模型、配额节拍调度与自动故障转移。"
          action={
            <button type="button" class="btn btn-primary btn-sm" onClick={openNewGroup}>
              <PlusIcon size={12} />
              <span>新建路由组</span>
            </button>
          }
        />
      ) : (
        <section class="panel-flat">
          <div class={`panel-head ${styles.topoPanelHead}`}>
            <div class={styles.topoHeadLeft}>
              <div class={styles.topoTitleGroup}>
                <span class={autoRefresh ? `${styles.topoLiveDot} ${styles.isLive}` : styles.topoLiveDot} aria-hidden="true" />
                <h2 class="section-title">实时拓扑</h2>
              </div>
              <div class="seg-group" role="tablist" aria-label="拓扑范围">
                <button type="button" role="tab" aria-selected={scope === 'active'} class={scope === 'active' ? 'seg-btn active' : 'seg-btn'} onClick={() => setScope('active')}>
                  实际使用
                </button>
                <button type="button" role="tab" aria-selected={scope === 'all'} class={scope === 'all' ? 'seg-btn active' : 'seg-btn'} onClick={() => setScope('all')}>
                  全部编排
                </button>
              </div>
            </div>
            <div class={styles.topoHeadRight}>
              <span class={`${styles.topoSummary} mono`}>
                {graph.providers.length} 供应商 · {graph.activeEdgeCount} 条活跃链路
              </span>
              <label class="switch" title="标签页可见时每 5 秒自动轮询">
                <input type="checkbox" checked={autoRefresh} onChange={(e) => setAutoRefresh((e.currentTarget as HTMLInputElement).checked)} />
                <span class="switch-track" />
                <span class="switch-label mono">5s</span>
              </label>
            </div>
          </div>

          <TopologyCanvas
            graph={graph}
            scope={scope}
            groupsCount={groups.length}
            quotasCount={quotas.length}
            healthCount={healthList.length}
            autoRefresh={autoRefresh}
            gatewayHost={gatewayHost}
            gatewayPort={gatewayPort}
            animSources={animSources}
            animProviders={animProviders}
            animLeftEdges={animLeftEdges}
            animRightEdges={animRightEdges}
            spotlight={spotlight}
            burstKeys={burstKeys}
            selectedNode={selectedNode}
            onHoverFocus={setHoverFocus}
            onEditGroup={openEditGroup}
            onSelectSource={(src) => setSelectedNode({ kind: 'source', sourceId: src.id })}
            onSelectProvider={(prov) => setSelectedNode({ kind: 'provider', providerId: prov.id })}
            onShowAllScope={() => setScope('all')}
          />

          <RoutingGroupsFooter
            groups={groups}
            liveGroupIds={graph.liveGroupIds}
            hubRoutes={graph.hubRoutes}
            onHoverFocus={setHoverFocus}
            onEditGroup={openEditGroup}
            onDeleteGroup={setDeleteTarget}
          />
        </section>
      )}

      <DecisionLedger
        decisions={decisions}
        groups={groups}
        providers={providers}
      />

      {selectedNode && (
        <TopologyNodeDrawer
          selectedNode={selectedNode}
          graph={graph}
          groups={groups}
          providers={providers}
          agents={agents}
          healthList={healthList}
          quotas={quotas}
          decisions={decisions}
          usageRecent={usageRecent}
          nowMs={Math.max(liveNowMs, drawerNowMs)}
          onClose={() => setSelectedNode(null)}
          onEditGroup={openEditGroup}
        />
      )}

      {/* Create / Edit Group Modal */}
      {showGroupModal && (
        <GroupEditorModal
          key={editingGroup ? editingGroup.id : '__new__'}
          editingGroup={editingGroup}
          groups={groups}
          providers={providers}
          onClose={() => setShowGroupModal(false)}
          onSaved={() => loadAll(true)}
          onNotify={onNotify}
        />
      )}

      {deleteTarget && (
        <Modal
          title="删除路由组"
          small
          onClose={() => setDeleteTarget(null)}
          footer={
            <>
              <button type="button" class="btn" onClick={() => setDeleteTarget(null)}>
                取消
              </button>
              <button
                type="button"
                class="btn btn-danger"
                onClick={() => void handleDeleteGroup()}
              >
                删除
              </button>
            </>
          }
        >
          <p style={{ margin: 0 }}>
            删除 <strong>{deleteTarget.name}</strong>（
            <code class="mono">group/{deleteTarget.id}</code>）？
          </p>
        </Modal>
      )}
    </div>
  );
}
