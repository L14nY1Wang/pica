import assert from 'node:assert/strict';
import { test } from 'node:test';
import { isAgentDrifted } from '../features/agents/helpers.ts';
import {
  createPollingController,
  shouldCatchUpOnVisible,
  type PollingScheduler,
} from './hooks.ts';
import { buildStatusBanners } from './statusBanners.ts';
import type { AgentStatus, GatewayInfo } from './types.ts';

function createFakeClock(startMs = 0) {
  let currentMs = startMs;
  let nextId = 1;
  const timers = new Map<number, () => void>();

  const scheduler: PollingScheduler = {
    now: () => currentMs,
    setInterval: (cb) => {
      const id = nextId++;
      timers.set(id, cb);
      return id;
    },
    clearInterval: (id) => {
      timers.delete(id as number);
    },
  };

  return {
    scheduler,
    setNow(ms: number) {
      currentMs = ms;
    },
    advance(deltaMs: number) {
      currentMs += deltaMs;
    },
    tick() {
      for (const cb of [...timers.values()]) cb();
    },
    activeTimerCount() {
      return timers.size;
    },
  };
}

function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => setImmediate(resolve));
}

test('shouldCatchUpOnVisible handles null, non-positive interval, and elapsed thresholds', () => {
  assert.equal(shouldCatchUpOnVisible(null, 1000, 5000), true);
  assert.equal(shouldCatchUpOnVisible(0, 1000, 0), false);
  assert.equal(shouldCatchUpOnVisible(0, 1000, -100), false);
  assert.equal(shouldCatchUpOnVisible(1000, 5999, 5000), false);
  assert.equal(shouldCatchUpOnVisible(1000, 6000, 5000), true);
  assert.equal(shouldCatchUpOnVisible(1000, 9000, 5000), true);
});

test('polling controller triggers catch-up on return when an in-flight poll was aborted on hide', async () => {
  const clock = createFakeClock(0);
  const calls: Array<{ signal: AbortSignal; resolve: () => void }> = [];

  const ctrl = createPollingController(
    () => (signal) =>
      new Promise<void>((resolve) => {
        calls.push({ signal, resolve });
      }),
    true,
    clock.scheduler
  );

  ctrl.sync(true, 5000, true);
  assert.equal(calls.length, 0);

  // Interval fires at t = 5000 and stays in flight
  clock.setNow(5000);
  clock.tick();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].signal.aborted, false);

  // User switches tab at t = 5100 while poll #1 is still in flight
  clock.setNow(5100);
  ctrl.sync(true, 5000, false);
  assert.equal(calls[0].signal.aborted, true);
  assert.equal(clock.activeTimerCount(), 0);

  // Even if poll #1 settles cleanly after abort, lastSuccessAt must NOT be stamped
  calls[0].resolve();
  await flushMicrotasks();
  assert.equal(ctrl.getLastSuccessAt(), 0);

  // User returns 200ms later at t = 5200 -> MUST immediately trigger catch-up poll #2
  clock.setNow(5200);
  ctrl.sync(true, 5000, true);
  assert.equal(calls.length, 2);
  assert.equal(calls[1].signal.aborted, false);

  // Poll #2 completes cleanly at t = 5250 -> stamps lastSuccessAt
  clock.setNow(5250);
  calls[1].resolve();
  await flushMicrotasks();
  assert.equal(ctrl.getLastSuccessAt(), 5250);

  ctrl.dispose();
});

test('polling controller skips catch-up on quick return after a clean completion, catches up after interval', async () => {
  const clock = createFakeClock(0);
  let callCount = 0;

  const ctrl = createPollingController(
    () => async () => {
      callCount += 1;
    },
    true,
    clock.scheduler
  );

  ctrl.sync(true, 5000, true);

  // Clean poll at t = 5000
  clock.setNow(5000);
  clock.tick();
  await flushMicrotasks();
  assert.equal(callCount, 1);
  assert.equal(ctrl.getLastSuccessAt(), 5000);

  // Hide at t = 5200, return quickly at t = 6500 (< 5000ms since completion) -> no catch-up
  clock.setNow(5200);
  ctrl.sync(true, 5000, false);
  clock.setNow(6500);
  ctrl.sync(true, 5000, true);
  assert.equal(callCount, 1);

  // Hide at t = 6600, return at t = 10000 (>= 5000ms since last clean completion at 5000) -> catch-up
  clock.setNow(6600);
  ctrl.sync(true, 5000, false);
  clock.setNow(10000);
  ctrl.sync(true, 5000, true);
  await flushMicrotasks();
  assert.equal(callCount, 2);
  assert.equal(ctrl.getLastSuccessAt(), 10000);

  ctrl.dispose();
});

test('polling controller prevents overlapping polls and does not stamp failed polls', async () => {
  const clock = createFakeClock(0);
  const pending: Array<{ resolve: () => void; reject: (err: Error) => void }> = [];

  const ctrl = createPollingController(
    () => () =>
      new Promise<void>((resolve, reject) => {
        pending.push({ resolve, reject });
      }),
    true,
    clock.scheduler
  );

  ctrl.sync(true, 5000, true);

  // Tick 1 starts poll #1
  clock.setNow(5000);
  clock.tick();
  assert.equal(pending.length, 1);

  // Tick 2 while poll #1 is still running -> skipped (no overlap)
  clock.setNow(10000);
  clock.tick();
  assert.equal(pending.length, 1);

  // Poll #1 rejects -> lastSuccessAt remains 0
  pending[0].reject(new Error('network error'));
  await flushMicrotasks();
  assert.equal(ctrl.getLastSuccessAt(), 0);

  // Hide and return immediately -> catches up because poll #1 failed
  clock.setNow(10100);
  ctrl.sync(true, 5000, false);
  clock.setNow(10200);
  ctrl.sync(true, 5000, true);
  assert.equal(pending.length, 2);

  // Dispose aborts timer cleanly
  ctrl.dispose();
  assert.equal(clock.activeTimerCount(), 0);
});

