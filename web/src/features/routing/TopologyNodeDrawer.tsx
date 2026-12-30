import type { ComponentChildren } from 'preact';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type {
  AgentStatus,
  MemberHealthSnapshot,
  ProviderWithStatus,
  QuotaSignal,
  RoutingDecisionRecord,
  RoutingGroup,
  UsageRecord,
} from '../../lib/types';
import {
  PROTOCOL_LABELS,
  clampPct,
  describeTargetModel,
  extractDomain,
  formatClockTime,
  formatCountdownCompact,
  formatRelativeTime,
  formatTokens,
  formatUsd,
  parseMemberKey,
  quotaTone,
  shortenHomePath,
} from '../../lib/utils/index.ts';
import { AgentBrandIcon, ProviderBrandIcon, XIcon } from '../../ui/icons';
import {
  type ProviderNodeDiagnostics,
  type RoutingGraphData,
  type SourceNodeDiagnostics,
  type TopologySelectedNode,
  buildProviderDiagnostics,
  buildSourceDiagnostics,
  formatBalanceUsd,
  formatDecisionNote,
  formatDurationSecsCompact,
} from './routingGraph';
import styles from './routing.module.css';

function KpiCell({ label, value, sub, title }: { label: string; value: string; sub: string; title?: string }) {
  return (
    <div class={styles.topoDiagKpiCell} title={title}>
      <span class={styles.topoDiagKpiLabel}>{label}</span>
      <span class={`${styles.topoDiagKpiValue} mono`}>{value}</span>
      <span class={styles.topoDiagKpiSub}>{sub}</span>
    </div>
  );
}

function DiagSection({ title, count, emptyText, children }: { title: string; count?: number; emptyText?: string; children?: ComponentChildren }) {
  return (
    <section class={styles.topoDiagSection}>
      <div class={styles.topoDiagSectionHead}>
        <h4>{title}</h4>
        {count !== undefined && <span class="mono tiny-text">{count}</span>}
      </div>
      {count === 0 && emptyText ? <p class={styles.topoDiagEmpty}>{emptyText}</p> : children}
    </section>
  );
}

function DecisionSection({ title, emptyText, decisions, groups, providers }: {
  title: string; emptyText: string; decisions: RoutingDecisionRecord[]; groups: RoutingGroup[]; providers: ProviderWithStatus[];
}) {
  return (
    <DiagSection title={title} count={decisions.length} emptyText={emptyText}>
      <div class={styles.topoDiagList}>
        {decisions.map((rec, i) => {
          const chosen = parseMemberKey(rec.chosen_member);
          const targetDesc = describeTargetModel(rec.target, groups, providers);
          return (
            <div key={`${rec.ts}-${i}`} class={styles.topoDiagRow}>
              <div class={styles.topoDiagRowStack}>
                <div class={styles.topoDiagRowMain}>
                  <span class="mono">{targetDesc.title}</span>
                  <span class="muted-text">→</span>
                  <span class="mono">{chosen.displayModel}</span>
                </div>
                <div class={styles.topoDiagRowSub}>{formatDecisionNote(rec)}</div>
              </div>
              <span class="mono muted-text nowrap" style={{ fontSize: '11px' }}>{formatClockTime(rec.ts)}</span>
            </div>
          );
        })}
      </div>
    </DiagSection>
  );
}

