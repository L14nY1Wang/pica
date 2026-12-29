import { PlusIcon, TrashIcon } from '../../ui/icons';
import styles from './providers.module.css';

export interface KeyValueRow {
  key: string;
  value: string;
}

export interface ProviderAdvancedTabProps {
  skipRedaction: boolean | null;
  headers: KeyValueRow[];
  queryParams: KeyValueRow[];
  onSkipRedactionChange: (val: boolean | null) => void;
  onHeadersChange: (updater: (prev: KeyValueRow[]) => KeyValueRow[]) => void;
  onQueryParamsChange: (updater: (prev: KeyValueRow[]) => KeyValueRow[]) => void;
}

export function ProviderAdvancedTab({
  skipRedaction,
  headers,
  queryParams,
  onSkipRedactionChange,
  onHeadersChange,
  onQueryParamsChange,
}: ProviderAdvancedTabProps) {
  return (
    <div class="stack">
      <div class={styles.settingsPanel}>
        <div class={styles.settingsRow}>
          <div class={styles.settingsRowLabel}>
            <span>隐私脱敏策略</span>
          </div>
          <div class={styles.settingsRowControl}>
            <div class="seg-group full">
              {(
                [
                  [null, '跟随默认'],
                  [true, '跳过脱敏'],
                  [false, '强制脱敏'],
                ] as Array<[boolean | null, string]>
              ).map(([val, label]) => (
                <button
                  key={String(val)}
                  type="button"
                  class={skipRedaction === val ? 'seg-btn active' : 'seg-btn'}
                  onClick={() => onSkipRedactionChange(val)}
                >
                  {label}
                </button>
              ))}
            </div>
            <span class="field-hint">
              Local 本地类型默认跳过脱敏，云端供应商默认跟随全局脱敏开关
            </span>
          </div>
        </div>
      </div>

      <div class="stack-sm">
        <div class="row-between">
          <span class="field-label">附加请求头</span>
          <button
            type="button"
            class="btn btn-sm"
            onClick={() => onHeadersChange((prev) => [...prev, { key: '', value: '' }])}
          >
            <PlusIcon size={12} />
            <span>添加</span>
          </button>
        </div>

        {headers.length === 0 ? (
          <div class="empty-state">无附加请求头</div>
        ) : (
          <div class="stack" style={{ gap: '6px' }}>
            {headers.map((h, idx) => (
              <div key={idx} class={styles.headerRow}>
                <input
                  class="input mono"
                  placeholder="Header"
                  value={h.key}
                  onInput={(e) => {
                    const v = (e.currentTarget as HTMLInputElement).value;
                    onHeadersChange((prev) =>
                      prev.map((item, i) => (i === idx ? { ...item, key: v } : item))
                    );
                  }}
                />
                <input
                  class="input mono"
                  placeholder="值"
                  value={h.value}
                  onInput={(e) => {
                    const v = (e.currentTarget as HTMLInputElement).value;
                    onHeadersChange((prev) =>
                      prev.map((item, i) => (i === idx ? { ...item, value: v } : item))
                    );
                  }}
                />
                <button
                  type="button"
                  class="icon-btn danger"
                  aria-label="移除"
                  onClick={() =>
                    onHeadersChange((prev) => prev.filter((_, i) => i !== idx))
                  }
                >
                  <TrashIcon size={13} />
                </button>
              </div>
            ))}
          </div>
        )}
      </div>

      <div class="stack-sm">
        <div class="row-between">
          <span class="field-label">额外查询参数 (Query Params)</span>
          <button
            type="button"
            class="btn btn-sm"
            onClick={() =>
              onQueryParamsChange((prev) => [...prev, { key: '', value: '' }])
            }
          >
            <PlusIcon size={12} />
            <span>添加</span>
          </button>
        </div>

        {queryParams.length === 0 ? (
          <div class="empty-state">无额外查询参数</div>
        ) : (
          <div class="stack" style={{ gap: '6px' }}>
            {queryParams.map((q, idx) => (
              <div key={idx} class={styles.headerRow}>
                <input
                  class="input mono"
                  placeholder="如 api-version"
                  value={q.key}
                  onInput={(e) => {
                    const v = (e.currentTarget as HTMLInputElement).value;
                    onQueryParamsChange((prev) =>
                      prev.map((item, i) => (i === idx ? { ...item, key: v } : item))
                    );
                  }}
                />
                <input
                  class="input mono"
                  placeholder="参数值"
                  value={q.value}
                  onInput={(e) => {
                    const v = (e.currentTarget as HTMLInputElement).value;
                    onQueryParamsChange((prev) =>
                      prev.map((item, i) => (i === idx ? { ...item, value: v } : item))
                    );
                  }}
                />
                <button
                  type="button"
                  class="icon-btn danger"
                  aria-label="移除"
                  onClick={() =>
                    onQueryParamsChange((prev) => prev.filter((_, i) => i !== idx))
                  }
                >
                  <TrashIcon size={13} />
                </button>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
