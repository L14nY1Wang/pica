import type { ClientKeyWithUsage } from '../../lib/types';
import {
  clampPct,
  formatRelativeTime,
  formatTokens,
  formatUsd,
} from '../../lib/utils/index.ts';
import { EmptyState } from '../../ui/EmptyState';
import {
  CheckIcon,
  CopyIcon,
  EyeIcon,
  EyeOffIcon,
  PlusIcon,
  TrashIcon,
} from '../../ui/icons';
import { describeKeyExpiry, usageBarTone } from './gatewayHelpers.ts';
import styles from './gateway.module.css';

export interface GatewayClientKeysPanelProps {
  clientKeys: ClientKeyWithUsage[];
  loadingKeys: boolean;
  revealedKeys: Record<string, string>;
  visibleKeyIds: Record<string, boolean>;
  revealingKeyId: string | null;
  copyingKeyId: string | null;
  copiedKeyId: string | null;
  busyKeyId: string | null;
  onCreateKey: () => void;
  onEditKey: (key: ClientKeyWithUsage) => void;
  onRotateKey: (key: ClientKeyWithUsage) => void;
  onDeleteKey: (key: ClientKeyWithUsage) => void;
  onToggleKeyEnabled: (key: ClientKeyWithUsage, enabled: boolean) => void;
  onToggleKeyVisible: (key: ClientKeyWithUsage) => void;
  onCopyKey: (key: ClientKeyWithUsage) => void;
}

