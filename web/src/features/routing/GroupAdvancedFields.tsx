import type { StickyMode } from '../../lib/types';
import { STICKY_MODE_META } from '../../lib/utils/index.ts';
import { ChevronDownIcon } from '../../ui/icons';
import {
  type GroupFormState,
  ROUTING_FAILOVER_STATUS_OPTIONS,
} from './routingGraph';
import styles from './routing.module.css';

export interface GroupAdvancedFieldsProps {
  groupForm: GroupFormState;
  open: boolean;
  onToggleOpen: () => void;
  onPatchForm: (patch: Partial<GroupFormState>) => void;
}

export function GroupAdvancedFields({
  groupForm,
  open,
  onToggleOpen,
  onPatchForm,
}: GroupAdvancedFieldsProps) {
  const baseCodes = new Set(ROUTING_FAILOVER_STATUS_OPTIONS.map((o) => o.code));
  const extraOptions = groupForm.failover_on_statuses
    .filter((c) => !baseCodes.has(c))
    .map((c) => ({ code: c, label: String(c) }));
  const statusOptions = [...ROUTING_FAILOVER_STATUS_OPTIONS, ...extraOptions];

  return (
    <div class={styles.advancedSection}>
      <button
        type="button"
        class={styles.advancedToggle}
        aria-expanded={open}
        onClick={onToggleOpen}
      >
        <div class={styles.advancedToggleLeft}>
          <span class={styles.advancedToggleTitle}>高级调度</span>
          <span class={styles.advancedToggleSummary}>
            {STICKY_MODE_META[groupForm.sticky_mode]?.short} · 切出{' '}
            {groupForm.quota_reserve_pct}%
            {groupForm.pace_hold ? ' · 速率守卫' : ''} · 重试 {groupForm.max_retries} 次
          </span>
        </div>
        <ChevronDownIcon size={14} class={open ? 'flip' : ''} />
      </button>

      {open && (
        <div class={`subpanel stack ${styles.advancedBody}`}>
          <div class="field">
            <span class="field-label">会话粘性</span>
            <div class="segmented">
              {(['auto', 'on', 'off'] as StickyMode[]).map((sm) => (
                <button
                  key={sm}
                  type="button"
                  class={groupForm.sticky_mode === sm ? 'active' : ''}
                  onClick={() => onPatchForm({ sticky_mode: sm })}
                >
                  {STICKY_MODE_META[sm].label}
                </button>
              ))}
            </div>
            <span class="field-hint">{STICKY_MODE_META[groupForm.sticky_mode].desc}</span>
          </div>

          <div class="grid-2">
            <div class="field">
              <label class="field-label" for="grp-ttl">
                TTL (秒)
              </label>
              <input
                id="grp-ttl"
                type="number"
                min={0}
                class="input mono ttl-input"
                value={groupForm.sticky_ttl_secs}
                onInput={(e) =>
                  onPatchForm({
                    sticky_ttl_secs:
                      Number((e.currentTarget as HTMLInputElement).value) || 0,
                  })
                }
              />
            </div>
            <div class="field">
              <label class="field-label" for="grp-quota-reserve">
                预留切出 (%)
              </label>
              <div class={styles.rangeWithNum}>
                <input
                  id="grp-quota-reserve"
                  type="range"
                  min={0}
                  max={95}
                  step={1}
                  value={groupForm.quota_reserve_pct}
                  onInput={(e) =>
                    onPatchForm({
                      quota_reserve_pct: Math.max(
                        0,
                        Math.min(
                          95,
                          Number((e.currentTarget as HTMLInputElement).value) || 0
                        )
                      ),
                    })
                  }
                />
                <input
                  type="number"
                  min={0}
                  max={95}
                  class={`input mono ${styles.reserveNum}`}
                  value={groupForm.quota_reserve_pct}
                  aria-label="预留切出百分比"
                  onInput={(e) =>
                    onPatchForm({
                      quota_reserve_pct: Math.max(
                        0,
                        Math.min(
                          95,
                          Number((e.currentTarget as HTMLInputElement).value) || 0
                        )
                      ),
                    })
                  }
                />
                <span class="mono">%</span>
              </div>
            </div>
          </div>

          <div class={styles.paceHoldRow}>
            <div class={styles.paceHoldText}>
              <span class="field-label">速率守卫 (Pace Hold)</span>
              <span class="field-hint">
                消耗快于时间进度时自动暂缓，窗口末段自动释放
              </span>
            </div>
            <label class="switch">
              <input
                type="checkbox"
                checked={groupForm.pace_hold}
                onChange={(e) =>
                  onPatchForm({
                    pace_hold: (e.currentTarget as HTMLInputElement).checked,
                  })
                }
              />
              <span class="switch-track" />
            </label>
          </div>

          <div class="grid-3">
            <div class="field">
              <label class="field-label" for="grp-max-retries">
                最大重试
              </label>
              <input
                id="grp-max-retries"
                type="number"
                min={0}
                max={20}
                class="input mono"
                value={groupForm.max_retries}
                onInput={(e) =>
                  onPatchForm({
                    max_retries: Math.max(
                      0,
                      Number((e.currentTarget as HTMLInputElement).value) || 0
                    ),
                  })
                }
              />
            </div>
            <div class="field">
              <label class="field-label" for="grp-cd-base">
                基础冷却 (秒)
              </label>
              <input
                id="grp-cd-base"
                type="number"
                min={1}
                class="input mono"
                value={groupForm.cooldown_base_secs}
                onInput={(e) =>
                  onPatchForm({
                    cooldown_base_secs: Math.max(
                      1,
                      Number((e.currentTarget as HTMLInputElement).value) || 30
                    ),
                  })
                }
              />
            </div>
            <div class="field">
              <label class="field-label" for="grp-cd-max">
                最大冷却 (秒)
              </label>
              <input
                id="grp-cd-max"
                type="number"
                min={1}
                class="input mono"
                value={groupForm.cooldown_max_secs}
                onInput={(e) =>
                  onPatchForm({
                    cooldown_max_secs: Math.max(
                      1,
                      Number((e.currentTarget as HTMLInputElement).value) || 600
                    ),
                  })
                }
              />
            </div>
          </div>

          <div class="field">
            <span class="field-label">故障转移状态码</span>
            <div class={`${styles.failoverChips} ${styles.failoverPillGroup}`}>
              {statusOptions.map((opt) => {
                const active = groupForm.failover_on_statuses.includes(opt.code);
                return (
                  <button
                    key={opt.code}
                    type="button"
                    class={
                      active
                        ? `${styles.filterChip} mono ${styles.active}`
                        : `${styles.filterChip} mono`
                    }
                    aria-pressed={active}
                    onClick={() => {
                      const has = groupForm.failover_on_statuses.includes(opt.code);
                      const next = has
                        ? groupForm.failover_on_statuses.filter((c) => c !== opt.code)
                        : [...groupForm.failover_on_statuses, opt.code];
                      onPatchForm({ failover_on_statuses: next });
                    }}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