function ProviderDiagBody({ diag, groups, providers }: { diag: ProviderNodeDiagnostics; groups: RoutingGroup[]; providers: ProviderWithStatus[] }) {
  const { healthSummary: hs } = diag;
  const candHealthSub = hs.failingCount > 0 ? `${hs.failingCount} 异常` : hs.coolingCount > 0 ? `${hs.coolingCount} 冷却` : '健康';
  return (
    <>
      <div class={styles.topoDiagKpiGrid}>
        <KpiCell label="密钥池" value={`${diag.enabledKeyCount}/${diag.keyCount}`} sub={diag.coolingKeyCount > 0 ? `${diag.coolingKeyCount} 冷却中` : '全部可用'} />
        <KpiCell label="健康候选" value={`${hs.healthyCount}/${diag.candidates.length}`} sub={candHealthSub} />
        <KpiCell label="请求 / 失败" value={`${hs.totalRequests}/${hs.totalFailures}`} sub="路由健康计数" />
        <KpiCell
          label="冷却恢复"
          value={hs.nextCooldownExpirySecs != null ? formatDurationSecsCompact(hs.nextCooldownExpirySecs) : '就绪'}
          sub={diag.node.remainingUsd != null ? `余额 ${formatBalanceUsd(diag.node.remainingUsd)}` : '实时倒计时'}
        />
      </div>

      {diag.keyStatuses.length > 0 && (
        <DiagSection title="密钥状态" count={diag.keyStatuses.length}>
          <div class={styles.topoDiagList}>
            {diag.keyStatuses.map((k) => {
              const kCooling = (k.cooldown_remaining_secs ?? 0) > 0;
              const tone = !k.enabled ? 'muted' : kCooling ? 'warn' : !k.has_secret ? 'danger' : 'ok';
              return (
                <div key={k.key_ref} class={styles.topoDiagRow}>
                  <div class={styles.topoDiagRowMain}>
                    <span class={`status-dot ${tone}`} />
                    <span class="mono privacy-sensitive">{k.label || k.key_ref}</span>
                    {!k.has_secret && <span class="badge badge-danger">未配置密钥</span>}
                  </div>
                  <div class={`${styles.topoDiagRowMeta} mono`}>
                    {kCooling && <span class="status-text warn">冷却 {formatDurationSecsCompact(k.cooldown_remaining_secs!)}</span>}
                    {!k.enabled && <span>停用</span>}
                    <span>w={k.weight}</span>
                    {k.max_rpm != null && <span>{k.max_rpm} rpm</span>}
                  </div>
                </div>
              );
            })}
          </div>
        </DiagSection>
      )}

      <DiagSection title="候选健康与冷却" count={diag.candidates.length} emptyText="暂无候选成员">
        <div class={styles.topoDiagList}>
          {diag.candidates.map((c) => {
            const tone = !c.enabled ? 'muted' : c.cooling ? 'warn' : c.failing ? 'danger' : 'ok';
            const statusLabel = !c.enabled ? '停用' : c.cooling ? `冷却 ${formatDurationSecsCompact(c.cooldownRemainingSecs ?? 0)}` : c.failing ? `连续失败 ${c.consecutiveFailures}` : '就绪';
            const metaParts = [`请求 ${c.totalRequests}`, `失败 ${c.totalFailures}`, c.lastStatusCode != null ? `HTTP ${c.lastStatusCode}` : null, c.lastFailureAt ? `最近失败 ${formatRelativeTime(c.lastFailureAt)}` : null].filter(Boolean);
            return (
              <div key={c.id} class={styles.topoDiagRow}>
                <div class={styles.topoDiagRowStack}>
                  <div class={styles.topoDiagRowMain}>
                    <span class={`status-dot ${tone}`} />
                    <span class="mono">{c.modelId}</span>
                    {c.keyLabel && <span class="key-badge mono privacy-sensitive">{c.keyLabel}</span>}
                  </div>
                  <div class={`${styles.topoDiagRowSub} mono`}>{metaParts.join(' · ')}</div>
                </div>
                <span class={`status-text ${tone} mono nowrap`} style={{ fontSize: '11.5px' }}>{statusLabel}</span>
              </div>
            );
          })}
        </div>
      </DiagSection>

      <DiagSection title="配额窗口与消耗节拍" count={diag.quotas.length} emptyText="暂无上报配额信号">
        <div class={styles.topoDiagList}>
          {diag.quotas.map((q) => {
            const cd = formatCountdownCompact(q.resetsAt);
            const paceAhead = q.paceDeltaPct != null && q.paceDeltaPct > 2;
            return (
              <div key={`${q.memberKey}:${q.windowName}`} class={styles.topoDiagQuotaCard}>
                <div class={styles.topoDiagQuotaTop}>
                  <div class={styles.topoDiagRowMain}>
                    <span class="mono">{q.modelLabel}</span>
                    <span class="tag-pill mono">{q.windowName}</span>
                    {q.keyLabel && <span class="key-badge mono privacy-sensitive">{q.keyLabel}</span>}
                  </div>
                  <div class={`${styles.topoDiagRowMeta} mono`}>
                    {q.remainingUsd != null && <span class={styles.topoUsdBadge}>{formatBalanceUsd(q.remainingUsd)}</span>}
                    <span>{Math.round(q.remainingPct)}%</span>
                  </div>
                </div>
                <div class="quota-bar-row">
                  <div class="quota-bar-track">
                    <div class={`quota-bar-fill ${quotaTone(q.remainingPct)}`} style={{ width: `${clampPct(q.remainingPct)}%` }} />
                    {q.idealRemainingPct != null && <span class="quota-pace-tick" style={{ left: `${q.idealRemainingPct}%` }} title={`理想余量 ${Math.round(q.idealRemainingPct)}%`} />}
                  </div>
                </div>
                <div class={`${styles.topoDiagRowSub} mono`}>
                  {q.paceDeltaPct != null && (
                    <span class={paceAhead ? 'status-text warn' : 'status-text ok'}>
                      {paceAhead ? `超前 +${q.paceDeltaPct.toFixed(1)}%` : `节拍稳健 (${q.paceDeltaPct > 0 ? `+${q.paceDeltaPct.toFixed(1)}` : q.paceDeltaPct.toFixed(1)}%)`}
                    </span>
                  )}
                  {q.resetsAt && <span>{q.paceDeltaPct != null ? ` · ${cd.text}` : cd.text}</span>}
                </div>
              </div>
            );
          })}
        </div>
      </DiagSection>

      <DecisionSection title="近期路由决策" emptyText="近期暂无命中该供应商的路由决策" decisions={diag.recentDecisions} groups={groups} providers={providers} />
    </>
  );
}

