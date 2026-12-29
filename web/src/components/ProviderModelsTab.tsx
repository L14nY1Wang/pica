import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api } from '../api';
import {
  CONTEXT_PRESETS,
  DEFAULT_REASONING_LEVELS,
  MAX_OUT_PRESETS,
  type ModelTestState,
  addCustomReasoningLevel,
  enrichModelFromCatalog,
  formatCompactPrice,
  formatModelTestOkTooltip,
  formatPriceTooltip,
  getReasoningLevelChips,
  hasAnyPricing,
  normalizeModelForEdit,
  sameStringArray,
  toggleReasoningLevel,
} from '../catalogMatch';
import type { ModelInfo, ProviderTestResult, ProviderWithStatus } from '../types';
import {
  BoltIcon,
  ChevronDownIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
  TrashIcon,
} from '../icons';
import { formatTokenSize, parseTokenSize, proxyResolvedLabel } from '../utils';

interface ProviderModelsTabProps {
  providerId: string;
  models: ModelInfo[];
  keyBusy: boolean;
  onModelsChange: (updater: (prev: ModelInfo[]) => ModelInfo[]) => void;
  onProviderFetched: (updated: ProviderWithStatus) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

function ModelTestSpinner({ size = 12 }: { size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="2.2"
      stroke-linecap="round"
      class="spin"
      aria-hidden="true"
    >
      <path d="M21 12a9 9 0 1 1-6.219-8.56" />
    </svg>
  );
}

function CustomReasoningLevelInput({
  modelId,
  onAdd,
}: {
  modelId: string;
  onAdd: (level: string) => void;
}) {
  const [draft, setDraft] = useState('');

  function submit() {
    const next = draft.trim().toLowerCase();
    setDraft('');
    if (next) onAdd(next);
  }

  return (
    <input
      type="text"
      class="reasoning-custom-input mono"
      value={draft}
      placeholder="+ 档位"
      aria-label={`${modelId} 添加自定义推理档位`}
      title="输入自定义推理档位（如 auto、ultra），回车添加"
      onInput={(e) => setDraft((e.currentTarget as HTMLInputElement).value)}
      onKeyDown={(e) => {
        if (e.key === 'Enter') {
          e.preventDefault();
          submit();
        } else if (e.key === 'Escape') {
          e.preventDefault();
          setDraft('');
          (e.currentTarget as HTMLInputElement).blur();
        }
      }}
    />
  );
}

interface DraftInputProps {
  value: number;
  format: (v: number) => string;
  parse: (raw: string) => number | null;
  onCommit: (next: number) => void;
  ariaLabel: string;
  placeholder?: string;
  className?: string;
  title?: string;
  inputMode?: 'text' | 'decimal';
  selectOnFocus?: boolean;
  stopPropagation?: boolean;
}

function DraftInput({
  value,
  format,
  parse,
  onCommit,
  ariaLabel,
  placeholder,
  className,
  title,
  inputMode,
  selectOnFocus,
  stopPropagation,
}: DraftInputProps) {
  const [draft, setDraft] = useState(() => format(value));
  const [focused, setFocused] = useState(false);
  const [invalid, setInvalid] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    if (!focused) setDraft(format(value));
  }, [value, focused]);

  useEffect(
    () => () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    },
    []
  );

  function flashInvalid() {
    setInvalid(true);
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => {
      setInvalid(false);
      timerRef.current = null;
    }, 900);
  }

  function commit() {
    const parsed = parse(draft);
    if (parsed !== null) {
      setInvalid(false);
      if (parsed !== value) onCommit(parsed);
      setDraft(format(parsed));
    } else {
      const formatted = format(value);
      if (draft.trim() !== formatted) flashInvalid();
      setDraft(formatted);
    }
  }

  const cls = [className || 'input mono', invalid ? 'is-invalid' : '']
    .filter(Boolean)
    .join(' ');

  return (
    <input
      type="text"
      inputMode={inputMode}
      class={cls}
      value={draft}
      placeholder={placeholder}
      aria-label={ariaLabel}
      title={title}
      onClick={stopPropagation ? (e) => e.stopPropagation() : undefined}
      onFocus={(e) => {
        setFocused(true);
        if (selectOnFocus) (e.currentTarget as HTMLInputElement).select();
      }}
      onInput={(e) => {
        setDraft((e.currentTarget as HTMLInputElement).value);
        if (invalid) setInvalid(false);
      }}
      onBlur={() => {
        setFocused(false);
        commit();
      }}
      onKeyDown={(e) => {
        if (e.key === 'Enter') {
          e.preventDefault();
          commit();
          (e.currentTarget as HTMLInputElement).blur();
        } else if (e.key === 'Escape') {
          e.preventDefault();
          setInvalid(false);
          setDraft(format(value));
          (e.currentTarget as HTMLInputElement).blur();
        }
      }}
    />
  );
}

