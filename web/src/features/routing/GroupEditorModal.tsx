import { useState } from 'preact/hooks';
import { api } from '../../lib/api';
import type { GroupMember, ProviderWithStatus, RoutingGroup } from '../../lib/types';
import { STRATEGY_META, STRATEGY_OPTIONS } from '../../lib/utils/index.ts';
import { Modal } from '../../ui/Modal';
import { GroupAdvancedFields } from './GroupAdvancedFields';
import { GroupMemberList } from './GroupMemberList';
import {
  EMPTY_GROUP_FORM,
  type GroupFormState,
  ROUTING_DEFAULT_FAILOVER_STATUSES,
} from './routingGraph';
import styles from './routing.module.css';

export interface GroupEditorModalProps {
  editingGroup: RoutingGroup | null;
  groups: RoutingGroup[];
  providers: ProviderWithStatus[];
  onClose: () => void;
  onSaved: () => Promise<void> | void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

function buildInitialGroupForm(
  editingGroup: RoutingGroup | null,
  providers: ProviderWithStatus[]
): GroupFormState {
  if (editingGroup) {
    return {
      id: editingGroup.id,
      name: editingGroup.name,
      strategy: editingGroup.strategy,
      sticky_ttl_secs: editingGroup.sticky_ttl_secs,
      sticky_mode: editingGroup.sticky_mode || 'auto',
      quota_reserve_pct: editingGroup.quota_reserve_pct ?? 5,
      pace_hold: Boolean(editingGroup.pace_hold),
      max_retries: editingGroup.max_retries ?? 3,
      cooldown_base_secs: editingGroup.cooldown_base_secs ?? 30,
      cooldown_max_secs: editingGroup.cooldown_max_secs ?? 600,
      failover_on_statuses: editingGroup.failover_on_statuses
        ? [...editingGroup.failover_on_statuses]
        : [...ROUTING_DEFAULT_FAILOVER_STATUSES],
      enabled: editingGroup.enabled,
      members: editingGroup.members.map((m) => ({
        provider_id: m.provider_id,
        model_id: m.model_id,
        key_ref: m.key_ref ?? null,
        weight: m.weight ?? 1,
        enabled: m.enabled !== false,
        max_rpm: m.max_rpm ?? null,
        target_group: m.target_group ?? null,
      })),
    };
  }
  const firstProv = providers[0];
  const firstModel =
    firstProv?.models.find((m) => m.enabled !== false)?.id || firstProv?.models[0]?.id || '';
  return {
    ...EMPTY_GROUP_FORM,
    failover_on_statuses: [...ROUTING_DEFAULT_FAILOVER_STATUSES],
    members: firstProv
      ? [
          {
            provider_id: firstProv.id,
            model_id: firstModel,
            key_ref: null,
            weight: 1,
            enabled: true,
            max_rpm: null,
            target_group: null,
          },
        ]
      : [],
  };
}

export function GroupEditorModal({
  editingGroup,
  groups,
  providers,
  onClose,
  onSaved,
  onNotify,
}: GroupEditorModalProps) {
  const editingGroupId = editingGroup?.id ?? null;
  const [groupForm, setGroupForm] = useState<GroupFormState>(() =>
    buildInitialGroupForm(editingGroup, providers)
  );
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [savingGroup, setSavingGroup] = useState(false);

  function patchForm(patch: Partial<GroupFormState>) {
    setGroupForm((f) => ({ ...f, ...patch }));
  }

  function addMemberRow() {
    const firstProv = providers[0];
    const firstModel =
      firstProv?.models.find((m) => m.enabled !== false)?.id || firstProv?.models[0]?.id || '';
    setGroupForm((f) => ({
      ...f,
      members: [
        ...f.members,
        {
          provider_id: firstProv?.id || '',
          model_id: firstModel,
          key_ref: null,
          weight: 1,
          enabled: true,
          max_rpm: null,
          target_group: null,
        },
      ],
    }));
  }

  function updateMember(idx: number, patch: Partial<GroupMember>) {
    setGroupForm((f) => ({
      ...f,
      members: f.members.map((m, i) => (i === idx ? { ...m, ...patch } : m)),
    }));
  }

  function moveMember(idx: number, delta: -1 | 1) {
    setGroupForm((f) => {
      const target = idx + delta;
      if (target < 0 || target >= f.members.length) return f;
      const next = f.members.slice();
      const [item] = next.splice(idx, 1);
      next.splice(target, 0, item);
      return { ...f, members: next };
    });
  }

  function removeMemberRow(idx: number) {
    setGroupForm((f) => ({
      ...f,
      members: f.members.filter((_, i) => i !== idx),
    }));
  }

  async function handleSaveGroup(e: Event) {
    e.preventDefault();
    const id = groupForm.id.trim();
    if (!id) {
      onNotify('请输入 ID', 'danger');
      return;
    }
    if (groupForm.members.length === 0) {
      onNotify('至少添加 1 个成员', 'danger');
      return;
    }
    const invalidSub = groupForm.members.find((m) => {
      const isSub = m.provider_id === 'group' || !!m.target_group;
      if (!isSub) return false;
      const subId = (
        m.target_group ||
        (m.provider_id === 'group' ? m.model_id.replace(/^group\//, '') : '')
      ).trim();
      return !subId || subId === id;
    });
    if (invalidSub) {
      onNotify('子路由组不可指向自身', 'danger');
      return;
    }
    setSavingGroup(true);
    try {
      const group: RoutingGroup = {
        id,
        name: groupForm.name.trim() || id,
        strategy: groupForm.strategy,
        sticky_ttl_secs: Math.max(0, Number(groupForm.sticky_ttl_secs) || 0),
        sticky_mode: groupForm.sticky_mode,
        quota_reserve_pct: Math.max(
          0,
          Math.min(95, Number(groupForm.quota_reserve_pct) || 0)
        ),
        pace_hold: groupForm.pace_hold,
        max_retries: Math.max(0, Math.floor(Number(groupForm.max_retries) || 0)),
        cooldown_base_secs: Math.max(
          1,
          Math.floor(Number(groupForm.cooldown_base_secs) || 30)
        ),
        cooldown_max_secs: Math.max(
          1,
          Math.floor(Number(groupForm.cooldown_max_secs) || 600)
        ),
        failover_on_statuses: [...groupForm.failover_on_statuses].sort((a, b) => a - b),
        members: groupForm.members.map((m) => {
          const isSub = m.provider_id === 'group' || !!m.target_group;
          const subId = isSub
            ? (
                m.target_group ||
                (m.provider_id === 'group' ? m.model_id.replace(/^group\//, '') : '')
              ).trim()
            : '';
          const weight = Math.max(1, Number(m.weight) || 1);
          const max_rpm =
            m.max_rpm != null && Number.isFinite(m.max_rpm) && m.max_rpm > 0
              ? Math.floor(m.max_rpm)
              : null;
          if (subId) {
            return {
              provider_id: 'group',
              model_id: `group/${subId}`,
              key_ref: null,
              weight,
              enabled: m.enabled !== false,
              max_rpm,
              target_group: subId,
            };
          }
          return {
            provider_id: m.provider_id,
            model_id: m.model_id,
            key_ref: m.key_ref || null,
            weight,
            enabled: m.enabled !== false,
            max_rpm,
            target_group: null,
          };
        }),
        enabled: groupForm.enabled,
      };
      await api.saveGroup(group);
      onNotify(`已保存「${group.name}」`, 'ok');
      onClose();
      await onSaved();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '保存失败', 'danger');
    } finally {
      setSavingGroup(false);
    }
  }

  return (
    <Modal
      title={editingGroupId ? `编辑路由组 · ${editingGroupId}` : '新建路由组'}
      wide
      onClose={onClose}
      footer={
        <>
          <button type="button" class="btn" onClick={onClose} disabled={savingGroup}>
            取消
          </button>
          <button
            type="submit"
            form="group-form"
            class="btn btn-primary"
            disabled={savingGroup}
          >
            {savingGroup ? '保存中…' : '保存'}
          </button>
        </>
      }
    >
      <form id="group-form" class="stack" onSubmit={handleSaveGroup}>
        <div class="grid-2">
          <div class="field">
            <label class="field-label" for="grp-id">
              ID <span class="req">*</span>
            </label>
            <input
              id="grp-id"
              class="input mono"
              value={groupForm.id}
              disabled={!!editingGroupId}
              placeholder="daily-coding"
              onInput={(e) =>
                patchForm({ id: (e.currentTarget as HTMLInputElement).value })
              }
            />
          </div>
          <div class="field">
            <label class="field-label" for="grp-name">
              名称
            </label>
            <input
              id="grp-name"
              class="input"
              value={groupForm.name}
              placeholder="日常编码"
              onInput={(e) =>
                patchForm({ name: (e.currentTarget as HTMLInputElement).value })
              }
            />
          </div>
        </div>

        <div class="row-between">
          <span class="field-label">策略</span>
          <label class="switch">
            <input
              type="checkbox"
              checked={groupForm.enabled}
              onChange={(e) =>
                patchForm({
                  enabled: (e.currentTarget as HTMLInputElement).checked,
                })
              }
            />
            <span class="switch-track" />
            <span>{groupForm.enabled ? '启用' : '停用'}</span>
          </label>
        </div>

        <div class={styles.strategyGrid}>
          {STRATEGY_OPTIONS.map((st) => {
            const meta = STRATEGY_META[st];
            const active = groupForm.strategy === st;
            return (
              <button
                key={st}
                type="button"
                class={
                  active
                    ? `${styles.strategyCard} ${styles.active}`
                    : styles.strategyCard
                }
                onClick={() => patchForm({ strategy: st })}
              >
                <div class={styles.strategyCardHead}>
                  <strong>{meta.short}</strong>
                  <span class={`mono ${styles.strategyId}`}>{st}</span>
                </div>
                <div class={styles.strategyCardDesc}>{meta.desc}</div>
              </button>
            );
          })}
        </div>

        <GroupMemberList
          members={groupForm.members}
          groups={groups}
          providers={providers}
          selfGroupId={(editingGroupId || groupForm.id).trim()}
          onAddMember={addMemberRow}
          onUpdateMember={updateMember}
          onMoveMember={moveMember}
          onRemoveMember={removeMemberRow}
        />

        <GroupAdvancedFields
          groupForm={groupForm}
          open={advancedOpen}
          onToggleOpen={() => setAdvancedOpen((v) => !v)}
          onPatchForm={patchForm}
        />
      </form>
    </Modal>
  );
}
