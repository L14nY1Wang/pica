import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import { api, isAbortError } from '../api';
import type {
  CustomRule,
  RedactConfig,
  RedactMode,
  RedactSummary,
  RedactTestResponse,
  RedactionEventRecord,
} from '../types';
import {
  PlusIcon,
  RefreshIcon,
  TrashIcon,
} from '../icons';
import {
  REDACT_MODE_META,
  actionDotTone,
  formatDateTime,
  formatRelativeTime,
} from '../utils';
import { CopyButton } from './CopyButton';
import { TagEditor } from './TagEditor';

interface RedactViewProps {
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  refreshSignal?: number;
  onRefreshingChange?: (busy: boolean) => void;
}

const SAMPLE_TEXT = [
  '请帮我排查上线问题，临时测试凭据如下：',
  'Anthropic Key: sk-ant-api03-demo1234567890abcdef1234',
  'AWS Access Key: AKIAIOSFODNN7EXAMPLE',
  '联系邮箱：alice.chen@acme-corp.io',
  '测试卡号：4532 0151 1283 0366',
  '内部代号：TOPSECRET_PROJECT',
].join('\n');

const REDACT_MODES: RedactMode[] = ['off', 'redact', 'warn', 'block'];

type AuditFilter = 'all' | 'secret' | 'email' | 'pii' | 'custom';

const AUDIT_FILTERS: Array<[AuditFilter, string]> = [
  ['all', '全部'],
  ['secret', '密钥'],
  ['email', '邮箱'],
  ['pii', 'PII'],
  ['custom', '自定义'],
];

const KNOWN_SECRET_KINDS = new Set([
  'PRIVATE_KEY',
  'SSH_PUBLIC_KEY',
  'PICA_KEY',
  'ANTHROPIC_KEY',
  'OPENROUTER_KEY',
  'OPENAI_KEY',
  'HF_TOKEN',
  'GOOGLE_KEY',
  'GITHUB_TOKEN',
  'AWS_KEY',
  'SLACK_TOKEN',
  'STRIPE_KEY',
  'JWT',
  'URL_CREDENTIAL',
  'BEARER_TOKEN',
  'SECRET_ASSIGNMENT',
]);

const KNOWN_PII_KINDS = new Set([
  'CN_ID',
  'CREDIT_CARD',
  'PHONE',
  'PRIVATE_IP',
  'FILE_PATH',
  'INTERNAL_DOMAIN',
]);

function classifyKind(kind: string): Exclude<AuditFilter, 'all'> {
  const k = (kind || '').trim().toUpperCase();
  if (k === 'EMAIL') return 'email';
  if (
    KNOWN_PII_KINDS.has(k) ||
    k.includes('ID_CARD') ||
    k.includes('BANK_CARD')
  ) {
    return 'pii';
  }
  if (KNOWN_SECRET_KINDS.has(k)) return 'secret';
  return 'custom';
}

