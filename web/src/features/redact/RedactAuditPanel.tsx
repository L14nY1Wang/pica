import { useMemo, useState } from 'preact/hooks';
import type { RedactSummary, RedactionEventRecord } from '../../lib/types';
import {
  actionDotTone,
  formatDateTime,
  formatRelativeTime,
} from '../../lib/utils/index.ts';
import { EmptyState } from '../../ui/EmptyState';
import { RefreshIcon } from '../../ui/icons';
import { AUDIT_FILTERS, type AuditFilter, classifyKind } from './helpers';
import styles from './redact.module.css';

export interface RedactAuditPanelProps {
  days: 7 | 30;
  summary: RedactSummary | null;
  events: RedactionEventRecord[];
  onChangeDays: (days: 7 | 30) => void;
  onRefreshAudit: () => void;
}

export function RedactAuditPanel({
  days,
  summary,
  events,
  onChangeDays,
  onRefreshAudit,
}: RedactAuditPanelProps) {
  const [auditFilter, setAuditFilter] = useState<AuditFilter>('all');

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

  const totalEvents = summary?.total_events ?? 0;
  const dailyCounts = summary?.daily_counts || [];
  const maxDaily = Math.max(1, ...dailyCounts.map((d) => d.count));
  const chartSvgW = Math.max(240, dailyCounts.length * 28);

  return (
    <>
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
              onClick={() => onChangeDays(7)}
            >
              7 天
            </button>
            <button
              type="button"
              class={days === 30 ? 'seg-btn active' : 'seg-btn'}
              onClick={() => onChangeDays(30)}
            >
              30 天
            </button>
          </div>
        </div>

        <div class="panel-body">
          {dailyCounts.length === 0 ? (
            <EmptyState
              variant="compact"
              showEmblem={false}
              borderless
              title="暂无脱敏趋势数据"
              description="当请求触发密钥、PII、内网 IP 或自定义脱敏规则时，这里会展示每日命中趋势。"
            />
          ) : (
            <div>
              <svg
                class={styles.miniBarSvg}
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
              <div class="row-between mono tiny-text" style={{ marginTop: '6px' }}>
                <span>{dailyCounts[0]?.label.slice(-5)}</span>
                <span>今天</span>
              </div>
            </div>
          )}
        </div>
      </section>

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
              onClick={onRefreshAudit}
            >
              <RefreshIcon size={12} />
              <span>刷新</span>
            </button>
          </div>
        </div>

        {filteredEvents.length === 0 ? (
          <div class="panel-body">
            <EmptyState
              variant="compact"
              showEmblem={false}
              borderless
              title={auditFilter === 'all' ? '暂无脱敏审计记录' : '当前筛选下暂无审计记录'}
              description={
                auditFilter === 'all'
                  ? '可在右侧沙盒测试脱敏规则，或等待网关流量触发实时脱敏与还原。'
                  : '切换上方筛选标签或点击刷新以查看全部类型的命中事件。'
              }
              action={
                auditFilter !== 'all' ? (
                  <button
                    type="button"
                    class="btn btn-ghost btn-xs"
                    onClick={() => setAuditFilter('all')}
                  >
                    查看全部类型
                  </button>
                ) : undefined
              }
            />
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
    </>
  );
}
