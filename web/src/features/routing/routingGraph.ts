import type {
  AgentStatus,
  GroupMember,
  MemberHealthSnapshot,
  ProviderKeyStatus,
  ProviderWithStatus,
  QuotaSignal,
  RoutingDecisionRecord,
  RoutingGroup,
  RoutingStrategy,
  StickyMode,
  UsageRecord,
  WireProtocol,
} from '../../lib/types.ts';
import {
  STRATEGY_META,
  clampPct,
  describeTargetModel,
  parseMemberKey,
  quotaTone,
  quotaWindowDurationSecs,
  stripEffortLevelSuffix,
} from '../../lib/utils/index.ts';

export const ROUTING_DEFAULT_FAILOVER_STATUSES = [408, 429, 500, 502, 503, 504];

export const ROUTING_FAILOVER_STATUS_OPTIONS: Array<{ code: number; label: string }> = [
  { code: 408, label: '408 超时' },
  { code: 429, label: '429 限流' },
  { code: 500, label: '500' },
  { code: 502, label: '502' },
  { code: 503, label: '503' },
  { code: 504, label: '504' },
  { code: 404, label: '404 未找到' },
];

export interface GroupFormState {
  id: string;
  name: string;
  strategy: RoutingStrategy;
  sticky_ttl_secs: number;
  sticky_mode: StickyMode;
  quota_reserve_pct: number;
  pace_hold: boolean;
  max_retries: number;
  cooldown_base_secs: number;
  cooldown_max_secs: number;
  failover_on_statuses: number[];
  enabled: boolean;
  members: GroupMember[];
}

export const EMPTY_GROUP_FORM: GroupFormState = {
  id: '',
  name: '',
  strategy: 'smart',
  sticky_ttl_secs: 300,
  sticky_mode: 'auto',
  quota_reserve_pct: 5,
  pace_hold: false,
  max_retries: 3,
  cooldown_base_secs: 30,
  cooldown_max_secs: 600,
  failover_on_statuses: [...ROUTING_DEFAULT_FAILOVER_STATUSES],
  enabled: true,
  members: [],
};

export type TopologyScope = 'active' | 'all';
export type NodePhase = 'entering' | 'present' | 'exiting';
export type EdgeState = 'active' | 'standby' | 'cooling' | 'error';

export const PICA_HUB_ID = '__pica_hub__';
export const DIRECT_ROUTE_ID = '__direct__';
export const API_DIRECT_SOURCE_ID = '__api_direct__';

/** Requests within this window count as active real-time traffic in the topology graph. */
export const LIVE_ACTIVE_WINDOW_MS = 10 * 60 * 1000;

/** Edges carrying requests within this window display live flowing signal particles. */
export const LIVE_PULSE_WINDOW_MS = 2 * 60 * 1000;

export interface AnimatedNode<T extends { id: string }> {
  id: string;
  item: T;
  phase: NodePhase;
}

export interface TopoSourceNode {
  id: string;
  agentId: string;
  kind: 'agent' | 'api';
  title: string;
  subtitle: string;
  rawTarget?: string;
  routeIds: string[];
  directProviderIds: string[];
  directCandidateKeys: string[];
  active: boolean;
}

export interface TopoHubRoute {
  id: string;
  kind: 'group' | 'direct';
  group?: RoutingGroup;
  title: string;
  strategyLabel: string;
  enabled: boolean;
  isLive: boolean;
  memberCount: number;
  recentReqCount: number;
}

export interface TopoCandidateRow {
  id: string;
  candidateKey: string;
  modelId: string;
  keyLabel: string | null;
  routeIds: string[];
  groupNames: string[];
  quota: QuotaSignal | null;
  health: MemberHealthSnapshot | null;
  cooling: boolean;
  failing: boolean;
  enabled: boolean;
  active: boolean;
  edgeState: EdgeState;
  pulsing: boolean;
  recentHits: number;
}

export interface TopoProviderNode {
  id: string;
  kind: 'provider' | 'subgroup';
  iconId: string;
  baseUrl?: string | null;
  iconUrl?: string | null;
  allowWebFetch: boolean;
  name: string;
  routeIds: string[];
  candidates: TopoCandidateRow[];
  dotTone: 'ok' | 'warn' | 'danger' | 'muted';
  statusText: string;
  statusColor: string;
  remainingUsd: number | null;
  active: boolean;
  enabled: boolean;
  edgeState: EdgeState;
  pulsing: boolean;
  totalHits: number;
}

export interface TopoEdge {
  id: string;
  fromId: string;
  toId: string;
  state: EdgeState;
  pulsing: boolean;
}

export interface MeasuredEdge {
  id: string;
  fromId: string;
  toId: string;
  state: EdgeState;
  pulsing: boolean;
  phase: NodePhase;
  x1: number;
  y1: number;
  x2: number;
  y2: number;
}

export interface CurveCoords {
  left: MeasuredEdge[];
  right: MeasuredEdge[];
  width: number;
  height: number;
}

export type HoverFocus =
  | { kind: 'source'; sourceId: string }
  | { kind: 'route'; routeId: string }
  | { kind: 'provider'; providerId: string };

export type ResolvedAgentTarget =
  | { kind: 'group'; groupId: string }
  | { kind: 'direct'; providerId: string; modelId: string; targetId: string; raw: string }
  | { kind: 'none' };

export interface RoutingGraphData {
  sources: TopoSourceNode[];
  hubRoutes: TopoHubRoute[];
  providers: TopoProviderNode[];
  leftEdges: TopoEdge[];
  rightEdges: TopoEdge[];
  liveGroupIds: Set<string>;
  activeEdgeCount: number;
}

export interface RoutingSpotlight {
  sources: Set<string>;
  routeIds: Set<string>;
  providers: Set<string>;
  candidateKeys: Set<string>;
  leftEdgeIds: Set<string>;
  rightEdgeIds: Set<string>;
}

export function formatBalanceUsd(usd: number): string {
  if (!Number.isFinite(usd)) return '$0.00';
  return `$${usd.toFixed(2)}`;
}

export function mergeAnimatedNodes<T extends { id: string }>(
  prev: AnimatedNode<T>[],
  items: T[]
): AnimatedNode<T>[] {
  const nextIds = new Set(items.map((item) => item.id));
  const prevById = new Map(prev.map((node) => [node.id, node]));
  const result: AnimatedNode<T>[] = [];
  const added = new Set<string>();

  let nextIdx = 0;
  for (const prevNode of prev) {
    if (!nextIds.has(prevNode.id)) {
      result.push(
        prevNode.phase === 'exiting'
          ? prevNode
          : { id: prevNode.id, item: prevNode.item, phase: 'exiting' }
      );
      added.add(prevNode.id);
    } else {
      while (nextIdx < items.length) {
        const cur = items[nextIdx++];
        if (!added.has(cur.id)) {
          const old = prevById.get(cur.id);
          const phase: NodePhase = !old || old.phase === 'exiting' ? 'entering' : old.phase;
          result.push({ id: cur.id, item: cur, phase });
          added.add(cur.id);
        }
        if (cur.id === prevNode.id) break;
      }
    }
  }

  while (nextIdx < items.length) {
    const cur = items[nextIdx++];
    if (!added.has(cur.id)) {
      const old = prevById.get(cur.id);
      const phase: NodePhase = !old || old.phase === 'exiting' ? 'entering' : old.phase;
      result.push({ id: cur.id, item: cur, phase });
      added.add(cur.id);
    }
  }

  return result;
}

export function memberKeyOf(m: GroupMember): string {
  const sub = (m.target_group || '').trim();
  if (sub) return `group/${sub}`;
  if (m.provider_id === 'group') {
    return m.model_id.startsWith('group/') ? m.model_id : `group/${m.model_id}`;
  }
  return m.key_ref && m.key_ref.trim()
    ? `${m.provider_id}:${m.model_id}:${m.key_ref.trim()}`
    : `${m.provider_id}:${m.model_id}`;
}

export function isMemberPreferred(
  mk: string,
  keyRef: string | null | undefined,
  preferredMemberKey: string | null
): boolean {
  if (!preferredMemberKey) return false;
  if (mk === preferredMemberKey) return true;
  if (keyRef && keyRef.trim()) return false;
  const parsedM = parseMemberKey(mk);
  const parsedP = parseMemberKey(preferredMemberKey);
  return parsedM.providerId === parsedP.providerId && parsedM.modelId === parsedP.modelId;
}

