import type { ComponentChildren } from 'preact';
import { PicaLogo } from './icons';

export interface EmptyStateProps {
  variant?: 'art' | 'compact';
  title: string;
  description?: string;
  action?: ComponentChildren;
  showEmblem?: boolean;
  emblemSize?: number;
  class?: string;
  borderless?: boolean;
  children?: ComponentChildren;
}

export function EmptyState({
  variant = 'art',
  title,
  description,
  action,
  showEmblem,
  emblemSize = 42,
  class: cls,
  borderless,
  children,
}: EmptyStateProps) {
  const isArt = variant === 'art';
  const renderEmblem = showEmblem ?? isArt;
  const baseClass = isArt ? 'empty-state-art' : 'empty-state';
  const fullClass = cls ? `${baseClass} ${cls}` : baseClass;
  const inlineStyle = borderless ? { border: 'none', borderRadius: 0 } : undefined;

  if (!isArt) {
    return (
      <div class={fullClass} style={inlineStyle}>
        {renderEmblem && (
          <div style={{ display: 'flex', justifyContent: 'center', marginBottom: '8px', opacity: 0.2 }}>
            <PicaLogo size={emblemSize} />
          </div>
        )}
        <p class="empty-state-title">{title}</p>
        {description && (
          <p class="empty-state-desc" style={{ margin: '6px auto 0' }}>
            {description}
          </p>
        )}
        {children}
        {action && <div class="empty-state-actions">{action}</div>}
      </div>
    );
  }

  return (
    <div class={fullClass} style={inlineStyle}>
      {renderEmblem && <PicaLogo size={emblemSize} />}
      <h3 class="empty-state-title">{title}</h3>
      {description && <p class="empty-state-desc">{description}</p>}
      {children}
      {action && <div class="empty-state-actions">{action}</div>}
    </div>
  );
}
