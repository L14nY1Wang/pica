import type { ProviderTestResult, ProviderWithStatus } from '../../lib/types';
import { ChevronDownIcon, ProviderBrandIcon } from '../../ui/icons';
import {
  copyTextToClipboard,
  normalizeProviderKeys,
  proxyResolvedLabel,
  summarizeProviderProxy,
  truncateMiddle,
} from '../../lib/utils/index.ts';
import styles from './providers.module.css';

function protocolBadgeLabel(p: ProviderWithStatus): string {
  if (p.kind.type === 'plugin') return 'Plugin';
  if (p.protocol === 'anthropic') return 'Anthropic';
  if (p.protocol === 'gemini') return 'Gemini';
  return 'OpenAI';
}

function simplifyProxyLabel(label: string): string {
  if (label === '继承全局代理') return '继承代理';
  if (label === '强制直连') return '直连';
  return label;
}

export interface ProviderRowProps {
  provider: ProviderWithStatus;
  testRes?: ProviderTestResult;
  testing: boolean;
  fetching: boolean;
  toggling: boolean;
  expanded: boolean;
  onToggleExpanded: () => void;
  onToggleEnabled: (next: boolean) => void;
  onFetchModels: () => void;
  onTest: () => void;
  onEdit: () => void;
  onDelete: () => void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

export function ProviderRow({
  provider: p,
  testRes,
  testing,
  fetching,
  toggling,
  expanded,
  onToggleExpanded,
  onToggleEnabled,
  onFetchModels,
  onTest,
  onEdit,
  onDelete,
  onNotify,
}: ProviderRowProps) {
  const maxPreview = 4;
  const visibleModels = expanded ? p.models : p.models.slice(0, maxPreview);
  const hideCount = p.models.length - maxPreview;

  const keys = normalizeProviderKeys(p);
  const enabledKeyCount = keys.filter((k) => k.enabled !== false).length;
  const enabledModelCount = p.models.filter((m) => m.enabled !== false).length;
  const proxySummary = summarizeProviderProxy(p);
  const proxyLabel = simplifyProxyLabel(proxySummary.label);
  const proxyTag = testRes ? proxyResolvedLabel(testRes.resolved_proxy) : '';

  const keyStatuses = p.key_statuses || [];
  const cooldownKeys = keyStatuses.filter(
    (ks) => ks.enabled && (ks.cooldown_remaining_secs ?? 0) > 0
  );
  const missingSecretKeys = keyStatuses.filter((ks) => ks.enabled && !ks.has_secret);
  const maxCooldownSecs = cooldownKeys.reduce(
    (acc, ks) => Math.max(acc, ks.cooldown_remaining_secs ?? 0),
    0
  );
  const skipRedactionActive =
    p.skip_redaction === true || (p.skip_redaction == null && p.kind.type === 'local');

  const missingKey = !p.has_keys && keys.length === 0 && p.kind.type === 'api_key';
  const keyLabel =
    keys.length > 0
      ? enabledKeyCount < keys.length
        ? `${enabledKeyCount}/${keys.length} 密钥`
        : `${keys.length} 密钥`
      : p.has_keys
        ? `${p.key_count} 密钥`
        : p.kind.type === 'local'
          ? '免密钥'
          : p.kind.type === 'plugin'
            ? '插件鉴权'
            : '未配密钥';
  const keyDotClass =
    missingSecretKeys.length > 0
      ? 'status-dot danger'
      : missingKey || cooldownKeys.length > 0
        ? 'status-dot warn'
        : p.enabled
          ? 'status-dot ok'
          : 'status-dot muted';

  return (
    <article
      class={
        p.enabled ? styles.providerRow : `${styles.providerRow} ${styles.disabled}`
      }
    >
      <div class={styles.providerRowTop}>
        <div class={styles.providerRowLeft}>
          <div class={styles.providerRowHead}>
            <ProviderBrandIcon
              id={p.id}
              baseUrl={p.base_url}
              iconUrl={p.icon_url}
              name={p.name}
              size={30}
            />
            <div class={styles.providerTitleText}>
              <div class={styles.providerNameRow}>
                <span class={styles.providerName}>{p.name}</span>
                <span class="badge badge-mono">{protocolBadgeLabel(p)}</span>
                {skipRedactionActive && (
                  <span
                    class="badge"
                    title={
                      p.skip_redaction === true
                        ? '已配置跳过隐私脱敏'
                        : '本地供应商默认跳过隐私脱敏'
                    }
                  >
                    免脱敏
                  </span>
                )}
                {cooldownKeys.length > 0 && (
                  <span
                    class="badge badge-warn badge-mono"
                    title={cooldownKeys
                      .map(
                        (ks) =>
                          `${ks.label || ks.key_ref}: 冷却 ${ks.cooldown_remaining_secs}s`
                      )
                      .join('\n')}
                  >
                    冷却中 {maxCooldownSecs}s
                  </span>
                )}
                {missingSecretKeys.length > 0 && (
                  <span
                    class="badge badge-danger"
                    title={`缺少密钥凭据：${missingSecretKeys
                      .map((ks) => ks.label || ks.key_ref)
                      .join(', ')}`}
                  >
                    缺凭据 ×{missingSecretKeys.length}
                  </span>
                )}
                <span class={`${styles.providerIdSub} mono`}>{p.id}</span>
              </div>

              <div class={`${styles.providerMetaLine} mono`} title={proxySummary.title}>
                <button
                  type="button"
                  class={`${styles.providerUrlBtn} mono`}
                  style={{ marginLeft: 0, display: 'inline', padding: 0 }}
                  title={`复制 ${p.base_url}`}
                  onClick={async () => {
                    const ok = await copyTextToClipboard(p.base_url);
                    if (ok) onNotify(`已复制 ${p.base_url}`, 'ok');
                  }}
                >
                  <span class="privacy-sensitive">
                    {truncateMiddle(p.base_url, 42)}
                  </span>
                </button>
                <span class="dot-sep">·</span>
                <span>
                  {proxySummary.customUrl
                    ? `${proxyLabel} ${truncateMiddle(proxySummary.customUrl, 20)}`
                    : proxyLabel}
                </span>
                <span class="dot-sep">·</span>
                <span class="status-inline" style={{ gap: '5px' }}>
                  <span class={keyDotClass} />
                  <span style={missingKey ? { color: 'var(--warn)' } : undefined}>
                    {keyLabel}
                  </span>
                </span>
                <span class="dot-sep">·</span>
                <span>{enabledModelCount} 模型</span>
              </div>
            </div>
          </div>

          {p.models.length > 0 && (
            <div class={styles.modelChips}>
              {visibleModels.map((m) => (
                <span
                  key={m.id}
                  class={
                    m.enabled === false
                      ? `${styles.modelChip} ${styles.disabled} mono`
                      : `${styles.modelChip} mono`
                  }
                >
                  {m.id}
                </span>
              ))}
              {hideCount > 0 && (
                <button
                  type="button"
                  class={`${styles.modelChip} ${styles.more} mono`}
                  onClick={onToggleExpanded}
                >
                  <span>{expanded ? '收起' : `+${hideCount}`}</span>
                  <ChevronDownIcon size={10} class={expanded ? 'flip' : ''} />
                </button>
              )}
            </div>
          )}

          {testRes && (
            <div
              class="status-inline mono"
              style={{
                marginLeft: '41px',
                marginTop: '4px',
                fontSize: '11.5px',
                color: testRes.ok ? 'var(--text-muted)' : 'var(--danger)',
              }}
            >
              <span class={testRes.ok ? 'status-dot ok' : 'status-dot danger'} />
              <span>
                {testRes.ok
                  ? `HTTP ${testRes.status} · ${proxyTag ? `${proxyTag} · ` : ''}${testRes.latency_ms}ms`
                  : `${testRes.message || `HTTP ${testRes.status}`}`}
              </span>
            </div>
          )}
        </div>

        <div class={styles.providerRowRight}>
          <label class="toggle-switch" title={p.enabled ? '停用' : '启用'}>
            <input
              type="checkbox"
              checked={p.enabled}
              disabled={toggling}
              onChange={(e) =>
                onToggleEnabled((e.currentTarget as HTMLInputElement).checked)
              }
            />
            <span class="switch-track" />
          </label>

          <div class={styles.providerRowActions}>
            <button
              type="button"
              class="btn btn-ghost btn-xs"
              disabled={fetching || toggling}
              onClick={onFetchModels}
            >
              {fetching ? '拉取中…' : '拉取'}
            </button>
            <button
              type="button"
              class="btn btn-ghost btn-xs"
              disabled={testing || toggling}
              onClick={onTest}
            >
              {testing ? '测试中…' : '测试'}
            </button>
            <button
              type="button"
              class="btn btn-ghost btn-xs"
              onClick={onEdit}
            >
              编辑
            </button>
            <button
              type="button"
              class="btn btn-ghost btn-xs"
              style={{ color: 'var(--danger)' }}
              onClick={onDelete}
            >
              删除
            </button>
          </div>
        </div>
      </div>
    </article>
  );
}