export function findQuotaForTarget(
  targetId: string,
  providerId: string,
  modelId: string,
  quotas: QuotaSignal[]
): QuotaSignal | null {
  const exact = quotas.find((q) => q.member_key === targetId);
  if (exact) return exact;
  if (!providerId || !modelId) return null;
  return (
    quotas.find((q) => {
      const pq = parseMemberKey(q.member_key);
      return pq.providerId === providerId && pq.modelId === modelId;
    }) || null
  );
}

export function findHealthForTarget(
  targetId: string,
  providerId: string,
  modelId: string,
  health: MemberHealthSnapshot[]
): MemberHealthSnapshot | null {
  const exact = health.find((h) => h.member_key === targetId);
  if (exact) return exact;
  if (!providerId || !modelId) return null;
  return (
    health.find((h) => {
      const ph = parseMemberKey(h.member_key);
      return ph.providerId === providerId && ph.modelId === modelId;
    }) || null
  );
}

export function isCooldownActive(
  h: MemberHealthSnapshot | null,
  nowMs: number = Date.now()
): boolean {
  if (!h || !h.cooldown_until) return false;
  const t = Date.parse(h.cooldown_until);
  return Number.isFinite(t) && t > nowMs;
}

export function resolveAgentModel(
  rawModel: string | null | undefined,
  groups: RoutingGroup[],
  providers: ProviderWithStatus[]
): ResolvedAgentTarget {
  const raw = (rawModel || '').trim();
  if (!raw) return { kind: 'none' };
  const strippedPrefix = raw.startsWith('pica/') ? raw.slice(5) : raw;
  const { base: norm } = stripEffortLevelSuffix(strippedPrefix);
  if (norm.startsWith('group/')) {
    const gid = norm.slice(6).trim();
    return gid ? { kind: 'group', groupId: gid } : { kind: 'none' };
  }
  if (groups.some((g) => g.id === norm)) {
    return { kind: 'group', groupId: norm };
  }
  const slash = norm.indexOf('/');
  if (slash > 0) {
    const providerId = norm.slice(0, slash).trim();
    const modelId = norm.slice(slash + 1).trim();
    if (providerId && modelId) {
      return {
        kind: 'direct',
        providerId,
        modelId,
        targetId: `${providerId}:${modelId}`,
        raw: norm,
      };
    }
  }
  const matchedProv = providers.find((p) => p.models.some((m) => m.id === norm));
  if (matchedProv) {
    return {
      kind: 'direct',
      providerId: matchedProv.id,
      modelId: norm,
      targetId: `${matchedProv.id}:${norm}`,
      raw: norm,
    };
  }
  return {
    kind: 'direct',
    providerId: '',
    modelId: norm,
    targetId: `direct:${norm}`,
    raw: norm,
  };
}

export function resolveDecisionGroupId(target: string, groups: RoutingGroup[]): string | null {
  const raw = (target || '').trim();
  if (!raw) return null;
  const strippedPrefix = raw.startsWith('pica/') ? raw.slice(5) : raw;
  const { base: norm } = stripEffortLevelSuffix(strippedPrefix);
  if (norm.startsWith('group/')) {
    const gid = norm.slice(6).trim();
    return groups.some((g) => g.id === gid) ? gid : null;
  }
  const matched = groups.find((g) => g.id === norm || g.name === norm);
  return matched ? matched.id : null;
}

