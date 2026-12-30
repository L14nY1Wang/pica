import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  actionDotTone,
  buildRestartRedirectUrl,
  classifyQuotaPace,
  computeWindowPaceRemainingPct,
  fmtCount,
  formatClockTime,
  formatContextWindow,
  formatQuotaAmount,
  formatQuotaPct,
  formatQuotaRemainingAmount,
  formatResetCountdown,
  formatSubscriptionDate,
  formatTokenSize,
  formatWindowApiPriceEstimate,
  groupQuotaWindows,
  isMemberBreakdownPool,
  isoToLocalDateInput,
  localDateEndOfDayIso,
  normalizeProviderKeys,
  normalizeProxyMode,
  parseHashTokenAndRest,
  parseMemberKey,
  parseOptionalNonNegativeDecimal,
  parseOptionalPositiveInt,
  parseOptionalTokenLimit,
  parseTabFromHash,
  parseTokenSize,
  proxyResolvedLabel,
  quotaRemainingTone,
  sourceTotalTokens,
} from './utils/index.ts';

test('parseMemberKey preserves colon-bearing model IDs with :provider: suffix', () => {
  const parsed = parseMemberKey('ollama:qwen2.5-coder:14b:provider:ollama:default');
  assert.deepEqual(parsed, {
    raw: 'ollama:qwen2.5-coder:14b:provider:ollama:default',
    providerId: 'ollama',
    modelId: 'qwen2.5-coder:14b',
    keyLabel: 'default',
    groupId: null,
    displayModel: 'qwen2.5-coder:14b',
  });
});

test('parseMemberKey preserves colon-bearing model IDs without key suffix', () => {
  const parsed = parseMemberKey('ollama:qwen2.5-coder:14b');
  assert.deepEqual(parsed, {
    raw: 'ollama:qwen2.5-coder:14b',
    providerId: 'ollama',
    modelId: 'qwen2.5-coder:14b',
    keyLabel: null,
    groupId: null,
    displayModel: 'qwen2.5-coder:14b',
  });
});

test('parseMemberKey parses standard provider:model:provider:key member key', () => {
  const parsed = parseMemberKey('openai:gpt-4o:provider:openai:k1');
  assert.deepEqual(parsed, {
    raw: 'openai:gpt-4o:provider:openai:k1',
    providerId: 'openai',
    modelId: 'gpt-4o',
    keyLabel: 'k1',
    groupId: null,
    displayModel: 'gpt-4o',
  });
});

test('parseMemberKey extracts groupId from group-prefixed :provider: suffix', () => {
  const parsed = parseMemberKey(
    'daily-coding:anthropic:claude-sonnet-4:provider:anthropic:key2'
  );
  assert.deepEqual(parsed, {
    raw: 'daily-coding:anthropic:claude-sonnet-4:provider:anthropic:key2',
    providerId: 'anthropic',
    modelId: 'claude-sonnet-4',
    keyLabel: 'key2',
    groupId: 'daily-coding',
    displayModel: 'claude-sonnet-4',
  });
});

test('parseMemberKey parses group/<id> member key', () => {
  const parsed = parseMemberKey('group/daily-coding');
  assert.deepEqual(parsed, {
    raw: 'group/daily-coding',
    providerId: 'group',
    modelId: 'group/daily-coding',
    keyLabel: null,
    groupId: 'daily-coding',
    displayModel: 'daily-coding',
  });
});

test('parseMemberKey handles empty string', () => {
  const parsed = parseMemberKey('');
  assert.deepEqual(parsed, {
    raw: '',
    providerId: 'custom',
    modelId: '',
    keyLabel: null,
    groupId: null,
    displayModel: '未知成员',
  });
});

