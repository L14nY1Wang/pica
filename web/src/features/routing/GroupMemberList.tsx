import type { GroupMember, ProviderWithStatus, RoutingGroup } from '../../lib/types';
import { normalizeProviderKeys } from '../../lib/utils/index.ts';
import { PlusIcon, ProviderBrandIcon, TrashIcon } from '../../ui/icons';
import styles from './routing.module.css';

export interface GroupMemberListProps {
  members: GroupMember[];
  groups: RoutingGroup[];
  providers: ProviderWithStatus[];
  selfGroupId: string;
  onAddMember: () => void;
  onUpdateMember: (idx: number, patch: Partial<GroupMember>) => void;
  onMoveMember: (idx: number, delta: -1 | 1) => void;
  onRemoveMember: (idx: number) => void;
}

export function GroupMemberList({
  members,
  groups,
  providers,
  selfGroupId,
  onAddMember,
  onUpdateMember,
  onMoveMember,
  onRemoveMember,
}: GroupMemberListProps) {
  const availableSubGroups = groups.filter((g) => g.id !== selfGroupId);

  return (
    <div class="field">
      <div class="row-between">
        <span class="field-label">成员 ({members.length})</span>
        <button type="button" class="btn btn-sm" onClick={onAddMember}>
          <PlusIcon size={12} />
          <span>添加成员</span>
        </button>
      </div>

      <div class={styles.memberEditorList}>
        {members.length === 0 ? (
          <div class="empty-state">暂无成员</div>
        ) : (
          members.map((m, idx) => {
            const isGroupMember = m.provider_id === 'group' || !!m.target_group;
            const effectiveSubId = isGroupMember
              ? (
                  m.target_group ||
                  (m.provider_id === 'group' ? m.model_id.replace(/^group\//, '') : '')
                ).trim()
              : '';
            const prov = providers.find((p) => p.id === m.provider_id);
            const provKeys = prov ? normalizeProviderKeys(prov) : [];

            return (
              <div key={idx} class={styles.memberEditorCard}>
                <div class={styles.memberEditorRow}>
                  <div class={styles.memberOrderBtns}>
                    <button
                      type="button"
                      class="icon-btn"
                      disabled={idx === 0}
                      title="上移"
                      onClick={() => onMoveMember(idx, -1)}
                    >
                      ↑
                    </button>
                    <button
                      type="button"
                      class="icon-btn"
                      disabled={idx === members.length - 1}
                      title="下移"
                      onClick={() => onMoveMember(idx, 1)}
                    >
                      ↓
                    </button>
                  </div>

                  <div class={`segmented ${styles.memberKindSeg}`} aria-label="成员类型">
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
                        onUpdateMember(idx, {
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
                        onUpdateMember(idx, {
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
                        onUpdateMember(idx, {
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
                          onUpdateMember(idx, {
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
                            onUpdateMember(idx, {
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
                            onUpdateMember(idx, {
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
                        onUpdateMember(idx, {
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
                    onClick={() => onRemoveMember(idx)}
                  >
                    <TrashIcon size={13} />
                  </button>
                </div>

                <div class={styles.memberEditorKnobs}>
                  {!isGroupMember ? (
                    <select
                      class={`select ${styles.memberKeySelect}`}
                      value={m.key_ref || ''}
                      onChange={(e) =>
                        onUpdateMember(idx, {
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

                  <label class={styles.memberNumField} title="权重">
                    <span>权重</span>
                    <input
                      class="input mono"
                      type="number"
                      min={1}
                      value={m.weight}
                      onInput={(e) =>
                        onUpdateMember(idx, {
                          weight: Math.max(
                            1,
                            Number((e.currentTarget as HTMLInputElement).value) || 1
                          ),
                        })
                      }
                    />
                  </label>

                  <label class={styles.memberNumField} title="每分钟请求上限">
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
                        onUpdateMember(idx, {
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
  );
}