export function safeSvgId(prefix: string, raw: string): string {
  let hash = 2166136261;
  for (let i = 0; i < raw.length; i++) {
    hash ^= raw.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  const slug = raw.replace(/[^a-zA-Z0-9_-]/g, '_').slice(0, 36);
  return `${prefix}-${slug}-${(hash >>> 0).toString(36)}`;
}

export function latestTimestampMs(records: Array<{ ts: string }>): number {
  let maxMs = 0;
  for (const r of records) {
    const t = Date.parse(r.ts);
    if (Number.isFinite(t) && t > maxMs) maxMs = t;
  }
  return maxMs;
}

export function curvesEqual(a: CurveCoords, b: CurveCoords): boolean {
  if (
    Math.abs(a.width - b.width) > 0.5 ||
    Math.abs(a.height - b.height) > 0.5 ||
    a.left.length !== b.left.length ||
    a.right.length !== b.right.length
  ) {
    return false;
  }
  const eps = 0.35;
  for (let i = 0; i < a.left.length; i++) {
    const x = a.left[i];
    const y = b.left[i];
    if (
      x.id !== y.id ||
      x.state !== y.state ||
      x.pulsing !== y.pulsing ||
      x.phase !== y.phase ||
      Math.abs(x.x1 - y.x1) > eps ||
      Math.abs(x.y1 - y.y1) > eps ||
      Math.abs(x.x2 - y.x2) > eps ||
      Math.abs(x.y2 - y.y2) > eps
    ) {
      return false;
    }
  }
  for (let i = 0; i < a.right.length; i++) {
    const x = a.right[i];
    const y = b.right[i];
    if (
      x.id !== y.id ||
      x.state !== y.state ||
      x.pulsing !== y.pulsing ||
      x.phase !== y.phase ||
      Math.abs(x.x1 - y.x1) > eps ||
      Math.abs(x.y1 - y.y1) > eps ||
      Math.abs(x.x2 - y.x2) > eps ||
      Math.abs(x.y2 - y.y2) > eps
    ) {
      return false;
    }
  }
  return true;
}

export function formatDecisionNote(rec: RoutingDecisionRecord): string {
  const meta = STRATEGY_META[rec.strategy as RoutingStrategy];
  const strategyName = meta ? meta.short : rec.strategy;
  const parts: string[] = [strategyName];
  if (rec.sticky_hit) parts.push('粘性命中');
  if (rec.attempts > 1) parts.push(`${rec.attempts} 次尝试`);
  const reason = rec.reason?.trim();
  if (reason) parts.push(reason);
  return parts.join(' · ');
}

export function mergeEdgeState(a: EdgeState, b: EdgeState): EdgeState {
  const rank: Record<EdgeState, number> = {
    active: 4,
    standby: 3,
    cooling: 2,
    error: 1,
  };
  return rank[a] >= rank[b] ? a : b;
}

export interface BuildRoutingGraphInput {
  groups: RoutingGroup[];
  providers: ProviderWithStatus[];
  wiredAgents: AgentStatus[];
  decisions: RoutingDecisionRecord[];
  usageRecent: UsageRecord[];
  healthList: MemberHealthSnapshot[];
  quotas: QuotaSignal[];
  scope: TopologyScope;
  nowMs?: number;
}

/**
 * Pure Magpie-style 3-column routing graph builder:
 * Active Sources (Left) -> Single Central pica Hub (Center) -> Grouped Provider Cards (Right)
 */
export function buildRoutingGraph({
  groups,
  providers,
  wiredAgents,
  decisions,
  usageRecent,
  healthList,
  quotas,
  scope,
  nowMs = Date.now(),
}: BuildRoutingGraphInput): RoutingGraphData {
  const providerById = new Map(providers.map((p) => [p.id, p]));
  const groupById = new Map(groups.map((g) => [g.id, g]));

  const wiredAgentsByGroup = new Map<string, AgentStatus[]>();
  const wiredDirectAgents: Array<{
    agent: AgentStatus;
    target: Extract<ResolvedAgentTarget, { kind: 'direct' }>;
  }> = [];

  for (const ag of wiredAgents) {
    const res = resolveAgentModel(ag.current_model, groups, providers);
    if (res.kind === 'group') {
      if (groupById.has(res.groupId)) {
        const list = wiredAgentsByGroup.get(res.groupId) || [];
        list.push(ag);
        wiredAgentsByGroup.set(res.groupId, list);
      }
    } else if (res.kind === 'direct') {
      wiredDirectAgents.push({ agent: ag, target: res });
    }
  }

  const wiredAgentIdSet = new Set(wiredAgents.map((a) => a.id));

  const isWithinWindow = (ts: string | undefined | null, windowMs: number): boolean => {
    if (!ts) return false;
    const ms = Date.parse(ts);
    if (!Number.isFinite(ms)) return false;
    return nowMs - ms <= windowMs && ms - nowMs <= 60_000;
  };

  const groupDecisionCount = new Map<string, number>();
  const groupLatestChosen = new Map<string, string>();
  const pulsingDecisionTargets = new Set<string>();
  const directDecisionTargets = new Map<
    string,
    { providerId: string; modelId: string; hits: number; pulsing: boolean }
  >();

  for (const rec of decisions) {
    const activeWindow = isWithinWindow(rec.ts, LIVE_ACTIVE_WINDOW_MS);
    const pulsingWindow = isWithinWindow(rec.ts, LIVE_PULSE_WINDOW_MS);
    const gid = resolveDecisionGroupId(rec.target, groups);
    if (gid) {
      if (scope === 'all' || activeWindow) {
        groupDecisionCount.set(gid, (groupDecisionCount.get(gid) || 0) + 1);
      }
      if (!groupLatestChosen.has(gid) && rec.chosen_member) {
        groupLatestChosen.set(gid, rec.chosen_member);
      }
      if (pulsingWindow && rec.chosen_member) {
        const parsed = parseMemberKey(rec.chosen_member);
        if (parsed.providerId && parsed.modelId) {
          pulsingDecisionTargets.add(`${parsed.providerId}:${parsed.modelId}`);
        }
      }
    } else if (!rec.target.trim().startsWith('group/') && rec.chosen_member) {
      if (scope === 'all' || activeWindow) {
        const parsed = parseMemberKey(rec.chosen_member);
        if (parsed.providerId && parsed.modelId) {
          const tid = `${parsed.providerId}:${parsed.modelId}`;
          const prev = directDecisionTargets.get(tid);
          directDecisionTargets.set(tid, {
            providerId: parsed.providerId,
            modelId: parsed.modelId,
            hits: (prev?.hits || 0) + 1,
            pulsing: Boolean(prev?.pulsing || pulsingWindow),
          });
        }
      }
    }
  }

  const groupUsageCount = new Map<string, number>();
  const groupLatestUsageMember = new Map<string, string>();
  const targetHitCount = new Map<string, number>();
  const pulsingTargets = new Set<string>(pulsingDecisionTargets);
  const directUsageTargets = new Map<
    string,
    { providerId: string; modelId: string; hits: number; pulsing: boolean }
  >();

  // Real-traffic attribution by `agent_id` within the active/pulse recency windows.
  const agentActiveHits = new Map<string, number>();
  const agentPulsingIds = new Set<string>();
  const agentLiveRoutes = new Map<string, Set<string>>();
  const apiActiveRouteIds = new Set<string>();
  const apiActiveDirectProviders = new Set<string>();
  const apiActiveDirectCands = new Set<string>();
  let apiActiveHits = 0;
  let apiPulsing = false;
  let hasAnyLiveTraffic = false;

  for (const rec of usageRecent) {
    if (rec.source === 'local') continue;
    const activeWindow = isWithinWindow(rec.ts, LIVE_ACTIVE_WINDOW_MS);
    const pulsingWindow = isWithinWindow(rec.ts, LIVE_PULSE_WINDOW_MS);
    const pairKey = `${rec.provider_id}:${rec.model_id}`;
    const rawGid = (rec.group_id || '').trim();
    const gid = rawGid ? (rawGid.startsWith('group/') ? rawGid.slice(6).trim() : rawGid) : '';
    const validGroup = Boolean(gid && groupById.has(gid));

    if (scope === 'all' || activeWindow) {
      targetHitCount.set(pairKey, (targetHitCount.get(pairKey) || 0) + 1);
    }
    if (pulsingWindow && rec.provider_id && rec.model_id) {
      pulsingTargets.add(pairKey);
    }

    if (validGroup) {
      if (scope === 'all' || activeWindow) {
        groupUsageCount.set(gid, (groupUsageCount.get(gid) || 0) + 1);
      }
      if (!groupLatestUsageMember.has(gid)) {
        groupLatestUsageMember.set(gid, pairKey);
      }
    } else if (rec.provider_id && rec.model_id && (scope === 'all' || activeWindow)) {
      const prev = directUsageTargets.get(pairKey);
      directUsageTargets.set(pairKey, {
        providerId: rec.provider_id,
        modelId: rec.model_id,
        hits: (prev?.hits || 0) + 1,
        pulsing: Boolean(prev?.pulsing || pulsingWindow),
      });
    }

    if (activeWindow) {
      hasAnyLiveTraffic = true;
      const rawAgentId = (rec.agent_id || '').trim();
      const matchedWiredAgent = rawAgentId && wiredAgentIdSet.has(rawAgentId) ? rawAgentId : null;
      if (matchedWiredAgent) {
        agentActiveHits.set(
          matchedWiredAgent,
          (agentActiveHits.get(matchedWiredAgent) || 0) + 1
        );
        if (pulsingWindow) {
          agentPulsingIds.add(matchedWiredAgent);
        }
        const rSet = agentLiveRoutes.get(matchedWiredAgent) || new Set<string>();
        if (validGroup) rSet.add(`group:${gid}`);
        else if (rec.provider_id && rec.model_id) rSet.add(DIRECT_ROUTE_ID);
        agentLiveRoutes.set(matchedWiredAgent, rSet);
      } else {
        // Unattributed (`agent_id == null`) or unwired caller -> genuine API direct call.
        apiActiveHits += 1;
        if (pulsingWindow) apiPulsing = true;
        if (validGroup) {
          apiActiveRouteIds.add(`group:${gid}`);
        } else if (rec.provider_id && rec.model_id) {
          apiActiveRouteIds.add(DIRECT_ROUTE_ID);
          apiActiveDirectProviders.add(rec.provider_id);
          apiActiveDirectCands.add(`${rec.provider_id}::${rec.model_id}`);
        }
      }
    }
  }

  const liveGroupIds = new Set<string>();
  const groupMetaMap = new Map<
    string,
    { wiredCount: number; reqCount: number; isLive: boolean; orderIdx: number }
  >();
  groups.forEach((g, idx) => {
    const wiredCount = wiredAgentsByGroup.get(g.id)?.length || 0;
    const reqCount = groupUsageCount.get(g.id) || groupDecisionCount.get(g.id) || 0;
    const isLive = wiredCount > 0 || reqCount > 0;
    if (isLive && g.enabled) liveGroupIds.add(g.id);
    groupMetaMap.set(g.id, { wiredCount, reqCount, isLive, orderIdx: idx });
  });

  const visibleGroups = groups
    .filter((g) => scope === 'all' || (groupMetaMap.get(g.id)?.isLive ?? false))
    .slice()
    .sort((a, b) => {
      const ma = groupMetaMap.get(a.id)!;
      const mb = groupMetaMap.get(b.id)!;
      if (ma.isLive !== mb.isLive) return ma.isLive ? -1 : 1;
      if (ma.wiredCount !== mb.wiredCount) return mb.wiredCount - ma.wiredCount;
      if (ma.reqCount !== mb.reqCount) return mb.reqCount - ma.reqCount;
      return ma.orderIdx - mb.orderIdx;
    });

  const directTargetsMap = new Map<
    string,
    { providerId: string; modelId: string; hits: number; wired: boolean; pulsing: boolean }
  >();
  for (const { target } of wiredDirectAgents) {
    const existing = directTargetsMap.get(target.targetId);
    directTargetsMap.set(target.targetId, {
      providerId: target.providerId,
      modelId: target.modelId,
      hits: existing?.hits ?? (targetHitCount.get(target.targetId) || 0),
      wired: true,
      pulsing: existing?.pulsing || pulsingTargets.has(target.targetId),
    });
  }
  for (const [tid, info] of directUsageTargets) {
    const existing = directTargetsMap.get(tid);
    directTargetsMap.set(tid, {
      providerId: info.providerId,
      modelId: info.modelId,
      hits: Math.max(existing?.hits || 0, info.hits),
      wired: existing?.wired || false,
      pulsing: Boolean(existing?.pulsing || info.pulsing),
    });
  }
  for (const [tid, info] of directDecisionTargets) {
    const existing = directTargetsMap.get(tid);
    directTargetsMap.set(tid, {
      providerId: info.providerId,
      modelId: info.modelId,
      hits: Math.max(existing?.hits || 0, info.hits),
      wired: existing?.wired || false,
      pulsing: Boolean(existing?.pulsing || info.pulsing),
    });
  }

  const hasDirect = directTargetsMap.size > 0;
  const directTotalReqs =
    Array.from(directUsageTargets.values()).reduce((sum, x) => sum + x.hits, 0) ||
    Array.from(directDecisionTargets.values()).reduce((sum, x) => sum + x.hits, 0);

  const hubRoutes: TopoHubRoute[] = visibleGroups.map((g) => {
    const meta = groupMetaMap.get(g.id)!;
    const enabledCount = g.members.filter((m) => m.enabled).length;
    return {
      id: `group:${g.id}`,
      kind: 'group',
      group: g,
      title: g.name,
      strategyLabel: g.strategy,
      enabled: g.enabled,
      isLive: meta.isLive,
      memberCount: scope === 'all' ? g.members.length : enabledCount || g.members.length,
      recentReqCount: meta.reqCount,
    };
  });

  if (hasDirect) {
    hubRoutes.push({
      id: DIRECT_ROUTE_ID,
      kind: 'direct',
      title: '直连路由',
      strategyLabel: 'direct',
      enabled: true,
      isLive: true,
      memberCount: directTargetsMap.size,
      recentReqCount: directTotalReqs,
    });
  }

  const routeIndexMap = new Map(hubRoutes.map((r, i) => [r.id, i]));

  const sources: TopoSourceNode[] = [];
  const leftEdges: TopoEdge[] = [];

  for (const ag of wiredAgents) {
    const res = resolveAgentModel(ag.current_model, groups, providers);
    const desc = describeTargetModel(ag.current_model, groups, providers);
    const liveHits = agentActiveHits.get(ag.id) || 0;
    const isPulsing = agentPulsingIds.has(ag.id);
    const extraRoutes = agentLiveRoutes.get(ag.id);

    if (res.kind === 'group' && routeIndexMap.has(`group:${res.groupId}`)) {
      const rid = `group:${res.groupId}`;
      const grp = groupById.get(res.groupId);
      const routeEnabled = grp ? grp.enabled : true;
      // When real traffic is active, only sources that actually sent requests glow active/pulse;
      // wired-but-idle agents stay in calm standby so animations never misattribute traffic.
      const isActive = routeEnabled && (!hasAnyLiveTraffic || liveHits > 0);
      const baseSub = desc.kind === 'group' ? `group/${desc.title}` : `group/${res.groupId}`;
      const routeIds = extraRoutes
        ? Array.from(new Set([rid, ...Array.from(extraRoutes).filter((r) => routeIndexMap.has(r))]))
        : [rid];
      sources.push({
        id: ag.id,
        agentId: ag.id,
        kind: 'agent',
        title: ag.name || ag.id,
        subtitle: liveHits > 0 ? `${baseSub} · ${liveHits} 次` : baseSub,
        rawTarget: desc.raw || ag.current_model || undefined,
        routeIds,
        directProviderIds: [],
        directCandidateKeys: [],
        active: isActive,
      });
      leftEdges.push({
        id: `${ag.id}->${PICA_HUB_ID}`,
        fromId: ag.id,
        toId: PICA_HUB_ID,
        state: isActive ? 'active' : 'standby',
        pulsing: isActive && isPulsing,
      });
    } else if (res.kind === 'direct' && hasDirect) {
      const provKey = res.providerId || 'direct:unknown';
      const candKey = `${provKey}::${res.modelId}`;
      const isActive = !hasAnyLiveTraffic || liveHits > 0;
      const baseSub = desc.title || res.modelId;
      sources.push({
        id: ag.id,
        agentId: ag.id,
        kind: 'agent',
        title: ag.name || ag.id,
        subtitle: liveHits > 0 ? `${baseSub} · ${liveHits} 次` : baseSub,
        rawTarget: desc.raw || ag.current_model || undefined,
        routeIds: [DIRECT_ROUTE_ID],
        directProviderIds: [provKey],
        directCandidateKeys: [candKey],
        active: isActive,
      });
      leftEdges.push({
        id: `${ag.id}->${PICA_HUB_ID}`,
        fromId: ag.id,
        toId: PICA_HUB_ID,
        state: isActive ? 'active' : 'standby',
        pulsing: isActive && isPulsing,
      });
    } else {
      const matchedLiveRoutes = extraRoutes
        ? Array.from(extraRoutes).filter((r) => routeIndexMap.has(r))
        : [];
      const isActive = liveHits > 0 && matchedLiveRoutes.length > 0;
      const baseSub = ag.current_model ? ag.current_model : '网关默认';
      sources.push({
        id: ag.id,
        agentId: ag.id,
        kind: 'agent',
        title: ag.name || ag.id,
        subtitle: liveHits > 0 ? `${baseSub} · ${liveHits} 次` : baseSub,
        rawTarget: ag.current_model || undefined,
        routeIds: matchedLiveRoutes,
        directProviderIds: [],
        directCandidateKeys: [],
        active: isActive,
      });
      leftEdges.push({
        id: `${ag.id}->${PICA_HUB_ID}`,
        fromId: ag.id,
        toId: PICA_HUB_ID,
        state: isActive ? 'active' : 'standby',
        pulsing: isActive && isPulsing,
      });
    }
  }

  const apiRouteIds: string[] = Array.from(apiActiveRouteIds).filter((r) => routeIndexMap.has(r));
  const apiDirectProviderSet = new Set<string>(apiActiveDirectProviders);
  const apiDirectCandSet = new Set<string>(apiActiveDirectCands);
  let apiReqTotal = apiActiveHits;

  // Fallback when in-memory routing decisions have live traffic before usageRecent lands,
  // and no wired agent covers that route.
  if (apiRouteIds.length === 0) {
    for (const g of visibleGroups) {
      const meta = groupMetaMap.get(g.id)!;
      if (meta.reqCount > 0 && meta.wiredCount === 0 && (scope === 'all' || groupDecisionCount.has(g.id))) {
        apiRouteIds.push(`group:${g.id}`);
        apiReqTotal += meta.reqCount;
      }
    }
    if (hasDirect && !hasAnyLiveTraffic) {
      let unwiredDirectHits = 0;
      let hasUnwiredDirect = false;
      for (const info of directTargetsMap.values()) {
        if (!info.wired && info.hits > 0) {
          hasUnwiredDirect = true;
          unwiredDirectHits += info.hits;
          const provKey = info.providerId || 'direct:unknown';
          apiDirectProviderSet.add(provKey);
          apiDirectCandSet.add(`${provKey}::${info.modelId}`);
        }
      }
      if (hasUnwiredDirect) {
        apiRouteIds.push(DIRECT_ROUTE_ID);
        apiReqTotal += unwiredDirectHits;
      }
    }
  }

  if (apiRouteIds.length > 0) {
    const apiActive = apiActiveHits > 0 || !hasAnyLiveTraffic;
    sources.push({
      id: API_DIRECT_SOURCE_ID,
      agentId: API_DIRECT_SOURCE_ID,
      kind: 'api',
      title: 'API 直调',
      subtitle: apiReqTotal > 0 ? `SDK / curl · ${apiReqTotal} 次` : 'SDK / curl 实时流量',
      routeIds: apiRouteIds,
      directProviderIds: Array.from(apiDirectProviderSet),
      directCandidateKeys: Array.from(apiDirectCandSet),
      active: apiActive,
    });
    leftEdges.push({
      id: `${API_DIRECT_SOURCE_ID}->${PICA_HUB_ID}`,
      fromId: API_DIRECT_SOURCE_ID,
      toId: PICA_HUB_ID,
      state: apiActive ? 'active' : 'standby',
      pulsing: apiActive && apiPulsing,
    });
  }

  sources.sort((a, b) => {
    if (a.kind !== b.kind) return a.kind === 'agent' ? -1 : 1;
    const ia =
      a.routeIds.length > 0
        ? Math.min(...a.routeIds.map((id) => routeIndexMap.get(id) ?? 999))
        : 999;
    const ib =
      b.routeIds.length > 0
        ? Math.min(...b.routeIds.map((id) => routeIndexMap.get(id) ?? 999))
        : 999;
    if (ia !== ib) return ia - ib;
    return a.title.localeCompare(b.title);
  });

  interface ProviderBucket {
    id: string;
    kind: 'provider' | 'subgroup';
    iconId: string;
    baseUrl?: string | null;
    iconUrl?: string | null;
    allowWebFetch: boolean;
    name: string;
    routeIdSet: Set<string>;
    candidates: Map<string, TopoCandidateRow>;
    orderScores: number[];
  }

  const providerBuckets = new Map<string, ProviderBucket>();

  const upsertProviderCandidate = (
    provSpec: {
      id: string;
      kind: 'provider' | 'subgroup';
      iconId: string;
      baseUrl?: string | null;
      iconUrl?: string | null;
      allowWebFetch: boolean;
      name: string;
    },
    candSpec: {
      id: string;
      modelId: string;
      keyLabel: string | null;
      routeId: string;
      groupName: string | null;
      quota: QuotaSignal | null;
      health: MemberHealthSnapshot | null;
      cooling: boolean;
      failing: boolean;
      enabled: boolean;
      active: boolean;
      edgeState: EdgeState;
      pulsing: boolean;
      recentHits: number;
    },
    orderScore: number
  ) => {
    let bucket = providerBuckets.get(provSpec.id);
    if (!bucket) {
      bucket = {
        ...provSpec,
        routeIdSet: new Set<string>(),
        candidates: new Map<string, TopoCandidateRow>(),
        orderScores: [],
      };
      providerBuckets.set(provSpec.id, bucket);
    }
    bucket.routeIdSet.add(candSpec.routeId);
    bucket.orderScores.push(orderScore);

    const existing = bucket.candidates.get(candSpec.id);
    if (existing) {
      if (!existing.routeIds.includes(candSpec.routeId)) {
        existing.routeIds.push(candSpec.routeId);
      }
      if (candSpec.groupName && !existing.groupNames.includes(candSpec.groupName)) {
        existing.groupNames.push(candSpec.groupName);
      }
      if (!existing.keyLabel && candSpec.keyLabel) existing.keyLabel = candSpec.keyLabel;
      if (!existing.quota && candSpec.quota) existing.quota = candSpec.quota;
      if (!existing.health && candSpec.health) existing.health = candSpec.health;
      existing.enabled = existing.enabled || candSpec.enabled;
      existing.active = existing.active || candSpec.active;
      existing.edgeState = mergeEdgeState(existing.edgeState, candSpec.edgeState);
      existing.pulsing = existing.pulsing || candSpec.pulsing;
      existing.recentHits = Math.max(existing.recentHits, candSpec.recentHits);
      if (existing.enabled) {
        existing.cooling = existing.cooling && candSpec.cooling;
        existing.failing = existing.failing && candSpec.failing;
      }
    } else {
      bucket.candidates.set(candSpec.id, {
        id: candSpec.id,
        candidateKey: `${provSpec.id}::${candSpec.id}`,
        modelId: candSpec.modelId,
        keyLabel: candSpec.keyLabel,
        routeIds: [candSpec.routeId],
        groupNames: candSpec.groupName ? [candSpec.groupName] : [],
        quota: candSpec.quota,
        health: candSpec.health,
        cooling: candSpec.cooling,
        failing: candSpec.failing,
        enabled: candSpec.enabled,
        active: candSpec.active,
        edgeState: candSpec.edgeState,
        pulsing: candSpec.pulsing,
        recentHits: candSpec.recentHits,
      });
    }
  };

  const pickPreferredForGroup = (g: RoutingGroup): string | null => {
    if (g.members.length === 0) return null;
    const fromDec = groupLatestChosen.get(g.id);
    if (fromDec) return fromDec;
    const fromUsage = groupLatestUsageMember.get(g.id);
    if (fromUsage) return fromUsage;
    const enabledPool = g.members.filter((m) => m.enabled);
    const pool = enabledPool.length > 0 ? enabledPool : g.members;
    let best = pool[0];
    let bestScore = -1;
    for (const m of pool) {
      const mk = memberKeyOf(m);
      const h = findHealthForTarget(mk, m.provider_id, m.model_id, healthList);
      if (isCooldownActive(h, nowMs)) continue;
      const q = findQuotaForTarget(mk, m.provider_id, m.model_id, quotas);
      const score = q ? q.remaining_pct : -1;
      if (score > bestScore) {
        bestScore = score;
        best = m;
      }
    }
    return memberKeyOf(best);
  };

  const addGroupMembers = (
    originRouteId: string,
    originGroupName: string,
    g: RoutingGroup,
    parentIsLive: boolean,
    parentEnabled: boolean,
    parentPreferred: boolean,
    routeIdx: number,
    visited: Set<string>
  ): number => {
    const preferredKey = pickPreferredForGroup(g);
    const enabledMembers = g.members.filter((m) => m.enabled);
    const visibleMembers =
      scope === 'all'
        ? g.members
        : enabledMembers.length > 0
          ? enabledMembers
          : g.members;

    let addedCount = 0;

    visibleMembers.forEach((m, mIdx) => {
      const mk = memberKeyOf(m);
      const parsed = parseMemberKey(mk);
      const isSubGroup = m.provider_id === 'group' || !!m.target_group;
      const preferred = parentPreferred && isMemberPreferred(mk, m.key_ref, preferredKey);
      const effEnabled = parentEnabled && g.enabled && m.enabled;

      if (isSubGroup) {
        const subId = (m.target_group || parsed.groupId || '').trim();
        const subGroupObj = subId ? groupById.get(subId) : undefined;
        if (subGroupObj && !visited.has(subGroupObj.id)) {
          const nextVisited = new Set(visited);
          nextVisited.add(subGroupObj.id);
          const resolved = addGroupMembers(
            originRouteId,
            originGroupName,
            subGroupObj,
            parentIsLive,
            effEnabled && subGroupObj.enabled,
            preferred,
            routeIdx,
            nextVisited
          );
          if (resolved > 0) {
            addedCount += resolved;
            return;
          }
        }

        const subKey = `subgroup:${subId || mk}`;
        const edgeState: EdgeState = !effEnabled
          ? 'standby'
          : preferred
            ? 'active'
            : 'standby';
        const pulsing = edgeState === 'active' && parentIsLive;
        const hits = subId ? groupUsageCount.get(subId) || 0 : 0;
        upsertProviderCandidate(
          {
            id: subKey,
            kind: 'subgroup',
            iconId: 'group',
            allowWebFetch: false,
            name: subGroupObj?.name || subId || mk,
          },
          {
            id: `group/${subId || mk}`,
            modelId: `group/${subId || mk}`,
            keyLabel: null,
            routeId: originRouteId,
            groupName: originGroupName,
            quota: null,
            health: null,
            cooling: false,
            failing: false,
            enabled: effEnabled,
            active: edgeState === 'active',
            edgeState,
            pulsing,
            recentHits: hits,
          },
          routeIdx + (preferred ? 0 : 0.1 + mIdx * 0.01)
        );
        addedCount += 1;
        return;
      }

      const prov = providerById.get(m.provider_id);
      const health = findHealthForTarget(mk, m.provider_id, m.model_id, healthList);
      const quota = findQuotaForTarget(mk, m.provider_id, m.model_id, quotas);
      const cooling = isCooldownActive(health, nowMs);
      const failing = !cooling && (health?.consecutive_failures ?? 0) > 0;

      let edgeState: EdgeState;
      if (!effEnabled) {
        edgeState = 'standby';
      } else if (cooling) {
        edgeState = 'cooling';
      } else if (failing) {
        edgeState = 'error';
      } else if (preferred) {
        edgeState = 'active';
      } else {
        edgeState = 'standby';
      }

      const pairKey = `${m.provider_id}:${m.model_id}`;
      const pulsing = edgeState === 'active' && parentIsLive && pulsingTargets.has(pairKey);
      const hits = targetHitCount.get(pairKey) || 0;
      const candId =
        !parsed.keyLabel || parsed.keyLabel === 'default'
          ? m.model_id
          : `${m.model_id}:${parsed.keyLabel}`;

      upsertProviderCandidate(
        {
          id: m.provider_id,
          kind: 'provider',
          iconId: prov?.id || m.provider_id,
          baseUrl: prov?.base_url,
          iconUrl: prov?.icon_url,
          allowWebFetch: !!prov,
          name: prov?.name || m.provider_id,
        },
        {
          id: candId,
          modelId: m.model_id,
          keyLabel: parsed.keyLabel,
          routeId: originRouteId,
          groupName: originGroupName,
          quota,
          health,
          cooling,
          failing,
          enabled: effEnabled,
          active: edgeState === 'active',
          edgeState,
          pulsing,
          recentHits: hits,
        },
        routeIdx + (preferred ? 0 : 0.1 + mIdx * 0.01)
      );
      addedCount += 1;
    });

    return addedCount;
  };

  hubRoutes.forEach((route, routeIdx) => {
    if (route.kind === 'group' && route.group) {
      const g = route.group;
      addGroupMembers(
        route.id,
        g.name,
        g,
        route.isLive,
        g.enabled,
        true,
        routeIdx,
        new Set([g.id])
      );
    } else if (route.kind === 'direct') {
      let dIdx = 0;
      for (const [tid, info] of directTargetsMap) {
        const prov = info.providerId ? providerById.get(info.providerId) : null;
        const provKey = info.providerId || 'direct:unknown';
        const health = findHealthForTarget(tid, info.providerId, info.modelId, healthList);
        const quota = findQuotaForTarget(tid, info.providerId, info.modelId, quotas);
        const cooling = isCooldownActive(health, nowMs);
        const failing = !cooling && (health?.consecutive_failures ?? 0) > 0;
        const edgeState: EdgeState = cooling ? 'cooling' : failing ? 'error' : 'active';
        const pulsing = edgeState === 'active' && info.pulsing;

        upsertProviderCandidate(
          {
            id: provKey,
            kind: 'provider',
            iconId: prov?.id || info.providerId || 'custom',
            baseUrl: prov?.base_url,
            iconUrl: prov?.icon_url,
            allowWebFetch: !!prov,
            name: prov?.name || info.providerId || '直连模型',
          },
          {
            id: info.modelId,
            modelId: info.modelId,
            keyLabel: null,
            routeId: DIRECT_ROUTE_ID,
            groupName: null,
            quota,
            health,
            cooling,
            failing,
            enabled: true,
            active: edgeState === 'active',
            edgeState,
            pulsing,
            recentHits: info.hits,
          },
          routeIdx + dIdx * 0.02
        );
        dIdx += 1;
      }
    }
  });

  const stateRank: Record<EdgeState, number> = {
    active: 4,
    standby: 3,
    cooling: 2,
    error: 1,
  };

  const providersList: TopoProviderNode[] = [];
  const providerOrderMap = new Map<string, number>();

  for (const bucket of providerBuckets.values()) {
    const candidates = Array.from(bucket.candidates.values()).sort((a, b) => {
      if (a.pulsing !== b.pulsing) return a.pulsing ? -1 : 1;
      if (stateRank[a.edgeState] !== stateRank[b.edgeState]) {
        return stateRank[b.edgeState] - stateRank[a.edgeState];
      }
      if (a.recentHits !== b.recentHits) return b.recentHits - a.recentHits;
      return a.modelId.localeCompare(b.modelId);
    });

    const enabledCands = candidates.filter((c) => c.enabled);
    const healthyCands = enabledCands.filter((c) => !c.cooling && !c.failing);
    const coolingCands = enabledCands.filter((c) => c.cooling);
    const failingCands = enabledCands.filter((c) => c.failing);
    const totalHits = candidates.reduce((sum, c) => sum + c.recentHits, 0);

    let edgeState: EdgeState;
    if (enabledCands.some((c) => c.edgeState === 'active')) {
      edgeState = 'active';
    } else if (healthyCands.length > 0) {
      edgeState = 'standby';
    } else if (coolingCands.length > 0) {
      edgeState = 'cooling';
    } else if (failingCands.length > 0) {
      edgeState = 'error';
    } else {
      edgeState = 'standby';
    }

    const pulsing = edgeState === 'active' && candidates.some((c) => c.pulsing);
    const provEnabled = enabledCands.length > 0;
    const provActive =
      provEnabled &&
      (edgeState === 'active' || (healthyCands.length > 0 && totalHits > 0));

    const quotaPool =
      candidates.filter((c) => c.active && c.quota).length > 0
        ? candidates.filter((c) => c.active && c.quota)
        : enabledCands.filter((c) => c.quota);
    const summaryQuota =
      quotaPool.length > 0
        ? quotaPool.reduce((best, cur) =>
            cur.quota!.remaining_pct < best.quota!.remaining_pct ? cur : best
          ).quota
        : null;

    const usdQuota =
      (summaryQuota && summaryQuota.remaining_usd != null ? summaryQuota : null) ||
      quotaPool.find((c) => c.quota?.remaining_usd != null)?.quota ||
      quotas.find((q) => {
        if (q.remaining_usd == null) return false;
        const pq = parseMemberKey(q.member_key);
        return pq.providerId === bucket.id;
      }) ||
      null;
    const remainingUsd = usdQuota?.remaining_usd ?? null;

    let dotTone: 'ok' | 'warn' | 'danger' | 'muted';
    let statusText: string;
    let statusColor: string;
    if (!provEnabled) {
      dotTone = 'muted';
      statusText = '停用';
      statusColor = 'var(--text-subtle)';
    } else if (healthyCands.length === 0 && coolingCands.length > 0) {
      dotTone = 'warn';
      statusText = '冷却';
      statusColor = 'var(--warn)';
    } else if (healthyCands.length === 0 && failingCands.length > 0) {
      dotTone = 'danger';
      statusText = '异常';
      statusColor = 'var(--danger)';
    } else if (summaryQuota) {
      const qt = quotaTone(summaryQuota.remaining_pct);
      dotTone = qt;
      statusText = `${Math.round(summaryQuota.remaining_pct)}%`;
      statusColor =
        qt === 'danger'
          ? 'var(--danger)'
          : qt === 'warn'
            ? 'var(--warn)'
            : 'var(--text-muted)';
    } else {
      dotTone = 'ok';
      statusText = '健康';
      statusColor = 'var(--text-muted)';
    }

    const avgOrder =
      bucket.orderScores.length > 0
        ? bucket.orderScores.reduce((s, v) => s + v, 0) / bucket.orderScores.length
        : 999;
    providerOrderMap.set(bucket.id, avgOrder);

    providersList.push({
      id: bucket.id,
      kind: bucket.kind,
      iconId: bucket.iconId,
      baseUrl: bucket.baseUrl,
      iconUrl: bucket.iconUrl,
      allowWebFetch: bucket.allowWebFetch,
      name: bucket.name,
      routeIds: Array.from(bucket.routeIdSet),
      candidates,
      dotTone,
      statusText,
      statusColor,
      remainingUsd,
      active: provActive,
      enabled: provEnabled,
      edgeState,
      pulsing,
      totalHits,
    });
  }

  providersList.sort((a, b) => {
    if (a.pulsing !== b.pulsing) return a.pulsing ? -1 : 1;
    if (a.active !== b.active) return a.active ? -1 : 1;
    const oa = providerOrderMap.get(a.id) ?? 999;
    const ob = providerOrderMap.get(b.id) ?? 999;
    if (Math.abs(oa - ob) > 0.001) return oa - ob;
    if (a.totalHits !== b.totalHits) return b.totalHits - a.totalHits;
    return a.name.localeCompare(b.name);
  });

  const rightEdges: TopoEdge[] = providersList.map((prov) => ({
    id: `${PICA_HUB_ID}->${prov.id}`,
    fromId: PICA_HUB_ID,
    toId: prov.id,
    state: prov.edgeState,
    pulsing: prov.pulsing,
  }));

  const activeEdgeCount =
    leftEdges.filter((e) => e.state === 'active').length +
    rightEdges.filter((e) => e.state === 'active').length;

  return {
    sources,
    hubRoutes,
    providers: providersList,
    leftEdges,
    rightEdges,
    liveGroupIds,
    activeEdgeCount,
  };
}

export function computeRoutingSpotlight(
  hoverFocus: HoverFocus | null,
  graph: Pick<RoutingGraphData, 'sources' | 'providers'>
): RoutingSpotlight | null {
  if (!hoverFocus) return null;
  const sources = new Set<string>();
  const routeIds = new Set<string>();
  const providersSet = new Set<string>();
  const candidateKeys = new Set<string>();
  const leftEdgeIds = new Set<string>();
  const rightEdgeIds = new Set<string>();

  if (hoverFocus.kind === 'source') {
    const src = graph.sources.find((s) => s.id === hoverFocus.sourceId);
    if (src) {
      sources.add(src.id);
      leftEdgeIds.add(`${src.id}->${PICA_HUB_ID}`);
      for (const rid of src.routeIds) routeIds.add(rid);

      const srcGroupRoutes = src.routeIds.filter((r) => r !== DIRECT_ROUTE_ID);
      const usesDirect = src.routeIds.includes(DIRECT_ROUTE_ID);

      for (const prov of graph.providers) {
        let provMatched = false;
        for (const cand of prov.candidates) {
          const byGroup = srcGroupRoutes.some((rid) => cand.routeIds.includes(rid));
          const byDirect =
            usesDirect &&
            cand.routeIds.includes(DIRECT_ROUTE_ID) &&
            (src.directCandidateKeys.length === 0 ||
              src.directCandidateKeys.includes(cand.candidateKey));
          if (byGroup || byDirect) {
            provMatched = true;
            candidateKeys.add(cand.candidateKey);
          }
        }
        if (provMatched) {
          providersSet.add(prov.id);
          rightEdgeIds.add(`${PICA_HUB_ID}->${prov.id}`);
        }
      }
    }
  } else if (hoverFocus.kind === 'route') {
    const rid = hoverFocus.routeId;
    routeIds.add(rid);
    for (const src of graph.sources) {
      if (src.routeIds.includes(rid)) {
        sources.add(src.id);
        leftEdgeIds.add(`${src.id}->${PICA_HUB_ID}`);
      }
    }
    for (const prov of graph.providers) {
      const matched = prov.candidates.filter((c) => c.routeIds.includes(rid));
      if (matched.length > 0) {
        providersSet.add(prov.id);
        rightEdgeIds.add(`${PICA_HUB_ID}->${prov.id}`);
        for (const c of matched) candidateKeys.add(c.candidateKey);
      }
    }
  } else {
    const prov = graph.providers.find((p) => p.id === hoverFocus.providerId);
    if (prov) {
      providersSet.add(prov.id);
      rightEdgeIds.add(`${PICA_HUB_ID}->${prov.id}`);
      for (const c of prov.candidates) candidateKeys.add(c.candidateKey);
      for (const rid of prov.routeIds) routeIds.add(rid);

      const provGroupRoutes = prov.routeIds.filter((r) => r !== DIRECT_ROUTE_ID);
      const provHasDirect = prov.routeIds.includes(DIRECT_ROUTE_ID);

      for (const src of graph.sources) {
        const byGroup = src.routeIds.some((rid) => provGroupRoutes.includes(rid));
        const byDirect =
          provHasDirect &&
          src.routeIds.includes(DIRECT_ROUTE_ID) &&
          (src.directProviderIds.length === 0 || src.directProviderIds.includes(prov.id));
        if (byGroup || byDirect) {
          sources.add(src.id);
          leftEdgeIds.add(`${src.id}->${PICA_HUB_ID}`);
        }
      }
    }
  }

  return {
    sources,
    routeIds,
    providers: providersSet,
    candidateKeys,
    leftEdgeIds,
    rightEdgeIds,
  };
}

export type TopologySelectedNode =
  | { kind: 'source'; sourceId: string }
  | { kind: 'provider'; providerId: string };

export interface CooldownCountdown {
  active: boolean;
  remainingSecs: number;
  label: string;
}

export interface CandidateHealthDiagnostic {
  id: string;
  candidateKey: string;
  modelId: string;
  keyLabel: string | null;
  enabled: boolean;
  cooling: boolean;
  failing: boolean;
  cooldownUntil: string | null;
  cooldownRemainingSecs: number | null;
  consecutiveFailures: number;
  totalRequests: number;
  totalFailures: number;
  totalTokens: number;
  lastStatusCode: number | null;
  lastSuccessAt: string | null;
  lastFailureAt: string | null;
  recentHits: number;
  groupNames: string[];
}

export interface ProviderQuotaDiagnostic {
  memberKey: string;
  modelLabel: string;
  keyLabel: string | null;
  windowName: string;
  remainingPct: number;
  remainingUsd: number | null;
  resetsAt: string | null;
  updatedAt: string;
  idealRemainingPct: number | null;
  paceDeltaPct: number | null;
}

export interface ProviderNodeDiagnostics {
  node: TopoProviderNode;
  provider: ProviderWithStatus | null;
  subgroup: RoutingGroup | null;
  enabled: boolean;
  protocol: WireProtocol | null;
  kindLabel: string;
  baseUrl: string | null;
  keyCount: number;
  enabledKeyCount: number;
  coolingKeyCount: number;
  keyStatuses: ProviderKeyStatus[];
  candidates: CandidateHealthDiagnostic[];
  healthSummary: {
    healthyCount: number;
    coolingCount: number;
    failingCount: number;
    disabledCount: number;
    totalRequests: number;
    totalFailures: number;
    nextCooldownExpirySecs: number | null;
  };
  quotas: ProviderQuotaDiagnostic[];
  recentDecisions: RoutingDecisionRecord[];
}

export interface SourceNodeDiagnostics {
  node: TopoSourceNode;
  agent: AgentStatus | null;
  wired: boolean;
  installed: boolean;
  portDrifted: boolean;
  protocol: WireProtocol | null;
  targetSummary: string;
  targetGroups: RoutingGroup[];
  trafficSummary: {
    recentHits: number;
    liveHits: number;
    errorHits: number;
    totalTokens: number;
    totalCostUsd: number;
    avgLatencyMs: number;
  };
  recentUsage: UsageRecord[];
  recentDecisions: RoutingDecisionRecord[];
}

export function formatDurationSecsCompact(totalSecs: number): string {
  const secs = Math.max(0, Math.ceil(totalSecs));
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) {
    const mins = Math.floor(secs / 60);
    const rem = secs % 60;
    return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
  }
  const hrs = Math.floor(secs / 3600);
  const mins = Math.floor((secs % 3600) / 60);
  return mins > 0 ? `${hrs}h ${mins}m` : `${hrs}h`;
}