function SourceDiagBody({ diag, groups, providers, onClose, onEditGroup }: {
  diag: SourceNodeDiagnostics; groups: RoutingGroup[]; providers: ProviderWithStatus[]; onClose: () => void; onEditGroup: (g: RoutingGroup) => void;
}) {
  const { trafficSummary: ts } = diag;
  return (
    <>
      <div class={styles.topoDiagKpiGrid}>
        <KpiCell
          label="24h 样本请求"
          value={String(ts.recentHits)}
          sub={`近 50 条 · 10m 活跃 ${ts.liveHits}`}
          title="基于最近 50 条网关请求中 24 小时内的样本统计"
        />
        <KpiCell label="异常次数" value={String(ts.errorHits)} sub="HTTP ≥ 400" />
        <KpiCell label="Token / 费用" value={formatTokens(ts.totalTokens)} sub={formatUsd(ts.totalCostUsd)} />
        <KpiCell label="平均延迟" value={ts.avgLatencyMs > 0 ? `${ts.avgLatencyMs}ms` : '—'} sub="网关往返" />
      </div>

      <DiagSection title="接线与目标路由">
        <div class={styles.topoDiagMetaBox}>
          <div class={styles.topoDiagKv}>
            <span class="muted-text">当前目标</span>
            <span class="mono">{diag.targetSummary}</span>
          </div>
          {diag.targetGroups.length > 0 && (
            <div class={styles.topoDiagKv}>
              <span class="muted-text">关联路由组</span>
              <div class="row-wrap" style={{ gap: '6px' }}>
                {diag.targetGroups.map((g) => (
                  <button key={g.id} type="button" class="btn btn-xs" onClick={() => { onClose(); onEditGroup(g); }}>
                    {g.name} ({g.strategy})
                  </button>
                ))}
              </div>
            </div>
          )}
          {diag.agent?.wired_gateway_url && (
            <div class={styles.topoDiagKv}><span class="muted-text">网关地址</span><span class="mono">{diag.agent.wired_gateway_url}</span></div>
          )}
          {diag.agent?.config_paths && diag.agent.config_paths.length > 0 && (
            <div class={styles.topoDiagKv}><span class="muted-text">配置文件</span><span class="mono privacy-sensitive">{diag.agent.config_paths.map(shortenHomePath).join(', ')}</span></div>
          )}
        </div>
      </DiagSection>

      <DiagSection title="近期请求记录" count={diag.recentUsage.length} emptyText="近期暂无该来源的网关请求">
        <div class={styles.topoDiagList}>
          {diag.recentUsage.map((u) => (
            <div key={u.id} class={styles.topoDiagRow}>
              <div class={styles.topoDiagRowStack}>
                <div class={styles.topoDiagRowMain}><span class={`status-dot ${u.status_code >= 400 ? 'danger' : 'ok'}`} /><span class="mono">{u.provider_id} · {u.model_id}</span></div>
                <div class={`${styles.topoDiagRowSub} mono`}>{`HTTP ${u.status_code} · ${u.latency_ms}ms · ${formatUsd(u.cost_usd)}`}</div>
              </div>
              <span class="mono muted-text nowrap" style={{ fontSize: '11px' }}>{formatClockTime(u.ts)}</span>
            </div>
          ))}
        </div>
      </DiagSection>

      <DecisionSection title="相关路由决策" emptyText="近期暂无相关路由决策" decisions={diag.recentDecisions} groups={groups} providers={providers} />
    </>
  );
}