function parseNonNegativeDecimal(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return 0;
  const n = Number(trimmed);
  return Number.isFinite(n) && n >= 0 ? n : null;
}

function formatPriceDraft(v: number): string {
  return Number.isFinite(v) && v > 0 ? String(v) : '';
}

function TokenSizeInput(props: {
  value: number;
  onCommit: (next: number) => void;
  placeholder?: string;
  ariaLabel: string;
  className?: string;
  title?: string;
  stopPropagation?: boolean;
}) {
  return (
    <DraftInput
      {...props}
      format={formatTokenSize}
      parse={parseTokenSize}
      selectOnFocus
    />
  );
}

function DecimalInput(props: {
  value: number;
  onCommit: (next: number) => void;
  ariaLabel: string;
  placeholder?: string;
}) {
  return (
    <DraftInput
      {...props}
      placeholder={props.placeholder ?? '0'}
      format={formatPriceDraft}
      parse={parseNonNegativeDecimal}
      inputMode="decimal"
    />
  );
}

export function ProviderModelsTab({
  providerId,
  models,
  keyBusy,
  onModelsChange,
  onProviderFetched,
  onNotify,
}: ProviderModelsTabProps) {
  const [modelSearch, setModelSearch] = useState('');
  const [newModelId, setNewModelId] = useState('');
  const [addingModel, setAddingModel] = useState(false);
  const [expandedModels, setExpandedModels] = useState<Record<string, boolean>>({});
  const [fetchingModels, setFetchingModels] = useState(false);
  const [matchingModels, setMatchingModels] = useState(false);
  const [fetchResult, setFetchResult] = useState<{
    added: number;
    updated?: number;
    total: number;
  } | null>(null);
  const [matchFeedback, setMatchFeedback] = useState<{
    text: string;
    tone: 'ok' | 'muted';
  } | null>(null);
  const [modelTests, setModelTests] = useState<Record<string, ModelTestState>>({});
  const [batchTesting, setBatchTesting] = useState({
    active: false,
    done: 0,
    total: 0,
  });

  const batchRunIdRef = useRef(0);
  const modelProbeSeqRef = useRef<Record<string, number>>({});
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      batchRunIdRef.current += 1;
    };
  }, []);

  const filteredModels = useMemo(() => {
    const q = modelSearch.trim().toLowerCase();
    if (!q) return models;
    return models.filter(
      (m) =>
        m.id.toLowerCase().includes(q) ||
        (m.display_name || '').toLowerCase().includes(q)
    );
  }, [models, modelSearch]);

  const enabledModelCount = useMemo(
    () => models.filter((m) => m.enabled !== false).length,
    [models]
  );

  const enabledTargetModels = useMemo(
    () => filteredModels.filter((m) => m.enabled !== false),
    [filteredModels]
  );

  const modelTestStats = useMemo(() => {
    let passed = 0;
    let failed = 0;
    let failedEnabledCount = 0;
    for (const m of models) {
      const entry = modelTests[m.id];
      if (!entry || entry.state !== 'done') continue;
      if (entry.result.ok) {
        passed += 1;
      } else {
        failed += 1;
        if (m.enabled !== false) failedEnabledCount += 1;
      }
    }
    return {
      passed,
      failed,
      completed: passed + failed,
      failedEnabledCount,
    };
  }, [models, modelTests]);

  const allFilteredEnabled =
    filteredModels.length > 0 && filteredModels.every((m) => m.enabled !== false);
  const allFilteredDisabled =
    filteredModels.length > 0 && filteredModels.every((m) => m.enabled === false);

  function updateModelById(id: string, patch: Partial<ModelInfo>, markModified = false) {
    onModelsChange((prev) =>
      prev.map((m) =>
        m.id === id
          ? { ...m, ...patch, ...(markModified ? { user_modified: true } : {}) }
          : m
      )
    );
  }

  function toggleModelReasoning(m: ModelInfo) {
    const nextReasoning = !m.supports_reasoning;
    const curLevels = Array.isArray(m.reasoning_levels) ? m.reasoning_levels : [];
    updateModelById(
      m.id,
      {
        supports_reasoning: nextReasoning,
        ...(nextReasoning && curLevels.length === 0
          ? { reasoning_levels: [...DEFAULT_REASONING_LEVELS] }
          : {}),
      },
      true
    );
  }

  function toggleModelExpanded(id: string) {
    setExpandedModels((prev) => ({ ...prev, [id]: !prev[id] }));
  }

  async function addModel() {
    const mid = newModelId.trim();
    if (!mid || addingModel) return;
    if (models.some((m) => m.id === mid)) {
      onNotify(`${mid} 已存在`, 'info');
      setExpandedModels((prev) => ({ ...prev, [mid]: true }));
      return;
    }

    setAddingModel(true);
    let matched: ModelInfo | undefined;
    try {
      const res = await api.matchCatalogModels([mid]);
      matched = res?.models?.[mid];
    } catch {
      // Fall back cleanly to sensible defaults
    } finally {
      setAddingModel(false);
    }

    const model: ModelInfo = matched
      ? normalizeModelForEdit({
          ...matched,
          id: mid,
          enabled: true,
        })
      : {
          id: mid,
          display_name: mid,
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
        };

    onModelsChange((prev) => (prev.some((m) => m.id === mid) ? prev : [model, ...prev]));
    setExpandedModels((prev) => ({ ...prev, [mid]: true }));
    if (modelSearch.trim() && !mid.toLowerCase().includes(modelSearch.trim().toLowerCase())) {
      setModelSearch('');
    }
    setNewModelId('');
    if (matched) {
      onNotify('已添加并自动匹配参数', 'ok');
    }
  }

  function removeModel(id: string) {
    onModelsChange((prev) => prev.filter((m) => m.id !== id));
    setExpandedModels((prev) => {
      if (!prev[id]) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    });
    setModelTests((prev) => {
      if (!(id in prev)) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    });
  }

  function disableFailedModels() {
    const failedIds = new Set<string>();
    for (const m of models) {
      const entry = modelTests[m.id];
      if (m.enabled !== false && entry?.state === 'done' && !entry.result.ok) {
        failedIds.add(m.id);
      }
    }
    if (failedIds.size === 0) return;
    onModelsChange((prev) =>
      prev.map((m) => (failedIds.has(m.id) ? { ...m, enabled: false } : m))
    );
    onNotify(`已停用 ${failedIds.size} 个失败模型，点保存生效`, 'info');
  }

  async function runModelProbe(m: ModelInfo): Promise<ProviderTestResult> {
    const seq = (modelProbeSeqRef.current[m.id] ?? 0) + 1;
    modelProbeSeqRef.current[m.id] = seq;
    setModelTests((prev) => ({ ...prev, [m.id]: { state: 'testing' } }));
    let result: ProviderTestResult;
    try {
      result = await api.testProvider(providerId, {
        model_id: m.id,
        upstream_id: m.upstream_id?.trim() || undefined,
      });
    } catch (err) {
      const msg = err instanceof Error ? err.message : '模型测试失败';
      result = {
        ok: false,
        status: 0,
        latency_ms: 0,
        message: msg,
        model_id: m.id,
      };
    }
    if (mountedRef.current && modelProbeSeqRef.current[m.id] === seq) {
      setModelTests((prev) => ({
        ...prev,
        [m.id]: { state: 'done', result },
      }));
    }
    return result;
  }

  async function handleTestSingleModel(m: ModelInfo) {
    if (modelTests[m.id]?.state === 'testing') return;
    const res = await runModelProbe(m);
    if (!mountedRef.current) return;
    const proxyTag = proxyResolvedLabel(res.resolved_proxy);
    onNotify(
      res.ok
        ? `${m.id} 通过 · ${proxyTag ? `${proxyTag} · ` : ''}${res.latency_ms}ms`
        : `${m.id} 失败 · ${res.message || `HTTP ${res.status}`}`,
      res.ok ? 'ok' : 'danger'
    );
  }

  function handleStopBatchTest() {
    batchRunIdRef.current += 1;
    setBatchTesting((prev) => ({ ...prev, active: false }));
  }

  async function handleBatchTestModels() {
    const targets = enabledTargetModels;
    if (targets.length === 0 || batchTesting.active) return;

    const runId = batchRunIdRef.current + 1;
    batchRunIdRef.current = runId;

    const total = targets.length;
    let nextIndex = 0;
    let done = 0;
    let passed = 0;
    let failed = 0;

    setBatchTesting({ active: true, done: 0, total });

    const concurrency = Math.min(3, total);
    const workers = Array.from({ length: concurrency }, async () => {
      while (true) {
        if (batchRunIdRef.current !== runId || !mountedRef.current) return;
        const idx = nextIndex;
        nextIndex += 1;
        if (idx >= total) return;

        const target = targets[idx];
        const res = await runModelProbe(target);

        if (batchRunIdRef.current !== runId || !mountedRef.current) return;
        done += 1;
        if (res.ok) passed += 1;
        else failed += 1;
        setBatchTesting({ active: true, done, total });
      }
    });

    await Promise.all(workers);

    if (batchRunIdRef.current !== runId || !mountedRef.current) return;
    setBatchTesting({ active: false, done, total });
    onNotify(
      failed > 0
        ? `测试完成：${passed} 通过 · ${failed} 失败`
        : `测试完成：${passed} 通过`,
      failed === 0 ? 'ok' : 'info'
    );
  }

  function setFilteredModelsEnabled(nextEnabled: boolean) {
    const targetIds = new Set(filteredModels.map((m) => m.id));
    if (targetIds.size === 0) return;
    onModelsChange((prev) =>
      prev.map((m) => (targetIds.has(m.id) ? { ...m, enabled: nextEnabled } : m))
    );
  }

  async function handleFetchModels() {
    if (batchTesting.active) handleStopBatchTest();
    setFetchingModels(true);
    try {
      const res = await api.fetchProviderModels(providerId);
      onProviderFetched(res.provider);
      onModelsChange(() => (res.provider.models || []).map(normalizeModelForEdit));
      const updatedCount = res.updated_count ?? res.updated ?? 0;
      setMatchFeedback(null);
      setFetchResult({ added: res.added, updated: updatedCount, total: res.total });
      const msg =
        updatedCount > 0
          ? `拉取 ${res.total} 个模型（新增 ${res.added} · 补全参数 ${updatedCount}）`
          : `拉取 ${res.total} 个模型（新增 ${res.added}）`;
      onNotify(msg, 'ok');
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '拉取失败', 'danger');
    } finally {
      setFetchingModels(false);
    }
  }

  async function handleAutoMatchModels() {
    if (models.length === 0 || matchingModels) return;
    setMatchingModels(true);
    try {
      const res = await api.matchCatalogModels(models.map((m) => m.id));
      const matchedMap = res?.models || {};
      let changedCount = 0;
      const nextModels = models.map((m) => {
        const hit = matchedMap[m.id];
        if (!hit) return m;
        const { model, changed } = enrichModelFromCatalog(m, hit);
        if (changed) changedCount += 1;
        return model;
      });

      setFetchResult(null);
      if (changedCount > 0) {
        onModelsChange(() => nextModels);
        const msg = `已自动匹配 ${changedCount} 个模型参数，点保存生效`;
        setMatchFeedback({ text: msg, tone: 'ok' });
        onNotify(msg, 'ok');
      } else {
        const msg = '当前模型均已是最新参数';
        setMatchFeedback({ text: msg, tone: 'muted' });
        onNotify(msg, 'info');
      }
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '自动匹配失败', 'danger');
    } finally {
      setMatchingModels(false);
    }
  }

  return (
    <div class="stack">
      <div class="model-toolbar">
        <div class="provider-search-wrap" style={{ flex: 1, maxWidth: '280px' }}>
          <SearchIcon size={14} class="picker-search-icon" />
          <input
            type="text"
            class="input provider-search-input"
            placeholder="搜索模型"
            value={modelSearch}
            onInput={(e) => setModelSearch((e.currentTarget as HTMLInputElement).value)}
          />
        </div>
        <div class="row-wrap">
          {models.length > 0 && (
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              disabled={matchingModels || fetchingModels || keyBusy || batchTesting.active}
              onClick={() => void handleAutoMatchModels()}
            >
              <span>{matchingModels ? '匹配中…' : '自动匹配'}</span>
            </button>
          )}
          <button
            type="button"
            class="btn btn-sm"
            disabled={fetchingModels || matchingModels || keyBusy || batchTesting.active}
            onClick={() => void handleFetchModels()}
          >
            <RefreshIcon size={12} class={fetchingModels ? 'spin' : ''} />
            <span>{fetchingModels ? '拉取中…' : '拉取'}</span>
          </button>
          {batchTesting.active ? (
            <button
              type="button"
              class="btn btn-danger btn-sm tabular"
              onClick={handleStopBatchTest}
            >
              <ModelTestSpinner size={12} />
              <span>
                停止 ({batchTesting.done}/{batchTesting.total})
              </span>
            </button>
          ) : (
            <button
              type="button"
              class="btn btn-sm tabular"
              disabled={
                enabledTargetModels.length === 0 ||
                fetchingModels ||
                matchingModels ||
                keyBusy
              }
              title="测试当前列表中所有已启用模型"
              onClick={() => void handleBatchTestModels()}
            >
              <BoltIcon size={12} />
              <span>测试已选 ({enabledTargetModels.length})</span>
            </button>
          )}
        </div>
      </div>

      <div class="input-inline">
        <input
          class="input mono"
          value={newModelId}
          placeholder="手动添加模型 ID"
          onInput={(e) => setNewModelId((e.currentTarget as HTMLInputElement).value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              void addModel();
            }
          }}
        />
        <button
          type="button"
          class="btn btn-sm"
          disabled={addingModel || !newModelId.trim()}
          onClick={() => void addModel()}
        >
          <PlusIcon size={12} />
          <span>{addingModel ? '添加中…' : '添加'}</span>
        </button>
      </div>

      {(models.length > 0 || fetchResult || matchFeedback) && (
        <div class="model-list-bar tabular">
          <div class="model-list-bar-left">
            <span class="model-count-summary">
              {modelSearch.trim()
                ? `显示 ${filteredModels.length} / ${models.length} 个模型 · 已启用 ${enabledModelCount}`
                : `${models.length} 个模型 · 已启用 ${enabledModelCount}`}
            </span>
            {fetchResult && (
              <span class="status-inline model-fetch-pill">
                <span class="status-dot ok" />
                <span>
                  {fetchResult.updated && fetchResult.updated > 0
                    ? `拉取 ${fetchResult.total} 个模型（新增 ${fetchResult.added} · 补全参数 ${fetchResult.updated}）`
                    : `拉取 ${fetchResult.total} 个模型（新增 ${fetchResult.added}）`}
                </span>
              </span>
            )}
            {matchFeedback && (
              <span class="status-inline model-fetch-pill">
                <span class={`status-dot ${matchFeedback.tone}`} />
                <span>{matchFeedback.text}</span>
              </span>
            )}
            {modelTestStats.completed > 0 && (
              <span class="model-test-summary tabular">
                <span class="status-inline">
                  <span class="status-dot ok" />
                  <span>{modelTestStats.passed} 通过</span>
                </span>
                {modelTestStats.failed > 0 && (
                  <>
                    <span class="provider-action-sep">·</span>
                    <span class="status-inline">
                      <span class="status-dot danger" />
                      <span>{modelTestStats.failed} 失败</span>
                    </span>
                  </>
                )}
              </span>
            )}
          </div>
          {(filteredModels.length > 0 || modelTestStats.failedEnabledCount > 0) && (
            <div class="model-batch-actions">
              {modelTestStats.failedEnabledCount > 0 && (
                <>
                  <button
                    type="button"
                    class="model-batch-btn danger tabular"
                    onClick={disableFailedModels}
                  >
                    停用失败 ({modelTestStats.failedEnabledCount})
                  </button>
                  {filteredModels.length > 0 && (
                    <span class="provider-action-sep">·</span>
                  )}
                </>
              )}
              {filteredModels.length > 0 && (
                <>
                  <button
                    type="button"
                    class="model-batch-btn"
                    disabled={allFilteredEnabled}
                    onClick={() => setFilteredModelsEnabled(true)}
                  >
                    全选
                  </button>
                  <span class="provider-action-sep">/</span>
                  <button
                    type="button"
                    class="model-batch-btn"
                    disabled={allFilteredDisabled}
                    onClick={() => setFilteredModelsEnabled(false)}
                  >
                    全停
                  </button>
                </>
              )}
            </div>
          )}
        </div>
      )}

      {filteredModels.length === 0 ? (
        <div class="empty-state">无模型</div>
      ) : (
        <div class="model-ledger">
          {filteredModels.map((m) => {
            const active = m.enabled !== false;
            const expanded = !!expandedModels[m.id];
            const showSubName =
              !!m.display_name &&
              m.display_name.trim() !== '' &&
              m.display_name.trim() !== m.id;
            const outLabel = formatTokenSize(m.max_output_tokens);
            const priced = hasAnyPricing(m);
            const ctxFormatted = formatTokenSize(m.context_window);
            const levels = Array.isArray(m.reasoning_levels) ? m.reasoning_levels : [];
            const testEntry = modelTests[m.id];
            const isModelTesting = testEntry?.state === 'testing';

            return (
              <div
                key={m.id}
                class={[
                  'model-item',
                  active ? '' : 'disabled',
                  expanded ? 'expanded' : '',
                ]
                  .filter(Boolean)
                  .join(' ')}
              >
                <div class="model-row-main" onClick={() => toggleModelExpanded(m.id)}>
                  <label
                    class="toggle-switch"
                    title="启用 / 停用"
                    onClick={(e) => e.stopPropagation()}
                  >
                    <input
                      type="checkbox"
                      checked={active}
                      onChange={(e) =>
                        updateModelById(m.id, {
                          enabled: (e.currentTarget as HTMLInputElement).checked,
                        })
                      }
                    />
                    <span class="switch-track" />
                  </label>

                  <div class="model-row-ident">
                    <span class="model-id-text mono" title={m.id}>
                      {m.id}
                    </span>
                    {m.upstream_id &&
                      m.upstream_id.trim() &&
                      m.upstream_id.trim() !== m.id && (
                        <span
                          class="model-alias-tag mono"
                          title={`上游模型 ID：${m.upstream_id}`}
                        >
                          → {m.upstream_id}
                        </span>
                      )}
                    {showSubName && (
                      <span class="model-display-sub" title={m.display_name}>
                        {m.display_name}
                      </span>
                    )}
                  </div>

                  <div class="model-row-meta">
                    <div class="model-spec-group tabular">
                      <TokenSizeInput
                        value={m.context_window}
                        onCommit={(next) =>
                          updateModelById(m.id, { context_window: next }, true)
                        }
                        ariaLabel={`${m.id} 上下文窗口`}
                        placeholder="128K"
                        title="上下文窗口（支持 128K / 200K / 1M，回车确认）"
                        className="model-token-inline mono"
                        stopPropagation
                      />
                      {outLabel && (
                        <span
                          class="model-out-readout mono"
                          title={`最大输出 ${outLabel}（点击配置）`}
                        >
                          / {outLabel}
                        </span>
                      )}
                    </div>

                    {priced && (
                      <span class="model-price-tag mono" title={formatPriceTooltip(m)}>
                        {formatCompactPrice(m.input_price_per_m)} /{' '}
                        {formatCompactPrice(m.output_price_per_m)}
                      </span>
                    )}

                    <div
                      class="model-cap-group"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <button
                        type="button"
                        class={m.supports_vision ? 'cap-chip active' : 'cap-chip'}
                        aria-pressed={!!m.supports_vision}
                        title="视觉理解"
                        onClick={() =>
                          updateModelById(
                            m.id,
                            { supports_vision: !m.supports_vision },
                            true
                          )
                        }
                      >
                        视觉
                      </button>
                      <button
                        type="button"
                        class={m.supports_reasoning ? 'cap-chip active' : 'cap-chip'}
                        aria-pressed={m.supports_reasoning}
                        title={
                          m.supports_reasoning && levels.length > 0
                            ? `推理（档位：${levels.join(', ')}）`
                            : '思考与推理'
                        }
                        onClick={() => toggleModelReasoning(m)}
                      >
                        推理
                      </button>
                      <button
                        type="button"
                        class={m.supports_tools ? 'cap-chip active' : 'cap-chip'}
                        aria-pressed={m.supports_tools}
                        title="工具调用"
                        onClick={() =>
                          updateModelById(
                            m.id,
                            { supports_tools: !m.supports_tools },
                            true
                          )
                        }
                      >
                        工具
                      </button>
                    </div>

                    {testEntry && (
                      <span
                        class={[
                          'model-test-pill',
                          testEntry.state === 'testing'
                            ? 'is-testing'
                            : testEntry.result.ok
                              ? 'is-ok'
                              : 'is-fail',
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
                              {testEntry.result.status > 0
                                ? testEntry.result.status
                                : '失败'}
                            </span>
                          </>
                        )}
                      </span>
                    )}

                    <div
                      class="model-row-actions"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <button
                        type="button"
                        class={
                          isModelTesting
                            ? 'icon-btn model-action-btn is-testing'
                            : 'icon-btn model-action-btn'
                        }
                        disabled={isModelTesting}
                        aria-label={`测试 ${m.id}`}
                        title="测试该模型"
                        onClick={(e) => {
                          e.stopPropagation();
                          void handleTestSingleModel(m);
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
                            ? 'icon-btn model-action-btn is-open'
                            : 'icon-btn model-action-btn'
                        }
                        aria-expanded={expanded}
                        aria-label={`配置 ${m.id}`}
                        title={expanded ? '收起配置' : '配置'}
                        onClick={() => toggleModelExpanded(m.id)}
                      >
                        <ChevronDownIcon size={13} class={expanded ? 'flip' : ''} />
                      </button>
                      <button
                        type="button"
                        class="icon-btn danger model-action-btn"
                        aria-label={`移除 ${m.id}`}
                        title="移除"
                        onClick={() => removeModel(m.id)}
                      >
                        <TrashIcon size={13} />
                      </button>
                    </div>
                  </div>
                </div>

                {expanded && (
                  <div class="model-drawer">
                    {testEntry && (
                      <div
                        class={[
                          'model-drawer-test-banner',
                          testEntry.state === 'testing'
                            ? 'is-testing'
                            : testEntry.result.ok
                              ? 'is-ok'
                              : 'is-fail',
                        ].join(' ')}
                      >
                        <div class="model-drawer-test-main">
                          {testEntry.state === 'testing' ? (
                            <>
                              <ModelTestSpinner size={12} />
                              <span class="model-drawer-test-msg">
                                正在测试{' '}
                                <code class="mono">{m.upstream_id?.trim() || m.id}</code>…
                              </span>
                            </>
                          ) : (
                            <>
                              <span
                                class={`status-dot ${testEntry.result.ok ? 'ok' : 'danger'}`}
                              />
                              <div class="model-drawer-test-body">
                                <span class="model-drawer-test-meta mono tabular">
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
                                  <span class="model-drawer-test-msg">
                                    {testEntry.result.message}
                                  </span>
                                )}
                              </div>
                            </>
                          )}
                        </div>
                        <button
                          type="button"
                          class="btn btn-xs model-drawer-retest-btn"
                          disabled={isModelTesting}
                          onClick={() => void handleTestSingleModel(m)}
                        >
                          {isModelTesting ? '测试中…' : '重新测试'}
                        </button>
                      </div>
                    )}

                    <div class="grid-2">
                      <div class="model-drawer-field">
                        <div class="model-drawer-label-row">
                          <span class="model-drawer-label">显示名称</span>
                        </div>
                        <input
                          type="text"
                          class="input"
                          value={m.display_name}
                          placeholder={m.id}
                          aria-label={`${m.id} 显示名称`}
                          onInput={(e) =>
                            updateModelById(
                              m.id,
                              {
                                display_name: (e.currentTarget as HTMLInputElement).value,
                              },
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

                      <div class="model-drawer-field">
                        <div class="model-drawer-label-row">
                          <span class="model-drawer-label">上游模型 ID (可选别名)</span>
                        </div>
                        <input
                          type="text"
                          class="input mono"
                          value={m.upstream_id ?? ''}
                          placeholder={m.id}
                          aria-label={`${m.id} 上游模型 ID`}
                          onInput={(e) => {
                            const raw = (e.currentTarget as HTMLInputElement).value;
                            updateModelById(
                              m.id,
                              { upstream_id: raw.trim() ? raw : null },
                              true
                            );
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
                      <div class="model-drawer-field">
                        <div class="model-drawer-label-row">
                          <span class="model-drawer-label">上下文窗口</span>
                          <div class="model-preset-pills">
                            {CONTEXT_PRESETS.map((p) => (
                              <button
                                key={p.label}
                                type="button"
                                class={
                                  ctxFormatted === p.label
                                    ? 'micro-preset active'
                                    : 'micro-preset'
                                }
                                onClick={() =>
                                  updateModelById(m.id, { context_window: p.value }, true)
                                }
                              >
                                {p.label}
                              </button>
                            ))}
                          </div>
                        </div>
                        <TokenSizeInput
                          value={m.context_window}
                          onCommit={(next) =>
                            updateModelById(m.id, { context_window: next }, true)
                          }
                          placeholder="如 128K、200K、1M"
                          ariaLabel={`${m.id} 上下文窗口详情`}
                        />
                      </div>

                      <div class="model-drawer-field">
                        <div class="model-drawer-label-row">
                          <span class="model-drawer-label">最大输出</span>
                          <div class="model-preset-pills">
                            {MAX_OUT_PRESETS.map((p) => (
                              <button
                                key={p.label}
                                type="button"
                                class={
                                  outLabel === p.label
                                    ? 'micro-preset active'
                                    : 'micro-preset'
                                }
                                onClick={() =>
                                  updateModelById(
                                    m.id,
                                    { max_output_tokens: p.value },
                                    true
                                  )
                                }
                              >
                                {p.label}
                              </button>
                            ))}
                          </div>
                        </div>
                        <TokenSizeInput
                          value={m.max_output_tokens}
                          onCommit={(next) =>
                            updateModelById(m.id, { max_output_tokens: next }, true)
                          }
                          placeholder="如 8K、32K、64K"
                          ariaLabel={`${m.id} 最大输出`}
                        />
                      </div>
                    </div>

                    <div class="model-drawer-section">
                      <div class="model-drawer-inline">
                        <span class="model-drawer-label">能力</span>
                        <div class="model-drawer-chips">
                          <button
                            type="button"
                            class={m.supports_vision ? 'cap-chip active' : 'cap-chip'}
                            aria-pressed={!!m.supports_vision}
                            onClick={() =>
                              updateModelById(
                                m.id,
                                { supports_vision: !m.supports_vision },
                                true
                              )
                            }
                          >
                            视觉
                          </button>
                          <button
                            type="button"
                            class={m.supports_reasoning ? 'cap-chip active' : 'cap-chip'}
                            aria-pressed={m.supports_reasoning}
                            onClick={() => toggleModelReasoning(m)}
                          >
                            推理
                          </button>
                          <button
                            type="button"
                            class={m.supports_tools ? 'cap-chip active' : 'cap-chip'}
                            aria-pressed={m.supports_tools}
                            onClick={() =>
                              updateModelById(
                                m.id,
                                { supports_tools: !m.supports_tools },
                                true
                              )
                            }
                          >
                            工具
                          </button>
                        </div>
                      </div>

                      {m.supports_reasoning && (
                        <div class="model-drawer-inline model-drawer-reasoning-row">
                          <span class="model-drawer-label">推理档位</span>
                          <div class="model-drawer-chips">
                            {getReasoningLevelChips(levels).map((chip) => (
                              <button
                                key={chip.value}
                                type="button"
                                class={[
                                  'cap-chip mono',
                                  chip.active ? 'active' : '',
                                  chip.custom ? 'reasoning-custom-chip' : '',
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
                                  updateModelById(
                                    m.id,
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
                                  <span
                                    class="reasoning-custom-chip-x"
                                    aria-hidden="true"
                                  >
                                    ×
                                  </span>
                                )}
                              </button>
                            ))}
                            <CustomReasoningLevelInput
                              modelId={m.id}
                              onAdd={(lvl) => {
                                const next = addCustomReasoningLevel(
                                  m.reasoning_levels,
                                  lvl
                                );
                                if (!sameStringArray(next, m.reasoning_levels)) {
                                  updateModelById(
                                    m.id,
                                    { reasoning_levels: next },
                                    true
                                  );
                                }
                              }}
                            />
                            {levels.length === 0 && (
                              <span class="model-drawer-hint">留空跟随默认</span>
                            )}
                          </div>
                        </div>
                      )}
                    </div>

                    <div class="model-drawer-section">
                      <span class="model-drawer-label">定价 ($/1M Tokens)</span>
                      <div class="model-drawer-grid-4">
                        <label class="model-price-field">
                          <span>输入</span>
                          <DecimalInput
                            value={m.input_price_per_m}
                            ariaLabel={`${m.id} 输入价格`}
                            onCommit={(v) =>
                              updateModelById(m.id, { input_price_per_m: v }, true)
                            }
                          />
                        </label>
                        <label class="model-price-field">
                          <span>输出</span>
                          <DecimalInput
                            value={m.output_price_per_m}
                            ariaLabel={`${m.id} 输出价格`}
                            onCommit={(v) =>
                              updateModelById(m.id, { output_price_per_m: v }, true)
                            }
                          />
                        </label>
                        <label class="model-price-field">
                          <span>缓存读</span>
                          <DecimalInput
                            value={m.cached_input_price_per_m}
                            ariaLabel={`${m.id} 缓存读价格`}
                            onCommit={(v) =>
                              updateModelById(
                                m.id,
                                { cached_input_price_per_m: v },
                                true
                              )
                            }
                          />
                        </label>
                        <label class="model-price-field">
                          <span>缓存写</span>
                          <DecimalInput
                            value={m.cache_write_price_per_m ?? 0}
                            ariaLabel={`${m.id} 缓存写价格`}
                            onCommit={(v) =>
                              updateModelById(
                                m.id,
                                { cache_write_price_per_m: v },
                                true
                              )
                            }
                          />
                        </label>
                      </div>
                    </div>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
