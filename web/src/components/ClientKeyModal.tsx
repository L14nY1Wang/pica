import { useMemo, useState } from 'preact/hooks';
import { api } from '../api';
import type {
  ClientKeyCreateRequest,
  ClientKeyCreated,
  ClientKeyUpdateRequest,
  ClientKeyWithUsage,
  ProviderWithStatus,
  RoutingGroup,
} from '../types';
import { ProviderBrandIcon, SearchIcon } from '../icons';
import {
  addDaysDateStr,
  formatTokenSize,
  isoToLocalDateInput,
  localDateEndOfDayIso,
  parseOptionalNonNegativeDecimal,
  parseOptionalPositiveInt,
  parseOptionalTokenLimit,
} from '../utils';
import { Modal } from './Modal';
import { TagEditor } from './TagEditor';

interface ClientKeyModalProps {
  mode: 'create' | 'edit';
  editingKey: ClientKeyWithUsage | null;
  providers: ProviderWithStatus[];
  groups: RoutingGroup[];
  onClose: () => void;
  onCreated: (created: ClientKeyCreated) => void;
  onSaved: () => Promise<void> | void;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

const EXPIRY_PRESETS: Array<{ days: number | null; label: string }> = [
  { days: null, label: '永不过期' },
  { days: 7, label: '7 天' },
  { days: 30, label: '30 天' },
  { days: 90, label: '90 天' },
];

export function ClientKeyModal({
  mode,
  editingKey,
  providers,
  groups,
  onClose,
  onCreated,
  onSaved,
  onNotify,
}: ClientKeyModalProps) {
  const isEdit = mode === 'edit' && editingKey !== null;

  const [name, setName] = useState(() => (isEdit ? editingKey.name : ''));
  const [notes, setNotes] = useState(() => (isEdit ? editingKey.notes || '' : ''));
  const [allowedProviders, setAllowedProviders] = useState<string[]>(() =>
    isEdit ? [...(editingKey.allowed_providers || [])] : []
  );
  const [allowedModels, setAllowedModels] = useState<string[]>(() =>
    isEdit ? [...(editingKey.allowed_models || [])] : []
  );
  const [modelFilter, setModelFilter] = useState('');
  const [dailyBudget, setDailyBudget] = useState(() =>
    isEdit && editingKey.daily_budget_usd != null ? String(editingKey.daily_budget_usd) : ''
  );
  const [monthlyBudget, setMonthlyBudget] = useState(() =>
    isEdit && editingKey.monthly_budget_usd != null ? String(editingKey.monthly_budget_usd) : ''
  );
  const [dailyTokens, setDailyTokens] = useState(() =>
    isEdit && editingKey.daily_token_limit != null
      ? formatTokenSize(editingKey.daily_token_limit)
      : ''
  );
  const [monthlyTokens, setMonthlyTokens] = useState(() =>
    isEdit && editingKey.monthly_token_limit != null
      ? formatTokenSize(editingKey.monthly_token_limit)
      : ''
  );
  const [rpmLimit, setRpmLimit] = useState(() =>
    isEdit && editingKey.rpm_limit != null ? String(editingKey.rpm_limit) : ''
  );
  const [expiresDate, setExpiresDate] = useState(() =>
    isEdit ? isoToLocalDateInput(editingKey.expires_at) : ''
  );
  const [saving, setSaving] = useState(false);

  const providerChoices = useMemo(() => {
    const known = new Map<string, ProviderWithStatus>();
    for (const p of providers) known.set(p.id, p);
    const items: Array<{ id: string; name: string; baseUrl?: string; iconUrl?: string | null }> =
      providers.map((p) => ({
        id: p.id,
        name: p.name,
        baseUrl: p.base_url,
        iconUrl: p.icon_url,
      }));
    for (const pid of allowedProviders) {
      if (!known.has(pid)) {
        items.push({ id: pid, name: pid });
      }
    }
    return items;
  }, [providers, allowedProviders]);

  const modelPalette = useMemo(() => {
    const q = modelFilter.trim().toLowerCase();
    const match = (s: string, extra = '') =>
      !q || s.toLowerCase().includes(q) || extra.toLowerCase().includes(q);

    const groupItems = groups
      .map((g) => ({
        pattern: `group/${g.id}`,
        label: `group/${g.id}`,
        sub: g.name !== g.id ? g.name : '',
      }))
      .filter((x) => match(x.pattern, x.sub));

    const wildcardItems = providers
      .map((p) => ({
        pattern: `${p.id}/*`,
        label: `${p.id}/*`,
        sub: p.name,
      }))
      .filter((x) => match(x.pattern, x.sub));

    const modelItems: Array<{ pattern: string; label: string; sub: string }> = [];
    for (const p of providers) {
      for (const m of p.models || []) {
        if (m.enabled === false) continue;
        const pattern = `${p.id}/${m.id}`;
        if (match(pattern, `${p.name} ${m.display_name || ''}`)) {
          modelItems.push({
            pattern,
            label: pattern,
            sub: m.display_name && m.display_name !== m.id ? m.display_name : p.name,
          });
        }
      }
    }
    return { groupItems, wildcardItems, modelItems };
  }, [groups, providers, modelFilter]);

  function toggleAllowedProvider(pid: string) {
    setAllowedProviders((prev) =>
      prev.includes(pid) ? prev.filter((x) => x !== pid) : [...prev, pid]
    );
  }

  function toggleAllowedModel(pattern: string) {
    setAllowedModels((prev) =>
      prev.includes(pattern) ? prev.filter((x) => x !== pattern) : [...prev, pattern]
    );
  }

  async function handleSubmit(e: Event) {
    e.preventDefault();
    const trimmedName = name.trim();
    if (!trimmedName) {
      onNotify('请填写密钥名称', 'danger');
      return;
    }

    const dailyBudgetVal = parseOptionalNonNegativeDecimal(dailyBudget);
    const monthlyBudgetVal = parseOptionalNonNegativeDecimal(monthlyBudget);
    const dailyTokenVal = parseOptionalTokenLimit(dailyTokens);
    const monthlyTokenVal = parseOptionalTokenLimit(monthlyTokens);
    const rpmVal = parseOptionalPositiveInt(rpmLimit);

    if (dailyBudgetVal === undefined) {
      onNotify('每日 $ 上限必须为不小于 0 的数值', 'danger');
      return;
    }
    if (monthlyBudgetVal === undefined) {
      onNotify('每月 $ 上限必须为不小于 0 的数值', 'danger');
      return;
    }
    if (dailyTokenVal === undefined) {
      onNotify('每日 Token 格式无效（支持整数或 100K / 1M）', 'danger');
      return;
    }
    if (monthlyTokenVal === undefined) {
      onNotify('每月 Token 格式无效（支持整数或 1M / 10M）', 'danger');
      return;
    }
    if (rpmVal === undefined) {
      onNotify('每分钟请求 (RPM) 必须为正整数', 'danger');
      return;
    }

    const trimmedDate = expiresDate.trim();
    let expiresAtIso: string | null = null;
    if (trimmedDate) {
      const converted = localDateEndOfDayIso(trimmedDate);
      if (!converted) {
        onNotify('有效期格式必须为有效的 YYYY-MM-DD', 'danger');
        return;
      }
      expiresAtIso = converted;
    }

    const notesVal = notes.trim() || null;

    setSaving(true);
    try {
      if (isEdit) {
        const payload: ClientKeyUpdateRequest = {
          name: trimmedName,
          notes: notesVal,
          allowed_providers: allowedProviders,
          allowed_models: allowedModels,
          daily_budget_usd: dailyBudgetVal,
          monthly_budget_usd: monthlyBudgetVal,
          daily_token_limit: dailyTokenVal,
          monthly_token_limit: monthlyTokenVal,
          rpm_limit: rpmVal,
          expires_at: expiresAtIso,
        };
        await api.updateClientKey(editingKey.id, payload);
        onNotify(`已更新「${trimmedName}」`, 'ok');
        onClose();
        await onSaved();
      } else {
        const payload: ClientKeyCreateRequest = {
          name: trimmedName,
          notes: notesVal,
          allowed_providers: allowedProviders,
          allowed_models: allowedModels,
          daily_budget_usd: dailyBudgetVal,
          monthly_budget_usd: monthlyBudgetVal,
          daily_token_limit: dailyTokenVal,
          monthly_token_limit: monthlyTokenVal,
          rpm_limit: rpmVal,
          expires_at: expiresAtIso,
        };
        const res = await api.createClientKey(payload);
        onCreated(res);
        onNotify(`已签发 ${res.config.name}，可随时点击「复制密钥」`, 'ok');
        onClose();
        await onSaved();
      }
    } catch (err) {
      onNotify(
        err instanceof Error ? err.message : isEdit ? '更新失败' : '签发失败',
        'danger'
      );
    } finally {
      setSaving(false);
    }
  }

  return (
    <Modal
      title={isEdit ? `编辑客户端密钥 · ${editingKey.name}` : '签发客户端密钥'}
      wide
      onClose={onClose}
      footer={
        <>
          <button type="button" class="btn" disabled={saving} onClick={onClose}>
            取消
          </button>
          <button
            type="submit"
            form="client-key-editor-form"
            class="btn btn-primary"
            disabled={saving || !name.trim()}
          >
            {saving ? (isEdit ? '保存中…' : '签发中…') : isEdit ? '保存' : '签发'}
          </button>
        </>
      }
    >
      <form id="client-key-editor-form" class="stack" onSubmit={handleSubmit}>
        <div class="grid-2">
          <div class="field">
            <label class="field-label" for="ck-name">
              名称 <span class="req">*</span>
            </label>
            <input
              id="ck-name"
              class="input"
              value={name}
              placeholder="ci-pipeline / team-mac"
              onInput={(e) => setName((e.currentTarget as HTMLInputElement).value)}
            />
          </div>
          <div class="field">
            <label class="field-label" for="ck-notes">
              备注
            </label>
            <input
              id="ck-notes"
              class="input"
              value={notes}
              placeholder="内网 Mac / 同事测试"
              onInput={(e) => setNotes((e.currentTarget as HTMLInputElement).value)}
            />
          </div>
        </div>

        <div class="subpanel stack-sm">
          <div class="row-between">
            <span class="field-label">允许的供应商</span>
            <div class="row-wrap" style={{ gap: '6px' }}>
              <span class="field-hint">
                {allowedProviders.length > 0
                  ? `已选 ${allowedProviders.length} 个`
                  : '留空表示不限供应商'}
              </span>
              {allowedProviders.length > 0 && (
                <button
                  type="button"
                  class="btn btn-ghost btn-xs"
                  onClick={() => setAllowedProviders([])}
                >
                  清空
                </button>
              )}
            </div>
          </div>
          {providerChoices.length === 0 ? (
            <span class="field-hint">尚未配置供应商</span>
          ) : (
            <div class="scope-pill-grid">
              {providerChoices.map((p) => {
                const active = allowedProviders.includes(p.id);
                return (
                  <button
                    key={p.id}
                    type="button"
                    class={active ? 'scope-pill active' : 'scope-pill'}
                    aria-pressed={active}
                    onClick={() => toggleAllowedProvider(p.id)}
                  >
                    <ProviderBrandIcon
                      id={p.id}
                      baseUrl={p.baseUrl}
                      iconUrl={p.iconUrl}
                      name={p.name}
                      size={16}
                      allowWebFetch={false}
                    />
                    <span>{p.name}</span>
                    <span class="scope-pill-id mono">{p.id}</span>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <div class="subpanel stack-sm">
          <div class="row-between">
            <span class="field-label">允许的模型 / 路由组</span>
            <div class="row-wrap" style={{ gap: '6px' }}>
              <span class="field-hint">
                {allowedModels.length > 0
                  ? `已选 ${allowedModels.length} 项`
                  : '留空表示允许全部模型'}
              </span>
              {allowedModels.length > 0 && (
                <button
                  type="button"
                  class="btn btn-ghost btn-xs"
                  onClick={() => setAllowedModels([])}
                >
                  清空
                </button>
              )}
            </div>
          </div>

          {(groups.length > 0 || providers.length > 0) && (
            <>
              <div class="scope-search-wrap">
                <SearchIcon size={13} class="picker-search-icon" />
                <input
                  type="text"
                  class="input scope-search-input"
                  value={modelFilter}
                  placeholder="筛选路由组、通配符或模型…"
                  onInput={(e) => setModelFilter((e.currentTarget as HTMLInputElement).value)}
                />
              </div>

              <div class="scope-palette">
                {modelPalette.groupItems.length > 0 && (
                  <div class="scope-palette-group">
                    <div class="scope-palette-label">路由组</div>
                    <div class="scope-pill-grid">
                      {modelPalette.groupItems.map((item) => {
                        const active = allowedModels.includes(item.pattern);
                        return (
                          <button
                            key={item.pattern}
                            type="button"
                            class={active ? 'scope-pill mono active' : 'scope-pill mono'}
                            title={item.sub || item.pattern}
                            aria-pressed={active}
                            onClick={() => toggleAllowedModel(item.pattern)}
                          >
                            {item.label}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                )}

                {modelPalette.wildcardItems.length > 0 && (
                  <div class="scope-palette-group">
                    <div class="scope-palette-label">供应商通配</div>
                    <div class="scope-pill-grid">
                      {modelPalette.wildcardItems.map((item) => {
                        const active = allowedModels.includes(item.pattern);
                        return (
                          <button
                            key={item.pattern}
                            type="button"
                            class={active ? 'scope-pill mono active' : 'scope-pill mono'}
                            title={item.sub}
                            aria-pressed={active}
                            onClick={() => toggleAllowedModel(item.pattern)}
                          >
                            {item.label}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                )}

                {modelPalette.modelItems.length > 0 && (
                  <div class="scope-palette-group">
                    <div class="scope-palette-label">已启用模型</div>
                    <div class="scope-pill-grid">
                      {modelPalette.modelItems.map((item) => {
                        const active = allowedModels.includes(item.pattern);
                        return (
                          <button
                            key={item.pattern}
                            type="button"
                            class={active ? 'scope-pill mono active' : 'scope-pill mono'}
                            title={item.sub}
                            aria-pressed={active}
                            onClick={() => toggleAllowedModel(item.pattern)}
                          >
                            {item.label}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>
            </>
          )}

          <TagEditor
            values={allowedModels}
            onChange={setAllowedModels}
            placeholder="手动添加模型或通配符，如 anthropic/claude-*"
            emptyHint="未限制（允许全部模型）"
          />
        </div>

        <div class="subpanel stack-sm">
          <span class="field-label">精细限额 & 限流</span>
          <div class="grid-3">
            <div class="field">
              <label class="field-label" for="ck-daily-usd">
                每日 $ 上限
              </label>
              <input
                id="ck-daily-usd"
                type="number"
                step="0.01"
                min="0"
                class="input mono"
                value={dailyBudget}
                placeholder="不限"
                onInput={(e) => setDailyBudget((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
            <div class="field">
              <label class="field-label" for="ck-monthly-usd">
                每月 $ 上限
              </label>
              <input
                id="ck-monthly-usd"
                type="number"
                step="0.01"
                min="0"
                class="input mono"
                value={monthlyBudget}
                placeholder="不限"
                onInput={(e) => setMonthlyBudget((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
            <div class="field">
              <label class="field-label" for="ck-rpm">
                每分钟请求 (RPM)
              </label>
              <input
                id="ck-rpm"
                type="number"
                min="1"
                step="1"
                class="input mono"
                value={rpmLimit}
                placeholder="不限"
                onInput={(e) => setRpmLimit((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
          </div>

          <div class="grid-2">
            <div class="field">
              <label class="field-label" for="ck-daily-tok">
                每日 Token
              </label>
              <input
                id="ck-daily-tok"
                type="text"
                class="input mono"
                value={dailyTokens}
                placeholder="如 100K / 1M（留空不限）"
                onInput={(e) => setDailyTokens((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
            <div class="field">
              <label class="field-label" for="ck-monthly-tok">
                每月 Token
              </label>
              <input
                id="ck-monthly-tok"
                type="text"
                class="input mono"
                value={monthlyTokens}
                placeholder="如 1M / 10M（留空不限）"
                onInput={(e) => setMonthlyTokens((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
          </div>

          <div class="field">
            <label class="field-label" for="ck-expires">
              有效期
            </label>
            <div class="expiry-row">
              <div class="seg-group">
                {EXPIRY_PRESETS.map((p) => {
                  const target = p.days === null ? '' : addDaysDateStr(p.days);
                  const active =
                    p.days === null ? expiresDate === '' : expiresDate === target;
                  return (
                    <button
                      key={p.label}
                      type="button"
                      class={active ? 'seg-btn active' : 'seg-btn'}
                      onClick={() => setExpiresDate(target)}
                    >
                      {p.label}
                    </button>
                  );
                })}
              </div>
              <input
                id="ck-expires"
                type="date"
                class="input mono expiry-date-input"
                value={expiresDate}
                onInput={(e) => setExpiresDate((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
          </div>
        </div>
      </form>
    </Modal>
  );
}
