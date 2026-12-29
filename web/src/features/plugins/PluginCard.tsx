import { useState } from 'preact/hooks';
import type {
  PluginAuthStatus,
  PluginEntry,
  PluginModel,
  PluginProbeResponse,
  QuotaCard,
} from '../../lib/types';
import {
  clampPct,
  formatQuotaAmount,
  formatQuotaPct,
  formatResetCountdown,
  formatTokenSize,
  quotaRemainingTone,
  shortenHomePath,
} from '../../lib/utils/index.ts';
import { ProviderBrandIcon, RefreshIcon, TrashIcon } from '../../ui/icons';
import { PluginAuthPanel } from './PluginAuthPanel';
import styles from './plugins.module.css';

export interface PluginCardProps {
  plugin: PluginEntry;
  probe?: PluginProbeResponse | null;
  probeError?: string | null;
  probing?: boolean;
  models?: PluginModel[] | null;
  loadingModels?: boolean;
  quotaCards: QuotaCard[];
  busy?: boolean;
  refreshingQuotas?: boolean;
  onToggleEnabled: (plugin: PluginEntry, enabled: boolean) => void;
  onProbe: (plugin: PluginEntry) => void;
  onRefreshQuotas: (plugin: PluginEntry) => void;
  onLoadModels: (plugin: PluginEntry) => void;
  onEdit: (plugin: PluginEntry) => void;
  onDelete: (plugin: PluginEntry) => void;
  onProbeUpdate: (pluginId: string, probe: PluginProbeResponse) => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

function normalizeAuthStatus(
  raw: PluginProbeResponse['auth_status'] | null | undefined
): PluginAuthStatus | null {
  if (!raw) return null;
  if (typeof raw === 'string') return { authenticated: true, details: raw };
  return raw;
}

export function PluginCard({
  plugin,
  probe,
  probeError,
  probing = false,
  models,
  loadingModels = false,
  quotaCards,
  busy = false,
  refreshingQuotas = false,
  onToggleEnabled,
  onProbe,
  onRefreshQuotas,
  onLoadModels,
  onEdit,
  onDelete,
  onProbeUpdate,
  onNotify,
}: PluginCardProps) {
  const [authOpen, setAuthOpen] = useState(false);
  const [modelsOpen, setModelsOpen] = useState(false);

  const firstProvider = plugin.providers[0] || plugin.id;
  const manifest = probe?.manifest;
  const authStatus = normalizeAuthStatus(probe?.auth_status);
  const supportsLogin = manifest ? manifest.supports_login : true;
  const supportsQuota = manifest ? manifest.supports_quota : false;
  const supportsHttpFetch = Boolean(manifest?.supports_http_fetch);

  const statusTone = !plugin.enabled
    ? 'muted'
    : probeError
      ? 'danger'
      : authStatus?.authenticated
        ? 'ok'
        : authStatus
          ? 'warn'
          : 'muted';

  const statusLabel = !plugin.enabled
    ? '已停用'
    : probing
      ? '探测中…'
      : probeError
        ? '探测失败'
        : authStatus?.authenticated
          ? authStatus.account_label || '已认证'
          : authStatus
            ? '未登录'
            : '待探测';

  const allWindows = quotaCards.flatMap((c) => c.windows || []);
  const primaryCard = quotaCards[0] || null;
  const nowMs = Date.now();

  function handleModelsClick() {
    if (!models && !loadingModels) {
      onLoadModels(plugin);
      setModelsOpen(true);
    } else {
      setModelsOpen((v) => !v);
    }
  }

  return (
    <article
      class={
        plugin.enabled
          ? styles.pluginCard
          : `${styles.pluginCard} ${styles.disabled}`
      }
    >
      <div class={styles.pluginCardHead}>
        <div class={styles.pluginCardIdent}>
          <ProviderBrandIcon id={firstProvider} size={30} />
          <div class={styles.pluginIdentText}>
            <div class={styles.pluginTitleRow}>
              <span class={styles.pluginCardName}>{plugin.name}</span>
              <span class="badge badge-mono">{plugin.id}</span>
              {manifest?.version && (
                <span class="badge badge-mono">v{manifest.version}</span>
              )}
            </div>
            <div class={styles.pluginMetaRow}>
              <span class="status-inline">
                <span class={`status-dot ${statusTone}`} />
                <span class={`status-text ${statusTone} ${styles.pluginStatusText}`}>
                  {statusLabel}
                </span>
              </span>
              <span class={`mono ${styles.pluginExecPath}`} title={plugin.executable}>
                {shortenHomePath(plugin.executable)}
              </span>
            </div>
          </div>
        </div>

        <label class="toggle-switch" title={plugin.enabled ? '停用插件' : '启用插件'}>
          <input
            type="checkbox"
            checked={plugin.enabled}
            disabled={busy}
            onChange={(e) =>
              onToggleEnabled(plugin, (e.currentTarget as HTMLInputElement).checked)
            }
          />
          <span class="switch-track" />
        </label>
      </div>

      {/* Capability Pills & Bound Providers */}
      <div class={styles.pluginPillsRow}>
        {supportsHttpFetch && <span class="badge badge-info">HTTP 透传</span>}
        {manifest?.supports_login && <span class="badge">OAuth 登录</span>}
        {manifest?.supports_quota && <span class="badge">配额查询</span>}
        {plugin.providers.map((pid) => (
          <span key={pid} class="tag-pill mono">
            {pid}
          </span>
        ))}
        {plugin.args.length > 0 && (
          <span
            class="tag-pill muted mono"
            title={`启动参数: ${plugin.args.join(' ')}`}
          >
            {plugin.args.length} 参数
          </span>
        )}
      </div>

      {probeError && (
        <div class="callout callout-danger" role="alert">
          {probeError}
        </div>
      )}

      {/* Inline Quota Progress Bars */}
      {(allWindows.length > 0 || primaryCard?.balance) && (
        <div class={styles.pluginQuotaBox}>
          <div class={styles.pluginQuotaHead}>
            <span class="tiny-text">插件额度</span>
            {primaryCard?.balance && (
              <span class="mono tiny-text" style={{ color: 'var(--text)' }}>
                余额 {primaryCard.balance}
              </span>
            )}
          </div>
          {allWindows.slice(0, 3).map((w, idx) => {
            const remPct = clampPct(w.remaining_pct);
            const tone = quotaRemainingTone(remPct);
            const amount = formatQuotaAmount(w);
            const reset = formatResetCountdown(w.resets_at, nowMs);
            return (
              <div key={`${w.name}-${idx}`} class={styles.pluginQuotaRow}>
                <div class={styles.pluginQuotaMeta}>
                  <span class={styles.pluginQuotaLabel}>{w.label || w.name}</span>
                  <span class="mono tiny-text">
                    {amount ? `${amount} · ` : ''}剩余 {formatQuotaPct(remPct)}% ·{' '}
                    {reset.text}
                  </span>
                </div>
                <div class="quota-bar-row">
                  <div class="progress-track">
                    <div
                      class={`quota-bar-fill ${tone}`}
                      style={{ width: `${remPct}%` }}
                    />
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {/* Expandable Auth Panel */}
      {authOpen && plugin.enabled && (
        <PluginAuthPanel
          pluginId={plugin.id}
          defaultSite={firstProvider}
          initialProbe={probe}
          onProbeUpdate={(next) => onProbeUpdate(plugin.id, next)}
          onNotify={onNotify}
        />
      )}

      {/* Expandable Models List */}
      {modelsOpen && (
        <div class={styles.pluginModelsBox}>
          <div class={styles.pluginModelsHead}>
            <span class="tiny-text">
              模型列表 {models ? `(${models.length})` : ''}
            </span>
            <button
              type="button"
              class="btn btn-ghost btn-xs"
              disabled={loadingModels || !plugin.enabled}
              onClick={() => onLoadModels(plugin)}
            >
              {loadingModels ? '拉取中…' : '刷新'}
            </button>
          </div>
          {loadingModels && !models ? (
            <div class="tiny-text">正在从插件读取模型目录…</div>
          ) : models && models.length === 0 ? (
            <div class="tiny-text">该插件暂未返回模型目录</div>
          ) : models ? (
            <div class={styles.pluginModelsChips}>
              {models.slice(0, 16).map((m) => {
                const ctx = formatTokenSize(m.context_window);
                return (
                  <span
                    key={m.id}
                    class="badge badge-mono"
                    title={`${m.display_name || m.id}${ctx ? ` · ${ctx}` : ''}`}
                  >
                    {m.id}
                    {ctx ? ` · ${ctx}` : ''}
                  </span>
                );
              })}
              {models.length > 16 && (
                <span class="tiny-text">+{models.length - 16} 更多</span>
              )}
            </div>
          ) : null}
        </div>
      )}

      {/* Action Footer */}
      <div class={styles.pluginCardFooter}>
        <div class={styles.pluginCardActions}>
          <button
            type="button"
            class="btn btn-xs"
            disabled={!plugin.enabled || probing || busy}
            onClick={() => onProbe(plugin)}
          >
            <RefreshIcon size={11} class={probing ? 'spin' : ''} />
            <span>{probing ? '探测中…' : '测活'}</span>
          </button>

          {supportsLogin !== false && (
            <button
              type="button"
              class={authOpen ? 'btn btn-xs btn-secondary' : 'btn btn-xs'}
              disabled={!plugin.enabled || busy}
              onClick={() => setAuthOpen((v) => !v)}
            >
              {authOpen
                ? '收起认证'
                : authStatus?.authenticated
                  ? '账号管理'
                  : '登录认证'}
            </button>
          )}

          <button
            type="button"
            class={modelsOpen ? 'btn btn-xs btn-secondary' : 'btn btn-xs'}
            disabled={!plugin.enabled || loadingModels || busy}
            onClick={handleModelsClick}
          >
            {loadingModels
              ? '模型…'
              : models
                ? `模型 (${models.length})`
                : '模型'}
          </button>

          {supportsQuota && (
            <button
              type="button"
              class="btn btn-xs"
              disabled={!plugin.enabled || refreshingQuotas || busy}
              onClick={() => onRefreshQuotas(plugin)}
            >
              {refreshingQuotas ? '刷新中…' : '刷新额度'}
            </button>
          )}
        </div>

        <div class={styles.pluginCardManage}>
          <button
            type="button"
            class="btn btn-ghost btn-xs"
            disabled={busy}
            onClick={() => onEdit(plugin)}
          >
            编辑
          </button>
          <button
            type="button"
            class="icon-btn danger"
            title="删除插件"
            aria-label={`删除插件 ${plugin.name}`}
            disabled={busy}
            onClick={() => onDelete(plugin)}
          >
            <TrashIcon size={13} />
          </button>
        </div>
      </div>
    </article>
  );
}
