import { useState } from 'preact/hooks';
import type { AgentStatus } from '../../lib/types';
import { fmtCount } from '../../lib/utils/index.ts';
import { EmptyState } from '../../ui/EmptyState';
import { ModelPicker } from '../../ui/ModelPicker';
import { PlusIcon, RefreshIcon } from '../../ui/icons';
import { AgentRow } from './AgentRow';
import { DeclarativeAgentModal, DeleteDeclarativeModal } from './DeclarativeAgentModal';
import { ProfilesBar } from './ProfilesBar';
import { YAML_TEMPLATE, isAgentDrifted } from './helpers';
import { useAgentsData } from './useAgentsData';
import styles from './agents.module.css';

export interface AgentsViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
  onCountChange?: (count: number) => void;
  onDriftedCountChange?: (count: number) => void;
  gatewayHost?: string;
  gatewayPort?: number;
}

export function AgentsView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
  onCountChange,
  onDriftedCountChange,
  gatewayHost,
  gatewayPort,
}: AgentsViewProps) {
  const {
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
  } = useAgentsData({
    onNotify,
    refreshSignal,
    onRefreshingChange,
    onCountChange,
    onDriftedCountChange,
    gatewayHost,
    gatewayPort,
  });

  const [expandedDetails, setExpandedDetails] = useState<Record<string, boolean>>({});
  const [showDisconnected, setShowDisconnected] = useState<boolean | null>(null);
  const [showUninstalled, setShowUninstalled] = useState(false);
  const disconnectedExpanded = showDisconnected ?? activeAgents.length === 0;

  const [pickerAgentId, setPickerAgentId] = useState<string | null>(null);
  const [pickerRect, setPickerRect] = useState<{
    top: number;
    bottom: number;
    left: number;
    right: number;
    width: number;
  } | null>(null);

  const [showCapture, setShowCapture] = useState(false);
  const [yamlModal, setYamlModal] = useState<{ id: string | null; yaml: string } | null>(null);
  const [deleteYamlTarget, setDeleteYamlTarget] = useState<{ id: string; name: string } | null>(
    null
  );

  function openPickerFor(agent: AgentStatus, e?: MouseEvent) {
    const btn = e?.currentTarget as HTMLElement | null;
    if (btn) {
      const r = btn.getBoundingClientRect();
      setPickerRect({ top: r.top, bottom: r.bottom, left: r.left, right: r.right, width: r.width });
    } else {
      setPickerRect(null);
    }
    setPickerAgentId(agent.id);
  }

  function handleConnect(agent: AgentStatus) {
    if (busyAgent[agent.id]) return;
    if (agent.supports_multi_model) {
      void performWireModels(agent, effectiveModelList(agent), false);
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

  function handlePickerSelect(modelRef: string) {
    const agentId = pickerAgentId;
    setPickerAgentId(null);
    if (!agentId) return;
    setSelectedModels((prev) => ({ ...prev, [agentId]: modelRef }));
    const ag = agents.find((a) => a.id === agentId);
    if (!ag) return;
    if (ag.wired && !isAgentDrifted(ag, gatewayHost, gatewayPort)) {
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
    if (ag.wired && !isAgentDrifted(ag, gatewayHost, gatewayPort)) {
      void performWireModels(ag, clean, true);
    } else {
      onNotify(
        clean.length > 0 ? `已选 ${clean.length} 个模型，开启开关即可接入` : '已清空模型选择',
        'info'
      );
    }
  }

  function renderRow(agent: AgentStatus) {
    return (
      <AgentRow
        key={agent.id}
        agent={agent}
        groups={groups}
        providers={providers}
        yamlManifest={agent.source === 'declarative_yaml' ? declarativeById.get(agent.id) : undefined}
        effectiveModel={effectiveModel(agent)}
        effectiveModelList={effectiveModelList(agent)}
        busy={busyAgent[agent.id]}
        drawerOpen={!!expandedDetails[agent.id]}
        gatewayHost={gatewayHost}
        gatewayPort={gatewayPort}
        onNotify={onNotify}
        onOpenPicker={openPickerFor}
        onToggleDrawer={(id) =>
          setExpandedDetails((prev) => ({ ...prev, [id]: !prev[id] }))
        }
        onConnect={handleConnect}
        onDisconnect={(ag) => void performDisconnect(ag)}
        onEditYaml={(manifest) => setYamlModal({ id: manifest.id, yaml: manifest.yaml })}
        onRequestDeleteYaml={setDeleteYamlTarget}
      />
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
            onClick={() => setYamlModal({ id: null, yaml: YAML_TEMPLATE })}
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
          <div class="kpi-value">{fmtCount(installedCount)}</div>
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
        <ProfilesBar
          profiles={profiles}
          showCapture={showCapture}
          onCloseCapture={() => setShowCapture(false)}
          onNotify={onNotify}
          onReload={reloadSilent}
        />
      )}

      {agents.length === 0 && !loading ? (
        <EmptyState title="暂无 Agent" />
      ) : (
        <section class="ledger-card">
          {activeAgents.length > 0 ? (
            <div class={styles.agentRows}>{activeAgents.map(renderRow)}</div>
          ) : (
            <EmptyState
              variant="compact"
              borderless
              title={
                disconnectedAgents.length > 0
                  ? '暂无已接入 Agent，可在下方打开开关一键接入'
                  : '未检测到已安装 Agent'
              }
            />
          )}

          {disconnectedAgents.length > 0 && (
            <div class={styles.uninstalledSection}>
              <button
                type="button"
                class={styles.uninstalledToggle}
                onClick={() => setShowDisconnected(!disconnectedExpanded)}
              >
                <span>
                  {disconnectedExpanded
                    ? '收起未接入 ▴'
                    : `未接入 ${disconnectedAgents.length} ▾`}
                </span>
              </button>
              {disconnectedExpanded && (
                <div class={styles.agentRows}>{disconnectedAgents.map(renderRow)}</div>
              )}
            </div>
          )}

          {uninstalledAgents.length > 0 && (
            <div class={styles.uninstalledSection}>
              <button
                type="button"
                class={styles.uninstalledToggle}
                onClick={() => setShowUninstalled((v) => !v)}
              >
                <span>
                  {showUninstalled ? '收起未安装 ▴' : `未安装 ${uninstalledAgents.length} ▾`}
                </span>
              </button>
              {showUninstalled && (
                <div class={styles.agentRows}>{uninstalledAgents.map(renderRow)}</div>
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

      {yamlModal && (
        <DeclarativeAgentModal
          editingYamlId={yamlModal.id}
          initialYaml={yamlModal.yaml}
          onNotify={onNotify}
          onSaved={reloadSilent}
          onClose={() => setYamlModal(null)}
        />
      )}

      {deleteYamlTarget && (
        <DeleteDeclarativeModal
          target={deleteYamlTarget}
          onNotify={onNotify}
          onDeleted={reloadSilent}
          onClose={() => setDeleteYamlTarget(null)}
        />
      )}
    </div>
  );
}
