import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  API_DIRECT_SOURCE_ID,
  DIRECT_ROUTE_ID,
  PICA_HUB_ID,
  buildProviderDiagnostics,
  buildRoutingGraph,
  buildSourceDiagnostics,
  computeIdealRemainingPctAt,
  computeRoutingSpotlight,
  curvesEqual,
  formatCooldownCountdown,
  formatDecisionNote,
  formatDurationSecsCompact,
  isCooldownActive,
  isMemberPreferred,
  memberKeyOf,
  mergeAnimatedNodes,
  mergeEdgeState,
  resolveAgentModel,
  resolveDecisionGroupId,
} from './routingGraph.ts';
import type {
  AgentStatus,
  MemberHealthSnapshot,
  ProviderWithStatus,
  QuotaSignal,
  RoutingDecisionRecord,
  RoutingGroup,
  UsageRecord,
} from '../../lib/types.ts';

function makeProvider(id: string, models: string[]): ProviderWithStatus {
  return {
    id,
    name: id.toUpperCase(),
    kind: { type: 'api_key' },
    protocol: 'openai_chat',
    base_url: `https://api.${id}.example/v1`,
    models: models.map((m) => ({
      id: m,
      display_name: m,
      context_window: 128_000,
      max_output_tokens: 8_192,
      input_price_per_m: 1,
      output_price_per_m: 2,
      cached_input_price_per_m: 0.1,
      supports_reasoning: false,
      supports_tools: true,
      enabled: true,
    })),
    key_refs: [`provider:${id}:default`],
    enabled: true,
    extra_headers: {},
    has_keys: true,
    key_count: 1,
  };
}

function makeGroup(id: string, members: RoutingGroup['members'], enabled = true): RoutingGroup {
  return {
    id,
    name: `Group ${id}`,
    strategy: 'smart',
    sticky_ttl_secs: 300,
    members,
    enabled,
  };
}

test('resolveAgentModel resolves group refs, provider/model pairs, bare models, and empty inputs', () => {
  const groups = [makeGroup('coding', [])];
  const providers = [makeProvider('anthropic', ['claude-sonnet-4'])];

  assert.deepEqual(resolveAgentModel('', groups, providers), { kind: 'none' });
  assert.deepEqual(resolveAgentModel('pica/group/coding', groups, providers), {
    kind: 'group',
    groupId: 'coding',
  });
  assert.deepEqual(resolveAgentModel('coding', groups, providers), {
    kind: 'group',
    groupId: 'coding',
  });
  assert.deepEqual(resolveAgentModel('pica/anthropic/claude-sonnet-4', groups, providers), {
    kind: 'direct',
    providerId: 'anthropic',
    modelId: 'claude-sonnet-4',
    targetId: 'anthropic:claude-sonnet-4',
    raw: 'anthropic/claude-sonnet-4',
  });
  assert.deepEqual(resolveAgentModel('claude-sonnet-4', groups, providers), {
    kind: 'direct',
    providerId: 'anthropic',
    modelId: 'claude-sonnet-4',
    targetId: 'anthropic:claude-sonnet-4',
    raw: 'claude-sonnet-4',
  });
  assert.deepEqual(resolveAgentModel('unknown-model', groups, providers), {
    kind: 'direct',
    providerId: '',
    modelId: 'unknown-model',
    targetId: 'direct:unknown-model',
    raw: 'unknown-model',
  });
});

test('resolveDecisionGroupId matches group ids and names with optional pica prefix', () => {
  const groups = [makeGroup('coding', [])];
  assert.equal(resolveDecisionGroupId('pica/group/coding', groups), 'coding');
  assert.equal(resolveDecisionGroupId('group/coding', groups), 'coding');
  assert.equal(resolveDecisionGroupId('Group coding', groups), 'coding');
  assert.equal(resolveDecisionGroupId('group/missing', groups), null);
});

test('memberKeyOf and isMemberPreferred handle key-pool vs pinned keys and subgroups', () => {
  const poolMember = {
    provider_id: 'openai',
    model_id: 'gpt-4o',
    key_ref: null,
    weight: 1,
    enabled: true,
  };
  const pinnedMember = {
    provider_id: 'openai',
    model_id: 'gpt-4o',
    key_ref: 'provider:openai:k2',
    weight: 1,
    enabled: true,
  };
  const subMember = {
    provider_id: 'group',
    model_id: 'group/backup',
    target_group: 'backup',
    weight: 1,
    enabled: true,
  };

  assert.equal(memberKeyOf(poolMember), 'openai:gpt-4o');
  assert.equal(memberKeyOf(pinnedMember), 'openai:gpt-4o:provider:openai:k2');
  assert.equal(memberKeyOf(subMember), 'group/backup');

  // Pool member (no explicit key_ref) matches any chosen key on same provider:model
  assert.equal(
    isMemberPreferred('openai:gpt-4o', null, 'openai:gpt-4o:provider:openai:k1'),
    true
  );
  // Pinned member must match exact key_ref
  assert.equal(
    isMemberPreferred(
      'openai:gpt-4o:provider:openai:k2',
      'provider:openai:k2',
      'openai:gpt-4o:provider:openai:k1'
    ),
    false
  );
  assert.equal(
    isMemberPreferred(
      'openai:gpt-4o:provider:openai:k2',
      'provider:openai:k2',
      'openai:gpt-4o:provider:openai:k2'
    ),
    true
  );
});

