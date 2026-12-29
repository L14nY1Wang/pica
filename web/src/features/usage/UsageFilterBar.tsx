import type {
  ClientKeyWithUsage,
  ProviderWithStatus,
  RoutingGroup,
  UsageFilterParams,
  UsageScope,
  UsageSourceBreakdown,
} from '../../lib/types';
import {
  formatCostValue,
  formatNumber,
  formatRelativeTime,
  formatTokens,
  sourceTotalTokens,
} from '../../lib/utils/index.ts';
import { AgentBrandIcon } from '../../ui/icons';
import styles from './usage.module.css';

const SOURCE_SCOPE_OPTIONS: Array<{ id: UsageScope; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'gateway', label: '经 pica 网关' },
  { id: 'local', label: '本地直连会话' },
];

export interface UsageFilterBarProps {
  source: UsageScope;
  currency: 'USD' | 'CNY';
  sourceBreakdown?: UsageSourceBreakdown;
  filter: UsageFilterParams;
  hasActiveFilter: boolean;
  providerOptions: string[];
  modelOptions: string[];
  groupOptions: string[];
  clientKeyOptions: string[];
  agentOptions: string[];
  providersById: Map<string, ProviderWithStatus>;
  groupsById: Map<string, RoutingGroup>;
  clientKeysById: Map<string, ClientKeyWithUsage>;
  onSelectSource: (next: UsageScope) => void;
  onToggleSourcePill: (target: 'gateway' | 'local') => void;
  onUpdateFilter: <K extends keyof UsageFilterParams>(
    key: K,
    value: string | undefined
  ) => void;
  onResetFilter: () => void;
}

