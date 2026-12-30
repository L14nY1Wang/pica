import { AuthGate } from './AuthGate';
import { MoonIcon, PicaLogo, SunIcon } from './icons';
import { ToastContainer, type ToastItem } from './Toast';

export interface ConnectionGateProps {
  healthChecked: boolean;
  connectionError: string | null;
  locked: boolean;
  version: string;
  gatewayAddress?: string;
  authError?: string;
  authRequired: boolean;
  theme: 'dark' | 'light';
  onToggleTheme: () => void;
  onRetryInit: () => void;
  onUnlock: (token: string) => Promise<void>;
  onSkipAuth: () => void;
  toasts: ToastItem[];
  onDismissToast: (id: number) => void;
}

export function ConnectionGate({
  healthChecked,
  connectionError,
  locked,
  version,
  gatewayAddress,
  authError,
  authRequired,
  theme,
  onToggleTheme,
  onRetryInit,
  onUnlock,
  onSkipAuth,
  toasts,
  onDismissToast,
}: ConnectionGateProps) {
  if (!healthChecked) {
    return (
      <div class="auth-gate">
        <div class="auth-stage">
          <PicaLogo size={56} class="auth-emblem" />
          <div class="auth-meta mono">正在连接…</div>
        </div>
      </div>
    );
  }

  if (connectionError) {
    return (
      <>
        <div class="auth-gate">
          <button
            type="button"
            class="auth-theme-toggle"
            title={theme === 'dark' ? '浅色外观' : '深色外观'}
            aria-label="切换外观"
            onClick={onToggleTheme}
          >
            {theme === 'dark' ? <SunIcon size={15} /> : <MoonIcon size={15} />}
          </button>
          <div class="auth-stage">
            <PicaLogo size={64} class="auth-emblem" />
            <h1 class="auth-title">pica</h1>
            <div class="callout callout-danger auth-error" role="alert">
              {connectionError}
            </div>
            <button type="button" class="btn btn-primary" onClick={onRetryInit}>
              重试
            </button>
          </div>
        </div>
        <ToastContainer items={toasts} onDismiss={onDismissToast} />
      </>
    );
  }

  if (locked) {
    return (
      <>
        <AuthGate
          version={version}
          gatewayAddress={gatewayAddress}
          error={authError}
          theme={theme}
          onToggleTheme={onToggleTheme}
          onSubmit={onUnlock}
          canSkipAuth={!authRequired}
          onUseNoAuth={onSkipAuth}
        />
        <ToastContainer items={toasts} onDismiss={onDismissToast} />
      </>
    );
  }

  return null;
}