test('mergeAnimatedNodes marks added items entering, removed items exiting, and re-added items entering', () => {
  const initial = [
    { id: 'a', item: { id: 'a', v: 1 }, phase: 'present' as const },
    { id: 'b', item: { id: 'b', v: 1 }, phase: 'present' as const },
  ];

  // Remove 'b', add 'c'
  const step1 = mergeAnimatedNodes(initial, [
    { id: 'a', v: 2 },
    { id: 'c', v: 1 },
  ]);
  assert.deepEqual(
    step1.map((n) => [n.id, n.phase]),
    [
      ['a', 'present'],
      ['b', 'exiting'],
      ['c', 'entering'],
    ]
  );

  // Re-add 'b' while still exiting -> transitions back to entering
  const step2 = mergeAnimatedNodes(step1, [
    { id: 'a', v: 3 },
    { id: 'b', v: 2 },
    { id: 'c', v: 2 },
  ]);
  assert.deepEqual(
    step2.map((n) => [n.id, n.phase]),
    [
      ['a', 'present'],
      ['b', 'entering'],
      ['c', 'entering'],
    ]
  );
});

test('isCooldownActive, mergeEdgeState, formatDecisionNote, and curvesEqual behave reliably', () => {
  const now = Date.parse('2026-12-29T10:00:00Z');
  assert.equal(
    isCooldownActive(
      {
        member_key: 'openai:gpt-4o',
        consecutive_failures: 1,
        total_requests: 5,
        total_failures: 1,
        total_tokens: 100,
        cooldown_until: '2026-12-29T10:05:00Z',
      },
      now
    ),
    true
  );
  assert.equal(
    isCooldownActive(
      {
        member_key: 'openai:gpt-4o',
        consecutive_failures: 0,
        total_requests: 5,
        total_failures: 0,
        total_tokens: 100,
        cooldown_until: '2026-12-29T09:59:00Z',
      },
      now
    ),
    false
  );

  assert.equal(mergeEdgeState('cooling', 'active'), 'active');
  assert.equal(mergeEdgeState('error', 'standby'), 'standby');

  assert.equal(
    formatDecisionNote({
      ts: '2026-12-29T10:00:00Z',
      target: 'group/coding',
      chosen_member: 'anthropic:claude-sonnet-4',
      strategy: 'smart',
      reason: 'fastest reset',
      sticky_hit: true,
      attempts: 2,
    }),
    '智能 · 粘性命中 · 2 次尝试 · fastest reset'
  );

  const c1 = {
    width: 800,
    height: 400,
    left: [
      {
        id: 'e1',
        fromId: 'a',
        toId: PICA_HUB_ID,
        state: 'active' as const,
        pulsing: true,
        phase: 'present' as const,
        x1: 10,
        y1: 20,
        x2: 100,
        y2: 200,
      },
    ],
    right: [],
  };
  assert.equal(curvesEqual(c1, { ...c1 }), true);
  assert.equal(curvesEqual(c1, { ...c1, width: 810 }), false);
});

