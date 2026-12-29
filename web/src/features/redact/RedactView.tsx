import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type {
  RedactConfig,
  RedactMode,
  RedactSummary,
  RedactTestResponse,
  RedactionEventRecord,
} from '../../lib/types';
import { REDACT_MODE_META } from '../../lib/utils/index.ts';
import { REDACT_MODES } from './helpers';
import { RedactAuditPanel } from './RedactAuditPanel';
import { RedactPlayground } from './RedactPlayground';
import { RedactRulesPanel } from './RedactRulesPanel';
import styles from './redact.module.css';

export interface RedactViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
}

export function RedactView({
  onNotify,
  refreshSignal = 0,
  onRefreshingChange,
}: RedactViewProps) {
  const [days, setDays] = useState<7 | 30>(7);
  const [config, setConfig] = useState<RedactConfig | null>(null);
  const [savedSnapshot, setSavedSnapshot] = useState<string>('');
  const [summary, setSummary] = useState<RedactSummary | null>(null);
  const [events, setEvents] = useState<RedactionEventRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);

  const [testInput, setTestInput] = useState('');
  const [testResult, setTestResult] = useState<RedactTestResponse | null>(null);
  const [testError, setTestError] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);

  const testSeqRef = useRef(0);
  const reqSeqRef = useRef(0);
  const hasLoadedConfigRef = useRef(false);
  const prevRefreshSignalRef = useRef(refreshSignal);
  const isDirtyRef = useRef(false);
  const manualAbortRef = useRef<AbortController | null>(null);

  isDirtyRef.current = config !== null && JSON.stringify(config) !== savedSnapshot;

  const load = useCallback(
    async (
      selectedDays: number,
      opts: { silent?: boolean; preserveDraft?: boolean; signal?: AbortSignal } = {}
    ) => {
      const { silent = false, preserveDraft = false, signal } = opts;
      const seq = ++reqSeqRef.current;
      if (!silent) {
        setLoading(true);
      }
      onRefreshingChange?.(true);
      try {
        const res = await api.redact(selectedDays, signal);
        if (signal?.aborted || seq !== reqSeqRef.current) return;
        if (!preserveDraft || !hasLoadedConfigRef.current) {
          setConfig(res.config);
          setSavedSnapshot(JSON.stringify(res.config));
          hasLoadedConfigRef.current = true;
        }
        setSummary(res.summary || null);
        setEvents(res.recent_events || []);
      } catch (err) {
        if (signal?.aborted || isAbortError(err) || seq !== reqSeqRef.current) return;
        onNotify(err instanceof Error ? err.message : '加载失败', 'danger');
      } finally {
        if (!signal?.aborted && seq === reqSeqRef.current) {
          setLoading(false);
          onRefreshingChange?.(false);
        }
      }
    },
    [onNotify, onRefreshingChange]
  );

  useEffect(() => {
    const ac = new AbortController();
    const isGlobalRefresh = refreshSignal !== prevRefreshSignalRef.current;
    prevRefreshSignalRef.current = refreshSignal;
    const preserveDraft =
      hasLoadedConfigRef.current && (!isGlobalRefresh || isDirtyRef.current);
    void load(days, {
      silent: hasLoadedConfigRef.current,
      preserveDraft,
      signal: ac.signal,
    });
    return () => ac.abort();
  }, [load, days, refreshSignal]);

  useEffect(() => {
    return () => {
      manualAbortRef.current?.abort();
    };
  }, []);

  const refreshAuditOnly = useCallback(() => {
    manualAbortRef.current?.abort();
    const ac = new AbortController();
    manualAbortRef.current = ac;
    void load(days, { silent: true, preserveDraft: true, signal: ac.signal });
  }, [load, days]);

  const runTest = useCallback(async (text: string, draftConfig?: RedactConfig | null) => {
    const seq = ++testSeqRef.current;
    if (!text.trim()) {
      setTestResult(null);
      setTestError(null);
      return;
    }
    setTesting(true);
    try {
      const res = await api.testRedact(text, draftConfig ?? undefined);
      if (seq === testSeqRef.current) {
        setTestResult(res);
        setTestError(null);
      }
    } catch (err) {
      if (seq === testSeqRef.current) {
        setTestResult(null);
        setTestError(err instanceof Error ? err.message : '演练失败');
      }
    } finally {
      if (seq === testSeqRef.current) setTesting(false);
    }
  }, []);

  useEffect(() => {
    if (!testInput.trim()) {
      setTestResult(null);
      setTestError(null);
      return;
    }
    const id = window.setTimeout(() => {
      void runTest(testInput, config);
    }, 320);
    return () => window.clearTimeout(id);
  }, [testInput, config, runTest]);

  function patchConfig(patch: Partial<RedactConfig>) {
    setConfig((prev) => (prev ? { ...prev, ...patch } : prev));
  }

  function selectMode(mode: RedactMode) {
    patchConfig({
      mode,
      enabled: mode !== 'off',
    });
  }

  async function handleSave() {
    if (!config) return;
    setSaving(true);
    try {
      const saved = await api.saveRedact(config);
      const normalized = saved ?? config;
      setConfig(normalized);
      setSavedSnapshot(JSON.stringify(normalized));
      onNotify('已保存', 'ok');
      if (testInput.trim()) {
        void runTest(testInput, normalized);
      }
      refreshAuditOnly();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '保存失败', 'danger');
    } finally {
      setSaving(false);
    }
  }

  if (!config && loading) {
    return <div class="empty-state">加载中…</div>;
  }

  if (!config) {
    return (
      <div class="stack">
        <div class="callout callout-danger">加载失败</div>
        <div>
          <button
            type="button"
            class="btn btn-primary"
            onClick={() => void load(days, { silent: false, preserveDraft: false })}
          >
            重试
          </button>
        </div>
      </div>
    );
  }

  const dirty = JSON.stringify(config) !== savedSnapshot;
  const activeMode: RedactMode = config.enabled ? config.mode : 'off';
  const modeMeta = REDACT_MODE_META[activeMode];
  const modeDot =
    activeMode === 'redact'
      ? 'ok'
      : activeMode === 'warn'
        ? 'warn'
        : activeMode === 'block'
          ? 'danger'
          : 'muted';

  const totalEvents = summary?.total_events ?? 0;
  const uniqueRequests = summary?.unique_requests ?? 0;
  const customRuleCount = config.custom_terms.length + config.custom_regexes.length;

  const trimmedTestInput = testInput.trim();
  const canQuickAddTerm =
    !!testResult &&
    testResult.matches.length === 0 &&
    activeMode !== 'off' &&
    trimmedTestInput.length >= 3 &&
    trimmedTestInput.length <= 64 &&
    !testInput.includes('\n') &&
    !config.custom_terms.includes(trimmedTestInput);

  function handleQuickAddTerm() {
    if (!config || !canQuickAddTerm) return;
    patchConfig({
      custom_terms: [...config.custom_terms, trimmedTestInput],
    });
    onNotify(`已加入「${trimmedTestInput}」`, 'info');
  }

  return (
    <div class="page-stack">
      <header class="page-head">
        <h1 class="page-title">脱敏</h1>
        <div class="page-head-actions">
          <div class="seg-group" role="tablist" aria-label="脱敏模式">
            {REDACT_MODES.map((m) => {
              const meta = REDACT_MODE_META[m];
              return (
                <button
                  key={m}
                  type="button"
                  role="tab"
                  aria-selected={activeMode === m}
                  class={activeMode === m ? 'seg-btn active' : 'seg-btn'}
                  title={meta.desc}
                  onClick={() => selectMode(m)}
                >
                  {meta.short}
                </button>
              );
            })}
          </div>
          {dirty && (
            <div class={styles.redactUnsavedGroup}>
              <span class={styles.redactUnsavedPill}>
                <span class="status-dot warn" />
                <span>有未保存更改</span>
              </span>
              <button
                type="button"
                class="btn btn-primary btn-sm"
                disabled={saving}
                onClick={() => void handleSave()}
              >
                {saving ? '保存中…' : '保存'}
              </button>
            </div>
          )}
        </div>
      </header>

      <section class="kpi-strip" aria-label="脱敏概览">
        <div class="kpi-cell">
          <span class="kpi-label">当前模式</span>
          <span class="kpi-value">{modeMeta.short}</span>
          <span class="kpi-sub">
            <span class="status-inline">
              <span class={`status-dot ${modeDot}`} />
              <span>{modeMeta.desc}</span>
            </span>
          </span>
        </div>

        <div class="kpi-cell">
          <span class="kpi-label">{days}日命中</span>
          <span class="kpi-value">{totalEvents.toLocaleString('en-US')}</span>
          <span class="kpi-sub">近 {days} 天脱敏处数</span>
        </div>

        <div class="kpi-cell">
          <span class="kpi-label">涉及请求</span>
          <span class="kpi-value">{uniqueRequests.toLocaleString('en-US')}</span>
          <span class="kpi-sub">
            {totalEvents > 0 && uniqueRequests > 0
              ? `均 ${(totalEvents / uniqueRequests).toFixed(1)} 处/请求`
              : '暂无命中'}
          </span>
        </div>

        <div class="kpi-cell">
          <span class="kpi-label">自定义规则</span>
          <span class="kpi-value">{customRuleCount}</span>
          <span class="kpi-sub">
            {config.custom_terms.length} 词 · {config.custom_regexes.length} 规则
          </span>
        </div>
      </section>

      <div class={styles.redactWorkspace}>
        <RedactRulesPanel
          config={config}
          dirty={dirty}
          onPatchConfig={patchConfig}
        />
        <RedactPlayground
          activeMode={activeMode}
          testInput={testInput}
          testResult={testResult}
          testError={testError}
          testing={testing}
          canQuickAddTerm={canQuickAddTerm}
          onInputChange={setTestInput}
          onRunTest={(text) => void runTest(text, config)}
          onQuickAddTerm={handleQuickAddTerm}
        />
      </div>

      <RedactAuditPanel
        days={days}
        summary={summary}
        events={events}
        onChangeDays={setDays}
        onRefreshAudit={refreshAuditOnly}
      />
    </div>
  );
}
