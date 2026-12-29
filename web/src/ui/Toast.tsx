import { XIcon } from './icons';

export interface ToastItem {
  id: number;
  kind: 'ok' | 'danger' | 'info';
  message: string;
}

export interface ToastContainerProps {
  items: ToastItem[];
  onDismiss: (id: number) => void;
}

export function ToastContainer({ items, onDismiss }: ToastContainerProps) {
  if (items.length === 0) return null;
  return (
    <div class="toast-container" aria-live="polite">
      {items.map((t) => (
        <div key={t.id} class={`toast ${t.kind === 'info' ? '' : t.kind}`}>
          <span class="toast-dot" />
          <span class="toast-msg">{t.message}</span>
          <button
            type="button"
            class="icon-btn"
            style={{ width: 22, height: 22 }}
            onClick={() => onDismiss(t.id)}
            aria-label="关闭通知"
          >
            <XIcon size={12} />
          </button>
        </div>
      ))}
    </div>
  );
}
