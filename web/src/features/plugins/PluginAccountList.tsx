import type {
  PluginAccountCheckin,
  PluginAccountSummary,
  PluginLoginRequest,
} from '../../lib/types';
import styles from './plugins.module.css';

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

const BADGE_TONE_CLASS: Record<'ok' | 'warn' | 'muted', string> = {
  ok: styles.toneOk,
  warn: styles.toneWarn,
  muted: styles.toneMuted,
};

export interface PluginAccountListProps {
  accounts: PluginAccountSummary[];
  busy: boolean;
  onAction: (
    actionKey: string,
    payload: PluginLoginRequest,
    successHint: string
  ) => Promise<void>;
}

export function PluginAccountList({
  accounts,
  busy,
  onAction,
}: PluginAccountListProps) {
  if (accounts.length === 0) return null;

  return (
    <div class={styles.pluginAccountsList}>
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
          <div key={rowKey} class={styles.pluginAccountRow}>
            <div class={styles.pluginAccountMain}>
              <span class={acct.authenticated ? 'status-dot ok' : 'status-dot warn'} />
              {acct.site_id && (
                <span class={`${styles.pluginAccountSite} mono`}>{acct.site_id}</span>
              )}
              <span class={styles.pluginAccountLabel} title={acct.id}>
                {acct.label || acct.id}
              </span>
              {acct.active && (
                <span class={`${styles.pluginAccountBadge} ${styles.toneOk}`}>默认</span>
              )}
              {acct.plan && (
                <span class={`${styles.pluginAccountBadge} ${styles.toneMuted}`}>
                  {acct.plan}
                </span>
              )}
              {quotaText && (
                <span
                  class={`${styles.pluginAccountBadge} ${styles.toneMuted} mono`}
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
                  class={`${styles.pluginAccountBadge} ${BADGE_TONE_CLASS[badge.tone]}`}
                  title={badge.title}
                >
                  {badge.text}
                </span>
              )}
            </div>
            {siteId && (
              <div class={styles.pluginAccountOps}>
                {!acct.active && acct.authenticated && (
                  <button
                    type="button"
                    class="btn btn-ghost btn-xs"
                    disabled={busy}
                    onClick={() =>
                      void onAction(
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
                  disabled={busy}
                  onClick={() =>
                    void onAction(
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
  );
}