test('normalizeProviderKeys normalizes keys array and key_refs fallback', () => {
  assert.deepEqual(
    normalizeProviderKeys({
      key_refs: ['provider:ollama:default'],
      keys: [
        {
          key_ref: 'provider:ollama:default',
          label: '',
          enabled: true,
          proxy_mode: { mode: 'direct' },
          weight: 1,
        },
        {
          key_ref: 'provider:ollama:key2',
          label: '备用',
          enabled: false,
          proxy_mode: { mode: 'custom', url: 'socks5h://127.0.0.1:7890' },
          weight: 2,
          max_rpm: 30,
        },
      ],
    }),
    [
      {
        key_ref: 'provider:ollama:default',
        label: '默认 Key',
        enabled: true,
        proxy_mode: { mode: 'direct' },
        weight: 1,
        max_rpm: null,
        cooldown_secs: null,
      },
      {
        key_ref: 'provider:ollama:key2',
        label: '备用',
        enabled: false,
        proxy_mode: { mode: 'custom', url: 'socks5h://127.0.0.1:7890' },
        weight: 2,
        max_rpm: 30,
        cooldown_secs: null,
      },
    ]
  );

  assert.deepEqual(
    normalizeProviderKeys({
      key_refs: ['provider:openai:default', 'provider:openai:k2'],
    }),
    [
      {
        key_ref: 'provider:openai:default',
        label: '默认 Key',
        enabled: true,
        proxy_mode: { mode: 'inherit' },
        weight: 1,
        max_rpm: null,
        cooldown_secs: null,
      },
      {
        key_ref: 'provider:openai:k2',
        label: 'k2',
        enabled: true,
        proxy_mode: { mode: 'inherit' },
        weight: 1,
        max_rpm: null,
        cooldown_secs: null,
      },
    ]
  );

  assert.deepEqual(normalizeProviderKeys({ key_refs: [] }), []);
});

test('normalizeProxyMode handles inherit, direct, custom and empty inputs', () => {
  assert.deepEqual(normalizeProxyMode(undefined), { mode: 'inherit' });
  assert.deepEqual(normalizeProxyMode(null), { mode: 'inherit' });
  assert.deepEqual(normalizeProxyMode({ mode: 'inherit' }), { mode: 'inherit' });
  assert.deepEqual(normalizeProxyMode({ mode: 'direct' }), { mode: 'direct' });
  assert.deepEqual(
    normalizeProxyMode({ mode: 'custom', url: 'http://127.0.0.1:7890' }),
    { mode: 'custom', url: 'http://127.0.0.1:7890' }
  );
  assert.deepEqual(normalizeProxyMode({ mode: 'custom', url: '' }), {
    mode: 'custom',
    url: '',
  });
});

test('parseTokenSize parses K, M, decimals, raw integers, spaces and commas', () => {
  assert.equal(parseTokenSize('128K'), 128_000);
  assert.equal(parseTokenSize('128k'), 128_000);
  assert.equal(parseTokenSize('200K'), 200_000);
  assert.equal(parseTokenSize('64k'), 64_000);
  assert.equal(parseTokenSize('256 k'), 256_000);
  assert.equal(parseTokenSize('1M'), 1_000_000);
  assert.equal(parseTokenSize('1.05M'), 1_050_000);
  assert.equal(parseTokenSize('1.5m'), 1_500_000);
  assert.equal(parseTokenSize('131072'), 131_072);
  assert.equal(parseTokenSize('1,048,576'), 1_048_576);
  assert.equal(parseTokenSize('  32K  '), 32_000);
  assert.equal(parseTokenSize('512'), 512);
});

test('parseTokenSize rejects empty, zero, negative and invalid inputs', () => {
  assert.equal(parseTokenSize(''), null);
  assert.equal(parseTokenSize('   '), null);
  assert.equal(parseTokenSize('0'), null);
  assert.equal(parseTokenSize('0K'), null);
  assert.equal(parseTokenSize('-128K'), null);
  assert.equal(parseTokenSize('128G'), null);
  assert.equal(parseTokenSize('abc'), null);
  assert.equal(parseTokenSize('12.3.4K'), null);
  assert.equal(parseTokenSize('K'), null);
});