export function GatewayClientKeysPanel({
  clientKeys,
  loadingKeys,
  revealedKeys,
  visibleKeyIds,
  revealingKeyId,
  copyingKeyId,
  copiedKeyId,
  busyKeyId,
  onCreateKey,
  onEditKey,
  onRotateKey,
  onDeleteKey,
  onToggleKeyEnabled,
  onToggleKeyVisible,
  onCopyKey,
}: GatewayClientKeysPanelProps) {
  const enabledKeysCount = clientKeys.filter((k) => k.enabled).length;

  return (
    <section class={`card ${styles.gwCard}`} aria-label="多客户端密钥">
      <div class={styles.gwSectionHead}>
        <div class={styles.gwSectionTitleGroup}>
          <h2 class="section-title">多客户端密钥</h2>
          <span class="badge badge-mono tabular">
            {enabledKeysCount}/{clientKeys.length} 启用
          </span>
        </div>
        <span class="tiny-text">
          支持按供应商 / 模型授权、每日/每月预算与 Token 限额、RPM 限流及有效期
        </span>
      </div>

      <div class={styles.gwKeysList}>
        {loadingKeys && clientKeys.length === 0 ? (
          <EmptyState
            variant="compact"
            showEmblem={false}
            borderless
            title="正在加载客户端密钥…"
          />
        ) : clientKeys.length === 0 ? (
          <EmptyState
            variant="compact"
            showEmblem={false}
            title="暂无客户端密钥"
            description="为不同团队、脚本或设备签发独立密钥，可分别限制允许访问的模型、RPM 速率、每日/每月预算与有效期。"
            action={
              <button type="button" class="btn btn-primary btn-sm" onClick={onCreateKey}>
                <PlusIcon size={12} />
                <span>签发第一把密钥</span>
              </button>
            }
          />
        ) : (
          clientKeys.map((k) => {
            const expiry = describeKeyExpiry(k.expires_at);
            const dotCls = !k.enabled ? 'muted' : expiry.expired ? 'danger' : 'ok';
            const allowedProvs = k.allowed_providers || [];
            const allowedMods = k.allowed_models || [];
            const hasScopeLimit = allowedProvs.length > 0 || allowedMods.length > 0;
            const scopeParts: string[] = [];
            if (allowedProvs.length > 0) scopeParts.push(`${allowedProvs.length} 供应商`);
            if (allowedMods.length > 0) scopeParts.push(`${allowedMods.length} 模型`);
            const scopeTooltip = [
              allowedProvs.length > 0 ? `供应商: ${allowedProvs.join(', ')}` : '',
              allowedMods.length > 0 ? `模型/路由组: ${allowedMods.join(', ')}` : '',
            ]
              .filter(Boolean)
              .join('\n');

            const revealedKey = revealedKeys[k.id];
            const isRevealed = Boolean(visibleKeyIds[k.id] && revealedKey);
            const canReveal = Boolean(k.can_reveal || revealedKey);

            const u = k.usage;
            const todayCost = u?.today_cost_usd ?? 0;
            const monthCost = u?.month_cost_usd ?? 0;
            const todayTokens = u?.today_tokens ?? 0;

            const dailyCostPct =
              k.daily_budget_usd != null && k.daily_budget_usd > 0
                ? clampPct((todayCost / k.daily_budget_usd) * 100)
                : null;
            const monthCostPct =
              k.monthly_budget_usd != null && k.monthly_budget_usd > 0
                ? clampPct((monthCost / k.monthly_budget_usd) * 100)
                : null;
            const dailyTokPct =
              k.daily_token_limit != null && k.daily_token_limit > 0
                ? clampPct((todayTokens / k.daily_token_limit) * 100)
                : null;

            return (
              <div
                key={k.id}
                class={
                  k.enabled && !expiry.expired
                    ? styles.clientKeyCard
                    : `${styles.clientKeyCard} ${styles.disabled}`
                }
              >
                <div class={styles.clientKeyCardTop}>
                  <div class={styles.clientKeyIdent}>
                    <span class={`status-dot ${dotCls}`} />
                    <strong class={styles.clientKeyName}>{k.name}</strong>
                    <span
                      class={
                        expiry.tone === 'danger'
                          ? 'badge badge-danger'
                          : expiry.tone === 'warn'
                            ? 'badge badge-warn'
                            : 'badge'
                      }
                      title={expiry.title}
                    >
                      {expiry.label}
                    </span>
                  </div>
                  <div class={styles.clientKeyActions}>
                    <button
                      type="button"
                      class="btn btn-ghost btn-xs"
                      disabled={busyKeyId === k.id}
                      onClick={() => onEditKey(k)}
                    >
                      编辑
                    </button>
                    <button
                      type="button"
                      class="btn btn-ghost btn-xs"
                      disabled={busyKeyId === k.id}
                      onClick={() => onRotateKey(k)}
                    >
                      轮换
                    </button>
                    <label class="switch" title={k.enabled ? '停用' : '启用'}>
                      <input
                        type="checkbox"
                        checked={k.enabled}
                        disabled={busyKeyId === k.id}
                        onChange={(e) =>
                          onToggleKeyEnabled(
                            k,
                            (e.currentTarget as HTMLInputElement).checked
                          )
                        }
                      />
                      <span class="switch-track" />
                    </label>
                    <button
                      type="button"
                      class="icon-btn danger"
                      title="删除"
                      aria-label="删除"
                      onClick={() => onDeleteKey(k)}
                    >
                      <TrashIcon size={13} />
                    </button>
                  </div>
                </div>

                <div class={styles.gwKeySecretRow}>
                  <code
                    class={
                      isRevealed
                        ? `${styles.gwKeyToken} mono privacy-sensitive`
                        : `${styles.gwKeyToken} ${styles.isMasked} mono privacy-sensitive`
                    }
                  >
                    {isRevealed ? revealedKey : `${k.prefix}…`}
                  </code>
                  <div class={styles.gwKeySecretActions}>
                    {canReveal ? (
                      <>
                        <button
                          type="button"
                          class={`icon-btn ${styles.gwKeyIconBtn}`}
                          title={isRevealed ? '隐藏密钥' : '显示完整密钥'}
                          aria-label={isRevealed ? '隐藏密钥' : '显示完整密钥'}
                          disabled={revealingKeyId === k.id || busyKeyId === k.id}
                          onClick={() => onToggleKeyVisible(k)}
                        >
                          {isRevealed ? <EyeOffIcon size={13} /> : <EyeIcon size={13} />}
                        </button>
                        <button
                          type="button"
                          class={
                            copiedKeyId === k.id
                              ? `btn btn-xs ${styles.gwKeyCopyBtn} ${styles.isCopied}`
                              : `btn btn-xs ${styles.gwKeyCopyBtn}`
                          }
                          disabled={copyingKeyId === k.id || busyKeyId === k.id}
                          onClick={() => onCopyKey(k)}
                        >
                          {copiedKeyId === k.id ? (
                            <CheckIcon size={12} />
                          ) : (
                            <CopyIcon size={12} />
                          )}
                          <span>
                            {copyingKeyId === k.id
                              ? '读取中…'
                              : copiedKeyId === k.id
                                ? '已复制'
                                : '复制密钥'}
                          </span>
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        class={`btn btn-ghost btn-xs ${styles.gwKeyLegacyBtn}`}
                        title="此密钥创建于旧版本，轮换后即可随时显示与复制"
                        disabled={busyKeyId === k.id}
                        onClick={() => onRotateKey(k)}
                      >
                        轮换后可复制
                      </button>
                    )}
                  </div>
                </div>

                {k.notes && <div class={styles.clientKeyNotes}>{k.notes}</div>}

                <div class={styles.clientKeyPills}>
                  <span class="badge" title={scopeTooltip || '允许访问全部供应商与模型'}>
                    {hasScopeLimit ? scopeParts.join(' · ') : '全部模型'}
                  </span>
                  {k.rpm_limit != null && (
                    <span class="badge badge-mono">{k.rpm_limit} RPM</span>
                  )}
                  {k.monthly_token_limit != null && (
                    <span class="badge badge-mono">
                      月限 {formatTokens(k.monthly_token_limit)} tok
                    </span>
                  )}
                  <span class="tiny-text" style={{ marginLeft: 'auto' }}>
                    {u?.last_used_at
                      ? `上次使用 ${formatRelativeTime(u.last_used_at)}`
                      : `创建于 ${formatRelativeTime(k.created_at)}`}
                  </span>
                </div>

                <div class={`${styles.clientKeyUsageStrip} tabular`}>
                  <div class={styles.ckUsageMetric}>
                    <div class={`${styles.ckUsageMetricText} mono`}>
                      <span>今日 {formatUsd(todayCost)}</span>
                      {k.daily_budget_usd != null && (
                        <span class="muted-text"> / {formatUsd(k.daily_budget_usd)}</span>
                      )}
                    </div>
                    {dailyCostPct !== null && (
                      <div class={styles.ckMiniBar}>
                        <div
                          class={`progress-fill ${usageBarTone(todayCost, k.daily_budget_usd!)}`}
                          style={{ width: `${dailyCostPct}%` }}
                        />
                      </div>
                    )}
                  </div>

                  <div class={styles.ckUsageMetric}>
                    <div class={`${styles.ckUsageMetricText} mono`}>
                      <span>本月 {formatUsd(monthCost)}</span>
                      {k.monthly_budget_usd != null && (
                        <span class="muted-text"> / {formatUsd(k.monthly_budget_usd)}</span>
                      )}
                    </div>
                    {monthCostPct !== null && (
                      <div class={styles.ckMiniBar}>
                        <div
                          class={`progress-fill ${usageBarTone(monthCost, k.monthly_budget_usd!)}`}
                          style={{ width: `${monthCostPct}%` }}
                        />
                      </div>
                    )}
                  </div>

                  <div class={styles.ckUsageMetric}>
                    <div class={`${styles.ckUsageMetricText} mono`}>
                      <span>今日 {formatTokens(todayTokens)} tok</span>
                      {k.daily_token_limit != null && (
                        <span class="muted-text">
                          {' '}
                          / {formatTokens(k.daily_token_limit)} tok
                        </span>
                      )}
                    </div>
                    {dailyTokPct !== null && (
                      <div class={styles.ckMiniBar}>
                        <div
                          class={`progress-fill ${usageBarTone(todayTokens, k.daily_token_limit!)}`}
                          style={{ width: `${dailyTokPct}%` }}
                        />
                      </div>
                    )}
                  </div>
                </div>
              </div>
            );
          })
        )}
      </div>
    </section>
  );
}