export function formatCooldownCountdown(
  cooldownUntil: string | null | undefined,
  nowMs: number = Date.now()
): CooldownCountdown {
  if (!cooldownUntil) {
    return { active: false, remainingSecs: 0, label: '就绪' };
  }
  const targetMs = Date.parse(cooldownUntil);
  if (!Number.isFinite(targetMs) || targetMs <= nowMs) {
    return { active: false, remainingSecs: 0, label: '已恢复' };
  }
  const remainingSecs = Math.max(1, Math.ceil((targetMs - nowMs) / 1000));
  return {
    active: true,
    remainingSecs,
    label: `冷却 ${formatDurationSecsCompact(remainingSecs)}`,
  };
}

export function computeIdealRemainingPctAt(
  windowName: string,
  resetsAt: string | undefined | null,
  nowMs: number = Date.now()
): number | null {
  if (!resetsAt) return null;
  const dur = quotaWindowDurationSecs(windowName);
  if (!dur) return null;
  const t = Date.parse(resetsAt);
  if (!Number.isFinite(t) || t <= nowMs) return null;
  const remainingSec = (t - nowMs) / 1000;
  return clampPct((remainingSec / dur) * 100);
}

function providerKindLabel(provider: ProviderWithStatus | null, node: TopoProviderNode): string {
  if (node.kind === 'subgroup') return '子路由组';
  if (!provider) return '直连目标';
  if (provider.kind.type === 'local') return '本地模型';
  if (provider.kind.type === 'plugin') return `插件 (${provider.kind.plugin_id})`;
  return 'API Key';
}