const BASE_GATEWAY: GatewayInfo = {
  host: '127.0.0.1',
  port: 3426,
  runtime_host: '127.0.0.1',
  runtime_port: 3426,
  restart_required: false,
  require_local_auth: true,
  allowed_origins: [],
};

test('buildStatusBanners surfaces drifted agents with wired=false & port_drifted=true on non-agent tabs', () => {
  const agents: AgentStatus[] = [
    {
      id: 'claude-code',
      name: 'Claude Code',
      installed: true,
      wired: false,
      port_drifted: true,
      wired_gateway_url: 'http://127.0.0.1:3425',
      config_paths: [],
      protocol: 'anthropic',
      source: 'builtin',
    },
    {
      id: 'codex',
      name: 'Codex',
      installed: true,
      wired: true,
      port_drifted: false,
      config_paths: [],
      protocol: 'openai_responses',
      source: 'builtin',
    },
  ];

  const driftedCount = agents.filter((a) => isAgentDrifted(a, '127.0.0.1', 3426)).length;
  assert.equal(driftedCount, 1);

  let navigated = false;
  let dismissed = false;
  const banners = buildStatusBanners({
    gateway: BASE_GATEWAY,
    liveGatewayHost: '127.0.0.1',
    liveGatewayPort: 3426,
    restartingGateway: false,
    onRestart: () => {},
    driftedAgentsCount: driftedCount,
    dismissedDriftBanner: false,
    activeTab: 'providers',
    onNavigateToAgents: () => {
      navigated = true;
    },
    onDismissDrift: () => {
      dismissed = true;
    },
  });

  assert.equal(banners.length, 1);
  assert.equal(banners[0].id, 'agent-port-drift');
  assert.equal(banners[0].tone, 'warn');
  assert.match(banners[0].title, /^1 个/);
  banners[0].onAction?.();
  banners[0].onDismiss?.();
  assert.equal(navigated, true);
  assert.equal(dismissed, true);
});

test('buildStatusBanners hides drift banner on agent tab, when dismissed, or when count is zero', () => {
  const common = {
    gateway: BASE_GATEWAY,
    liveGatewayHost: '127.0.0.1',
    liveGatewayPort: 3426,
    restartingGateway: false,
    onRestart: () => {},
    onNavigateToAgents: () => {},
    onDismissDrift: () => {},
  };

  assert.equal(
    buildStatusBanners({
      ...common,
      driftedAgentsCount: 2,
      dismissedDriftBanner: false,
      activeTab: 'agent',
    }).length,
    0
  );

  assert.equal(
    buildStatusBanners({
      ...common,
      driftedAgentsCount: 2,
      dismissedDriftBanner: true,
      activeTab: 'gateway',
    }).length,
    0
  );

  assert.equal(
    buildStatusBanners({
      ...common,
      driftedAgentsCount: 0,
      dismissedDriftBanner: false,
      activeTab: 'gateway',
    }).length,
    0
  );
});

test('buildStatusBanners renders restart-required banner and reflects restarting state', () => {
  let restarted = false;
  const gw: GatewayInfo = {
    ...BASE_GATEWAY,
    host: '0.0.0.0',
    port: 3427,
    runtime_host: '127.0.0.1',
    runtime_port: 3426,
    restart_required: true,
  };

  const idleBanners = buildStatusBanners({
    gateway: gw,
    liveGatewayHost: '127.0.0.1',
    liveGatewayPort: 3426,
    restartingGateway: false,
    onRestart: () => {
      restarted = true;
    },
    driftedAgentsCount: 1,
    dismissedDriftBanner: false,
    activeTab: 'routing',
    onNavigateToAgents: () => {},
    onDismissDrift: () => {},
  });

  assert.deepEqual(
    idleBanners.map((b) => b.id),
    ['restart-required', 'agent-port-drift']
  );
  assert.equal(idleBanners[0].actionLabel, '立即重启');
  assert.equal(idleBanners[0].actionDisabled, false);
  assert.match(idleBanners[0].detail || '', /0\.0\.0\.0:3427.*127\.0\.0\.1:3426/);
  idleBanners[0].onAction?.();
  assert.equal(restarted, true);

  const busyBanners = buildStatusBanners({
    gateway: gw,
    liveGatewayHost: '127.0.0.1',
    liveGatewayPort: 3426,
    restartingGateway: true,
    onRestart: () => {},
    driftedAgentsCount: 0,
    dismissedDriftBanner: false,
    activeTab: 'agent',
    onNavigateToAgents: () => {},
    onDismissDrift: () => {},
  });

  assert.equal(busyBanners.length, 1);
  assert.equal(busyBanners[0].actionLabel, '重启中…');
  assert.equal(busyBanners[0].actionDisabled, true);
});
