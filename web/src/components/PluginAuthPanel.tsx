import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { ApiError, api } from '../api';
import type {
  PluginAccountCheckin,
  PluginAccountSummary,
  PluginAuthStatus,
  PluginLoginRequest,
  PluginProbeResponse,
} from '../types';

interface PluginAuthPanelProps {
  pluginId: string;
  defaultSite?: string;
  onNotify?: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

function normalizeAuthStatus(
  raw: PluginProbeResponse['auth_status'] | null | undefined
): PluginAuthStatus | null {
  if (!raw) return null;
  if (typeof raw === 'string') {
    return { authenticated: true, details: raw };
  }
  return raw;
}

function friendlyPluginError(pluginId: string, err: unknown): string {
  if (err instanceof ApiError) {
    const msg = err.message || '';
    if (err.status === 404 || msg.toLowerCase().includes('not found')) {
      return `未找到插件「${pluginId}」，请先在「插件」页注册并启用`;
    }
    if (msg.toLowerCase().includes('disabled')) {
      return `插件「${pluginId}」已停用，请先在「插件」页启用`;
    }
    if (msg.toLowerCase().includes('does not support interactive login')) {
      return `插件「${pluginId}」不支持交互式登录`;
    }
    return msg || `请求失败 (HTTP ${err.status})`;
  }
  return err instanceof Error ? err.message : '无法检查插件状态';
}

export function formatCheckinBadge(c: PluginAccountCheckin | null | undefined): {
  text: string;
  tone: 'ok' | 'warn' | 'muted';
  title?: string;
} | null {
  if (!c || !c.outcome) return null;
  if (c.outcome === 'claimed') {
    const parts = [c.today ? '今日已签' : `${c.day || ''}已签`];
    if (typeof c.credit === 'number' && c.credit > 0) parts.push(`+${c.credit}`);
    if (typeof c.streak === 'number' && c.streak > 0) parts.push(`${c.streak}天`);
    return { text: parts.join(' '), tone: 'ok', title: c.message || undefined };
  }
  if (c.outcome === 'done') {
    const parts = [c.today ? '今日已签' : `${c.day || ''}已签`];
    if (typeof c.credit === 'number' && c.credit > 0) parts.push(`+${c.credit}`);
    return { text: parts.join(' '), tone: 'ok', title: c.message || undefined };
  }
  if (c.outcome === 'failed') {
    return {
      text: '签到失败',
      tone: 'warn',
      title: c.message || '稍后自动重试',
    };
  }
  if (c.outcome === 'inactive') {
    return { text: '签到未开启', tone: 'muted', title: c.message || undefined };
  }
  if (c.outcome === 'ineligible') {
    return { text: '不可签到', tone: 'muted', title: c.message || undefined };
  }
  return { text: c.outcome, tone: 'muted', title: c.message || undefined };
}

function manifestProviders(probe: PluginProbeResponse | null): string[] {
  const raw = probe?.manifest?.providers;
  if (!Array.isArray(raw)) return [];
  return raw.filter((v): v is string => typeof v === 'string' && v.trim().length > 0);
}

export function PluginAuthPanel({
  pluginId,
  defaultSite,
  onNotify,
}: PluginAuthPanelProps) {
  const trimmedId = pluginId.trim();
  const [probing, setProbing] = useState(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [probe, setProbe] = useState<PluginProbeResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [selectedSite, setSelectedSite] = useState<string>(defaultSite || '');
  const [feedback, setFeedback] = useState<{
    tone: 'ok' | 'info' | 'danger';
    text: string;
  } | null>(null);

  const reqSeqRef = useRef(0);

  const runProbe = useCallback(async (targetId: string) => {
    const id = targetId.trim();
    const seq = ++reqSeqRef.current;
    if (!id) {
      setProbe(null);
      setError(null);
      setProbing(false);
      return;
    }
    setProbing(true);
    setError(null);
    try {
      const res = await api.probePlugin(id);
      if (reqSeqRef.current !== seq) return;
      setProbe(res);
      setError(null);
    } catch (err) {
      if (reqSeqRef.current !== seq) return;
      setProbe(null);
      setError(friendlyPluginError(id, err));
    } finally {
      if (reqSeqRef.current === seq) {
        setProbing(false);
      }
    }
  }, []);

  useEffect(() => {
    setFeedback(null);
    if (!trimmedId) {
      reqSeqRef.current += 1;
      setProbe(null);
      setError(null);
      setProbing(false);
      return;
    }
    const timer = window.setTimeout(() => {
      void runProbe(trimmedId);
    }, 180);
    return () => window.clearTimeout(timer);
  }, [trimmedId, runProbe]);

  const providers = useMemo(() => manifestProviders(probe), [probe]);

  useEffect(() => {
    if (defaultSite && providers.includes(defaultSite)) {
      setSelectedSite(defaultSite);
      return;
    }
    if (providers.length > 0 && (!selectedSite || !providers.includes(selectedSite))) {
      setSelectedSite(providers[0]);
    }
  }, [defaultSite, providers, selectedSite]);

  async function runLoginAction(
    actionKey: string,
    payload?: PluginLoginRequest,
    successHint?: string
  ) {
    if (!trimmedId || busyAction) return;
    setBusyAction(actionKey);
    setFeedback(null);
    setError(null);
    try {
      const res = await api.loginPlugin(trimmedId, payload);
      setProbe({ manifest: res.manifest, auth_status: res.auth_status });
      if (successHint) {
        const text = res.auth_status.details
          ? `${successHint} · ${res.auth_status.details}`
          : successHint;
        setFeedback({ tone: 'ok', text });
        onNotify?.(text, 'ok');
      } else if (res.auth_status.authenticated) {
        const label = res.auth_status.account_label
          ? `已登录 · ${res.auth_status.account_label}`
          : '插件账号已登录';
        setFeedback({ tone: 'ok', text: label });
        onNotify?.(label, 'ok');
      } else {
        const msg =
          res.auth_status.details || '未完成登录，请在浏览器完成授权后重试';
        setFeedback({ tone: 'info', text: msg });
        onNotify?.(msg, 'info');
      }
    } catch (err) {
      const msg = friendlyPluginError(trimmedId, err);
      setFeedback({ tone: 'danger', text: msg });
      onNotify?.(msg, 'danger');
    } finally {
      setBusyAction(null);
    }
  }

  const authStatus = normalizeAuthStatus(probe?.auth_status);
  const accounts: PluginAccountSummary[] = Array.isArray(authStatus?.accounts)
    ? authStatus.accounts
    : [];
  const supportsLogin =
    probe?.manifest && typeof probe.manifest.supports_login === 'boolean'
      ? probe.manifest.supports_login
      : null;
  const supportsQuota = probe?.manifest?.supports_quota === true;
  const pluginLabel =
    (typeof probe?.manifest?.name === 'string' && probe.manifest.name.trim()) ||
    trimmedId ||
    '插件';

  const isMultiAccountCapable =
    Array.isArray(authStatus?.accounts) || providers.length > 1;
  const targetSite = selectedSite || providers[0] || undefined;

  const dotClass = !trimmedId
    ? 'status-dot muted'
    : error
      ? 'status-dot danger'
      : authStatus?.authenticated
        ? 'status-dot ok'
        : probing
          ? 'status-dot muted'
          : 'status-dot warn';

  const statusHeading = !trimmedId
    ? '请先填写 Plugin ID'
    : error
      ? error
      : probing && !authStatus
        ? `正在检查「${trimmedId}」登录状态…`
        : authStatus?.authenticated
          ? accounts.length > 0
            ? `已登录 ${accounts.filter((a) => a.authenticated).length}/${accounts.length} 个账号`
            : authStatus.account_label
              ? `已登录 · ${authStatus.account_label}`
              : `${pluginLabel} 已登录`
          : authStatus
            ? `${pluginLabel} 尚未登录`
            : `等待检查「${trimmedId}」登录状态`;

  const loginDisabled =
    !trimmedId || Boolean(busyAction) || Boolean(error) || supportsLogin === false;

  return (
    <div class="plugin-auth-panel">
      <div class="plugin-auth-top">
        <div class="plugin-auth-status">
          <span class={dotClass} />
          <div class="plugin-auth-status-text">
            <div class="plugin-auth-title">{statusHeading}</div>
            {!error && authStatus?.details && (
              <div class="plugin-auth-detail">{authStatus.details}</div>
            )}
          </div>
        </div>
        <div class="plugin-auth-actions">
          {providers.length > 1 && supportsLogin !== false && (
            <select
              class="select plugin-site-select"
              value={targetSite || ''}
              disabled={loginDisabled}
              title="选择要添加账号的站点"
              onChange={(e) =>
                setSelectedSite((e.currentTarget as HTMLSelectElement).value)
              }
            >
              {providers.map((site) => (
                <option key={site} value={site}>
                  {site}
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            class={
              authStatus?.authenticated
                ? 'btn btn-sm'
                : 'btn btn-primary btn-sm'
            }
            disabled={loginDisabled}
            title={
              supportsLogin === false
                ? '该插件不支持交互式登录'
                : authStatus?.authenticated && isMultiAccountCapable
                  ? '拉起浏览器 OAuth 追加新账号（同一账号会自动刷新并去重）'
                  : '调用插件官方登录流程（未登录时会自动打开浏览器完成 OAuth 授权）'
            }
            onClick={() =>
              void runLoginAction(
                'login',
                authStatus?.authenticated && isMultiAccountCapable
                  ? { mode: 'add', ...(targetSite ? { site: targetSite } : {}) }
                  : undefined
              )
            }
          >
            {busyAction === 'login'
              ? '登录中（请在浏览器完成授权）…'
              : supportsLogin === false
                ? '不支持交互登录'
                : authStatus?.authenticated && isMultiAccountCapable
                  ? '+ 添加账号'
                  : '登录插件账号'}
          </button>
          {isMultiAccountCapable && authStatus?.authenticated && supportsQuota && (
            <button
              type="button"
              class="btn btn-sm"
              disabled={loginDisabled}
              title="对所有已登录账号立即执行每日签到"
              onClick={() =>
                void runLoginAction(
                  'checkin',
                  { action: 'checkin', site: 'both', force: true },
                  '签到已完成'
                )
              }
            >
              {busyAction === 'checkin' ? '签到中…' : '立即签到'}
            </button>
          )}
          <button
            type="button"
            class="btn btn-ghost btn-sm"
            disabled={!trimmedId || probing || Boolean(busyAction)}
            onClick={() => void runProbe(trimmedId)}
          >
            {probing ? '检查中…' : '刷新状态'}
          </button>
        </div>
      </div>

      {accounts.length > 0 && (
        <div class="plugin-accounts-list">
          {accounts.map((acct) => {
            const siteId = acct.site_id || '';
            const badge = formatCheckinBadge(acct.checkin);
            const quotaText =
              acct.quota?.display ||
              (typeof acct.quota?.remaining_pct === 'number'
                ? `${Math.round(acct.quota.remaining_pct)}% 剩余`
                : null);
            const rowKey = `${siteId}:${acct.id}`;
            return (
              <div key={rowKey} class="plugin-account-row">
                <div class="plugin-account-main">
                  <span
                    class={
                      acct.authenticated ? 'status-dot ok' : 'status-dot warn'
                    }
                  />
                  {acct.site_id && (
                    <span class="plugin-account-site mono">{acct.site_id}</span>
                  )}
                  <span class="plugin-account-label" title={acct.id}>
                    {acct.label || acct.id}
                  </span>
                  {acct.active && (
                    <span class="plugin-account-badge tone-ok">默认</span>
                  )}
                  {acct.plan && (
                    <span class="plugin-account-badge tone-muted">
                      {acct.plan}
                    </span>
                  )}
                  {quotaText && (
                    <span
                      class="plugin-account-badge tone-muted mono"
                      title={
                        typeof acct.quota?.remaining_pct === 'number'
                          ? `剩余 ${Math.round(acct.quota.remaining_pct)}%`
                          : undefined
                      }
                    >
                      额度 {quotaText}
                    </span>
                  )}
                  {badge && (
                    <span
                      class={`plugin-account-badge tone-${badge.tone}`}
                      title={badge.title}
                    >
                      {badge.text}
                    </span>
                  )}
                </div>
                {siteId && (
                  <div class="plugin-account-ops">
                    {!acct.active && acct.authenticated && (
                      <button
                        type="button"
                        class="btn btn-ghost btn-xs"
                        disabled={Boolean(busyAction)}
                        onClick={() =>
                          void runLoginAction(
                            `use:${rowKey}`,
                            {
                              action: 'use',
                              site: siteId,
                              account_id: acct.id,
                            },
                            `已切换默认账号为 ${acct.label || acct.id}`
                          )
                        }
                      >
                        设为默认
                      </button>
                    )}
                    <button
                      type="button"
                      class="btn btn-ghost btn-xs"
                      style={{ color: 'var(--danger)' }}
                      disabled={Boolean(busyAction)}
                      onClick={() =>
                        void runLoginAction(
                          `remove:${rowKey}`,
                          {
                            action: 'remove',
                            site: siteId,
                            account_id: acct.id,
                          },
                          `已移除账号 ${acct.label || acct.id}`
                        )
                      }
                    >
                      移除
                    </button>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}

      <div class="plugin-auth-hint">
        {authStatus?.authenticated
          ? '此供应商通过插件官方 OAuth 登录鉴权，支持每站点添加多个账号、聚合额度并自动每日签到，无需填写 API Key。'
          : '此供应商通过插件官方 OAuth 登录鉴权，不是填写 API Key。点击「登录插件账号」将拉起浏览器完成登录。'}
      </div>

      {feedback && (
        <div class={`plugin-auth-feedback tone-${feedback.tone}`}>
          {feedback.text}
        </div>
      )}
    </div>
  );
}