test('formatTokenSize formats binary/vendor standard sizes and general numbers cleanly', () => {
  assert.equal(formatTokenSize(undefined), '');
  assert.equal(formatTokenSize(null), '');
  assert.equal(formatTokenSize(0), '');
  assert.equal(formatTokenSize(-100), '');
  assert.equal(formatTokenSize(Number.NaN), '');

  // Binary / vendor standard windows
  assert.equal(formatTokenSize(1_048_576), '1M');
  assert.equal(formatTokenSize(1_047_576), '1M');
  assert.equal(formatTokenSize(262_144), '256K');
  assert.equal(formatTokenSize(131_072), '128K');
  assert.equal(formatTokenSize(65_536), '64K');
  assert.equal(formatTokenSize(32_768), '32K');
  assert.equal(formatTokenSize(16_384), '16K');
  assert.equal(formatTokenSize(8_192), '8K');
  assert.equal(formatTokenSize(4_096), '4K');

  // Decimal windows
  assert.equal(formatTokenSize(1_000_000), '1M');
  assert.equal(formatTokenSize(1_050_000), '1.05M');
  assert.equal(formatTokenSize(1_500_000), '1.5M');
  assert.equal(formatTokenSize(2_000_000), '2M');
  assert.equal(formatTokenSize(200_000), '200K');
  assert.equal(formatTokenSize(128_000), '128K');
  assert.equal(formatTokenSize(64_000), '64K');
  assert.equal(formatTokenSize(1_500), '1.5K');
  assert.equal(formatTokenSize(512), '512');

  // formatContextWindow delegates consistently
  assert.equal(formatContextWindow(131_072), '128K');
  assert.equal(formatContextWindow(1_048_576), '1M');
  assert.equal(formatContextWindow(0), '');
});

test('quotaRemainingTone uses emerald >= 30%, amber 10-30%, crimson < 10%', () => {
  assert.equal(quotaRemainingTone(100), 'ok');
  assert.equal(quotaRemainingTone(30), 'ok');
  assert.equal(quotaRemainingTone(29.9), 'warn');
  assert.equal(quotaRemainingTone(10), 'warn');
  assert.equal(quotaRemainingTone(9.9), 'danger');
  assert.equal(quotaRemainingTone(0), 'danger');
  assert.equal(quotaRemainingTone(Number.NaN), 'danger');
});

test('formatQuotaPct formats integers cleanly and preserves 1 decimal for fractions', () => {
  assert.equal(formatQuotaPct(87), '87');
  assert.equal(formatQuotaPct(87.02), '87');
  assert.equal(formatQuotaPct(12.4), '12.4');
  assert.equal(formatQuotaPct(-5), '0');
  assert.equal(formatQuotaPct(120), '100');
});

test('computeWindowPaceRemainingPct computes 100 - elapsed_pct accurately', () => {
  const nowMs = Date.parse('2026-12-29T10:00:00Z');
  // 5h window = 18000s, resets in 3h (10800s) -> 40% elapsed, 60% remaining pace
  const pace = computeWindowPaceRemainingPct(18000, '2026-12-29T13:00:00Z', nowMs);
  assert.deepEqual(pace, { remainingPacePct: 60, elapsedPct: 40 });

  // Expired window returns null
  assert.equal(computeWindowPaceRemainingPct(18000, '2026-12-29T09:59:00Z', nowMs), null);
  // Missing window_secs or resets_at returns null
  assert.equal(computeWindowPaceRemainingPct(null, '2026-12-29T13:00:00Z', nowMs), null);
  assert.equal(computeWindowPaceRemainingPct(18000, null, nowMs), null);
});

test('formatResetCountdown formats live countdowns, tomorrow, expired, and missing resets_at', () => {
  const base = new Date(2026, 11, 29, 9, 0, 0).getTime();

  assert.equal(formatResetCountdown(null, base).text, '未开始计时');
  assert.equal(formatResetCountdown(new Date(base - 10_000).toISOString(), base).text, '已重置');
  assert.equal(formatResetCountdown(new Date(base + 45_000).toISOString(), base).text, '45 秒后重置');
  assert.equal(formatResetCountdown(new Date(base + 12 * 60_000).toISOString(), base).text, '12 分钟后重置');
  assert.equal(
    formatResetCountdown(new Date(base + (3 * 3600 + 12 * 60) * 1000).toISOString(), base).text,
    '3 小时 12 分钟后重置'
  );
  // Tomorrow at 11:44 (>24h away from 09:00 today)
  const tomorrow1144 = new Date(2026, 11, 30, 11, 44, 0).toISOString();
  assert.equal(formatResetCountdown(tomorrow1144, base).text, '明天 11:44 重置');
});