function renderRedactedTokens(text: string): ComponentChildren {
  const splitRe = /(\{\{PICA_[A-Z0-9_]{1,30}_[0-9a-f]{8}\}\})/g;
  const parts = text.split(splitRe);
  return parts.map((part, idx) => {
    if (/^\{\{PICA_[A-Z0-9_]{1,30}_[0-9a-f]{8}\}\}$/.test(part)) {
      return (
        <span key={idx} class="pica-token mono">
          {part}
        </span>
      );
    }
    return <span key={idx}>{part}</span>;
  });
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
  const [auditFilter, setAuditFilter] = useState<AuditFilter>('all');

  const [ruleMode, setRuleMode] = useState<'prefix' | 'regex'>('prefix');
  const [ruleName, setRuleName] = useState('');
  const [rulePrefix, setRulePrefix] = useState('');
  const [rulePattern, setRulePattern] = useState('');
  const [ruleKind, setRuleKind] = useState('custom');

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

  function addCustomRule() {
    const name = ruleName.trim();
    if (!name) return;
    const kind = ruleKind.trim() || 'custom';
    let rule: CustomRule;
    if (ruleMode === 'prefix') {
      const prefix = rulePrefix.trim();
      if (prefix.length < 3 || prefix.length > 64) return;
      rule = {
        name,
        kind,
        prefix,
        pattern: '',
        enabled: true,
      };
    } else {
      const pattern = rulePattern.trim();
      if (!pattern) return;
      rule = {
        name,
        kind,
        prefix: null,
        pattern,
        enabled: true,
      };
    }
    setConfig((prev) =>
      prev ? { ...prev, custom_regexes: [...prev.custom_regexes, rule] } : prev
    );
    setRuleName('');
    setRulePrefix('');
    setRulePattern('');
    setRuleKind('custom');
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

  const auditCounts = useMemo(() => {
    const counts: Record<AuditFilter, number> = {
      all: events.length,
      secret: 0,
      email: 0,
      pii: 0,
      custom: 0,
    };
    for (const ev of events) {
      counts[classifyKind(ev.kind)] += 1;
    }
    return counts;
  }, [events]);

  const filteredEvents = useMemo(() => {
    if (auditFilter === 'all') return events;
    return events.filter((ev) => classifyKind(ev.kind) === auditFilter);
  }, [events, auditFilter]);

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
  const dailyCounts = summary?.daily_counts || [];
  const maxDaily = Math.max(1, ...dailyCounts.map((d) => d.count));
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

  const chartSvgW = Math.max(240, dailyCounts.length * 28);

  return (
    <div class="page-stack">
      {/* Page Header */}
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
            <div class="redact-unsaved-group">
              <span class="redact-unsaved-pill">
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

      {/* 4-Column Hairline KPI Strip */}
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

      {/* Split Tactile Studio: Left Rules | Right Live Playground */}
      <div class="redact-workspace">
        {/* Left: Rule Switches & Custom Rule Editors */}
        <section class="panel-flat">
          <div class="panel-head">
            <h2 class="section-title">规则</h2>
            <span class="tiny-text">
              {dirty ? '未保存' : '已同步'}
            </span>
          </div>

          <div class="panel-body stack">
            <div class="settings-panel">
              <div class="settings-row">
                <div class="settings-row-label">密钥与令牌</div>
                <div class="settings-row-control" style={{ alignItems: 'flex-end' }}>
                  <label class="switch">
                    <input
                      type="checkbox"
                      checked={config.detect_secrets}
                      onChange={(e) =>
                        patchConfig({
                          detect_secrets: (e.currentTarget as HTMLInputElement).checked,
                        })
                      }
                    />
                    <span class="switch-track" />
                  </label>
                </div>
              </div>

              <div class="settings-row">
                <div class="settings-row-label">敏感 PII</div>
                <div class="settings-row-control" style={{ alignItems: 'flex-end' }}>
                  <label class="switch">
                    <input
                      type="checkbox"
                      checked={config.detect_pii}
                      onChange={(e) =>
                        patchConfig({
                          detect_pii: (e.currentTarget as HTMLInputElement).checked,
                        })
                      }
                    />
                    <span class="switch-track" />
                  </label>
                </div>
              </div>

              <div class="settings-row">
                <div class="settings-row-label">内网 IP · RFC1918</div>
                <div class="settings-row-control" style={{ alignItems: 'flex-end' }}>
                  <label class="switch">
                    <input
                      type="checkbox"
                      checked={config.detect_private_ips !== false}
                      onChange={(e) =>
                        patchConfig({
                          detect_private_ips: (e.currentTarget as HTMLInputElement).checked,
                        })
                      }
                    />
                    <span class="switch-track" />
                  </label>
                </div>
              </div>

              <div class="settings-row">
                <div class="settings-row-label">本机用户路径</div>
                <div class="settings-row-control" style={{ alignItems: 'flex-end' }}>
                  <label class="switch">
                    <input
                      type="checkbox"
                      checked={Boolean(config.detect_file_paths)}
                      onChange={(e) =>
                        patchConfig({
                          detect_file_paths: (e.currentTarget as HTMLInputElement).checked,
                        })
                      }
                    />
                    <span class="switch-track" />
                  </label>
                </div>
              </div>

              <div class="settings-row">
                <div class="settings-row-label">
                  <label for="redact-ttl">会话 TTL</label>
                </div>
                <div class="settings-row-control">
                  <div class="input-inline">
                    <input
                      id="redact-ttl"
                      type="number"
                      min={60}
                      class="input mono ttl-input"
                      value={config.session_ttl_secs}
                      onInput={(e) =>
                        patchConfig({
                          session_ttl_secs: Math.max(
                            60,
                            Number((e.currentTarget as HTMLInputElement).value) || 3600
                          ),
                        })
                      }
                    />
                    <span class="tiny-text">秒</span>
                  </div>
                </div>
              </div>
            </div>

            <details class="config-details" open>
              <summary>
                <span>自定义词</span>
                <span class="tiny-text mono">{config.custom_terms.length}</span>
              </summary>
              <div class="details-body">
                <TagEditor
                  values={config.custom_terms}
                  onChange={(next) => patchConfig({ custom_terms: next })}
                  placeholder="加入敏感词条"
                  emptyHint="无"
                />
              </div>
            </details>

            <details class="config-details" open={config.custom_regexes.length > 0}>
              <summary>
                <span>自定义前缀 / 正则</span>
                <span class="tiny-text mono">{config.custom_regexes.length}</span>
              </summary>
              <div class="details-body stack" style={{ gap: '8px' }}>
                {config.custom_regexes.length === 0 ? (
                  <span class="field-hint">无</span>
                ) : (
                  config.custom_regexes.map((r, idx) => {
                    const prefixVal = (r.prefix || '').trim();
                    return (
                      <div key={`${r.name}:${idx}`} class="regex-row">
                        <div style={{ minWidth: 0, flex: 1 }}>
                          <div class="row-wrap" style={{ gap: '6px' }}>
                            <strong style={{ fontSize: '12.5px' }}>{r.name}</strong>
                            <span class="tiny-text mono">{r.kind}</span>
                          </div>
                          <div class="rule-badge-wrap">
                            {prefixVal ? (
                              <span class="rule-kind-badge prefix mono">
                                前缀 {prefixVal}*
                              </span>
                            ) : (
                              <span class="rule-kind-badge regex mono">
                                正则 /{r.pattern}/
                              </span>
                            )}
                          </div>
                        </div>
                        <label class="switch">
                          <input
                            type="checkbox"
                            checked={r.enabled}
                            onChange={(e) => {
                              const checked = (e.currentTarget as HTMLInputElement).checked;
                              patchConfig({
                                custom_regexes: config.custom_regexes.map((item, i) =>
                                  i === idx ? { ...item, enabled: checked } : item
                                ),
                              });
                            }}
                          />
                          <span class="switch-track" />
                        </label>
                        <button
                          type="button"
                          class="icon-btn danger"
                          title="移除"
                          aria-label="移除"
                          onClick={() =>
                            patchConfig({
                              custom_regexes: config.custom_regexes.filter((_, i) => i !== idx),
                            })
                          }
                        >
                          <TrashIcon size={13} />
                        </button>
                      </div>
                    );
                  })
                )}

                <div class="regex-adder stack" style={{ gap: '7px' }}>
                  <div class="rule-mode-row">
                    <div class="seg-group" role="tablist" aria-label="规则匹配方式">
                      <button
                        type="button"
                        role="tab"
                        aria-selected={ruleMode === 'prefix'}
                        class={ruleMode === 'prefix' ? 'seg-btn active' : 'seg-btn'}
                        onClick={() => setRuleMode('prefix')}
                      >
                        前缀匹配（免写正则）
                      </button>
                      <button
                        type="button"
                        role="tab"
                        aria-selected={ruleMode === 'regex'}
                        class={ruleMode === 'regex' ? 'seg-btn active' : 'seg-btn'}
                        onClick={() => setRuleMode('regex')}
                      >
                        正则表达式
                      </button>
                    </div>
                  </div>
                  <div class="grid-2">
                    <input
                      class="input"
                      placeholder="名称"
                      value={ruleName}
                      onInput={(e) => setRuleName((e.currentTarget as HTMLInputElement).value)}
                    />
                    <input
                      class="input"
                      placeholder="类型"
                      value={ruleKind}
                      onInput={(e) => setRuleKind((e.currentTarget as HTMLInputElement).value)}
                    />
                  </div>
                  <div class="input-inline">
                    {ruleMode === 'prefix' ? (
                      <input
                        class="input mono"
                        placeholder="前缀，如 mycorp_（至少 3 位）"
                        minLength={3}
                        maxLength={64}
                        value={rulePrefix}
                        onInput={(e) => setRulePrefix((e.currentTarget as HTMLInputElement).value)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') {
                            e.preventDefault();
                            addCustomRule();
                          }
                        }}
                      />
                    ) : (
                      <input
                        class="input mono"
                        placeholder="正则，如 INT-[0-9]{6}"
                        value={rulePattern}
                        onInput={(e) => setRulePattern((e.currentTarget as HTMLInputElement).value)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') {
                            e.preventDefault();
                            addCustomRule();
                          }
                        }}
                      />
                    )}
                    <button
                      type="button"
                      class="btn btn-sm"
                      disabled={
                        !ruleName.trim() ||
                        (ruleMode === 'prefix'
                          ? rulePrefix.trim().length < 3 || rulePrefix.trim().length > 64
                          : !rulePattern.trim())
                      }
                      onClick={addCustomRule}
                    >
                      <PlusIcon size={11} />
                      <span>添加</span>
                    </button>
                  </div>
                  {ruleMode === 'prefix' &&
                    rulePrefix.trim().length > 0 &&
                    rulePrefix.trim().length < 3 && (
                      <span class="tiny-text status-text warn">前缀至少需要 3 个字符</span>
                    )}
                </div>
              </div>
            </details>

            <details class="config-details">
              <summary>
                <span>白名单</span>
                <span class="tiny-text mono">{config.never_redact.length}</span>
              </summary>
              <div class="details-body">
                <TagEditor
                  values={config.never_redact}
                  onChange={(next) => patchConfig({ never_redact: next })}
                  placeholder="域名 / 精确值 / 通配，如 acme.com、192.168.1.*"
                  emptyHint="无"
                />
              </div>
            </details>
          </div>
        </section>

        {/* Right: Live Interactive Playground */}
        <section class="panel-flat">
          <div class="panel-head">
            <h2 class="section-title">实时演练</h2>
            <div class="row-wrap" style={{ gap: '6px' }}>
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onClick={() => {
                  setTestInput(SAMPLE_TEXT);
                  void runTest(SAMPLE_TEXT, config);
                }}
              >
                填入示例
              </button>
              <button
                type="button"
                class="btn btn-primary btn-xs"
                disabled={testing || !testInput.trim()}
                onClick={() => void runTest(testInput, config)}
              >
                {testing ? '演练中…' : '演练'}
              </button>
            </div>
          </div>

          <div class="panel-body stack">
            <textarea
              id="redact-test-input"
              class="textarea mono"
              style={{ minHeight: '104px' }}
              value={testInput}
              placeholder="输入或粘贴待检测文本"
              aria-label="待检测文本"
              onInput={(e) => setTestInput((e.currentTarget as HTMLTextAreaElement).value)}
            />

            {testError && <div class="callout callout-danger">{testError}</div>}

            {testResult && (
              <div class="diag-results stack">
                {testResult.matches.length > 0 && (
                  <div class="diag-badge-row">
                    {testResult.matches.map((m, idx) => (
                      <span
                        key={`${m.kind}:${idx}`}
                        class="badge badge-mono"
                        title={`长度 ${m.value_len} · ${m.prefix_hint}`}
                      >
                        <span class={`status-dot ${actionDotTone(m.action)}`} />
                        <span>{m.kind}</span>
                      </span>
                    ))}
                  </div>
                )}

                <div class="diag-box">
                  <div class="diag-box-head">
                    <span class="diag-label">出站预览</span>
                    <div class="row-wrap" style={{ gap: '6px' }}>
                      {testResult.matches.length === 0 ? (
                        <>
                          <span class="tiny-text">未命中</span>
                          {canQuickAddTerm && (
                            <button
                              type="button"
                              class="btn btn-xs"
                              onClick={handleQuickAddTerm}
                            >
                              <PlusIcon size={11} />
                              <span>设为自定义词</span>
                            </button>
                          )}
                        </>
                      ) : (
                        <>
                          <span class="tiny-text mono">{testResult.matches.length} 处</span>
                          <CopyButton text={testResult.redacted} compact />
                        </>
                      )}
                    </div>
                  </div>
                  <div class="diag-pre mono">
                    {testResult.redacted ? renderRedactedTokens(testResult.redacted) : '—'}
                  </div>
                </div>

                <div class="diag-box">
                  <div class="diag-box-head">
                    <span class="diag-label">还原校验</span>
                    {testResult.blocked ? (
                      <span class="status-inline tiny-text">
                        <span class="status-dot danger" />
                        <span class="status-text danger">已拦截</span>
                      </span>
                    ) : activeMode === 'off' ? (
                      <span class="status-inline tiny-text">
                        <span class="status-dot muted" />
                        <span class="status-text muted">已关闭</span>
                      </span>
                    ) : testResult.matches.length === 0 ? (
                      <span class="status-inline tiny-text">
                        <span class="status-dot muted" />
                        <span class="status-text muted">未命中</span>
                      </span>
                    ) : activeMode === 'warn' ? (
                      <span class="status-inline tiny-text">
                        <span class="status-dot warn" />
                        <span class="status-text warn">仅告警</span>
                      </span>
                    ) : testResult.restored === testInput ? (
                      <span class="status-inline tiny-text">
                        <span class="status-dot ok" />
                        <span class="status-text ok">100% 还原</span>
                      </span>
                    ) : (
                      <span class="status-inline tiny-text">
                        <span class="status-dot warn" />
                        <span class="status-text warn">不一致</span>
                      </span>
                    )}
                  </div>
                  <div class="diag-pre restored mono">{testResult.restored || '—'}</div>
                </div>
              </div>
            )}
          </div>
        </section>
      </div>

      {/* Bottom 1: Monochrome Daily Hit Column Chart */}
      <section class="panel-flat">
        <div class="panel-head">
          <div class="row-wrap" style={{ gap: '8px' }}>
            <h2 class="section-title">命中趋势</h2>
            <span class="tiny-text mono">{totalEvents.toLocaleString('en-US')}</span>
          </div>
          <div class="seg-group">
            <button
              type="button"
              class={days === 7 ? 'seg-btn active' : 'seg-btn'}
              onClick={() => setDays(7)}
            >
              7 天
            </button>
            <button
              type="button"
              class={days === 30 ? 'seg-btn active' : 'seg-btn'}
              onClick={() => setDays(30)}
            >
              30 天
            </button>
          </div>
        </div>

        <div class="panel-body">
          {dailyCounts.length === 0 ? (
            <div class="muted-text" style={{ textAlign: 'center', padding: '12px 0' }}>
              暂无趋势数据
            </div>
          ) : (
            <div>
              <svg
                class="mini-bar-svg"
                viewBox={`0 0 ${chartSvgW} 64`}
                preserveAspectRatio="none"
                role="img"
                aria-label="每日脱敏量"
              >
                <line
                  x1="0"
                  y1="59.5"
                  x2={chartSvgW}
                  y2="59.5"
                  stroke="var(--border)"
                  stroke-width="1"
                />
                {dailyCounts.map((d, i) => {
                  const colW = chartSvgW / dailyCounts.length;
                  const barW = Math.max(4, Math.min(18, colW * 0.56));
                  const barH = d.count > 0 ? Math.max(4, (d.count / maxDaily) * 52) : 2;
                  const x = i * colW + (colW - barW) / 2;
                  const y = 59 - barH;
                  return (
                    <rect
                      key={`${d.label}-${i}`}
                      x={x}
                      y={y}
                      width={barW}
                      height={barH}
                      rx={1}
                      fill={d.count > 0 ? 'var(--ink-solid)' : 'var(--border)'}
                    >
                      <title>{`${d.label}：${d.count}`}</title>
                    </rect>
                  );
                })}
              </svg>
              <div
                class="row-between mono tiny-text"
                style={{ marginTop: '6px' }}
              >
                <span>{dailyCounts[0]?.label.slice(-5)}</span>
                <span>今天</span>
              </div>
            </div>
          )}
        </div>
      </section>

      {/* Bottom 2: Recent Redaction Audit Ledger */}
      <section class="ledger-card">
        <div class="ledger-card-head">
          <div class="row-wrap" style={{ gap: '8px' }}>
            <h2 class="section-title">审计记录</h2>
            <span class="tiny-text mono">{events.length}</span>
          </div>
          <div class="row-wrap" style={{ gap: '8px' }}>
            <div class="seg-group">
              {AUDIT_FILTERS.map(([id, label]) => (
                <button
                  key={id}
                  type="button"
                  class={auditFilter === id ? 'seg-btn active' : 'seg-btn'}
                  onClick={() => setAuditFilter(id)}
                >
                  {label}
                  {auditCounts[id] > 0 ? ` ${auditCounts[id]}` : ''}
                </button>
              ))}
            </div>
            <button
              type="button"
              class="btn btn-ghost btn-xs"
              onClick={refreshAuditOnly}
            >
              <RefreshIcon size={12} />
              <span>刷新</span>
            </button>
          </div>
        </div>

        {filteredEvents.length === 0 ? (
          <div class="panel-body">
            <div class="muted-text" style={{ textAlign: 'center', padding: '16px 0' }}>
              暂无记录
            </div>
          </div>
        ) : (
          <div class="ledger-scroll">
            <table class="ledger-table">
              <thead>
                <tr>
                  <th>时间</th>
                  <th>请求</th>
                  <th>类型</th>
                  <th>动作</th>
                  <th class="col-right">长度</th>
                  <th class="col-right">前缀</th>
                </tr>
              </thead>
              <tbody>
                {filteredEvents.slice(0, 40).map((ev, idx) => {
                  const shortId = ev.request_id.replace(/^req[-_]?/i, '').slice(0, 8);
                  const tone = actionDotTone(ev.action);
                  return (
                    <tr key={`${ev.id ?? ev.ts}:${idx}`}>
                      <td class="nowrap muted-text" title={formatDateTime(ev.ts)}>
                        {formatRelativeTime(ev.ts)}
                      </td>
                      <td class="mono muted-text">#{shortId}</td>
                      <td>
                        <span class="badge badge-mono">{ev.kind}</span>
                      </td>
                      <td>
                        <span class="status-inline mono">
                          <span class={`status-dot ${tone}`} />
                          <span>{ev.action}</span>
                        </span>
                      </td>
                      <td class="col-right mono muted-text">{ev.value_len}</td>
                      <td class="col-right mono muted-text">{ev.prefix_hint}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
}