test('buildRoutingGraph & computeRoutingSpotlight assemble 3-column topology including nested groups and API direct traffic', () => {
  const providers = [
    makeProvider('anthropic', ['claude-sonnet-4']),
    makeProvider('deepseek', ['deepseek-chat']),
  ];
  const backupGroup = makeGroup('backup', [
    {
      provider_id: 'deepseek',
      model_id: 'deepseek-chat',
      weight: 1,
      enabled: true,
    },
  ]);
  const mainGroup = makeGroup('coding', [
    {
      provider_id: 'anthropic',
      model_id: 'claude-sonnet-4',
      weight: 2,
      enabled: true,
    },
    {
      provider_id: 'group',
      model_id: 'group/backup',
      target_group: 'backup',
      weight: 1,
      enabled: true,
    },
  ]);
  const idleGroup = makeGroup('idle', [
    {
      provider_id: 'deepseek',
      model_id: 'deepseek-chat',
      weight: 1,
      enabled: true,
    },
  ]);

  const wiredAgents: AgentStatus[] = [
    {
      id: 'claude-code',
      name: 'Claude Code',
      installed: true,
      wired: true,
      current_model: 'group/coding',
      config_paths: [],
      protocol: 'anthropic',
      source: 'builtin',
    },
  ];

  const usageRecent: UsageRecord[] = [
    {
      id: 'req-direct-1',
      ts: '2026-12-29T10:00:00Z',
      provider_id: 'deepseek',
      model_id: 'deepseek-chat',
      group_id: null,
      protocol: 'openai_chat',
      status_code: 200,
      input_tokens: 100,
      output_tokens: 50,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      reasoning_tokens: 0,
      cost_usd: 0.01,
      latency_ms: 400,
      redacted_count: 0,
      streamed: true,
    },
  ];

  const activeGraph = buildRoutingGraph({
    groups: [mainGroup, backupGroup, idleGroup],
    providers,
    wiredAgents,
    decisions: [],
    usageRecent,
    healthList: [],
    quotas: [],
    scope: 'active',
    nowMs: Date.parse('2026-12-29T10:01:00Z'),
  });

  // Active scope includes live `coding` group + direct route, excludes `idle`
  assert.deepEqual(
    activeGraph.hubRoutes.map((r) => r.id),
    ['group:coding', DIRECT_ROUTE_ID]
  );
  // Left sources include wired Claude Code + virtual API direct source
  assert.deepEqual(
    activeGraph.sources.map((s) => s.id),
    ['claude-code', API_DIRECT_SOURCE_ID]
  );
  // Nested subgroup `backup` resolved directly into `deepseek` provider card
  assert.equal(activeGraph.providers.some((p) => p.id === 'anthropic'), true);
  assert.equal(activeGraph.providers.some((p) => p.id === 'deepseek'), true);

  // Spotlight on claude-code highlights only coding route and its edge/providers
  const spot = computeRoutingSpotlight(
    { kind: 'source', sourceId: 'claude-code' },
    activeGraph
  );
  assert.ok(spot);
  assert.equal(spot.sources.has('claude-code'), true);
  assert.equal(spot.sources.has(API_DIRECT_SOURCE_ID), false);
  assert.equal(spot.routeIds.has('group:coding'), true);
  assert.equal(spot.providers.has('anthropic'), true);
  assert.equal(spot.providers.has('deepseek'), true);

  // All scope surfaces idle group too
  const allGraph = buildRoutingGraph({
    groups: [mainGroup, backupGroup, idleGroup],
    providers,
    wiredAgents,
    decisions: [],
    usageRecent: [],
    healthList: [],
    quotas: [],
    scope: 'all',
    nowMs: Date.parse('2026-12-29T10:01:00Z'),
  });
  assert.equal(allGraph.hubRoutes.some((r) => r.id === 'group:idle'), true);
});

