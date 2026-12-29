import { CNY_RATE } from '../../lib/utils/index.ts';
import { RefreshIcon, TrashIcon } from '../../ui/icons';
import styles from './usage.module.css';

const RANGE_OPTIONS = [
  { hours: 24, label: '24H' },
  { hours: 168, label: '7D' },
  { hours: 720, label: '30D' },
  { hours: 0, label: 'ALL' },
];

export interface UsageHeaderProps {
  currency: 'USD' | 'CNY';
  hours: number;
  loading: boolean;
  syncingLocal: boolean;
  exporting: 'csv' | 'json' | null;
  onOpenQuotas?: () => void;
  onCurrencyChange: (next: 'USD' | 'CNY') => void;
  onHoursChange: (next: number) => void;
  onSyncLocal: () => void;
  onExport: (format: 'csv' | 'json') => void;
  onOpenPrune: () => void;
  onRefresh: () => void;
}

export function UsageHeader({
  currency,
  hours,
  loading,
  syncingLocal,
  exporting,
  onOpenQuotas,
  onCurrencyChange,
  onHoursChange,
  onSyncLocal,
  onExport,
  onOpenPrune,
  onRefresh,
}: UsageHeaderProps) {
  return (
    <div class="page-head">
      <div class="row-wrap" style={{ gap: '10px' }}>
        <h1 class="page-title">用量</h1>
        {onOpenQuotas && (
          <button
            type="button"
            class={`btn btn-ghost btn-sm ${styles.usageQuotasLink}`}
            onClick={onOpenQuotas}
          >
            供应商额度 →
          </button>
        )}
      </div>
      <div class="page-head-actions">
        <div class="seg-group" aria-label="货币单位">
          <button
            type="button"
            class={currency === 'USD' ? 'seg-btn active' : 'seg-btn'}
            title="USD"
            onClick={() => onCurrencyChange('USD')}
          >
            $
          </button>
          <button
            type="button"
            class={currency === 'CNY' ? 'seg-btn active' : 'seg-btn'}
            title={`CNY · 1 USD ≈ ${CNY_RATE} CNY`}
            onClick={() => onCurrencyChange('CNY')}
          >
            ¥
          </button>
        </div>
        <div class="seg-group" role="tablist" aria-label="时间范围">
          {RANGE_OPTIONS.map((opt) => (
            <button
              key={opt.hours}
              type="button"
              role="tab"
              aria-selected={hours === opt.hours}
              class={hours === opt.hours ? 'seg-btn active mono' : 'seg-btn mono'}
              onClick={() => onHoursChange(opt.hours)}
            >
              {opt.label}
            </button>
          ))}
        </div>
        <button
          type="button"
          class="btn btn-secondary btn-sm"
          disabled={syncingLocal}
          onClick={onSyncLocal}
        >
          <RefreshIcon size={12} class={syncingLocal ? 'spin' : ''} />
          <span>{syncingLocal ? '同步中…' : '同步本地会话'}</span>
        </button>
        <button
          type="button"
          class="btn btn-secondary btn-sm"
          disabled={exporting !== null}
          onClick={() => onExport('csv')}
        >
          {exporting === 'csv' ? '导出中…' : '导出 CSV'}
        </button>
        <button
          type="button"
          class="btn btn-secondary btn-sm"
          disabled={exporting !== null}
          onClick={() => onExport('json')}
        >
          {exporting === 'json' ? '导出中…' : '导出 JSON'}
        </button>
        <button type="button" class="btn btn-ghost btn-sm" onClick={onOpenPrune}>
          <TrashIcon size={12} />
          <span>清理历史</span>
        </button>
        <button
          type="button"
          class="icon-btn"
          title="刷新"
          aria-label="刷新"
          onClick={onRefresh}
          disabled={loading}
        >
          <RefreshIcon size={14} class={loading ? 'spin' : ''} />
        </button>
      </div>
    </div>
  );
}