test('formatQuotaAmount prioritizes display and formats numeric amounts cleanly', () => {
  assert.equal(
    formatQuotaAmount({ display: '1.5M / 10M credits', amount_used: 1, amount_limit: 2, unit: 'x' }),
    '1.5M / 10M credits'
  );
  assert.equal(
    formatQuotaAmount({ amount_used: 1_500_000, amount_limit: 10_000_000, unit: 'credits' }),
    '1.50M / 10.00M credits'
  );
  assert.equal(
    formatQuotaAmount({ amount_used: 14.2, amount_limit: 50, unit: 'USD' }),
    '$14.2 / $50'
  );
  assert.equal(formatQuotaAmount({}), null);
});

test('groupQuotaWindows groups by pool preserving first-seen order', () => {
  const grouped = groupQuotaWindows([
    { name: 'g1', label: 'Gemini Pro', used_pct: 10, remaining_pct: 90, pool: 'Gemini Models' },
    { name: 'c1', label: 'Claude', used_pct: 20, remaining_pct: 80, pool: 'Claude and GPT models' },
    { name: 'g2', label: 'Gemini Flash', used_pct: 5, remaining_pct: 95, pool: 'Gemini Models' },
  ]);
  assert.equal(grouped.length, 2);
  assert.equal(grouped[0].pool, 'Gemini Models');
  assert.deepEqual(
    grouped[0].windows.map((w) => w.name),
    ['g1', 'g2']
  );
  assert.equal(grouped[1].pool, 'Claude and GPT models');
  assert.deepEqual(
    grouped[1].windows.map((w) => w.name),
    ['c1']
  );

  // No pools -> single ungrouped bucket
  const plain = groupQuotaWindows([
    { name: '5h', label: '5h', used_pct: 15, remaining_pct: 85 },
  ]);
  assert.equal(plain.length, 1);
  assert.equal(plain[0].pool, null);
});

test('sourceTotalTokens and formatSubscriptionDate handle typical inputs', () => {
  assert.equal(
    sourceTotalTokens({
      requests: 10,
      input_tokens: 1000,
      output_tokens: 500,
      cache_read_tokens: 200,
      cache_write_tokens: 100,
      reasoning_tokens: 50,
      cost_usd: 0.12,
    }),
    1800
  );
  assert.equal(formatSubscriptionDate('2027-01-15'), '2027-01-15');
  assert.equal(formatSubscriptionDate('2027-01-15T00:00:00Z').startsWith('2027-01-'), true);
  assert.equal(formatSubscriptionDate(null), '—');
});

test('parseHashTokenAndRest strips only token while preserving route hash fragments', () => {
  assert.deepEqual(parseHashTokenAndRest(''), { token: null, remainingHash: '' });
  assert.deepEqual(parseHashTokenAndRest('#token=abc123'), {
    token: 'abc123',
    remainingHash: '',
  });
  assert.deepEqual(parseHashTokenAndRest('#token=pica%2Dlocal%2Dxyz'), {
    token: 'pica-local-xyz',
    remainingHash: '',
  });
  assert.deepEqual(parseHashTokenAndRest('#/usage'), {
    token: null,
    remainingHash: '#/usage',
  });
  assert.deepEqual(parseHashTokenAndRest('#/usage&token=secret'), {
    token: 'secret',
    remainingHash: '#/usage',
  });
  assert.deepEqual(parseHashTokenAndRest('#token=secret&/quotas'), {
    token: 'secret',
    remainingHash: '#/quotas',
  });
  assert.deepEqual(parseHashTokenAndRest('#/quotas?token=secret'), {
    token: 'secret',
    remainingHash: '#/quotas',
  });
  assert.deepEqual(parseHashTokenAndRest('#/quotas?foo=1&token=secret&bar=2'), {
    token: 'secret',
    remainingHash: '#/quotas?foo=1&bar=2',
  });
  assert.deepEqual(parseHashTokenAndRest('#token='), {
    token: null,
    remainingHash: '',
  });
});