export interface TopologyNodeDrawerProps {
  selectedNode: TopologySelectedNode;
  graph: RoutingGraphData;
  groups: RoutingGroup[];
  providers: ProviderWithStatus[];
  providersLoadedAtMs: number;
  agents: AgentStatus[];
  healthList: MemberHealthSnapshot[];
  quotas: QuotaSignal[];
  decisions: RoutingDecisionRecord[];
  usageRecent: UsageRecord[];
  baseNowMs: number;
  onClose: () => void;
  onEditGroup: (g: RoutingGroup) => void;
}

export function TopologyNodeDrawer({
  selectedNode,
  graph,
  groups,
  providers,
  providersLoadedAtMs,
  agents,
  healthList,
  quotas,
  decisions,
  usageRecent,
  baseNowMs,
  onClose,
  onEditGroup,
}: TopologyNodeDrawerProps) {
  const panelRef = useRef<HTMLDivElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const [drawerNowMs, setDrawerNowMs] = useState<number>(() => Date.now());

  useEffect(() => {
    setDrawerNowMs(Date.now());
    const id = window.setInterval(() => setDrawerNowMs(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);

  const nowMs = Math.max(baseNowMs, drawerNowMs);

  useEffect(() => {
    const prevFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const timer = window.setTimeout(() => {
      if (panelRef.current && !panelRef.current.contains(document.activeElement)) {
        panelRef.current.focus({ preventScroll: true });
      }
    }, 0);
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onCloseRef.current();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('keydown', onKeyDown);
      if (prevFocus && prevFocus.isConnected) prevFocus.focus({ preventScroll: true });
    };
  }, []);

  const providerDiag = useMemo(() => {
    if (selectedNode.kind !== 'provider') return null;
    const node = graph.providers.find((p) => p.id === selectedNode.providerId);
    return node
      ? buildProviderDiagnostics({
          node,
          providers,
          groups,
          healthList,
          quotas,
          decisions,
          nowMs,
          providersLoadedAtMs,
        })
      : null;
  }, [selectedNode, graph.providers, providers, providersLoadedAtMs, groups, healthList, quotas, decisions, nowMs]);

  const sourceDiag = useMemo(() => {
    if (selectedNode.kind !== 'source') return null;
    const node = graph.sources.find((s) => s.id === selectedNode.sourceId);
    if (!node) return null;
    const wiredAgentIds = new Set(agents.filter((a) => a.wired && !a.port_drifted).map((a) => a.id));
    return buildSourceDiagnostics({ node, agents, groups, usageRecent, decisions, wiredAgentIds, nowMs });
  }, [selectedNode, graph.sources, agents, groups, usageRecent, decisions, nowMs]);

  if (!providerDiag && !sourceDiag) return null;
  const jumpTo = (hash: '#/providers' | '#/quotas' | '#/agent' | '#/usage') => {
    onClose();
    window.location.hash = hash;
  };
  const title = providerDiag ? providerDiag.node.name : sourceDiag!.node.title;
  const metaText = providerDiag
    ? [providerDiag.kindLabel, providerDiag.protocol ? PROTOCOL_LABELS[providerDiag.protocol] : null, providerDiag.baseUrl ? extractDomain(providerDiag.baseUrl) : null].filter(Boolean).join(' · ')
    : [sourceDiag!.node.kind === 'api' ? 'Gateway SDK / curl' : sourceDiag!.node.agentId, sourceDiag!.protocol ? PROTOCOL_LABELS[sourceDiag!.protocol] : null].filter(Boolean).join(' · ');

  return (
    <div class={styles.topoDrawerBackdrop} onClick={(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <aside ref={panelRef} class={styles.topoDrawer} role="dialog" aria-modal="true" aria-label={`${title} 节点诊断`} tabIndex={-1}>
        <div class={styles.topoDrawerHead}>
          <div class={styles.topoDrawerIdentity}>
            {providerDiag ? (
              <ProviderBrandIcon id={providerDiag.node.iconId} baseUrl={providerDiag.node.baseUrl} iconUrl={providerDiag.node.iconUrl} name={providerDiag.node.name} size={32} allowWebFetch={providerDiag.node.allowWebFetch} />
            ) : sourceDiag!.node.kind === 'agent' ? (
              <AgentBrandIcon id={sourceDiag!.node.agentId} name={sourceDiag!.node.title} size={32} />
            ) : (
              <span class={styles.topoApiIconTile} aria-hidden="true">
                <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M4 17l6-6-6-6" /><path d="M12 19h8" />
                </svg>
              </span>
            )}
            <div class={styles.topoDrawerTitleWrap}>
              <div class={styles.topoDrawerTitleRow}>
                <h3 class={styles.topoDrawerTitle}>{title}</h3>
                {providerDiag ? (
                  <span class={`badge ${providerDiag.node.dotTone === 'danger' ? 'badge-danger' : providerDiag.node.dotTone === 'warn' ? 'badge-warn' : ''}`}>
                    <span class={`status-dot ${providerDiag.node.dotTone}`} />
                    <span>{providerDiag.node.statusText}</span>
                  </span>
                ) : (
                  <span class={`badge ${sourceDiag!.portDrifted ? 'badge-warn' : ''}`}>
                    <span class={`status-dot ${sourceDiag!.portDrifted ? 'warn' : sourceDiag!.node.active ? 'ok' : 'muted'}`} />
                    <span>{sourceDiag!.node.kind === 'api' ? 'API 直调' : sourceDiag!.portDrifted ? '端口漂移' : sourceDiag!.wired ? '已接入' : '未接线'}</span>
                  </span>
                )}
              </div>
              <div class={`${styles.topoDrawerMeta} mono`}>{metaText}</div>
            </div>
          </div>
          <button type="button" class="icon-btn modal-close" onClick={onClose} aria-label="关闭诊断">
            <XIcon size={14} />
          </button>
        </div>

        <div class={styles.topoDrawerBody}>
          {providerDiag ? (
            <ProviderDiagBody diag={providerDiag} groups={groups} providers={providers} />
          ) : (
            <SourceDiagBody diag={sourceDiag!} groups={groups} providers={providers} onClose={onClose} onEditGroup={onEditGroup} />
          )}
        </div>

        <div class={styles.topoDrawerFoot}>
          {providerDiag ? (
            <>
              {providerDiag.subgroup && (
                <button type="button" class="btn btn-sm" onClick={() => { const sg = providerDiag.subgroup!; onClose(); onEditGroup(sg); }}>
                  编辑子路由组
                </button>
              )}
              <button type="button" class="btn btn-sm" onClick={() => jumpTo('#/quotas')}>查看额度详情</button>
              <button type="button" class="btn btn-primary btn-sm" onClick={() => jumpTo('#/providers')}>管理供应商 &amp; 密钥</button>
            </>
          ) : (
            <>
              <button type="button" class="btn btn-sm" onClick={() => jumpTo('#/usage')}>查看请求用量</button>
              <button type="button" class="btn btn-primary btn-sm" onClick={() => jumpTo('#/agent')}>配置 Agent 接线</button>
            </>
          )}
        </div>
      </aside>
    </div>
  );
}
