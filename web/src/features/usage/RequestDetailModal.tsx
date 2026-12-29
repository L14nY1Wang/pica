import { useEffect, useState } from 'preact/hooks';
import { api, isAbortError } from '../../lib/api';
import type { RedactionEventRecord, UsageRecord } from '../../lib/types';
import { actionDotTone, formatCostValue, formatDateTime, formatNumber } from '../../lib/utils/index.ts';
import { CopyButton } from '../../ui/CopyButton';
import { Modal } from '../../ui/Modal';
import styles from './usage.module.css';

export interface RequestDetailModalProps {
  request: UsageRecord;
  currency: 'USD' | 'CNY';
  clientKeyName?: string | null;
  onClose: () => void;
}

function computeRecordTps(req: UsageRecord): number | null {
  if (!req.streamed || req.output_tokens <= 0 || req.ttft_ms == null) return null;
  const decodeMs = req.latency_ms - req.ttft_ms;
  if (decodeMs <= 0) return null;
  return req.output_tokens / (decodeMs / 1000);
}

export function RequestDetailModal({
  request,
  currency,
  clientKeyName,
  onClose,
}: RequestDetailModalProps) {
  const [reqRedactions, setReqRedactions] = useState<RedactionEventRecord[]>([]);
  const [loadingRedactions, setLoadingRedactions] = useState(false);
  const [redactionsError, setRedactionsError] = useState<string | null>(null);

  useEffect(() => {
    if (request.source === 'local' || request.redacted_count <= 0) {
      setReqRedactions([]);
      setLoadingRedactions(false);
      setRedactionsError(null);
      return;
    }
    const ac = new AbortController();
    setLoadingRedactions(true);
    setRedactionsError(null);
    api
      .requestRedactions(request.id, ac.signal)
      .then((rows) => {
        if (!ac.signal.aborted) setReqRedactions(rows || []);
      })
      .catch((err) => {
        if (ac.signal.aborted || isAbortError(err)) return;
        setReqRedactions([]);
        setRedactionsError(err instanceof Error ? err.message : '加载脱敏记录失败');
      })
      .finally(() => {
        if (!ac.signal.aborted) setLoadingRedactions(false);
      });
    return () => ac.abort();
  }, [request]);

  const selectedTps = computeRecordTps(request);
  const isError = request.status_code >= 400 || !!request.error_kind;

  return (
    <Modal
      title="请求详情"
      wide
      onClose={onClose}
      footer={
        <button type="button" class="btn" onClick={onClose}>
          关闭
        </button>
      }
    >
      <div class="stack">
        <div class={styles.reqDetailMeta}>
          <div class="row-wrap" style={{ gap: '8px' }}>
            <span class="status-inline mono">
              <span class={isError ? 'status-dot danger' : 'status-dot ok'} />
              <strong class={isError ? 'status-text danger' : ''}>
                HTTP {request.status_code}
              </strong>
            </span>
            <span class="badge badge-mono">{request.protocol}</span>
            <span class="badge">{request.streamed ? '流式' : '非流式'}</span>
            <span
              class={
                request.source === 'local'
                  ? `${styles.usageRowSourcePill} ${styles.isLocal}`
                  : `${styles.usageRowSourcePill} ${styles.isGateway}`
              }
            >
              {request.source === 'local' ? '本地' : '网关'}
            </span>
            {request.error_kind && (
              <span class="badge badge-danger mono">{request.error_kind}</span>
            )}
          </div>
          <span class="mono tiny-text">{formatDateTime(request.ts)}</span>
        </div>

        <div class="code-box">
          <code class="mono">{request.id}</code>
          <CopyButton text={request.id} label="复制请求 ID" compact />
        </div>

        <div class={styles.reqDetailSection}>
          <div class={styles.reqDetailHeading}>路由上下文</div>
          <div class={styles.reqDetailGrid}>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>来源</span>
              <span class={styles.reqDetailVal}>
                {request.source === 'local' ? '本地直连会话' : '经 pica 网关'}
              </span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>供应商</span>
              <span class={`${styles.reqDetailVal} mono`}>{request.provider_id}</span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>模型</span>
              <span class={`${styles.reqDetailVal} mono`}>{request.model_id}</span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>路由组</span>
              <span class={`${styles.reqDetailVal} mono`}>{request.group_id || '直连'}</span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>Agent</span>
              <span class={`${styles.reqDetailVal} mono`}>{request.agent_id || '—'}</span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>客户端 Key</span>
              <span
                class={
                  request.client_key_id
                    ? `${styles.reqDetailVal} mono privacy-sensitive`
                    : `${styles.reqDetailVal} mono`
                }
              >
                {request.client_key_id ? clientKeyName || request.client_key_id : '—'}
              </span>
            </div>
          </div>
        </div>

        <div class={styles.reqDetailSection}>
          <div class={styles.reqDetailHeading}>Token 与费用</div>
          <div class={`${styles.reqDetailGrid} ${styles.cols3}`}>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>输入</span>
              <span class={`${styles.reqDetailVal} mono`}>{formatNumber(request.input_tokens)}</span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>输出</span>
              <span class={`${styles.reqDetailVal} mono`}>{formatNumber(request.output_tokens)}</span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>缓存读</span>
              <span class={`${styles.reqDetailVal} mono`}>
                {formatNumber(request.cache_read_tokens)}
              </span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>缓存写</span>
              <span class={`${styles.reqDetailVal} mono`}>
                {formatNumber(request.cache_write_tokens)}
              </span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>思考</span>
              <span class={`${styles.reqDetailVal} mono`}>
                {formatNumber(request.reasoning_tokens)}
              </span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>总费用</span>
              <span class={`${styles.reqDetailVal} mono`}>
                {formatCostValue(request.cost_usd, currency)}
              </span>
            </div>
          </div>
        </div>

        <div class={styles.reqDetailSection}>
          <div class={styles.reqDetailHeading}>延迟与吞吐</div>
          <div class={`${styles.reqDetailGrid} ${styles.cols3}`}>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>总耗时</span>
              <span class={`${styles.reqDetailVal} mono`}>{request.latency_ms}ms</span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>首字延迟 (TTFT)</span>
              <span class={`${styles.reqDetailVal} mono`}>
                {request.ttft_ms != null ? `${request.ttft_ms}ms` : '—'}
              </span>
            </div>
            <div class={styles.reqDetailKv}>
              <span class={styles.reqDetailLabel}>解码速度 (TPS)</span>
              <span class={`${styles.reqDetailVal} mono`}>
                {selectedTps != null ? `${selectedTps.toFixed(1)} tok/s` : '—'}
              </span>
            </div>
          </div>
        </div>

        {request.source === 'local' ? (
          <div class={styles.reqLocalNote}>本地直连会话不经过 pica 脱敏网关</div>
        ) : (
          request.redacted_count > 0 && (
            <div class={styles.reqDetailSection}>
              <div class={styles.reqDetailHeading}>脱敏记录 ({request.redacted_count})</div>
              {loadingRedactions ? (
                <div class="tiny-text">加载脱敏记录中…</div>
              ) : redactionsError ? (
                <div class="callout callout-danger">{redactionsError}</div>
              ) : reqRedactions.length === 0 ? (
                <div class="tiny-text">暂无详细脱敏条目</div>
              ) : (
                <div class={styles.reqRedactionList}>
                  {reqRedactions.map((ev, idx) => (
                    <div key={`${ev.id ?? ev.ts}-${idx}`} class={styles.reqRedactionRow}>
                      <span class="badge badge-mono">{ev.kind}</span>
                      <span class="status-inline mono tiny-text">
                        <span class={`status-dot ${actionDotTone(ev.action)}`} />
                        <span>{ev.action}</span>
                      </span>
                      <span class="mono tiny-text muted-text">长度 {ev.value_len}</span>
                      <span class={`mono tiny-text ${styles.reqRedactionHint}`}>
                        {ev.prefix_hint || '—'}
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )
        )}
      </div>
    </Modal>
  );
}