test('omp traffic with :max suffix pulses only omp -> workbuddy, leaving idle agy-native quiet and ignoring stale/local traffic', () => {
  const providers = [
    makeProvider('workbuddy', ['deepseek-v4.1-flash']),
    makeProvider('TokenCake', ['deepseek/deepseek-v4.1-flash']),
  ];
  const group: RoutingGroup = {
    ...makeGroup('deepseek-flash', [
      { provider_id: 'workbuddy', model_id: 'deepseek-v4.1-flash', weight: 1, enabled: true },
      { provider_id: 'TokenCake', model_id: 'deepseek/deepseek-v4.1-flash', weight: 1, enabled: true },
    ]),
    name: 'DeepSeek-Flash',
  };

  assert.deepEqual(
    resolveAgentModel('pica/group/deepseek-flash:max', [group], providers),
    { kind: 'group', groupId: 'deepseek-flash' }
  );

  const wiredAgents: AgentStatus[] = [
    {
      id: 'agy-native',
      name: 'Antigravity · native',
      installed: true,
      wired: true,
      current_model: 'group/deepseek-flash',
      config_paths: [],
      protocol: 'gemini',
      source: 'declarative',
    },
    {
      id: 'omp',
      name: 'oh-my-pi',
      installed: true,
      wired: true,
      current_model: 'pica/group/deepseek-flash:max',
      config_paths: [],
      protocol: 'openai_chat',
      source: 'builtin',
    },
  ];

  const nowMs = Date.parse('2026-12-29T06:21:30Z');
  const usageRecent: UsageRecord[] = [
    // Active live omp traffic through group/deepseek-flash -> workbuddy
    {
      id: 'omp-live-1',
      ts: '2026-12-29T06:21:10Z',
      provider_id: 'workbuddy',
      model_id: 'deepseek-v4.1-flash',
      group_id: 'deepseek-flash',
      agent_id: 'omp',
      source: 'gateway',
      protocol: 'openai_chat',
      status_code: 200,
      input_tokens: 1000,
      output_tokens: 200,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      reasoning_tokens: 0,
      cost_usd: 0,
      latency_ms: 800,
      redacted_count: 0,
      streamed: true,
    },
    // Stale 4-hour-old direct call (must NOT resurrect API direct or pulse TokenCake)
    {
      id: 'stale-direct-1',
      ts: '2026-12-29T02:09:49Z',
      provider_id: 'TokenCake',
      model_id: 'deepseek/deepseek-v4.1-flash',
      group_id: null,
      agent_id: null,
      source: 'gateway',
      protocol: 'openai_chat',
      status_code: 200,
      input_tokens: 500,
      output_tokens: 100,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      reasoning_tokens: 0,
      cost_usd: 0.001,
      latency_ms: 600,
      redacted_count: 0,
      streamed: false,
    },
    // Local non-gateway session (must be completely ignored by gateway topology)
    {
      id: 'local-agy-1',
      ts: '2026-12-29T06:21:20Z',
      provider_id: 'gemini',
      model_id: 'gemini-4-neon-high',
      group_id: null,
      agent_id: 'agy',
      source: 'local',
      protocol: 'local',
      status_code: 200,
      input_tokens: 1000,
      output_tokens: 300,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      reasoning_tokens: 0,
      cost_usd: 0.01,
      latency_ms: 0,
      redacted_count: 0,
      streamed: false,
    },
  ];

  const liveGraph = buildRoutingGraph({
    groups: [group],
    providers,
    wiredAgents,
    decisions: [],
    usageRecent,
    healthList: [],
    quotas: [],
    scope: 'active',
    nowMs,
  });

  // Only omp is active & pulsing; agy-native stays quiet standby; API direct is absent
  const ompEdge = liveGraph.leftEdges.find((e) => e.fromId === 'omp');
  const agyEdge = liveGraph.leftEdges.find((e) => e.fromId === 'agy-native');
  const apiSource = liveGraph.sources.find((s) => s.id === API_DIRECT_SOURCE_ID);
  assert.equal(ompEdge?.state, 'active');
  assert.equal(ompEdge?.pulsing, true);
  assert.equal(agyEdge?.state, 'standby');
  assert.equal(agyEdge?.pulsing, false);
  assert.equal(apiSource, undefined);

  // Only group:deepseek-flash in hub (no stale direct route)
  assert.deepEqual(liveGraph.hubRoutes.map((r) => r.id), ['group:deepseek-flash']);

  // Only WorkBuddy pulses on the right; TokenCake stays standby
  const wbEdge = liveGraph.rightEdges.find((e) => e.toId === 'workbuddy');
  const tcEdge = liveGraph.rightEdges.find((e) => e.toId === 'TokenCake');
  assert.equal(wbEdge?.state, 'active');
  assert.equal(wbEdge?.pulsing, true);
  assert.equal(tcEdge?.state, 'standby');
  assert.equal(tcEdge?.pulsing, false);

  // 3 minutes later with no new traffic: pulses gracefully stop
  const settledGraph = buildRoutingGraph({
    groups: [group],
    providers,
    wiredAgents,
    decisions: [],
    usageRecent,
    healthList: [],
    quotas: [],
    scope: 'active',
    nowMs: nowMs + 3 * 60 * 1000,
  });
  assert.equal(settledGraph.leftEdges.find((e) => e.fromId === 'omp')?.pulsing, false);
  assert.equal(settledGraph.rightEdges.find((e) => e.toId === 'workbuddy')?.pulsing, false);
});

test('formatCooldownCountdown, formatDurationSecsCompact, and computeIdealRemainingPctAt compute deterministic countdowns and pace', () => {
  const nowMs = Date.parse('2026-12-29T10:00:00Z');
  assert.equal(formatDurationSecsCompact(45), '45s');
  assert.equal(formatDurationSecsCompact(125), '2m 5s');
  assert.equal(formatDurationSecsCompact(7200), '2h');

  assert.deepEqual(formatCooldownCountdown(null, nowMs), {
    active: false,
    remainingSecs: 0,
    label: '就绪',
  });
  assert.deepEqual(formatCooldownCountdown('2026-12-29T09:59:50Z', nowMs), {
    active: false,
    remainingSecs: 0,
    label: '已恢复',
  });
  assert.deepEqual(formatCooldownCountdown('2026-12-29T10:02:15Z', nowMs), {
    active: true,
    remainingSecs: 135,
    label: '冷却 2m 15s',
  });

  // 5h window with 2.5h remaining -> 50% ideal remaining
  assert.equal(
    computeIdealRemainingPctAt('5h', '2026-12-29T12:30:00Z', nowMs),
    50
  );
  // Daily window expired -> null
  assert.equal(
    computeIdealRemainingPctAt('daily', '2026-12-29T09:00:00Z', nowMs),
    null
  );
  // Exact boundary (t === nowMs) -> null
  assert.equal(
    computeIdealRemainingPctAt('daily', '2026-12-29T10:00:00Z', nowMs),
    null
  );
  assert.equal(computeIdealRemainingPctAt('unknown', '2026-12-29T12:00:00Z', nowMs), null);
});

