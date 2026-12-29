import { useState } from 'preact/hooks';
import { api } from '../api';
import {
  EMPTY_GROUP_FORM,
  type GroupFormState,
  ROUTING_DEFAULT_FAILOVER_STATUSES,
  ROUTING_FAILOVER_STATUS_OPTIONS,
} from '../routingGraph';
import type {
  GroupMember,
  ProviderWithStatus,
  RoutingGroup,
  StickyMode,
} from '../types';
import { ChevronDownIcon, PlusIcon, ProviderBrandIcon, TrashIcon } from '../icons';
import {
  STICKY_MODE_META,
  STRATEGY_META,
  STRATEGY_OPTIONS,
  normalizeProviderKeys,
} from '../utils';
import { Modal } from './Modal';

interface GroupEditorModalProps {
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
                setGroupForm((f) => ({ ...f, id: (e.currentTarget as HTMLInputElement).value }))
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
                setGroupForm((f) => ({
                  ...f,
                  name: (e.currentTarget as HTMLInputElement).value,
                }))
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
                setGroupForm((f) => ({
                  ...f,
                  enabled: (e.currentTarget as HTMLInputElement).checked,
                }))
              }
            />
            <span class="switch-track" />
            <span>{groupForm.enabled ? '启用' : '停用'}</span>
          </label>
        </div>

        <div class="strategy-grid">
          {STRATEGY_OPTIONS.map((st) => {
            const meta = STRATEGY_META[st];
            const active = groupForm.strategy === st;
            return (
              <button
                key={st}
                type="button"
                class={active ? 'strategy-card active' : 'strategy-card'}
                onClick={() => setGroupForm((f) => ({ ...f, strategy: st }))}
              >
                <div class="strategy-card-head">
                  <strong>{meta.short}</strong>
                  <span class="mono strategy-id">{st}</span>
                </div>
                <div class="strategy-card-desc">{meta.desc}</div>
              </button>
            );
          })}
        </div>

        <div class="field">
          <div class="row-between">
            <span class="field-label">成员 ({groupForm.members.length})</span>
            <button type="button" class="btn btn-sm" onClick={addMemberRow}>
              <PlusIcon size={12} />
              <span>添加成员</span>
            </button>
          </div>

          <div class="member-editor-list">
            {groupForm.members.length === 0 ? (
              <div class="empty-state">暂无成员</div>
            ) : (
              groupForm.members.map((m, idx) => {
                const isGroupMember = m.provider_id === 'group' || !!m.target_group;
                const effectiveSubId = isGroupMember
                  ? (
                      m.target_group ||
                      (m.provider_id === 'group' ? m.model_id.replace(/^group\//, '') : '')
                    ).trim()
                  : '';
                const prov = providers.find((p) => p.id === m.provider_id);
                const provKeys = prov ? normalizeProviderKeys(prov) : [];
                const selfId = (editingGroupId || groupForm.id).trim();
                const availableSubGroups = groups.filter((g) => g.id !== selfId);

                return (
                  <div key={idx} class="member-editor-card">
                    <div class="member-editor-row">
                      <div class="member-order-btns">
                        <button
                          type="button"
                          class="icon-btn"
                          disabled={idx === 0}
                          title="上移"
                          onClick={() => moveMember(idx, -1)}
                        >
                          ↑
                        </button>
                        <button
                          type="button"
                          class="icon-btn"
                          disabled={idx === groupForm.members.length - 1}
                          title="下移"
                          onClick={() => moveMember(idx, 1)}
                        >
                          ↓
                        </button>
                      </div>

                      <div class="segmented member-kind-seg" aria-label="成员类型">
                        <button
                          type="button"
                          class={!isGroupMember ? 'active' : ''}
                          onClick={() => {
                            if (!isGroupMember) return;
                            const firstProv = providers[0];
                            const firstModel =
                              firstProv?.models.find((x) => x.enabled !== false)?.id ||
                              firstProv?.models[0]?.id ||
                              '';
                            updateMember(idx, {
                              provider_id: firstProv?.id || '',
                              model_id: firstModel,
                              key_ref: null,
                              target_group: null,
                            });
                          }}
                        >
                          模型
                        </button>
                        <button
                          type="button"
                          class={isGroupMember ? 'active' : ''}
                          onClick={() => {
                            if (isGroupMember) return;
                            const firstSub = availableSubGroups[0];
                            updateMember(idx, {
                              provider_id: 'group',
                              model_id: firstSub ? `group/${firstSub.id}` : 'group/',
                              key_ref: null,
                              target_group: firstSub?.id || null,
                            });
                          }}
                        >
                          子组
                        </button>
                      </div>

                      <ProviderBrandIcon
                        id={isGroupMember ? 'group' : m.provider_id}
                        baseUrl={isGroupMember ? undefined : prov?.base_url}
                        iconUrl={isGroupMember ? undefined : prov?.icon_url}
                        name={isGroupMember ? undefined : prov?.name}
                        size={22}
                      />

                      {isGroupMember ? (
                        <select
                          class="select"
                          value={effectiveSubId}
                          aria-label="子路由组"
                          onChange={(e) => {
                            const subId = (e.currentTarget as HTMLSelectElement).value;
                            updateMember(idx, {
                              provider_id: 'group',
                              model_id: subId ? `group/${subId}` : 'group/',
                              target_group: subId || null,
                              key_ref: null,
                            });
                          }}
                        >
                          {availableSubGroups.length === 0 ? (
                            <option value="">无其他路由组</option>
                          ) : (
                            <>
                              {!effectiveSubId && <option value="">选择子组…</option>}
                              {effectiveSubId &&
                                !availableSubGroups.some((g) => g.id === effectiveSubId) && (
                                  <option value={effectiveSubId}>{effectiveSubId}</option>
                                )}
                              {availableSubGroups.map((g) => (
                                <option key={g.id} value={g.id}>
                                  {g.name}
                                </option>
                              ))}
                            </>
                          )}
                        </select>
                      ) : (
                        <>
                          <select
                            class="select"
                            value={m.provider_id}
                            onChange={(e) => {
                              const pid = (e.currentTarget as HTMLSelectElement).value;
                              const np = providers.find((p) => p.id === pid);
                              const firstModel =
                                np?.models.find((x) => x.enabled !== false)?.id ||
                                np?.models[0]?.id ||
                                '';
                              updateMember(idx, {
                                provider_id: pid,
                                model_id: firstModel,
                                key_ref: null,
                                target_group: null,
                              });
                            }}
                          >
                            {providers.length === 0 && (
                              <option value={m.provider_id}>{m.provider_id || '—'}</option>
                            )}
                            {providers.map((p) => (
                              <option key={p.id} value={p.id}>
                                {p.name}
                              </option>
                            ))}
                          </select>
                          {prov && prov.models.length > 0 ? (
                            <select
                              class="select mono"
                              value={m.model_id}
                              onChange={(e) =>
                                updateMember(idx, {
                                  model_id: (e.currentTarget as HTMLSelectElement).value,
                                })
                              }
                            >
                              {!prov.models.some((x) => x.id === m.model_id) && m.model_id && (
                                <option value={m.model_id}>{m.model_id}</option>
                              )}
                              {prov.models.map((mod) => (
                                <option key={mod.id} value={mod.id}>
                                  {mod.id}
                                </option>
                              ))}
                            </select>
                          ) : (
                            <input
                              class="input mono"
                              value={m.model_id}
                              placeholder="模型 ID"
                              onInput={(e) =>
                                updateMember(idx, {
                                  model_id: (e.currentTarget as HTMLInputElement).value,
                                })
                              }
                            />
                          )}
                        </>
                      )}

                      <label class="switch" title="启用 / 停用">
                        <input
                          type="checkbox"
                          checked={m.enabled}
                          onChange={(e) =>
                            updateMember(idx, {
                              enabled: (e.currentTarget as HTMLInputElement).checked,
                            })
                          }
                        />
                        <span class="switch-track" />
                      </label>
                      <button
                        type="button"
                        class="icon-btn danger"
                        title="移除"
                        aria-label="移除"
                        onClick={() => removeMemberRow(idx)}
                      >
                        <TrashIcon size={13} />
                      </button>
                    </div>

                    <div class="member-editor-knobs">
                      {!isGroupMember ? (
                        <select
                          class="select member-key-select"
                          value={m.key_ref || ''}
                          onChange={(e) =>
                            updateMember(idx, {
                              key_ref: (e.currentTarget as HTMLSelectElement).value || null,
                            })
                          }
                        >
                          <option value="">自动 Key 池</option>
                          {m.key_ref && !provKeys.some((k) => k.key_ref === m.key_ref) && (
                            <option value={m.key_ref}>{m.key_ref}</option>
                          )}
                          {provKeys.map((k) => (
                            <option key={k.key_ref} value={k.key_ref}>
                              {k.label}
                            </option>
                          ))}
                        </select>
                      ) : (
                        <span class="field-hint">按子组策略调度</span>
                      )}

                      <label class="member-num-field" title="权重">
                        <span>权重</span>
                        <input
                          class="input mono"
                          type="number"
                          min={1}
                          value={m.weight}
                          onInput={(e) =>
                            updateMember(idx, {
                              weight: Math.max(
                                1,
                                Number((e.currentTarget as HTMLInputElement).value) || 1
                              ),
                            })
                          }
                        />
                      </label>

                      <label class="member-num-field" title="每分钟请求上限">
                        <span>限速</span>
                        <input
                          class="input mono"
                          type="number"
                          min={1}
                          value={m.max_rpm ?? ''}
                          placeholder="不限"
                          onInput={(e) => {
                            const raw = (e.currentTarget as HTMLInputElement).value.trim();
                            const n = raw ? Number(raw) : NaN;
                            updateMember(idx, {
                              max_rpm: Number.isFinite(n) && n > 0 ? Math.floor(n) : null,
                            });
                          }}
                        />
                      </label>
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </div>

        {/* Collapsible Advanced Scheduling */}
        <div class="advanced-section">
          <button
            type="button"
            class="advanced-toggle"
            aria-expanded={advancedOpen}
            onClick={() => setAdvancedOpen((v) => !v)}
          >
            <div class="advanced-toggle-left">
              <span class="advanced-toggle-title">高级调度</span>
              <span class="advanced-toggle-summary">
                {STICKY_MODE_META[groupForm.sticky_mode]?.short} · 切出{' '}
                {groupForm.quota_reserve_pct}%
                {groupForm.pace_hold ? ' · 速率守卫' : ''} · 重试 {groupForm.max_retries} 次
              </span>
            </div>
            <ChevronDownIcon size={14} class={advancedOpen ? 'flip' : ''} />
          </button>

          {advancedOpen && (
            <div class="subpanel stack advanced-body">
              <div class="field">
                <span class="field-label">会话粘性</span>
                <div class="segmented">
                  {(['auto', 'on', 'off'] as StickyMode[]).map((sm) => (
                    <button
                      key={sm}
                      type="button"
                      class={groupForm.sticky_mode === sm ? 'active' : ''}
                      onClick={() => setGroupForm((f) => ({ ...f, sticky_mode: sm }))}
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
                      setGroupForm((f) => ({
                        ...f,
                        sticky_ttl_secs:
                          Number((e.currentTarget as HTMLInputElement).value) || 0,
                      }))
                    }
                  />
                </div>
                <div class="field">
                  <label class="field-label" for="grp-quota-reserve">
                    预留切出 (%)
                  </label>
                  <div class="range-with-num">
                    <input
                      id="grp-quota-reserve"
                      type="range"
                      min={0}
                      max={95}
                      step={1}
                      value={groupForm.quota_reserve_pct}
                      onInput={(e) =>
                        setGroupForm((f) => ({
                          ...f,
                          quota_reserve_pct: Math.max(
                            0,
                            Math.min(
                              95,
                              Number((e.currentTarget as HTMLInputElement).value) || 0
                            )
                          ),
                        }))
                      }
                    />
                    <input
                      type="number"
                      min={0}
                      max={95}
                      class="input mono reserve-num"
                      value={groupForm.quota_reserve_pct}
                      aria-label="预留切出百分比"
                      onInput={(e) =>
                        setGroupForm((f) => ({
                          ...f,
                          quota_reserve_pct: Math.max(
                            0,
                            Math.min(
                              95,
                              Number((e.currentTarget as HTMLInputElement).value) || 0
                            )
                          ),
                        }))
                      }
                    />
                    <span class="mono">%</span>
                  </div>
                </div>
              </div>

              <div class="pace-hold-row">
                <div class="pace-hold-text">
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
                      setGroupForm((f) => ({
                        ...f,
                        pace_hold: (e.currentTarget as HTMLInputElement).checked,
                      }))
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
                      setGroupForm((f) => ({
                        ...f,
                        max_retries: Math.max(
                          0,
                          Number((e.currentTarget as HTMLInputElement).value) || 0
                        ),
                      }))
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
                      setGroupForm((f) => ({
                        ...f,
                        cooldown_base_secs: Math.max(
                          1,
                          Number((e.currentTarget as HTMLInputElement).value) || 30
                        ),
                      }))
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
                      setGroupForm((f) => ({
                        ...f,
                        cooldown_max_secs: Math.max(
                          1,
                          Number((e.currentTarget as HTMLInputElement).value) || 600
                        ),
                      }))
                    }
                  />
                </div>
              </div>

              <div class="field">
                <span class="field-label">故障转移状态码</span>
                <div class="failover-chips failover-pill-group">
                  {(() => {
                    const baseCodes = new Set(
                      ROUTING_FAILOVER_STATUS_OPTIONS.map((o) => o.code)
                    );
                    const extraOptions = groupForm.failover_on_statuses
                      .filter((c) => !baseCodes.has(c))
                      .map((c) => ({ code: c, label: String(c) }));
                    return [...ROUTING_FAILOVER_STATUS_OPTIONS, ...extraOptions].map((opt) => {
                      const active = groupForm.failover_on_statuses.includes(opt.code);
                      return (
                        <button
                          key={opt.code}
                          type="button"
                          class={active ? 'filter-chip mono active' : 'filter-chip mono'}
                          aria-pressed={active}
                          onClick={() =>
                            setGroupForm((f) => {
                              const has = f.failover_on_statuses.includes(opt.code);
                              const next = has
                                ? f.failover_on_statuses.filter((c) => c !== opt.code)
                                : [...f.failover_on_statuses, opt.code];
                              return { ...f, failover_on_statuses: next };
                            })
                          }
                        >
                          {opt.label}
                        </button>
                      );
                    });
                  })()}
                </div>
              </div>
            </div>
          )}
        </div>
      </form>
    </Modal>
  );
}