test('parseTabFromHash resolves valid tab slugs and falls back cleanly', () => {
  const tabs = ['agent', 'providers', 'routing', 'gateway', 'quotas', 'usage', 'redact', 'plugins'] as const;
  assert.equal(parseTabFromHash('#/usage', tabs, 'agent'), 'usage');
  assert.equal(parseTabFromHash('#/quotas?foo=1', tabs, 'agent'), 'quotas');
  assert.equal(parseTabFromHash('#/ROUTING/', tabs, 'agent'), 'routing');
  assert.equal(parseTabFromHash('#/unknown', tabs, 'agent'), 'agent');
  assert.equal(parseTabFromHash('', tabs, 'agent'), 'agent');
});

test('localDateEndOfDayIso computes local 23:59:59 and round-trips via isoToLocalDateInput', () => {
  const iso = localDateEndOfDayIso('2026-12-30');
  assert.ok(iso);
  const parsed = new Date(iso);
  assert.equal(parsed.getFullYear(), 2026);
  assert.equal(parsed.getMonth(), 11);
  assert.equal(parsed.getDate(), 30);
  assert.equal(parsed.getHours(), 23);
  assert.equal(parsed.getMinutes(), 59);
  assert.equal(parsed.getSeconds(), 59);
  assert.equal(isoToLocalDateInput(iso), '2026-12-30');

  assert.equal(localDateEndOfDayIso('2026-02-31'), null);
  assert.equal(localDateEndOfDayIso('not-a-date'), null);
  assert.equal(localDateEndOfDayIso(''), null);
  assert.equal(isoToLocalDateInput(null), '');
});

test('client key optional parsers and shared formatting helpers work accurately', () => {
  assert.equal(parseOptionalNonNegativeDecimal(''), null);
  assert.equal(parseOptionalNonNegativeDecimal('0'), 0);
  assert.equal(parseOptionalNonNegativeDecimal('12.5'), 12.5);
  assert.equal(parseOptionalNonNegativeDecimal('-1'), undefined);

  assert.equal(parseOptionalPositiveInt(''), null);
  assert.equal(parseOptionalPositiveInt('60'), 60);
  assert.equal(parseOptionalPositiveInt('0'), undefined);
  assert.equal(parseOptionalPositiveInt('1.5'), undefined);

  assert.equal(parseOptionalTokenLimit(''), null);
  assert.equal(parseOptionalTokenLimit('100K'), 100_000);
  assert.equal(parseOptionalTokenLimit('bad'), undefined);

  assert.equal(fmtCount(0), '00');
  assert.equal(fmtCount(7), '07');
  assert.equal(fmtCount(42), '42');
  assert.equal(actionDotTone('redact'), 'ok');
  assert.equal(actionDotTone('warn'), 'warn');
  assert.equal(actionDotTone('block'), 'danger');
  assert.equal(actionDotTone('other'), 'muted');
  assert.equal(proxyResolvedLabel('direct'), '直连');
  assert.equal(proxyResolvedLabel('custom'), '代理');
  assert.equal(proxyResolvedLabel('system'), '系统代理');
  assert.equal(proxyResolvedLabel(undefined), '');
  assert.equal(formatClockTime(null), '—');
  assert.match(formatClockTime('2026-12-29T08:09:05Z'), /^\d{2}:\d{2}:\d{2}$/);
});

test('buildRestartRedirectUrl returns null on same port and carries route+token on port change', () => {
  assert.equal(
    buildRestartRedirectUrl('http://127.0.0.1:3425/#/gateway', 3425, 'pica-local-abc'),
    null
  );
  assert.equal(
    buildRestartRedirectUrl('http://127.0.0.1:3425/', null, 'pica-local-abc'),
    null
  );

  const next = buildRestartRedirectUrl(
    'http://127.0.0.1:3425/#/gateway',
    3426,
    'pica-local-abc'
  );
  assert.equal(next, 'http://127.0.0.1:3426/#/gateway?token=pica-local-abc');
  const parsed = parseHashTokenAndRest(new URL(next!).hash);
  assert.deepEqual(parsed, { token: 'pica-local-abc', remainingHash: '#/gateway' });

  const rootNext = buildRestartRedirectUrl(
    'http://192.168.1.10:3425/',
    3426,
    'pica-local-xyz'
  );
  assert.equal(rootNext, 'http://192.168.1.10:3426/#token=pica-local-xyz');
  assert.deepEqual(parseHashTokenAndRest(new URL(rootNext!).hash), {
    token: 'pica-local-xyz',
    remainingHash: '',
  });
});