test('buildProviderDiagnostics aggregates key pool, candidate health, cooldowns, quotas with pace, and provider decisions', () => {
  const nowMs = Date.parse('2026-12-29T10:00:00Z');
  const anthropic: ProviderWithStatus = {
    ...makeProvider('anthropic', ['claude-sonnet-4', 'claude-opus-4']),
    protocol: 'anthropic',
    key_count: 2,
    key_refs: ['provider:anthropic:k1', 'provider:anthropic:k2'],
    key_statuses: [
      {
        key_ref: 'provider:anthropic:k1',
        label: 'primary',
        enabled: true,
        has_secret: true,
        cooldown_remaining_secs: 90,
        proxy_mode: { mode: 'inherit' },
        weight: 2,
      },
      {
        key_ref: 'provider:anthropic:k2',
        label: 'backup',
        enabled: true,
        has_secret: true,
        cooldown_remaining_secs: null,
        proxy_mode: { mode: 'inherit' },
        weight: 1,
      },
    ],
  };
  const openai = makeProvider('openai', ['gpt-4o']);
  const group = makeGroup('coding', [
    { provider_id: 'anthropic', model_id: 'claude-sonnet-4', weight: 2, enabled: true },
    { provider_id: 'anthropic', model_id: 'claude-opus-4', weight: 1, enabled: true },
    { provider_id: 'openai', model_id: 'gpt-4o', weight: 1, enabled: true },
  ]);

  const healthList: MemberHealthSnapshot[] = [
    {
      member_key: 'anthropic:claude-sonnet-4',
      consecutive_failures: 2,
      total_requests: 20,
      total_failures: 3,
      total_tokens: 45_000,
      cooldown_until: '2026-12-29T10:01:30Z',
      last_status_code: 429,
      last_failure_at: '2026-12-29T09:59:55Z',
    },
    {
      member_key: 'anthropic:claude-opus-4',
      consecutive_failures: 0,
      total_requests: 10,
      total_failures: 1,
      total_tokens: 15_000,
      last_status_code: 200,
    },
    {
      member_key: 'openai:gpt-4o',
      consecutive_failures: 0,
      total_requests: 50,
      total_failures: 0,
      total_tokens: 80_000,
    },
  ];

  const quotas: QuotaSignal[] = [
    {
      member_key: 'anthropic:claude-sonnet-4',
      window_name: '5h',
      remaining_pct: 32,
      resets_at: '2026-12-29T12:30:00Z', // 50% ideal remaining -> paceDelta = +18
      remaining_usd: 14.5,
      updated_at: '2026-12-29T09:59:00Z',
    },
    {
      member_key: 'anthropic:claude-opus-4',
      window_name: 'daily',
      remaining_pct: 80,
      resets_at: '2026-12-29T22:00:00Z', // 50% ideal remaining -> paceDelta = -30
      remaining_usd: null,
      updated_at: '2026-12-29T09:59:00Z',
    },
    {
      member_key: 'openai:gpt-4o',
      window_name: 'daily',
      remaining_pct: 90,
      updated_at: '2026-12-29T09:59:00Z',
    },
  ];

  const decisions: RoutingDecisionRecord[] = [
    {
      ts: '2026-12-29T09:59:50Z',
      target: 'group/coding',
      chosen_member: 'anthropic:claude-opus-4',
      strategy: 'smart',
      reason: 'failover',
      sticky_hit: false,
      attempts: 2,
    },
    {
      ts: '2026-12-29T09:58:00Z',
      target: 'group/coding',
      chosen_member: 'openai:gpt-4o',
      strategy: 'smart',
      reason: 'quota',
      sticky_hit: false,
      attempts: 1,
    },
  ];

  const graph = buildRoutingGraph({
    groups: [group],
    providers: [anthropic, openai],
    wiredAgents: [],
    decisions,
    usageRecent: [],
    healthList,
    quotas,
    scope: 'all',
    nowMs,
  });
  const anthropicNode = graph.providers.find((p) => p.id === 'anthropic');
  assert.ok(anthropicNode);

  const diag = buildProviderDiagnostics({
    node: anthropicNode,
    providers: [anthropic, openai],
    groups: [group],
    healthList,
    quotas,
    decisions,
    nowMs,
  });

  assert.equal(diag.keyCount, 2);
  assert.equal(diag.enabledKeyCount, 2);
  assert.equal(diag.coolingKeyCount, 1);
  assert.equal(diag.healthSummary.healthyCount, 1);
  assert.equal(diag.healthSummary.coolingCount, 1);
  assert.equal(diag.healthSummary.failingCount, 0);
  assert.equal(diag.healthSummary.totalRequests, 30);
  assert.equal(diag.healthSummary.totalFailures, 4);
  assert.equal(diag.healthSummary.nextCooldownExpirySecs, 90);

  // Quotas sorted tightest-first with pace delta
  assert.equal(diag.quotas.length, 2);
  assert.equal(diag.quotas[0].modelLabel, 'claude-sonnet-4');
  assert.equal(diag.quotas[0].remainingUsd, 14.5);
  assert.equal(diag.quotas[0].idealRemainingPct, 50);
  assert.equal(diag.quotas[0].paceDeltaPct, 18);
  assert.equal(diag.quotas[1].paceDeltaPct, -30);

  // Decisions filtered strictly to anthropic
  assert.equal(diag.recentDecisions.length, 1);
  assert.equal(diag.recentDecisions[0].chosen_member, 'anthropic:claude-opus-4');
});

