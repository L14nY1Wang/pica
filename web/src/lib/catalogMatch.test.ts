import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  addCustomReasoningLevel,
  enrichModelFromCatalog,
  formatCompactPrice,
  formatModelTestOkTooltip,
  getReasoningLevelChips,
  normalizeModelForEdit,
  orderReasoningLevels,
  resolveProviderIconUrlForSave,
  toggleReasoningLevel,
} from './catalogMatch.ts';
import type { ModelInfo } from './types.ts';

function baseModel(overrides: Partial<ModelInfo> = {}): ModelInfo {
  return {
    id: 'claude-sonnet-4',
    display_name: 'claude-sonnet-4',
    context_window: 128_000,
    max_output_tokens: 8_192,
    input_price_per_m: 0,
    output_price_per_m: 0,
    cached_input_price_per_m: 0,
    cache_write_price_per_m: 0,
    supports_vision: false,
    supports_reasoning: false,
    supports_tools: true,
    reasoning_levels: [],
    enabled: true,
    ...overrides,
  };
}

test('resolveProviderIconUrlForSave sends empty string on clear instead of null', () => {
  // User cleared existing HTTP icon URL -> must emit "" so Rust clears icon_url
  assert.equal(resolveProviderIconUrlForSave('', null, false), '');
  assert.equal(resolveProviderIconUrlForSave('   ', null, false), '');

  // User entered an explicit URL -> trimmed URL sent
  assert.equal(
    resolveProviderIconUrlForSave('  https://example.com/logo.png  ', null, false),
    'https://example.com/logo.png'
  );

  // Inline stored data URL preserved unless explicitly cleared
  assert.equal(
    resolveProviderIconUrlForSave('', 'data:image/png;base64,AAA', false),
    'data:image/png;base64,AAA'
  );
  assert.equal(
    resolveProviderIconUrlForSave('', 'data:image/png;base64,AAA', true),
    ''
  );
});

test('orderReasoningLevels, toggleReasoningLevel, addCustomReasoningLevel, and getReasoningLevelChips', () => {
  assert.deepEqual(orderReasoningLevels(['HIGH', 'low', 'custom-x', 'medium', 'low']), [
    'low',
    'medium',
    'high',
    'custom-x',
  ]);

  assert.deepEqual(toggleReasoningLevel(['low', 'high'], 'medium'), ['low', 'medium', 'high']);
  assert.deepEqual(toggleReasoningLevel(['low', 'medium', 'high'], 'medium'), ['low', 'high']);
  assert.deepEqual(toggleReasoningLevel(['low', 'ultra'], 'ultra'), ['low']);

  assert.deepEqual(addCustomReasoningLevel(['low'], '  Auto '), ['low', 'auto']);
  assert.deepEqual(addCustomReasoningLevel(['low', 'auto'], 'auto'), ['low', 'auto']);

  const chips = getReasoningLevelChips(['high', 'ultra']);
  assert.equal(chips.find((c) => c.value === 'high')?.active, true);
  assert.equal(chips.find((c) => c.value === 'low')?.active, false);
  assert.deepEqual(chips.find((c) => c.value === 'ultra'), {
    value: 'ultra',
    active: true,
    custom: true,
  });
});

test('normalizeModelForEdit applies safe fallbacks for missing/invalid fields', () => {
  const normalized = normalizeModelForEdit({
    id: 'test-model',
    display_name: '',
    context_window: -1,
    max_output_tokens: 0,
    input_price_per_m: -5,
    output_price_per_m: Number.NaN,
    cached_input_price_per_m: 0,
    supports_reasoning: false,
    supports_tools: true,
  });
  assert.equal(normalized.display_name, 'test-model');
  assert.equal(normalized.context_window, 128_000);
  assert.equal(normalized.max_output_tokens, 8_192);
  assert.equal(normalized.input_price_per_m, 0);
  assert.equal(normalized.output_price_per_m, 0);
  assert.equal(normalized.enabled, true);
});

test('enrichModelFromCatalog populates unpriced models and respects user-modified pricing/levels', () => {
  const catalogHit = baseModel({
    display_name: 'Claude Sonnet 4',
    context_window: 200_000,
    max_output_tokens: 64_000,
    input_price_per_m: 3,
    output_price_per_m: 15,
    cached_input_price_per_m: 0.3,
    cache_write_price_per_m: 3.75,
    supports_vision: true,
    supports_reasoning: true,
    reasoning_levels: ['low', 'medium', 'high', 'max'],
  });

  // 1. Unpriced model gets full enrichment
  const res1 = enrichModelFromCatalog(baseModel(), catalogHit);
  assert.equal(res1.changed, true);
  assert.equal(res1.model.display_name, 'Claude Sonnet 4');
  assert.equal(res1.model.context_window, 200_000);
  assert.equal(res1.model.max_output_tokens, 64_000);
  assert.equal(res1.model.input_price_per_m, 3);
  assert.equal(res1.model.supports_vision, true);
  assert.deepEqual(res1.model.reasoning_levels, ['low', 'medium', 'high', 'max']);

  // 2. Running again is idempotent
  const res2 = enrichModelFromCatalog(res1.model, catalogHit);
  assert.equal(res2.changed, false);

  // 3. Priced & user-modified model preserves custom pricing and custom reasoning levels
  const custom = baseModel({
    input_price_per_m: 2.5,
    output_price_per_m: 10,
    max_output_tokens: 8_192,
    user_modified: true,
    supports_reasoning: true,
    reasoning_levels: ['minimal', 'high'],
  });
  const res3 = enrichModelFromCatalog(custom, catalogHit);
  assert.equal(res3.changed, true);
  assert.equal(res3.model.input_price_per_m, 2.5);
  assert.equal(res3.model.max_output_tokens, 64_000);
  assert.deepEqual(res3.model.reasoning_levels, ['minimal', 'high']);
});

test('formatCompactPrice and formatModelTestOkTooltip format cleanly', () => {
  assert.equal(formatCompactPrice(0), '$0');
  assert.equal(formatCompactPrice(3.75), '$3.75');
  assert.equal(
    formatModelTestOkTooltip({
      ok: true,
      status: 200,
      latency_ms: 180,
      message: '',
      resolved_proxy: 'direct',
    }),
    '通过 · HTTP 200 · 180ms · 直连'
  );
});
