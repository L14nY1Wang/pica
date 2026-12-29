import type { ComponentChildren } from 'preact';
import type { RedactMode, RedactTestResponse } from '../../lib/types';
import { actionDotTone } from '../../lib/utils/index.ts';
import { CopyButton } from '../../ui/CopyButton';
import { PlusIcon } from '../../ui/icons';
import { SAMPLE_TEXT } from './helpers';
import styles from './redact.module.css';

export interface RedactPlaygroundProps {
  activeMode: RedactMode;
  testInput: string;
  testResult: RedactTestResponse | null;
  testError: string | null;
  testing: boolean;
  canQuickAddTerm: boolean;
  onInputChange: (value: string) => void;
  onRunTest: (text: string) => void;
  onQuickAddTerm: () => void;
}

function renderRedactedTokens(text: string): ComponentChildren {
  const splitRe = /(\{\{PICA_[A-Z0-9_]{1,30}_[0-9a-f]{8}\}\})/g;
  const parts = text.split(splitRe);
  return parts.map((part, idx) => {
    if (/^\{\{PICA_[A-Z0-9_]{1,30}_[0-9a-f]{8}\}\}$/.test(part)) {
      return (
        <span key={idx} class={`${styles.picaToken} mono`}>
          {part}
        </span>
      );
    }
    return <span key={idx}>{part}</span>;
  });
}

export function RedactPlayground({
  activeMode,
  testInput,
  testResult,
  testError,
  testing,
  canQuickAddTerm,
  onInputChange,
  onRunTest,
  onQuickAddTerm,
}: RedactPlaygroundProps) {
  return (
    <section class="panel-flat">
      <div class="panel-head">
        <h2 class="section-title">实时演练</h2>
        <div class="row-wrap" style={{ gap: '6px' }}>
          <button
            type="button"
            class="btn btn-ghost btn-xs"
            onClick={() => {
              onInputChange(SAMPLE_TEXT);
              onRunTest(SAMPLE_TEXT);
            }}
          >
            填入示例
          </button>
          <button
            type="button"
            class="btn btn-primary btn-xs"
            disabled={testing || !testInput.trim()}
            onClick={() => onRunTest(testInput)}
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
          onInput={(e) => onInputChange((e.currentTarget as HTMLTextAreaElement).value)}
        />

        {testError && <div class="callout callout-danger">{testError}</div>}

        {testResult && (
          <div class={`${styles.diagResults} stack`}>
            {testResult.matches.length > 0 && (
              <div class={styles.diagBadgeRow}>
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

            <div class={styles.diagBox}>
              <div class={styles.diagBoxHead}>
                <span class={styles.diagLabel}>出站预览</span>
                <div class="row-wrap" style={{ gap: '6px' }}>
                  {testResult.matches.length === 0 ? (
                    <>
                      <span class="tiny-text">未命中</span>
                      {canQuickAddTerm && (
                        <button
                          type="button"
                          class="btn btn-xs"
                          onClick={onQuickAddTerm}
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
              <div class={`${styles.diagPre} mono`}>
                {testResult.redacted ? renderRedactedTokens(testResult.redacted) : '—'}
              </div>
            </div>

            <div class={styles.diagBox}>
              <div class={styles.diagBoxHead}>
                <span class={styles.diagLabel}>还原校验</span>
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
              <div class={`${styles.diagPre} ${styles.restored} mono`}>
                {testResult.restored || '—'}
              </div>
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
