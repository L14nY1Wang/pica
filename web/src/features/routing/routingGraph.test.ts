import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  API_DIRECT_SOURCE_ID,
  DIRECT_ROUTE_ID,
  PICA_HUB_ID,
  buildRoutingGraph,
  computeRoutingSpotlight,
  curvesEqual,
  formatDecisionNote,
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
  ProviderWithStatus,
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
