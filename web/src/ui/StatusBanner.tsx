import { XIcon } from './icons';

export interface StatusBannerItem {
  id: string;
  tone: 'warn' | 'danger' | 'info';
  title: string;
  detail?: string;
  actionLabel?: string;
  actionDisabled?: boolean;
  onAction?: () => void;
  onDismiss?: () => void;
}

export interface StatusBannerStackProps {
  items: StatusBannerItem[];
}

export function StatusBannerStack({ items }: StatusBannerStackProps) {
  if (items.length === 0) return null;

  return (
    <div class="status-banner-stack" role="region" aria-label="系统状态提示">
      {items.map((item) => {
        const dotTone = item.tone === 'info' ? 'muted' : item.tone;
        const hasActions = Boolean((item.actionLabel && item.onAction) || item.onDismiss);
        return (
          <div
            key={item.id}
            class={`status-banner ${item.tone}`}
            role={item.tone === 'danger' ? 'alert' : 'status'}
          >
            <div class="status-banner-left">
              <span class={`status-dot ${dotTone}`} aria-hidden="true" />
              <div class="status-banner-body">
                <span class="status-banner-title">{item.title}</span>
                {item.detail && <span class="status-banner-detail">{item.detail}</span>}
              </div>
            </div>
            {hasActions && (
              <div class="status-banner-actions">
                {item.actionLabel && item.onAction && (
                  <button
                    type="button"
                    class={item.tone === 'danger' ? 'btn btn-danger btn-xs' : 'btn btn-secondary btn-xs'}
                    disabled={item.actionDisabled}
                    onClick={item.onAction}
                  >
                    {item.actionLabel}
                  </button>
                )}
                {item.onDismiss && (
                  <button
                    type="button"
                    class="icon-btn"
                    style={{ width: 24, height: 24 }}
                    onClick={item.onDismiss}
                    aria-label="关闭提示"
                  >
                    <XIcon size={12} />
                  </button>
                )}
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}