test('buildSourceDiagnostics aggregates agent and API-direct gateway traffic while ignoring local records', () => {
  const nowMs = Date.parse('2026-12-29T10:05:00Z');
  const providers = [makeProvider('anthropic', ['claude-sonnet-4'])];
  const group = makeGroup('coding', [
    { provider_id: 'anthropic', model_id: 'claude-sonnet-4', weight: 1, enabled: true },
  ]);
  const wiredAgents: AgentStatus[] = [
    {
      id: 'omp',
      name: 'oh-my-pi',
      installed: true,
      wired: true,
      current_model: 'group/coding',
      config_paths: ['/Users/alice/.omp/agent/config.yml'],
      protocol: 'openai_chat',
      source: 'builtin',
      wired_gateway_url: 'http://127.0.0.1:3426/v1',
    },
  ];

  const usageRecent: UsageRecord[] = [
    {
      id: 'gw-omp-1',
      ts: '2026-12-29T10:04:00Z',
      source: 'gateway',
      provider_id: 'anthropic',
      model_id: 'claude-sonnet-4',
      group_id: 'coding',
      agent_id: 'omp',
      protocol: 'anthropic',
      status_code: 200,
      input_tokens: 1000,
      output_tokens: 500,
      cache_read_tokens: 200,
      cache_write_tokens: 0,
      reasoning_tokens: 0,
      cost_usd: 0.02,
      latency_ms: 400,
      redacted_count: 0,
      streamed: true,
    },
    {
      id: 'gw-omp-err',
      ts: '2026-12-29T09:00:00Z', // 65 min ago -> outside 10m live window, still in 24h
      source: 'gateway',
      provider_id: 'anthropic',
      model_id: 'claude-sonnet-4',
      group_id: 'coding',
      agent_id: 'omp',
      protocol: 'anthropic',
      status_code: 429,
      input_tokens: 100,
      output_tokens: 0,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      reasoning_tokens: 0,
      cost_usd: 0,
      latency_ms: 200,
      redacted_count: 0,
      streamed: false,
    },
    {
      id: 'gw-omp-stale-3d',
      ts: '2026-12-26T10:00:00Z', // 3 days old -> excluded from 24h source diagnostics
      source: 'gateway',
      provider_id: 'anthropic',
      model_id: 'claude-sonnet-4',
      group_id: 'coding',
      agent_id: 'omp',
      protocol: 'anthropic',
      status_code: 500,
      input_tokens: 5000,
      output_tokens: 2000,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      reasoning_tokens: 0,
      cost_usd: 1.5,
      latency_ms: 9999,
      redacted_count: 0,
      streamed: false,
    },
    {
      id: 'local-omp-ignored',
      ts: '2026-12-29T10:04:30Z',
      source: 'local',
      provider_id: 'anthropic',
      model_id: 'claude-sonnet-4',
      group_id: null,
      agent_id: 'omp',
      protocol: 'local',
      status_code: 200,
      input_tokens: 9999,
      output_tokens: 9999,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      reasoning_tokens: 0,
      cost_usd: 9.99,
      latency_ms: 100,
      redacted_count: 0,
      streamed: false,
    },
    {
      id: 'gw-api-direct',
      ts: '2026-12-29T10:03:00Z',
      source: 'gateway',
      provider_id: 'anthropic',
      model_id: 'claude-sonnet-4',
      group_id: null,
      agent_id: null,
      protocol: 'anthropic',
      status_code: 200,
      input_tokens: 300,
      output_tokens: 100,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      reasoning_tokens: 0,
      cost_usd: 0.005,
      latency_ms: 300,
      redacted_count: 0,
      streamed: false,
    },
  ];

  const decisions: RoutingDecisionRecord[] = [
    {
      ts: '2026-12-29T10:04:00Z',
      target: 'group/coding',
      chosen_member: 'anthropic:claude-sonnet-4',
      strategy: 'smart',
      reason: 'best',
      sticky_hit: true,
      attempts: 1,
    },
  ];

  const graph = buildRoutingGraph({
    groups: [group],
    providers,
    wiredAgents,
    decisions,
    usageRecent,
    healthList: [],
    quotas: [],
    scope: 'active',
    nowMs,
  });

  const ompNode = graph.sources.find((s) => s.id === 'omp');
  const apiNode = graph.sources.find((s) => s.id === API_DIRECT_SOURCE_ID);
  assert.ok(ompNode);
  assert.ok(apiNode);

  const ompDiag = buildSourceDiagnostics({
    node: ompNode,
    agents: wiredAgents,
    groups: [group],
    usageRecent,
    decisions,
    nowMs,
  });
  assert.equal(ompDiag.wired, true);
  assert.equal(ompDiag.targetGroups.map((g) => g.id).includes('coding'), true);
  assert.equal(ompDiag.trafficSummary.recentHits, 2);
  assert.equal(ompDiag.trafficSummary.liveHits, 1);
  assert.equal(ompDiag.trafficSummary.errorHits, 1);
  assert.equal(ompDiag.trafficSummary.totalTokens, 1800);
  assert.equal(ompDiag.trafficSummary.avgLatencyMs, 300);
  assert.equal(ompDiag.recentDecisions.length, 1);

  const apiDiag = buildSourceDiagnostics({
    node: apiNode,
    agents: wiredAgents,
    groups: [group],
    usageRecent,
    decisions,
    nowMs,
  });
  assert.equal(apiDiag.trafficSummary.recentHits, 1);
  assert.equal(apiDiag.trafficSummary.totalTokens, 400);
});

