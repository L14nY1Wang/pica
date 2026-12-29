import {
  CONTEXT_PRESETS,
  MAX_OUT_PRESETS,
  type ModelTestState,
  addCustomReasoningLevel,
  getReasoningLevelChips,
  sameStringArray,
  toggleReasoningLevel,
} from '../../lib/catalogMatch.ts';
import type { ModelInfo } from '../../lib/types';
import { formatTokenSize, proxyResolvedLabel } from '../../lib/utils/index.ts';
import {
  CustomReasoningLevelInput,
  DecimalInput,
  ModelTestSpinner,
  TokenSizeInput,
} from './ModelDraftInputs';
import styles from './providers.module.css';

export interface ModelEditDrawerProps {
  model: ModelInfo;
  testEntry?: ModelTestState;
  onUpdate: (patch: Partial<ModelInfo>, markModified?: boolean) => void;
  onToggleReasoning: () => void;
  onRetest: () => void;
}

export function ModelEditDrawer({
  model: m,
  testEntry,
  onUpdate,
  onToggleReasoning,
  onRetest,
}: ModelEditDrawerProps) {
  const outLabel = formatTokenSize(m.max_output_tokens);
  const ctxFormatted = formatTokenSize(m.context_window);
  const levels = Array.isArray(m.reasoning_levels) ? m.reasoning_levels : [];
  const isModelTesting = testEntry?.state === 'testing';

  return (
    <div class={styles.modelDrawer}>
      {testEntry && (
        <div
          class={[
            styles.modelDrawerTestBanner,
            testEntry.state === 'testing'
              ? styles.isTesting
              : testEntry.result.ok
                ? styles.isOk
                : styles.isFail,
          ].join(' ')}
        >
          <div class={styles.modelDrawerTestMain}>
            {testEntry.state === 'testing' ? (
              <>
                <ModelTestSpinner size={12} />
                <span class={styles.modelDrawerTestMsg}>
                  正在测试{' '}
                  <code class="mono">{m.upstream_id?.trim() || m.id}</code>…
                </span>
              </>
            ) : (
              <>
                <span
                  class={`status-dot ${testEntry.result.ok ? 'ok' : 'danger'}`}
                />
                <div class={styles.modelDrawerTestBody}>
                  <span class={`${styles.modelDrawerTestMeta} mono tabular`}>
                    {testEntry.result.ok ? '通过' : '失败'}
                    {testEntry.result.status > 0
                      ? ` · HTTP ${testEntry.result.status}`
                      : ''}
                    {` · ${testEntry.result.latency_ms}ms`}
                    {proxyResolvedLabel(testEntry.result.resolved_proxy)
                      ? ` · ${proxyResolvedLabel(testEntry.result.resolved_proxy)}`
                      : ''}
                  </span>
                  {testEntry.result.message && (
                    <span class={styles.modelDrawerTestMsg}>
                      {testEntry.result.message}
                    </span>
                  )}
                </div>
              </>
            )}
          </div>
          <button
            type="button"
            class={`btn btn-xs ${styles.modelDrawerRetestBtn}`}
            disabled={isModelTesting}
            onClick={onRetest}
          >
            {isModelTesting ? '测试中…' : '重新测试'}
          </button>
        </div>
      )}

      <div class="grid-2">
        <div class={styles.modelDrawerField}>
          <div class={styles.modelDrawerLabelRow}>
            <span class={styles.modelDrawerLabel}>显示名称</span>
          </div>
          <input
            type="text"
            class="input"
            value={m.display_name}
            placeholder={m.id}
            aria-label={`${m.id} 显示名称`}
            onInput={(e) =>
              onUpdate(
                { display_name: (e.currentTarget as HTMLInputElement).value },
                true
              )
            }
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault();
                (e.currentTarget as HTMLInputElement).blur();
              }
            }}
          />
        </div>

        <div class={styles.modelDrawerField}>
          <div class={styles.modelDrawerLabelRow}>
            <span class={styles.modelDrawerLabel}>上游模型 ID (可选别名)</span>
          </div>
          <input
            type="text"
            class="input mono"
            value={m.upstream_id ?? ''}
            placeholder={m.id}
            aria-label={`${m.id} 上游模型 ID`}
            onInput={(e) => {
              const raw = (e.currentTarget as HTMLInputElement).value;
              onUpdate({ upstream_id: raw.trim() ? raw : null }, true);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault();
                (e.currentTarget as HTMLInputElement).blur();
              }
            }}
          />
        </div>
      </div>

      <div class="grid-2">
        <div class={styles.modelDrawerField}>
          <div class={styles.modelDrawerLabelRow}>
            <span class={styles.modelDrawerLabel}>上下文窗口</span>
            <div class={styles.modelPresetPills}>
              {CONTEXT_PRESETS.map((p) => (
                <button
                  key={p.label}
                  type="button"
                  class={
                    ctxFormatted === p.label
                      ? `${styles.microPreset} ${styles.active}`
                      : styles.microPreset
                  }
                  onClick={() => onUpdate({ context_window: p.value }, true)}
                >
                  {p.label}
                </button>
              ))}
            </div>
          </div>
          <TokenSizeInput
            value={m.context_window}
            onCommit={(next) => onUpdate({ context_window: next }, true)}
            placeholder="如 128K、200K、1M"
            ariaLabel={`${m.id} 上下文窗口详情`}
          />
        </div>

        <div class={styles.modelDrawerField}>
          <div class={styles.modelDrawerLabelRow}>
            <span class={styles.modelDrawerLabel}>最大输出</span>
            <div class={styles.modelPresetPills}>
              {MAX_OUT_PRESETS.map((p) => (
                <button
                  key={p.label}
                  type="button"
                  class={
                    outLabel === p.label
                      ? `${styles.microPreset} ${styles.active}`
                      : styles.microPreset
                  }
                  onClick={() => onUpdate({ max_output_tokens: p.value }, true)}
                >
                  {p.label}
                </button>
              ))}
            </div>
          </div>
          <TokenSizeInput
            value={m.max_output_tokens}
            onCommit={(next) => onUpdate({ max_output_tokens: next }, true)}
            placeholder="如 8K、32K、64K"
            ariaLabel={`${m.id} 最大输出`}
          />
        </div>
      </div>

      <div class={styles.modelDrawerSection}>
        <div class={styles.modelDrawerInline}>
          <span class={styles.modelDrawerLabel}>能力</span>
          <div class={styles.modelDrawerChips}>
            <button
              type="button"
              class={
                m.supports_vision
                  ? `${styles.capChip} ${styles.active}`
                  : styles.capChip
              }
              aria-pressed={!!m.supports_vision}
              onClick={() => onUpdate({ supports_vision: !m.supports_vision }, true)}
            >
              视觉
            </button>
            <button
              type="button"
              class={
                m.supports_reasoning
                  ? `${styles.capChip} ${styles.active}`
                  : styles.capChip
              }
              aria-pressed={m.supports_reasoning}
              onClick={onToggleReasoning}
            >
              推理
            </button>
            <button
              type="button"
              class={
                m.supports_tools
                  ? `${styles.capChip} ${styles.active}`
                  : styles.capChip
              }
              aria-pressed={m.supports_tools}
              onClick={() => onUpdate({ supports_tools: !m.supports_tools }, true)}
            >
              工具
            </button>
          </div>
        </div>

        {m.supports_reasoning && (
          <div
            class={`${styles.modelDrawerInline} ${styles.modelDrawerReasoningRow}`}
          >
            <span class={styles.modelDrawerLabel}>推理档位</span>
            <div class={styles.modelDrawerChips}>
              {getReasoningLevelChips(levels).map((chip) => (
                <button
                  key={chip.value}
                  type="button"
                  class={[
                    styles.capChip,
                    'mono',
                    chip.active ? styles.active : '',
                    chip.custom ? styles.reasoningCustomChip : '',
                  ]
                    .filter(Boolean)
                    .join(' ')}
                  aria-pressed={chip.active}
                  title={
                    chip.custom
                      ? `自定义档位（点击移除「${chip.value}」）`
                      : undefined
                  }
                  onClick={() =>
                    onUpdate(
                      {
                        reasoning_levels: toggleReasoningLevel(
                          m.reasoning_levels,
                          chip.value
                        ),
                      },
                      true
                    )
                  }
                >
                  <span>{chip.value}</span>
                  {chip.custom && (
                    <span class={styles.reasoningCustomChipX} aria-hidden="true">
                      ×
                    </span>
                  )}
                </button>
              ))}
              <CustomReasoningLevelInput
                modelId={m.id}
                onAdd={(lvl) => {
                  const next = addCustomReasoningLevel(m.reasoning_levels, lvl);
                  if (!sameStringArray(next, m.reasoning_levels)) {
                    onUpdate({ reasoning_levels: next }, true);
                  }
                }}
              />
              {levels.length === 0 && (
                <span class={styles.modelDrawerHint}>留空跟随默认</span>
              )}
            </div>
          </div>
        )}
      </div>

      <div class={styles.modelDrawerSection}>
        <span class={styles.modelDrawerLabel}>定价 ($/1M Tokens)</span>
        <div class={styles.modelDrawerGrid4}>
          <label class={styles.modelPriceField}>
            <span>输入</span>
            <DecimalInput
              value={m.input_price_per_m}
              ariaLabel={`${m.id} 输入价格`}
              onCommit={(v) => onUpdate({ input_price_per_m: v }, true)}
            />
          </label>
          <label class={styles.modelPriceField}>
            <span>输出</span>
            <DecimalInput
              value={m.output_price_per_m}
              ariaLabel={`${m.id} 输出价格`}
              onCommit={(v) => onUpdate({ output_price_per_m: v }, true)}
            />
          </label>
          <label class={styles.modelPriceField}>
            <span>缓存读</span>
            <DecimalInput
              value={m.cached_input_price_per_m}
              ariaLabel={`${m.id} 缓存读价格`}
              onCommit={(v) => onUpdate({ cached_input_price_per_m: v }, true)}
            />
          </label>
          <label class={styles.modelPriceField}>
            <span>缓存写</span>
            <DecimalInput
              value={m.cache_write_price_per_m ?? 0}
              ariaLabel={`${m.id} 缓存写价格`}
              onCommit={(v) => onUpdate({ cache_write_price_per_m: v }, true)}
            />
          </label>
        </div>
      </div>
    </div>
  );
}
