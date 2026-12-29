import { useState } from 'preact/hooks';
import { api } from '../../lib/api';
import type {
  ClientKeyCreateRequest,
  ClientKeyCreated,
  ClientKeyUpdateRequest,
  ClientKeyWithUsage,
  ProviderWithStatus,
  RoutingGroup,
} from '../../lib/types';
import {
  addDaysDateStr,
  formatTokenSize,
  isoToLocalDateInput,
  localDateEndOfDayIso,
  parseOptionalNonNegativeDecimal,
  parseOptionalPositiveInt,
  parseOptionalTokenLimit,
} from '../../lib/utils/index.ts';
import { Modal } from '../../ui/Modal';
import { ClientKeyScopePicker } from './ClientKeyScopePicker';
import styles from './gateway.module.css';

export interface ClientKeyModalProps {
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

        <ClientKeyScopePicker
          providers={providers}
          groups={groups}
          allowedProviders={allowedProviders}
          allowedModels={allowedModels}
          onAllowedProvidersChange={setAllowedProviders}
          onAllowedModelsChange={setAllowedModels}
        />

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
            <div class={styles.expiryRow}>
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
                class={`input mono ${styles.expiryDateInput}`}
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
