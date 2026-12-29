import { useState } from 'preact/hooks';
import { MoonIcon, PicaLogo, SunIcon } from './icons';

export interface AuthGateProps {
  version?: string;
  gatewayAddress?: string;
  error?: string;
  theme?: 'dark' | 'light';
  onToggleTheme?: () => void;
  onSubmit: (token: string) => Promise<void>;
  onUseNoAuth?: () => void;
  canSkipAuth: boolean;
}

export function AuthGate({
  version,
  gatewayAddress,
  error,
  theme = 'dark',
  onToggleTheme,
  onSubmit,
  onUseNoAuth,
  canSkipAuth,
}: AuthGateProps) {
  const [token, setToken] = useState('');
  const [busy, setBusy] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);

  async function handleSubmit(e: Event) {
    e.preventDefault();
    const trimmed = token.trim();
    if (!trimmed) {
      setLocalError('请输入本地密钥');
      return;
    }
    setBusy(true);
    setLocalError(null);
    try {
      await onSubmit(trimmed);
    } catch (err) {
      setLocalError(err instanceof Error ? err.message : '解锁失败');
    } finally {
      setBusy(false);
    }
  }

  const shownError = localError || error;
  const hostHint =
    gatewayAddress ||
    (typeof window !== 'undefined' && window.location.host ? window.location.host : '') ||
    (version ? `v${version}` : '127.0.0.1:3426');

  return (
    <div class="auth-gate">
      {onToggleTheme && (
        <button
          type="button"
          class="auth-theme-toggle"
          title={theme === 'dark' ? '浅色外观' : '深色外观'}
          aria-label="切换外观"
          onClick={onToggleTheme}
        >
          {theme === 'dark' ? <SunIcon size={15} /> : <MoonIcon size={15} />}
        </button>
      )}

      <div class="auth-stage">
        <PicaLogo size={68} class="auth-emblem" />
        <h1 class="auth-title">pica</h1>
        <div class="auth-meta mono" title={version ? `pica v${version}` : undefined}>
          {hostHint}
        </div>

        <form class="auth-form" onSubmit={handleSubmit}>
          <div class="auth-input-row">
            <input
              id="pica-token-input"
              type="password"
              class="input mono auth-input"
              placeholder="输入本地密钥"
              value={token}
              autoComplete="off"
              autoFocus
              aria-label="本地密钥"
              onInput={(e) => setToken((e.currentTarget as HTMLInputElement).value)}
            />
            <button type="submit" class="btn btn-primary auth-submit" disabled={busy}>
              {busy ? '验证中…' : '解锁'}
            </button>
          </div>

          {shownError && (
            <div class="callout callout-danger auth-error" role="alert">
              {shownError}
            </div>
          )}

          {canSkipAuth && onUseNoAuth && (
            <button type="button" class="auth-skip-btn" onClick={onUseNoAuth}>
              跳过
            </button>
          )}
        </form>

        <p class="auth-hint mono">pica key local</p>
      </div>
    </div>
  );
}
