import { Modal } from '../../ui/Modal';
import styles from './usage.module.css';

const PRUNE_DAY_OPTIONS = [30, 90, 180] as const;

export interface PruneUsageModalProps {
  pruneDays: number;
  pruning: boolean;
  onPruneDaysChange: (days: number) => void;
  onClose: () => void;
  onConfirm: () => void;
}

export function PruneUsageModal({
  pruneDays,
  pruning,
  onPruneDaysChange,
  onClose,
  onConfirm,
}: PruneUsageModalProps) {
  return (
    <Modal
      title="清理历史用量"
      small
      onClose={() => !pruning && onClose()}
      footer={
        <>
          <button type="button" class="btn" disabled={pruning} onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            class="btn btn-danger"
            disabled={pruning}
            onClick={onConfirm}
          >
            {pruning ? '清理中…' : `清理 ${pruneDays} 天前记录`}
          </button>
        </>
      }
    >
      <div class="stack">
        <div class="field">
          <span class="field-label">保留期限</span>
          <div class={`seg-group full ${styles.pruneDaysGroup}`}>
            {PRUNE_DAY_OPTIONS.map((d) => (
              <button
                key={d}
                type="button"
                class={pruneDays === d ? 'seg-btn active mono' : 'seg-btn mono'}
                onClick={() => onPruneDaysChange(d)}
              >
                {d} 天前
              </button>
            ))}
          </div>
        </div>
        <p class="tiny-text" style={{ margin: 0 }}>
          将永久删除超过 {pruneDays} 天的历史请求用量与关联审计统计，此操作不可撤销。
        </p>
      </div>
    </Modal>
  );
}