export function UsageFilterBar({
  source,
  currency,
  sourceBreakdown,
  filter,
  hasActiveFilter,
  providerOptions,
  modelOptions,
  groupOptions,
  clientKeyOptions,
  agentOptions,
  providersById,
  groupsById,
  clientKeysById,
  onSelectSource,
  onToggleSourcePill,
  onUpdateFilter,
  onResetFilter,
}: UsageFilterBarProps) {
  const gatewayTokens = sourceBreakdown ? sourceTotalTokens(sourceBreakdown.gateway) : 0;
  const localTokens = sourceBreakdown ? sourceTotalTokens(sourceBreakdown.local) : 0;
  const showSourceMeta = Boolean(
    sourceBreakdown &&
      (sourceBreakdown.agents_detected.length > 0 ||
        sourceBreakdown.scanned_files > 0 ||
        sourceBreakdown.last_scan_at)
  );

  return (
    <>
      {/* Source Switcher + Through vs Direct Overview Bar */}
      <div class={styles.usageSourceBar} role="region" aria-label="流量来源切换与对比">
        <div class={styles.usageSourceTop}>
          <div class="seg-group" role="tablist" aria-label="流量来源">
            {SOURCE_SCOPE_OPTIONS.map((opt) => (
              <button
                key={opt.id}
                type="button"
                role="tab"
                aria-selected={source === opt.id}
                class={source === opt.id ? 'seg-btn active' : 'seg-btn'}
                onClick={() => onSelectSource(opt.id)}
              >
                {opt.label}
              </button>
            ))}
          </div>

          {sourceBreakdown && (
            <div class={styles.usageSourcePills}>
              <button
                type="button"
                class={
                  source === 'gateway'
                    ? `${styles.usageSourcePill} ${styles.isActive}`
                    : styles.usageSourcePill
                }
                aria-pressed={source === 'gateway'}
                title={
                  source === 'gateway'
                    ? '点击恢复查看全部来源'
                    : '点击仅查看经 pica 网关流量'
                }
                onClick={() => onToggleSourcePill('gateway')}
              >
                <span class={`${styles.usageSourceDot} ${styles.gateway}`} />
                <span class={styles.usageSourcePillLabel}>经 pica 网关</span>
                <span class={`${styles.usageSourcePillStat} mono tabular`}>
                  {formatNumber(sourceBreakdown.gateway.requests)} 次 ·{' '}
                  {formatTokens(gatewayTokens)} tok ·{' '}
                  {formatCostValue(sourceBreakdown.gateway.cost_usd, currency)}
                </span>
              </button>

              <button
                type="button"
                class={
                  source === 'local'
                    ? `${styles.usageSourcePill} ${styles.isActive}`
                    : styles.usageSourcePill
                }
                aria-pressed={source === 'local'}
                title={
                  source === 'local'
                    ? '点击恢复查看全部来源'
                    : '点击仅查看本地直连会话流量'
                }
                onClick={() => onToggleSourcePill('local')}
              >
                <span class={`${styles.usageSourceDot} ${styles.local}`} />
                <span class={styles.usageSourcePillLabel}>本地直连会话</span>
                <span class={`${styles.usageSourcePillStat} mono tabular`}>
                  {formatNumber(sourceBreakdown.local.requests)} 次 ·{' '}
                  {formatTokens(localTokens)} tok ·{' '}
                  {formatCostValue(sourceBreakdown.local.cost_usd, currency)}
                </span>
              </button>
            </div>
          )}
        </div>

        {showSourceMeta && sourceBreakdown && (
          <div class={styles.usageSourceMeta}>
            <div class={styles.usageSourceAgents}>
              {sourceBreakdown.agents_detected.map((agentId) => (
                <span key={agentId} class={`${styles.usageAgentChip} mono`}>
                  <AgentBrandIcon id={agentId} name={agentId} size={12} />
                  <span>{agentId}</span>
                </span>
              ))}
            </div>
            <div class={`${styles.usageSourceIndex} mono`}>
              <span>已索引 {formatNumber(sourceBreakdown.scanned_files)} 文件</span>
              {sourceBreakdown.last_scan_at && (
                <span> · 上次 {formatRelativeTime(sourceBreakdown.last_scan_at)}</span>
              )}
            </div>
          </div>
        )}
      </div>

      {/* Compact Multi-Dimension Filter Bar */}
      <div class={styles.usageFilterBar} role="region" aria-label="多维筛选">
        <select
          class={
            filter.provider
              ? `select ${styles.usageFilterSelect} ${styles.isActive}`
              : `select ${styles.usageFilterSelect}`
          }
          aria-label="按供应商筛选"
          value={filter.provider || ''}
          onChange={(e) =>
            onUpdateFilter('provider', (e.currentTarget as HTMLSelectElement).value)
          }
        >
          <option value="">供应商：全部</option>
          {providerOptions.map((id) => (
            <option key={id} value={id}>
              {providersById.get(id)?.name || id}
            </option>
          ))}
        </select>

        <select
          class={
            filter.model
              ? `select ${styles.usageFilterSelect} ${styles.isActive} mono`
              : `select ${styles.usageFilterSelect}`
          }
          aria-label="按模型筛选"
          value={filter.model || ''}
          onChange={(e) =>
            onUpdateFilter('model', (e.currentTarget as HTMLSelectElement).value)
          }
        >
          <option value="">模型：全部</option>
          {modelOptions.map((m) => (
            <option key={m} value={m}>
              {m}
            </option>
          ))}
        </select>

        <select
          class={
            filter.group
              ? `select ${styles.usageFilterSelect} ${styles.isActive}`
              : `select ${styles.usageFilterSelect}`
          }
          aria-label="按路由组筛选"
          value={filter.group || ''}
          onChange={(e) =>
            onUpdateFilter('group', (e.currentTarget as HTMLSelectElement).value)
          }
        >
          <option value="">路由组：全部</option>
          {groupOptions.map((gid) => (
            <option key={gid} value={gid}>
              {groupsById.get(gid)?.name || gid}
            </option>
          ))}
        </select>

        <select
          class={
            filter.client_key
              ? `select ${styles.usageFilterSelect} ${styles.isActive}`
              : `select ${styles.usageFilterSelect}`
          }
          aria-label="按客户端 Key 筛选"
          value={filter.client_key || ''}
          onChange={(e) =>
            onUpdateFilter('client_key', (e.currentTarget as HTMLSelectElement).value)
          }
        >
          <option value="">客户端 Key：全部</option>
          {clientKeyOptions.map((kid) => (
            <option key={kid} value={kid}>
              {clientKeysById.get(kid)?.name || kid}
            </option>
          ))}
        </select>

        <select
          class={
            filter.agent
              ? `select ${styles.usageFilterSelect} ${styles.isActive}`
              : `select ${styles.usageFilterSelect}`
          }
          aria-label="按 Agent 筛选"
          value={filter.agent || ''}
          onChange={(e) =>
            onUpdateFilter('agent', (e.currentTarget as HTMLSelectElement).value)
          }
        >
          <option value="">Agent：全部</option>
          {agentOptions.map((aid) => (
            <option key={aid} value={aid}>
              {aid}
            </option>
          ))}
        </select>

        {hasActiveFilter && (
          <button
            type="button"
            class={`btn btn-ghost btn-xs ${styles.usageFilterReset}`}
            onClick={onResetFilter}
          >
            重置筛选
          </button>
        )}
      </div>
    </>
  );
}
