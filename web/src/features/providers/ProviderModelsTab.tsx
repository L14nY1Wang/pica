import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api } from '../../lib/api';
import {
  DEFAULT_REASONING_LEVELS,
  type ModelTestState,
  enrichModelFromCatalog,
  normalizeModelForEdit,
} from '../../lib/catalogMatch.ts';
import type { ModelInfo, ProviderTestResult, ProviderWithStatus } from '../../lib/types';
import { proxyResolvedLabel } from '../../lib/utils/index.ts';
import { ModelBatchTestBar } from './ModelBatchTestBar';
import { ModelRowItem } from './ModelRowItem';
import styles from './providers.module.css';

export interface ProviderModelsTabProps {
  providerId: string;
  models: ModelInfo[];
  keyBusy: boolean;
  onModelsChange: (updater: (prev: ModelInfo[]) => ModelInfo[]) => void;
  onProviderFetched: (updated: ProviderWithStatus) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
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
    if (
      modelSearch.trim() &&
      !mid.toLowerCase().includes(modelSearch.trim().toLowerCase())
    ) {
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
      <ModelBatchTestBar
        modelSearch={modelSearch}
        newModelId={newModelId}
        totalCount={models.length}
        filteredCount={filteredModels.length}
        enabledCount={enabledModelCount}
        enabledTargetCount={enabledTargetModels.length}
        addingModel={addingModel}
        fetchingModels={fetchingModels}
        matchingModels={matchingModels}
        keyBusy={keyBusy}
        batchTesting={batchTesting}
        fetchResult={fetchResult}
        matchFeedback={matchFeedback}
        modelTestStats={modelTestStats}
        allFilteredEnabled={allFilteredEnabled}
        allFilteredDisabled={allFilteredDisabled}
        onModelSearchChange={setModelSearch}
        onNewModelIdChange={setNewModelId}
        onAutoMatch={() => void handleAutoMatchModels()}
        onFetchModels={() => void handleFetchModels()}
        onStartBatchTest={() => void handleBatchTestModels()}
        onStopBatchTest={handleStopBatchTest}
        onAddModel={() => void addModel()}
        onDisableFailed={disableFailedModels}
        onSetFilteredEnabled={setFilteredModelsEnabled}
      />

      {filteredModels.length === 0 ? (
        <div class="empty-state">无模型</div>
      ) : (
        <div class={styles.modelLedger}>
          {filteredModels.map((m) => (
            <ModelRowItem
              key={m.id}
              model={m}
              expanded={!!expandedModels[m.id]}
              testEntry={modelTests[m.id]}
              onToggleExpanded={() => toggleModelExpanded(m.id)}
              onUpdate={(patch, markModified) =>
                updateModelById(m.id, patch, markModified)
              }
              onToggleReasoning={() => toggleModelReasoning(m)}
              onTest={() => void handleTestSingleModel(m)}
              onRemove={() => removeModel(m.id)}
            />
          ))}
        </div>
      )}
    </div>
  );
}
