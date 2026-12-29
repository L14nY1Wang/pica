import type { ProviderWithStatus, UsageRecord } from '../../lib/types';
import {
  formatClockTime,
  formatCostValue,
  formatDateTime,
  formatNumber,
} from '../../lib/utils/index.ts';
import { ProviderBrandIcon } from '../../ui/icons';
import styles from './usage.module.css';

export interface RecentRequestsTableProps {
  recent: UsageRecord[];
  currency: 'USD' | 'CNY';
  providersById: Map<string, ProviderWithStatus>;
  onSelectRequest: (req: UsageRecord) => void;
}

export function RecentRequestsTable({
  recent,
  currency,
  providersById,
  onSelectRequest,
}: RecentRequestsTableProps) {
  return (
    <section class="ledger-card">
      <div class="ledger-card-head">
        <h3 class="section-title">最近请求</h3>
        <span class="mono tiny-text">{recent.length}</span>
      </div>

      {recent.length === 0 ? (
        <div class={styles.recentEmpty}>暂无请求记录</div>
      ) : (
        <div class="ledger-scroll">
          <table class="ledger-table">
            <thead>
              <tr>
                <th class="nowrap">时间</th>
                <th class="nowrap">来源</th>
                <th>模型</th>
                <th class="nowrap">供应商</th>
                <th class="nowrap col-right">Token</th>
                <th class="nowrap col-right">费用</th>
                <th class="nowrap col-right">延迟</th>
                <th class="nowrap col-right">状态</th>
              </tr>
            </thead>
            <tbody>
              {recent.slice(0, 50).map((req) => {
                const prov = providersById.get(req.provider_id);
                const isLocal = req.source === 'local';
                const rowTokens =
                  req.input_tokens +
                  req.output_tokens +
                  req.cache_read_tokens +
                  (req.cache_write_tokens || 0);
                const isErr = req.status_code >= 400 || !!req.error_kind;
                const breakdownParts = [
                  `入 ${formatNumber(req.input_tokens)}`,
                  `出 ${formatNumber(req.output_tokens)}`,
                  `缓 ${formatNumber(req.cache_read_tokens)}`,
                ];
                if (req.cache_write_tokens > 0) {
                  breakdownParts.push(`写 ${formatNumber(req.cache_write_tokens)}`);
                }
                if (req.reasoning_tokens > 0) {
                  breakdownParts.push(`思 ${formatNumber(req.reasoning_tokens)}`);
                }
                const tokenBreakdown = breakdownParts.join(' · ');

                return (
                  <tr
                    key={req.id}
                    class={styles.ledgerRowClickable}
                    tabIndex={0}
                    onClick={() => onSelectRequest(req)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        onSelectRequest(req);
                      }
                    }}
                  >
                    <td class="mono nowrap muted-text" title={formatDateTime(req.ts)}>
                      {formatClockTime(req.ts)}
                    </td>
                    <td class="nowrap">
                      <span
                        class={
                          isLocal
                            ? `${styles.usageRowSourcePill} ${styles.isLocal}`
                            : `${styles.usageRowSourcePill} ${styles.isGateway}`
                        }
                        title={isLocal ? '本地直连会话' : '经 pica 网关'}
                      >
                        {isLocal ? '本地' : '网关'}
                      </span>
                    </td>
                    <td>
                      <div class="row-wrap" style={{ gap: '6px' }}>
                        <span class="mono" title={req.model_id}>
                          {req.model_id}
                        </span>
                        {req.group_id && (
                          <span class={`${styles.keyBadge} mono`}>{req.group_id}</span>
                        )}
                        {req.agent_id && (
                          <span class={`${styles.keyBadge} mono`}>{req.agent_id}</span>
                        )}
                        {req.redacted_count > 0 && (
                          <span
                            class={`${styles.keyBadge} mono`}
                            title={`脱敏 ${req.redacted_count} 处`}
                          >
                            ×{req.redacted_count}
                          </span>
                        )}
                      </div>
                    </td>
                    <td class="nowrap">
                      <div class="row-wrap" style={{ gap: '7px', flexWrap: 'nowrap' }}>
                        <ProviderBrandIcon
                          id={req.provider_id}
                          baseUrl={prov?.base_url}
                          iconUrl={prov?.icon_url}
                          name={prov?.name || req.provider_id}
                          size={16}
                        />
                        <span class="mono muted-text">{req.provider_id}</span>
                      </div>
                    </td>
                    <td class="mono nowrap col-right" title={tokenBreakdown}>
                      {formatNumber(rowTokens)}
                    </td>
                    <td class="mono nowrap col-right">
                      {formatCostValue(req.cost_usd, currency)}
                    </td>
                    <td
                      class="mono nowrap col-right"
                      title={req.ttft_ms != null ? `首字 ${req.ttft_ms}ms` : undefined}
                    >
                      {req.latency_ms}ms
                    </td>
                    <td
                      class="mono nowrap col-right"
                      title={req.error_kind || `HTTP ${req.status_code}`}
                    >
                      <span class="status-inline">
                        <span class={isErr ? 'status-dot danger' : 'status-dot ok'} />
                        <span class={isErr ? 'status-text danger' : ''}>
                          {req.status_code}
                        </span>
                      </span>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}