test('quota helpers handle 0%/100%/skewed/expired windows and USD-only amounts', () => {
  const nowMs = Date.parse('2026-12-29T10:00:00Z');
  // 0% and 100% boundary tones & formatting
  assert.equal(quotaRemainingTone(0), 'danger');
  assert.equal(quotaRemainingTone(100), 'ok');
  assert.equal(formatQuotaPct(0), '0');
  assert.equal(formatQuotaPct(100), '100');

  // Clock skew / resets_at farther than window_secs clamps elapsedPct to 0%
  assert.deepEqual(
    computeWindowPaceRemainingPct(3600, '2026-12-29T13:00:00Z', nowMs),
    { remainingPacePct: 100, elapsedPct: 0 }
  );

  // Near-end window (99% elapsed)
  const nearEnd = computeWindowPaceRemainingPct(18000, '2026-12-29T10:03:00Z', nowMs);
  assert.deepEqual(nearEnd, { remainingPacePct: 1, elapsedPct: 99 });

  // Expired window
  assert.equal(computeWindowPaceRemainingPct(18000, '2026-12-29T10:00:00Z', nowMs), null);
  assert.equal(formatResetCountdown('2026-12-29T10:00:00Z', nowMs).expired, true);

  // USD-only without limit
  assert.equal(formatQuotaAmount({ amount_used: 12.5, unit: 'USD' }), '$12.5');
});

test('formatWindowApiPriceEstimate formats observed and peer API valuations in USD and CNY', () => {
  const wbObserved = formatWindowApiPriceEstimate(
    {
      full_window_usd: 7.15,
      remaining_usd: 4.29,
      observed_used_usd: 2.86,
      sample_requests: 470,
      basis: 'observed',
      top_model: 'deepseek-v4.1-flash',
    },
    'USD'
  );
  assert.ok(wbObserved);
  assert.equal(wbObserved.primaryText, '≈ $7.15');
  assert.equal(wbObserved.secondaryCurrencyText, '¥51.84');
  assert.equal(wbObserved.remainingText, '余值 $4.29');
  assert.equal(wbObserved.metaText, '已耗 $2.86 · 470 次样本');
  assert.equal(wbObserved.shortBadge, '整窗 ≈ $7.15');
  assert.equal(wbObserved.memberBadge, '≈ $7.15');
  assert.equal(wbObserved.isPeerEstimate, false);
  assert.match(wbObserved.title, /deepseek-v4\.1-flash/);

  const wbCny = formatWindowApiPriceEstimate(
    {
      full_window_usd: 7.15,
      remaining_usd: 4.29,
      observed_used_usd: 2.86,
      sample_requests: 470,
      basis: 'observed',
    },
    'CNY'
  );
  assert.ok(wbCny);
  assert.equal(wbCny.primaryText, '≈ ¥51.84');
  assert.equal(wbCny.secondaryCurrencyText, '$7.15');
  assert.equal(wbCny.remainingText, '余值 ¥31.10');

  const peer = formatWindowApiPriceEstimate(
    {
      full_window_usd: 0.526,
      remaining_usd: 0.465,
      observed_used_usd: 0,
      sample_requests: 470,
      basis: 'plugin_peer',
      basis_provider: 'WorkBuddy',
      top_model: 'deepseek-v4.1-flash',
    },
    'USD'
  );
  assert.ok(peer);
  assert.equal(peer.primaryText, '≈ $0.526');
  assert.equal(peer.metaText, '参考 WorkBuddy 费率');
  assert.equal(peer.isPeerEstimate, true);
  assert.match(peer.title, /参考同插件「WorkBuddy」/);

  assert.equal(formatWindowApiPriceEstimate(null, 'USD'), null);
  assert.equal(
    formatWindowApiPriceEstimate(
      {
        full_window_usd: 0,
        remaining_usd: 0,
        observed_used_usd: 0,
        sample_requests: 0,
        basis: 'observed',
      },
      'USD'
    ),
    null
  );

  // Remaining amount & breakdown pool helpers
  assert.equal(
    formatQuotaRemainingAmount({ amount_used: 4832.2, amount_limit: 12097, unit: 'credits' }),
    '余 7.3K / 12.1K credits'
  );
  assert.equal(
    formatQuotaRemainingAmount({ amount_used: 103.16, amount_limit: 890, unit: 'credits' }),
    '余 786.84 / 890 credits'
  );
  assert.equal(
    formatQuotaRemainingAmount({ amount_used: 6_390_000, amount_limit: 100_000_000, unit: 'credits' }),
    '余 93.61M / 100.00M credits'
  );
  assert.equal(isMemberBreakdownPool('分账号明细'), true);
  assert.equal(isMemberBreakdownPool('分 Key 明细'), true);
  assert.equal(isMemberBreakdownPool('Gemini Models'), false);
});