test('buildRoutingGraph handles colon-bearing model IDs, empty providers with wired agents, and missing quotas', () => {
  const nowMs = Date.parse('2026-12-29T10:00:00Z');
  const ollama = makeProvider('ollama', ['qwen2.5:14b']);
  const openrouter = makeProvider('openrouter', ['deepseek/deepseek-r1:free']);
  const group = makeGroup('local-mix', [
    { provider_id: 'ollama', model_id: 'qwen2.5:14b', weight: 1, enabled: true },
    {
      provider_id: 'openrouter',
      model_id: 'deepseek/deepseek-r1:free',
      key_ref: 'provider:openrouter:k2',
      weight: 1,
      enabled: true,
    },
  ]);

  const wiredAgents: AgentStatus[] = [
    {
      id: 'claude-code',
      name: 'Claude Code',
      installed: true,
      wired: true,
      current_model: 'pica/ollama/qwen2.5:14b',
      config_paths: [],
      protocol: 'anthropic',
      source: 'builtin',
    },
  ];

  // 1. Colon-bearing models with missing quotas
  const colonGraph = buildRoutingGraph({
    groups: [group],
    providers: [ollama, openrouter],
    wiredAgents,
    decisions: [],
    usageRecent: [],
    healthList: [],
    quotas: [],
    scope: 'all',
    nowMs,
  });
  const ollamaNode = colonGraph.providers.find((p) => p.id === 'ollama');
  const orNode = colonGraph.providers.find((p) => p.id === 'openrouter');
  assert.ok(ollamaNode);
  assert.ok(orNode);
  assert.equal(ollamaNode.candidates[0].modelId, 'qwen2.5:14b');
  assert.equal(ollamaNode.statusText, '健康');
  assert.equal(orNode.candidates[0].modelId, 'deepseek/deepseek-r1:free');
  assert.equal(orNode.candidates[0].keyLabel, 'k2');

  const orDiag = buildProviderDiagnostics({
    node: orNode,
    providers: [ollama, openrouter],
    groups: [group],
    healthList: [],
    quotas: [],
    decisions: [],
    nowMs,
  });
  assert.equal(orDiag.quotas.length, 0);
  assert.equal(orDiag.candidates[0].modelId, 'deepseek/deepseek-r1:free');

  // 2. Empty providers with wired agents (should not crash; falls back gracefully)
  const emptyProvGraph = buildRoutingGraph({
    groups: [],
    providers: [],
    wiredAgents,
    decisions: [],
    usageRecent: [],
    healthList: [],
    quotas: [],
    scope: 'active',
    nowMs,
  });
  assert.equal(emptyProvGraph.sources.length, 1);
  assert.equal(emptyProvGraph.hubRoutes[0].id, DIRECT_ROUTE_ID);
  assert.equal(emptyProvGraph.providers.length, 1);
  assert.equal(emptyProvGraph.providers[0].id, 'ollama');
  assert.equal(emptyProvGraph.providers[0].allowWebFetch, false);
});

