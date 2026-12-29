import {
  type ModelTestState,
  formatCompactPrice,
  formatModelTestOkTooltip,
  formatPriceTooltip,
  hasAnyPricing,
} from '../../lib/catalogMatch.ts';
import type { ModelInfo } from '../../lib/types';
import { formatTokenSize } from '../../lib/utils/index.ts';
import { BoltIcon, ChevronDownIcon, TrashIcon } from '../../ui/icons';
import { ModelTestSpinner, TokenSizeInput } from './ModelDraftInputs';
import { ModelEditDrawer } from './ModelEditDrawer';
import styles from './providers.module.css';

export interface ModelRowItemProps {
  model: ModelInfo;
  expanded: boolean;
  testEntry?: ModelTestState;
  onToggleExpanded: () => void;
  onUpdate: (patch: Partial<ModelInfo>, markModified?: boolean) => void;
  onToggleReasoning: () => void;
  onTest: () => void;
  onRemove: () => void;
}

export function ModelRowItem({
  model: m,
  expanded,
  testEntry,
  onToggleExpanded,
  onUpdate,
  onToggleReasoning,
  onTest,
  onRemove,
}: ModelRowItemProps) {
  const active = m.enabled !== false;
  const showSubName =
    !!m.display_name &&
    m.display_name.trim() !== '' &&
    m.display_name.trim() !== m.id;
  const outLabel = formatTokenSize(m.max_output_tokens);
  const priced = hasAnyPricing(m);
  const levels = Array.isArray(m.reasoning_levels) ? m.reasoning_levels : [];
  const isModelTesting = testEntry?.state === 'testing';

  return (
    <div
      class={[
        styles.modelItem,
        active ? '' : styles.disabled,
        expanded ? styles.expanded : '',
      ]
        .filter(Boolean)
        .join(' ')}
    >
      <div class={styles.modelRowMain} onClick={onToggleExpanded}>
        <label
          class="toggle-switch"
          title="启用 / 停用"
          onClick={(e) => e.stopPropagation()}
        >
          <input
            type="checkbox"
            checked={active}
            onChange={(e) =>
              onUpdate({
                enabled: (e.currentTarget as HTMLInputElement).checked,
              })
            }
          />
          <span class="switch-track" />
        </label>

        <div class={styles.modelRowIdent}>
          <span class={`${styles.modelIdText} mono`} title={m.id}>
            {m.id}
          </span>
          {m.upstream_id &&
            m.upstream_id.trim() &&
            m.upstream_id.trim() !== m.id && (
              <span
                class={`${styles.modelAliasTag} mono`}
                title={`上游模型 ID：${m.upstream_id}`}
              >
                → {m.upstream_id}
              </span>
            )}
          {showSubName && (
            <span class={styles.modelDisplaySub} title={m.display_name}>
              {m.display_name}
            </span>
          )}
        </div>

        <div class={styles.modelRowMeta}>
          <div class={`${styles.modelSpecGroup} tabular`}>
            <TokenSizeInput
              value={m.context_window}
              onCommit={(next) => onUpdate({ context_window: next }, true)}
              ariaLabel={`${m.id} 上下文窗口`}
              placeholder="128K"
              title="上下文窗口（支持 128K / 200K / 1M，回车确认）"
              className={`${styles.modelTokenInline} mono`}
              stopPropagation
            />
            {outLabel && (
              <span
                class={`${styles.modelOutReadout} mono`}
                title={`最大输出 ${outLabel}（点击配置）`}
              >
                / {outLabel}
              </span>
            )}
          </div>

          {priced && (
            <span class={`${styles.modelPriceTag} mono`} title={formatPriceTooltip(m)}>
              {formatCompactPrice(m.input_price_per_m)} /{' '}
              {formatCompactPrice(m.output_price_per_m)}
            </span>
          )}

          <div class={styles.modelCapGroup} onClick={(e) => e.stopPropagation()}>
            <button
              type="button"
              class={
                m.supports_vision
                  ? `${styles.capChip} ${styles.active}`
                  : styles.capChip
              }
              aria-pressed={!!m.supports_vision}
              title="视觉理解"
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
              title={
                m.supports_reasoning && levels.length > 0
                  ? `推理（档位：${levels.join(', ')}）`
                  : '思考与推理'
              }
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
              title="工具调用"
              onClick={() => onUpdate({ supports_tools: !m.supports_tools }, true)}
            >
              工具
            </button>
          </div>

          {testEntry && (
            <span
              class={[
                styles.modelTestPill,
                testEntry.state === 'testing'
                  ? styles.isTesting
                  : testEntry.result.ok
                    ? styles.isOk
                    : styles.isFail,
              ].join(' ')}
              title={
                testEntry.state === 'testing'
                  ? '正在测试该模型…'
                  : testEntry.result.ok
                    ? formatModelTestOkTooltip(testEntry.result)
                    : `${testEntry.result.message || '测试失败'} (${testEntry.result.latency_ms}ms)`
              }
            >
              {testEntry.state === 'testing' ? (
                <>
                  <ModelTestSpinner size={10} />
                  <span>测…</span>
                </>
              ) : testEntry.result.ok ? (
                <>
                  <span class="status-dot ok" />
                  <span>{testEntry.result.latency_ms}ms</span>
                </>
              ) : (
                <>
                  <span class="status-dot danger" />
                  <span>
                    {testEntry.result.status > 0 ? testEntry.result.status : '失败'}
                  </span>
                </>
              )}
            </span>
          )}

          <div class={styles.modelRowActions} onClick={(e) => e.stopPropagation()}>
            <button
              type="button"
              class={
                isModelTesting
                  ? `icon-btn ${styles.modelActionBtn} ${styles.isTesting}`
                  : `icon-btn ${styles.modelActionBtn}`
              }
              disabled={isModelTesting}
              aria-label={`测试 ${m.id}`}
              title="测试该模型"
              onClick={(e) => {
                e.stopPropagation();
                onTest();
              }}
            >
              {isModelTesting ? (
                <ModelTestSpinner size={13} />
              ) : (
                <BoltIcon size={13} />
              )}
            </button>
            <button
              type="button"
              class={
                expanded
                  ? `icon-btn ${styles.modelActionBtn} ${styles.isOpen}`
                  : `icon-btn ${styles.modelActionBtn}`
              }
              aria-expanded={expanded}
              aria-label={`配置 ${m.id}`}
              title={expanded ? '收起配置' : '配置'}
              onClick={onToggleExpanded}
            >
              <ChevronDownIcon size={13} class={expanded ? 'flip' : ''} />
            </button>
            <button
              type="button"
              class={`icon-btn danger ${styles.modelActionBtn}`}
              aria-label={`移除 ${m.id}`}
              title="移除"
              onClick={onRemove}
            >
              <TrashIcon size={13} />
            </button>
          </div>
        </div>
      </div>

      {expanded && (
        <ModelEditDrawer
          model={m}
          testEntry={testEntry}
          onUpdate={onUpdate}
          onToggleReasoning={onToggleReasoning}
          onRetest={onTest}
        />
      )}
    </div>
  );
}
