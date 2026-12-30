import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { ApiError, api } from '../../lib/api';
import { useMountedRef } from '../../lib/hooks';
import type {
  PluginAccountSummary,
  PluginAuthStatus,
  PluginLoginRequest,
  PluginProbeResponse,
} from '../../lib/types';
import { PluginAccountList } from './PluginAccountList';
import styles from './plugins.module.css';

export interface PluginAuthPanelProps {
  pluginId: string;
  defaultSite?: string;
  onNotify?: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

function normalizeAuthStatus(raw: PluginProbeResponse['auth_status'] | null | undefined): PluginAuthStatus | null {
  if (!raw) return null;
  return typeof raw === 'string' ? { authenticated: true, details: raw } : raw;
}

function friendlyPluginError(pluginId: string, err: unknown): string {
  if (err instanceof ApiError) {
    const msg = err.message || '';
    const lower = msg.toLowerCase();
    if (err.status === 404 || lower.includes('not found')) {
      return `未找到插件「${pluginId}」，请先在「插件」页注册并启用`;
    }
    if (lower.includes('disabled')) return `插件「${pluginId}」已停用，请先在「插件」页启用`;
    if (lower.includes('does not support interactive login')) return `插件「${pluginId}」不支持交互式登录`;
    return msg || `请求失败 (HTTP ${err.status})`;
  }
  return err instanceof Error ? err.message : '无法检查插件状态';
}

function manifestProviders(probe: PluginProbeResponse | null): string[] {
  const raw = probe?.manifest?.providers;
  if (!Array.isArray(raw)) return [];
  return raw.filter((v): v is string => typeof v === 'string' && v.trim().length > 0);
}

function extractSafeHttpUrl(text: string | null | undefined): string | null {
  const match = text?.match(/https?:\/\/[^\s)>"']+/i);
  if (!match) return null;
  try {
    const u = new URL(match[0]);
    return u.protocol === 'http:' || u.protocol === 'https:' ? u.toString() : null;
  } catch {
    return null;
  }
}

function detectCredentialPrompt(details: string | null | undefined): 'api_key' | 'code' | null {
  if (!details) return null;
  const lower = details.toLowerCase();
  if (lower.includes('api_key') || lower.includes('api key')) return 'api_key';
  if (lower.includes('submit code') || lower.includes('provide code') || lower.includes('authorize at')) {
    return 'code';
  }
  return null;
}

const FEEDBACK_TONE_CLASS: Record<'ok' | 'info' | 'danger', string> = {
  ok: styles.toneOk,
  info: '',
  danger: styles.toneDanger,
};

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
  const [credExpanded, setCredExpanded] = useState(false);
  const [credMode, setCredMode] = useState<'api_key' | 'code'>('api_key');
  const [credValue, setCredValue] = useState('');
  const [methodIndex, setMethodIndex] = useState('');
  const [feedback, setFeedback] = useState<{ tone: 'ok' | 'info' | 'danger'; text: string } | null>(null);

  const mountedRef = useMountedRef();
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
      if (!mountedRef.current || reqSeqRef.current !== seq) return;
      setProbe(res);
      setError(null);
    } catch (err) {
      if (!mountedRef.current || reqSeqRef.current !== seq) return;
      setProbe(null);
      setError(friendlyPluginError(id, err));
    } finally {
      if (mountedRef.current && reqSeqRef.current === seq) setProbing(false);
    }
  }, [mountedRef]);

  useEffect(() => {
    reqSeqRef.current += 1;
    setFeedback(null);
    setCredValue('');
    setBusyAction(null);
    setProbe(null);
    setError(null);
    setProbing(false);
    if (!trimmedId) {
      return;
    }
    const timer = window.setTimeout(() => void runProbe(trimmedId), 180);
    return () => {
      window.clearTimeout(timer);
      reqSeqRef.current += 1;
    };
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

  async function runLoginAction(actionKey: string, payload?: PluginLoginRequest, successHint?: string) {
    if (!trimmedId || busyAction) return;
    const targetId = trimmedId;
    const seq = ++reqSeqRef.current;
    setProbing(false);
    setBusyAction(actionKey);
    setFeedback(null);
    setError(null);
    try {
      const res = await api.loginPlugin(targetId, payload);
      if (!mountedRef.current || reqSeqRef.current !== seq) return;
      const nextProbe: PluginProbeResponse = { manifest: res.manifest, auth_status: res.auth_status };
      setProbe(nextProbe);

      const promptHint = detectCredentialPrompt(res.auth_status.details);
      if (!res.auth_status.authenticated && promptHint) {
        setCredMode(promptHint);
        setCredExpanded(true);
      }

      if (successHint && res.auth_status.authenticated) {
        const text = res.auth_status.details ? `${successHint} · ${res.auth_status.details}` : successHint;
        setFeedback({ tone: 'ok', text });
        onNotify?.(text, 'ok');
      } else if (res.auth_status.authenticated) {
        const label = res.auth_status.account_label ? `已登录 · ${res.auth_status.account_label}` : '插件账号已登录';
        setFeedback({ tone: 'ok', text: label });
        setCredValue('');
        onNotify?.(label, 'ok');
      } else {
        const msg = res.auth_status.details || '未完成登录，请在浏览器完成授权或输入凭证后重试';
        setFeedback({ tone: 'info', text: msg });
        onNotify?.(msg, 'info');
      }
    } catch (err) {
      if (!mountedRef.current || reqSeqRef.current !== seq) return;
      const msg = friendlyPluginError(targetId, err);
      setFeedback({ tone: 'danger', text: msg });
      onNotify?.(msg, 'danger');
    } finally {
      if (mountedRef.current && reqSeqRef.current === seq) {
        setBusyAction(null);
      }
    }
  }

  const authStatus = normalizeAuthStatus(probe?.auth_status);
  const accounts: PluginAccountSummary[] = Array.isArray(authStatus?.accounts) ? authStatus.accounts : [];
  const supportsLogin = probe?.manifest && typeof probe.manifest.supports_login === 'boolean' ? probe.manifest.supports_login : null;
  const supportsQuota = probe?.manifest?.supports_quota === true;
  const pluginLabel = (typeof probe?.manifest?.name === 'string' && probe.manifest.name.trim()) || trimmedId || '插件';
  const isMultiAccountCapable = Array.isArray(authStatus?.accounts) || providers.length > 1;
  const targetSite = selectedSite || providers[0] || undefined;
  const authUrl = extractSafeHttpUrl(feedback?.text || authStatus?.details || undefined);
  const promptKind = detectCredentialPrompt(feedback?.text || authStatus?.details || undefined);
  const showInlineCredForm = credExpanded || Boolean(promptKind);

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

  const loginDisabled = !trimmedId || Boolean(busyAction) || Boolean(error) || supportsLogin === false;

  async function handleSubmitCredential() {
    if (loginDisabled) return;
    const trimmedCred = credValue.trim();
    if (!trimmedCred) return;
    const rawIdx = methodIndex.trim();
    const parsedMethodIdx = rawIdx !== '' && Number.isInteger(Number(rawIdx)) ? Number(rawIdx) : undefined;
    await runLoginAction(
      'cred-login',
      {
        ...(credMode === 'api_key' ? { api_key: trimmedCred } : { code: trimmedCred }),
        ...(parsedMethodIdx !== undefined ? { method_index: parsedMethodIdx } : {}),
        ...(targetSite ? { site: targetSite } : {}),
      },
      '插件凭证已提交'
    );
  }

  function handleCredKeyDown(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      e.stopPropagation();
      void handleSubmitCredential();
    }
  }

  return (
    <div class={styles.pluginAuthPanel}>
      <div class={styles.pluginAuthTop}>
        <div class={styles.pluginAuthStatus}>
          <span class={dotClass} />
          <div class={styles.pluginAuthStatusText}>
            <div class={styles.pluginAuthTitle}>{statusHeading}</div>
            {!error && authStatus?.details && <div class={styles.pluginAuthDetail}>{authStatus.details}</div>}
          </div>
        </div>
        <div class={styles.pluginAuthActions}>
          {providers.length > 1 && supportsLogin !== false && (
            <select
              class={`select ${styles.pluginSiteSelect}`}
              value={targetSite || ''}
              disabled={loginDisabled}
              title="选择要添加账号的站点"
              onChange={(e) => setSelectedSite((e.currentTarget as HTMLSelectElement).value)}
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
            class={authStatus?.authenticated ? 'btn btn-sm' : 'btn btn-primary btn-sm'}
            disabled={loginDisabled}
            title={
              supportsLogin === false
                ? '该插件不支持交互式登录'
                : authStatus?.authenticated && isMultiAccountCapable
                  ? '拉起浏览器 OAuth 追加新账号（同一账号会自动刷新并去重）'
                  : '调用插件登录流程（OAuth 授权或探测可用登录方式）'
            }
            onClick={() =>
              void runLoginAction(
                'login',
                authStatus?.authenticated && isMultiAccountCapable
                  ? { mode: 'add', ...(targetSite ? { site: targetSite } : {}) }
                  : targetSite
                    ? { site: targetSite }
                    : undefined
              )
            }
          >
            {busyAction === 'login'
              ? '登录中…'
              : supportsLogin === false
                ? '不支持交互登录'
                : authStatus?.authenticated && isMultiAccountCapable
                  ? '+ 添加账号'
                  : '登录插件账号'}
          </button>
          {supportsLogin !== false && (
            <button
              type="button"
              class="btn btn-sm"
              disabled={loginDisabled}
              onClick={() => setCredExpanded((v) => !v)}
              title="手动提交 API Key 或 OAuth 授权码（适用于 OpenCode Bridge 等插件）"
            >
              {showInlineCredForm ? '收起凭证' : 'API Key / 授权码'}
            </button>
          )}
          {isMultiAccountCapable && authStatus?.authenticated && supportsQuota && (
            <button
              type="button"
              class="btn btn-sm"
              disabled={loginDisabled}
              title="对所有已登录账号立即执行每日签到"
              onClick={() => void runLoginAction('checkin', { action: 'checkin', site: 'both', force: true }, '签到已完成')}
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

      {showInlineCredForm && supportsLogin !== false && (
        <div class={styles.pluginCredForm}>
          <div class={styles.pluginCredRow}>
            <div class="seg-group">
              <button
                type="button"
                class={credMode === 'api_key' ? 'seg-btn active' : 'seg-btn'}
                onClick={() => setCredMode('api_key')}
              >
                API Key
              </button>
              <button
                type="button"
                class={credMode === 'code' ? 'seg-btn active' : 'seg-btn'}
                onClick={() => setCredMode('code')}
              >
                OAuth Code
              </button>
            </div>
            <input
              type="number"
              min={0}
              class={`input mono ${styles.pluginMethodInput}`}
              value={methodIndex}
              placeholder="method #0"
              title="可选：auth.methods 索引（默认 0）"
              onInput={(e) => setMethodIndex((e.currentTarget as HTMLInputElement).value)}
              onKeyDown={handleCredKeyDown}
            />
            <input
              type={credMode === 'api_key' ? 'password' : 'text'}
              class={`input mono privacy-sensitive ${styles.pluginCredInput}`}
              value={credValue}
              placeholder={credMode === 'api_key' ? '输入上游 API Key…' : '粘贴 OAuth 授权码 (code)…'}
              autoComplete="off"
              onInput={(e) => setCredValue((e.currentTarget as HTMLInputElement).value)}
              onKeyDown={handleCredKeyDown}
            />
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={loginDisabled || !credValue.trim()}
              onClick={() => void handleSubmitCredential()}
            >
              {busyAction === 'cred-login' ? '提交中…' : '提交登录'}
            </button>
          </div>
          {authUrl && (
            <div class={styles.pluginAuthUrlRow}>
              <span class="tiny-text">授权链接：</span>
              <a href={authUrl} target="_blank" rel="noopener noreferrer" class="mono tiny-text">
                {authUrl}
              </a>
            </div>
          )}
        </div>
      )}

      <PluginAccountList accounts={accounts} busy={Boolean(busyAction)} onAction={runLoginAction} />

      <div class={styles.pluginAuthHint}>
        {authStatus?.authenticated
          ? '此插件通过隔离进程管理鉴权凭证（0600 保护），支持刷新状态或追加凭证。'
          : '支持浏览器 OAuth 登录、API Key 或 OAuth 授权码（OpenCode Bridge）鉴权，凭证安全存储于本地隔离目录。'}
      </div>

      {feedback && (
        <div class={[styles.pluginAuthFeedback, FEEDBACK_TONE_CLASS[feedback.tone]].filter(Boolean).join(' ')}>
          {feedback.text}
        </div>
      )}
    </div>
  );
}