test('classifyQuotaPace handles tail (95%), steady (+2%), warn (+2.1%), danger (+15.1%), and expired/missing windows', () => {
  const nowMs = Date.parse('2026-12-29T10:00:00Z');
  const windowSecs = 10_000;
  // Halfway through window -> 50% elapsed, 50% ideal remaining
  const halfwayReset = new Date(nowMs + 5_000 * 1000).toISOString();

  // +2.0% delta (remaining = 48%) -> steady / ok
  const steadyBoundary = classifyQuotaPace(48, windowSecs, halfwayReset, nowMs);
  assert.ok(steadyBoundary);
  assert.equal(steadyBoundary.kind, 'steady');
  assert.equal(steadyBoundary.tone, 'ok');
  assert.equal(steadyBoundary.label, '节拍稳健');
  assert.equal(steadyBoundary.shortLabel, '节拍稳健');

  // +2.1% delta (remaining = 47.9%) -> ahead / warn
  const warnBoundary = classifyQuotaPace(47.9, windowSecs, halfwayReset, nowMs);
  assert.ok(warnBoundary);
  assert.equal(warnBoundary.kind, 'ahead');
  assert.equal(warnBoundary.tone, 'warn');
  assert.equal(warnBoundary.label, '节奏超前 +2%');
  assert.equal(warnBoundary.shortLabel, '超前 +2%');

  // +15.0% delta (remaining = 35%) -> still warn
  const warnUpper = classifyQuotaPace(35, windowSecs, halfwayReset, nowMs);
  assert.ok(warnUpper);
  assert.equal(warnUpper.kind, 'ahead');
  assert.equal(warnUpper.tone, 'warn');

  // +15.1% delta (remaining = 34.9%) -> ahead / danger
  const dangerBoundary = classifyQuotaPace(34.9, windowSecs, halfwayReset, nowMs);
  assert.ok(dangerBoundary);
  assert.equal(dangerBoundary.kind, 'ahead');
  assert.equal(dangerBoundary.tone, 'danger');
  assert.equal(dangerBoundary.label, '节奏超前 +15%');
  assert.equal(dangerBoundary.shortLabel, '超前 +15%');

  // 95% elapsed (5% remaining time = 500s) -> tail regardless of high delta
  const tailReset = new Date(nowMs + 500 * 1000).toISOString();
  const tail = classifyQuotaPace(0, windowSecs, tailReset, nowMs);
  assert.ok(tail);
  assert.equal(tail.kind, 'tail');
  assert.equal(tail.tone, 'tail');
  assert.equal(tail.label, '末段释放');
  assert.equal(tail.shortLabel, '末段释放');

  // Expired or missing inputs -> null
  assert.equal(classifyQuotaPace(50, windowSecs, new Date(nowMs).toISOString(), nowMs), null);
  assert.equal(classifyQuotaPace(50, windowSecs, new Date(nowMs - 1000).toISOString(), nowMs), null);
  assert.equal(classifyQuotaPace(50, null, halfwayReset, nowMs), null);
  assert.equal(classifyQuotaPace(50, windowSecs, null, nowMs), null);
});
