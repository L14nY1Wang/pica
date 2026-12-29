import { BoltIcon, PlusIcon, RefreshIcon, SearchIcon } from '../../ui/icons';
import { ModelTestSpinner } from './ModelDraftInputs';
import styles from './providers.module.css';

export interface ModelBatchTestBarProps {
  modelSearch: string;
  newModelId: string;
  totalCount: number;
  filteredCount: number;
  enabledCount: number;
  enabledTargetCount: number;
  addingModel: boolean;
  fetchingModels: boolean;
  matchingModels: boolean;
  keyBusy: boolean;
  batchTesting: { active: boolean; done: number; total: number };
  fetchResult: { added: number; updated?: number; total: number } | null;
  matchFeedback: { text: string; tone: 'ok' | 'muted' } | null;
  modelTestStats: {
    passed: number;
    failed: number;
    completed: number;
    failedEnabledCount: number;
  };
  allFilteredEnabled: boolean;
  allFilteredDisabled: boolean;
  onModelSearchChange: (value: string) => void;
  onNewModelIdChange: (value: string) => void;
  onAutoMatch: () => void;
  onFetchModels: () => void;
  onStartBatchTest: () => void;
  onStopBatchTest: () => void;
  onAddModel: () => void;
  onDisableFailed: () => void;
  onSetFilteredEnabled: (enabled: boolean) => void;
}

export function ModelBatchTestBar({
  modelSearch,
  newModelId,
  totalCount,
  filteredCount,
  enabledCount,
  enabledTargetCount,
  addingModel,
  fetchingModels,
  matchingModels,
  keyBusy,
  batchTesting,
  fetchResult,
  matchFeedback,
  modelTestStats,
  allFilteredEnabled,
  allFilteredDisabled,
  onModelSearchChange,
  onNewModelIdChange,
  onAutoMatch,
  onFetchModels,
  onStartBatchTest,
  onStopBatchTest,
  onAddModel,
  onDisableFailed,
  onSetFilteredEnabled,
}: ModelBatchTestBarProps) {
  return (
    <>
      <div class={styles.modelToolbar}>
        <div class={styles.providerSearchWrap} style={{ flex: 1, maxWidth: '280px' }}>
          <SearchIcon size={14} class="picker-search-icon" />
          <input
            type="text"
            class={`input ${styles.providerSearchInput}`}
            placeholder="搜索模型"
            value={modelSearch}
            onInput={(e) =>
              onModelSearchChange((e.currentTarget as HTMLInputElement).value)
            }
          />
        </div>
        <div class="row-wrap">
          {totalCount > 0 && (
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              disabled={matchingModels || fetchingModels || keyBusy || batchTesting.active}
              onClick={onAutoMatch}
            >
              <span>{matchingModels ? '匹配中…' : '自动匹配'}</span>
            </button>
          )}
          <button
            type="button"
            class="btn btn-sm"
            disabled={fetchingModels || matchingModels || keyBusy || batchTesting.active}
            onClick={onFetchModels}
          >
            <RefreshIcon size={12} class={fetchingModels ? 'spin' : ''} />
            <span>{fetchingModels ? '拉取中…' : '拉取'}</span>
          </button>
          {batchTesting.active ? (
            <button
              type="button"
              class="btn btn-danger btn-sm tabular"
              onClick={onStopBatchTest}
            >
              <ModelTestSpinner size={12} />
              <span>
                停止 ({batchTesting.done}/{batchTesting.total})
              </span>
            </button>
          ) : (
            <button
              type="button"
              class="btn btn-sm tabular"
              disabled={
                enabledTargetCount === 0 || fetchingModels || matchingModels || keyBusy
              }
              title="测试当前列表中所有已启用模型"
              onClick={onStartBatchTest}
            >
              <BoltIcon size={12} />
              <span>测试已选 ({enabledTargetCount})</span>
            </button>
          )}
        </div>
      </div>

      <div class="input-inline">
        <input
          class="input mono"
          value={newModelId}
          placeholder="手动添加模型 ID"
          onInput={(e) =>
            onNewModelIdChange((e.currentTarget as HTMLInputElement).value)
          }
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              onAddModel();
            }
          }}
        />
        <button
          type="button"
          class="btn btn-sm"
          disabled={addingModel || !newModelId.trim()}
          onClick={onAddModel}
        >
          <PlusIcon size={12} />
          <span>{addingModel ? '添加中…' : '添加'}</span>
        </button>
      </div>

      {(totalCount > 0 || fetchResult || matchFeedback) && (
        <div class={`${styles.modelListBar} tabular`}>
          <div class={styles.modelListBarLeft}>
            <span class={styles.modelCountSummary}>
              {modelSearch.trim()
                ? `显示 ${filteredCount} / ${totalCount} 个模型 · 已启用 ${enabledCount}`
                : `${totalCount} 个模型 · 已启用 ${enabledCount}`}
            </span>
            {fetchResult && (
              <span class={`status-inline ${styles.modelFetchPill}`}>
                <span class="status-dot ok" />
                <span>
                  {fetchResult.updated && fetchResult.updated > 0
                    ? `拉取 ${fetchResult.total} 个模型（新增 ${fetchResult.added} · 补全参数 ${fetchResult.updated}）`
                    : `拉取 ${fetchResult.total} 个模型（新增 ${fetchResult.added}）`}
                </span>
              </span>
            )}
            {matchFeedback && (
              <span class={`status-inline ${styles.modelFetchPill}`}>
                <span class={`status-dot ${matchFeedback.tone}`} />
                <span>{matchFeedback.text}</span>
              </span>
            )}
            {modelTestStats.completed > 0 && (
              <span class={`${styles.modelTestSummary} tabular`}>
                <span class="status-inline">
                  <span class="status-dot ok" />
                  <span>{modelTestStats.passed} 通过</span>
                </span>
                {modelTestStats.failed > 0 && (
                  <>
                    <span class={styles.providerActionSep}>·</span>
                    <span class="status-inline">
                      <span class="status-dot danger" />
                      <span>{modelTestStats.failed} 失败</span>
                    </span>
                  </>
                )}
              </span>
            )}
          </div>
          {(filteredCount > 0 || modelTestStats.failedEnabledCount > 0) && (
            <div class={styles.modelBatchActions}>
              {modelTestStats.failedEnabledCount > 0 && (
                <>
                  <button
                    type="button"
                    class={`${styles.modelBatchBtn} ${styles.danger} tabular`}
                    onClick={onDisableFailed}
                  >
                    停用失败 ({modelTestStats.failedEnabledCount})
                  </button>
                  {filteredCount > 0 && <span class={styles.providerActionSep}>·</span>}
                </>
              )}
              {filteredCount > 0 && (
                <>
                  <button
                    type="button"
                    class={styles.modelBatchBtn}
                    disabled={allFilteredEnabled}
                    onClick={() => onSetFilteredEnabled(true)}
                  >
                    全选
                  </button>
                  <span class={styles.providerActionSep}>/</span>
                  <button
                    type="button"
                    class={styles.modelBatchBtn}
                    disabled={allFilteredDisabled}
                    onClick={() => onSetFilteredEnabled(false)}
                  >
                    全停
                  </button>
                </>
              )}
            </div>
          )}
        </div>
      )}
    </>
  );
}