export interface BuildProviderDiagnosticsInput {
  node: TopoProviderNode;
  providers: ProviderWithStatus[];
  groups: RoutingGroup[];
  healthList: MemberHealthSnapshot[];
  quotas: QuotaSignal[];
  decisions: RoutingDecisionRecord[];
  nowMs?: number;
  providersLoadedAtMs?: number;
}

export function buildProviderDiagnostics({
  node,
  providers,
  groups,
  healthList,
  quotas,
  decisions,
  nowMs = Date.now(),
  providersLoadedAtMs = nowMs,
}: BuildProviderDiagnosticsInput): ProviderNodeDiagnostics {
  const provider =
    node.kind === 'provider'
      ? providers.find((p) => p.id === node.id) ?? null
      : null;
  const subgroupId =
    node.kind === 'subgroup'
      ? node.id.startsWith('subgroup:')
        ? node.id.slice(9)
        : node.id
      : '';
  const subgroup = subgroupId
    ? groups.find((g) => g.id === subgroupId) ?? null
    : null;

  const elapsedSinceProvidersLoadSecs = Math.max(0, nowMs - providersLoadedAtMs) / 1000;
  const keyStatuses: ProviderKeyStatus[] = (provider?.key_statuses ?? []).map((k) => {
    if (k.cooldown_remaining_secs == null || k.cooldown_remaining_secs <= 0) return k;
    return {
      ...k,
      cooldown_remaining_secs: Math.max(
        0,
        Math.ceil(k.cooldown_remaining_secs - elapsedSinceProvidersLoadSecs)
      ),
    };
  });
  const keyCount = provider
    ? keyStatuses.length > 0
      ? keyStatuses.length
      : Math.max(provider.key_count ?? 0, provider.key_refs.length)
    : 0;
  const enabledKeyCount =
    keyStatuses.length > 0
      ? keyStatuses.filter((k) => k.enabled).length
      : keyCount;
  const coolingKeyCount = keyStatuses.filter(
    (k) => (k.cooldown_remaining_secs ?? 0) > 0
  ).length;

  const candidates: CandidateHealthDiagnostic[] = node.candidates.map((cand) => {
    const cd = formatCooldownCountdown(cand.health?.cooldown_until, nowMs);
    const cooling = cand.health?.cooldown_until ? cd.active : cand.cooling;
    const consecutiveFailures = cand.health?.consecutive_failures ?? 0;
    const failing = !cooling && (cand.failing || consecutiveFailures > 0);
    return {
      id: cand.id,
      candidateKey: cand.candidateKey,
      modelId: cand.modelId,
      keyLabel: cand.keyLabel,
      enabled: cand.enabled,
      cooling,
      failing,
      cooldownUntil: cand.health?.cooldown_until ?? null,
      cooldownRemainingSecs: cd.active ? cd.remainingSecs : null,
      consecutiveFailures,
      totalRequests: cand.health?.total_requests ?? 0,
      totalFailures: cand.health?.total_failures ?? 0,
      totalTokens: cand.health?.total_tokens ?? 0,
      lastStatusCode: cand.health?.last_status_code ?? null,
      lastSuccessAt: cand.health?.last_success_at ?? null,
      lastFailureAt: cand.health?.last_failure_at ?? null,
      recentHits: cand.recentHits,
      groupNames: cand.groupNames,
    };
  });

  const providerHealthSnapshots = healthList.filter(
    (h) => parseMemberKey(h.member_key).providerId === node.id
  );
  const totalRequests =
    providerHealthSnapshots.length > 0
      ? providerHealthSnapshots.reduce((s, h) => s + h.total_requests, 0)
      : candidates.reduce((s, c) => s + c.totalRequests, 0);
  const totalFailures =
    providerHealthSnapshots.length > 0
      ? providerHealthSnapshots.reduce((s, h) => s + h.total_failures, 0)
      : candidates.reduce((s, c) => s + c.totalFailures, 0);

  const cooldownCandidates = [
    ...candidates
      .map((c) => c.cooldownRemainingSecs)
      .filter((s): s is number => s != null && s > 0),
    ...keyStatuses
      .map((k) => k.cooldown_remaining_secs)
      .filter((s): s is number => s != null && s > 0),
  ];
  const nextCooldownExpirySecs =
    cooldownCandidates.length > 0 ? Math.min(...cooldownCandidates) : null;

  const healthyCount = candidates.filter(
    (c) => c.enabled && !c.cooling && !c.failing
  ).length;
  const coolingCount = candidates.filter((c) => c.enabled && c.cooling).length;
  const failingCount = candidates.filter(
    (c) => c.enabled && !c.cooling && c.failing
  ).length;
  const disabledCount = candidates.filter((c) => !c.enabled).length;

  const matchedQuotas: ProviderQuotaDiagnostic[] = quotas
    .filter((q) => parseMemberKey(q.member_key).providerId === node.id)
    .map((q) => {
      const parsed = parseMemberKey(q.member_key);
      const idealRemainingPct = computeIdealRemainingPctAt(
        q.window_name,
        q.resets_at,
        nowMs
      );
      const paceDeltaPct =
        idealRemainingPct != null
          ? Math.round((idealRemainingPct - q.remaining_pct) * 10) / 10
          : null;
      return {
        memberKey: q.member_key,
        modelLabel: parsed.displayModel || q.member_key,
        keyLabel: parsed.keyLabel,
        windowName: q.window_name,
        remainingPct: q.remaining_pct,
        remainingUsd: q.remaining_usd ?? null,
        resetsAt: q.resets_at ?? null,
        updatedAt: q.updated_at,
        idealRemainingPct,
        paceDeltaPct,
      };
    })
    .sort((a, b) => a.remainingPct - b.remainingPct);

  const recentDecisions = decisions
    .filter((rec) => {
      if (node.kind === 'subgroup' && subgroupId) {
        return resolveDecisionGroupId(rec.target, groups) === subgroupId;
      }
      return parseMemberKey(rec.chosen_member).providerId === node.id;
    })
    .slice(0, 10);

  return {
    node,
    provider,
    subgroup,
    enabled: provider ? provider.enabled : node.enabled,
    protocol: provider?.protocol ?? null,
    kindLabel: providerKindLabel(provider, node),
    baseUrl: provider?.base_url || node.baseUrl || null,
    keyCount,
    enabledKeyCount,
    coolingKeyCount,
    keyStatuses,
    candidates,
    healthSummary: {
      healthyCount,
      coolingCount,
      failingCount,
      disabledCount,
      totalRequests,
      totalFailures,
      nextCooldownExpirySecs,
    },
    quotas: matchedQuotas,
    recentDecisions,
  };
}