test('buildProviderDiagnostics clears expired cooldowns when nowMs advances past cooldown_until', () => {
  const t0 = Date.parse('2026-12-29T10:00:00Z');
  const t1 = t0 + 6_000;
  const openai = makeProvider('openai', ['gpt-4o']);
  const group = makeGroup('coding', [
    { provider_id: 'openai', model_id: 'gpt-4o', weight: 1, enabled: true },
  ]);
  const healthList: MemberHealthSnapshot[] = [
    {
      member_key: 'openai:gpt-4o',
      consecutive_failures: 0,
      total_requests: 10,
      total_failures: 1,
      total_tokens: 1000,
      cooldown_until: new Date(t0 + 5_000).toISOString(),
      last_status_code: 429,
    },
  ];

  // Topology snapshot captured while cooldown is still active (5s left)
  const graphAtT0 = buildRoutingGraph({
    groups: [group],
    providers: [openai],
    wiredAgents: [],
    decisions: [],
    usageRecent: [],
    healthList,
    quotas: [],
    scope: 'all',
    nowMs: t0,
  });
  const node = graphAtT0.providers.find((p) => p.id === 'openai');
  assert.ok(node);
  assert.equal(node.candidates[0].cooling, true);

  // Diagnostics drawer ticks past cooldown_until before the 5s graph poll refreshes
  const diagAtT1 = buildProviderDiagnostics({
    node,
    providers: [openai],
    groups: [group],
    healthList,
    quotas: [],
    decisions: [],
    nowMs: t1,
  });

  assert.equal(diagAtT1.candidates[0].cooling, false);
  assert.equal(diagAtT1.candidates[0].cooldownRemainingSecs, null);
  assert.equal(diagAtT1.healthSummary.coolingCount, 0);
  assert.equal(diagAtT1.healthSummary.healthyCount, 1);
});

test('buildProviderDiagnostics decays key cooldowns relative to providersLoadedAtMs and clears once expired', () => {
  const loadedAt = Date.parse('2026-12-29T10:00:00Z');
  const anthropic: ProviderWithStatus = {
    ...makeProvider('anthropic', ['claude-sonnet-4']),
    key_count: 2,
    key_refs: ['provider:anthropic:k1', 'provider:anthropic:k2'],
    key_statuses: [
      {
        key_ref: 'provider:anthropic:k1',
        label: 'primary',
        enabled: true,
        has_secret: true,
        cooldown_remaining_secs: 90,
        proxy_mode: { mode: 'inherit' },
        weight: 1,
      },
      {
        key_ref: 'provider:anthropic:k2',
        label: 'backup',
        enabled: true,
        has_secret: true,
        cooldown_remaining_secs: null,
        proxy_mode: { mode: 'inherit' },
        weight: 1,
      },
    ],
  };
  const group = makeGroup('coding', [
    { provider_id: 'anthropic', model_id: 'claude-sonnet-4', weight: 1, enabled: true },
  ]);
  const graph = buildRoutingGraph({
    groups: [group],
    providers: [anthropic],
    wiredAgents: [],
    decisions: [],
    usageRecent: [],
    healthList: [],
    quotas: [],
    scope: 'all',
    nowMs: loadedAt,
  });
  const node = graph.providers.find((p) => p.id === 'anthropic');
  assert.ok(node);

  // 30.2s after providers loaded -> ceil(90 - 30.2) = 60s remaining
  const midDiag = buildProviderDiagnostics({
    node,
    providers: [anthropic],
    groups: [group],
    healthList: [],
    quotas: [],
    decisions: [],
    nowMs: loadedAt + 30_200,
    providersLoadedAtMs: loadedAt,
  });
  assert.equal(midDiag.keyStatuses[0].cooldown_remaining_secs, 60);
  assert.equal(midDiag.keyStatuses[1].cooldown_remaining_secs, null);
  assert.equal(midDiag.coolingKeyCount, 1);
  assert.equal(midDiag.healthSummary.nextCooldownExpirySecs, 60);

  // 95s after providers loaded -> cooldown expired
  const expiredDiag = buildProviderDiagnostics({
    node,
    providers: [anthropic],
    groups: [group],
    healthList: [],
    quotas: [],
    decisions: [],
    nowMs: loadedAt + 95_000,
    providersLoadedAtMs: loadedAt,
  });
  assert.equal(expiredDiag.keyStatuses[0].cooldown_remaining_secs, 0);
  assert.equal(expiredDiag.coolingKeyCount, 0);
  assert.equal(expiredDiag.healthSummary.nextCooldownExpirySecs, null);
});