export interface BuildSourceDiagnosticsInput {
  node: TopoSourceNode;
  agents: AgentStatus[];
  groups: RoutingGroup[];
  usageRecent: UsageRecord[];
  decisions: RoutingDecisionRecord[];
  wiredAgentIds?: Set<string>;
  nowMs?: number;
}

export function buildSourceDiagnostics({
  node,
  agents,
  groups,
  usageRecent,
  decisions,
  wiredAgentIds,
  nowMs = Date.now(),
}: BuildSourceDiagnosticsInput): SourceNodeDiagnostics {
  const agent =
    node.kind === 'agent'
      ? agents.find((a) => a.id === node.agentId) ?? null
      : null;

  const targetGroupIds = new Set(
    node.routeIds
      .filter((rid) => rid.startsWith('group:'))
      .map((rid) => rid.slice(6))
  );
  const targetGroups = groups.filter((g) => targetGroupIds.has(g.id));

  const effectiveWiredSet =
    wiredAgentIds ??
    new Set(agents.filter((a) => a.wired && !a.port_drifted).map((a) => a.id));

  const WINDOW_24H_MS = 24 * 3_600_000;
  const matchingUsage = usageRecent.filter((rec) => {
    if (rec.source === 'local') return false;
    const ms = Date.parse(rec.ts);
    if (!Number.isFinite(ms) || nowMs - ms > WINDOW_24H_MS) return false;
    if (node.kind === 'agent') {
      return rec.agent_id === node.agentId;
    }
    const aid = (rec.agent_id || '').trim();
    return !aid || !effectiveWiredSet.has(aid);
  });

  const liveHits = matchingUsage.filter((rec) => {
    const ms = Date.parse(rec.ts);
    return Number.isFinite(ms) && nowMs - ms <= LIVE_ACTIVE_WINDOW_MS && ms - nowMs <= 60_000;
  }).length;
  const errorHits = matchingUsage.filter(
    (rec) => rec.status_code >= 400 || Boolean(rec.error_kind)
  ).length;
  const totalTokens = matchingUsage.reduce(
    (sum, rec) =>
      sum +
      (rec.input_tokens || 0) +
      (rec.output_tokens || 0) +
      (rec.cache_read_tokens || 0) +
      (rec.cache_write_tokens || 0),
    0
  );
  const totalCostUsd = matchingUsage.reduce((sum, rec) => sum + (rec.cost_usd || 0), 0);
  const avgLatencyMs =
    matchingUsage.length > 0
      ? Math.round(
          matchingUsage.reduce((sum, rec) => sum + (rec.latency_ms || 0), 0) /
            matchingUsage.length
        )
      : 0;

  const recentDecisions = decisions
    .filter((rec) => {
      const gid = resolveDecisionGroupId(rec.target, groups);
      if (gid && targetGroupIds.has(gid)) return true;
      if (node.routeIds.includes(DIRECT_ROUTE_ID) && !rec.target.trim().startsWith('group/')) {
        const parsed = parseMemberKey(rec.chosen_member);
        const candKey = `${parsed.providerId || 'direct:unknown'}::${parsed.modelId}`;
        return (
          node.directCandidateKeys.includes(candKey) ||
          node.directProviderIds.includes(parsed.providerId)
        );
      }
      return false;
    })
    .slice(0, 8);

  return {
    node,
    agent,
    wired: agent ? agent.wired : node.kind === 'api',
    installed: agent ? agent.installed : true,
    portDrifted: Boolean(agent?.port_drifted),
    protocol: agent?.protocol ?? null,
    targetSummary: node.rawTarget || node.subtitle || '网关默认',
    targetGroups,
    trafficSummary: {
      recentHits: matchingUsage.length,
      liveHits,
      errorHits,
      totalTokens,
      totalCostUsd,
      avgLatencyMs,
    },
    recentUsage: matchingUsage.slice(0, 8),
    recentDecisions,
  };
}
