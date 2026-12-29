import { useRef, useState } from 'preact/hooks';
import type { PluginEntry, PluginUpdateRequest } from '../../lib/types';
import { Modal } from '../../ui/Modal';
import { TagEditor } from '../../ui/TagEditor';

export interface PluginEditorModalProps {
  mode: 'create' | 'edit';
  plugin?: PluginEntry | null;
  existingIds: Set<string>;
  onClose: () => void;
  onCreate: (entry: PluginEntry) => Promise<void>;
  onUpdate: (id: string, req: PluginUpdateRequest) => Promise<void>;
}

export function PluginEditorModal({
  mode,
  plugin,
  existingIds,
  onClose,
  onCreate,
  onUpdate,
}: PluginEditorModalProps) {
  const isEdit = mode === 'edit' && Boolean(plugin);

  const [id, setId] = useState(plugin?.id || '');
  const [name, setName] = useState(plugin?.name || '');
  const [executable, setExecutable] = useState(plugin?.executable || '');
  const [args, setArgs] = useState<string[]>(plugin?.args || []);
  const [providers, setProviders] = useState<string[]>(plugin?.providers || []);
  const [sha256, setSha256] = useState(plugin?.sha256 || '');
  const [recomputeSha, setRecomputeSha] = useState(false);
  const [enabled, setEnabled] = useState(plugin?.enabled ?? true);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  const [error, setError] = useState<string | null>(null);

  async function handleSubmit(e: Event) {
    e.preventDefault();
    if (savingRef.current || saving) return;
    const trimmedId = id.trim();
    const trimmedExe = executable.trim();
    const trimmedSha = sha256.trim().toLowerCase();

    if (!isEdit && !trimmedId) {
      setError('Plugin ID 不能为空');
      return;
    }
    if (!isEdit && existingIds.has(trimmedId)) {
      setError(`Plugin ID「${trimmedId}」已存在`);
      return;
    }
    if (!trimmedExe) {
      setError('可执行文件路径不能为空');
      return;
    }
    if (trimmedSha && !/^[0-9a-f]{64}$/.test(trimmedSha)) {
      setError('SHA-256 必须为 64 位十六进制摘要（或留空自动计算）');
      return;
    }

    savingRef.current = true;
    setError(null);
    setSaving(true);
    try {
      if (isEdit && plugin) {
        const payload: PluginUpdateRequest = {
          name: name.trim() || plugin.id,
          executable: trimmedExe,
          args,
          providers,
          enabled,
        };
        if (recomputeSha) {
          payload.sha256 = '';
        } else if (trimmedSha !== plugin.sha256.toLowerCase()) {
          payload.sha256 = trimmedSha;
        }
        await onUpdate(plugin.id, payload);
      } else {
        await onCreate({
          id: trimmedId,
          name: name.trim() || trimmedId,
          executable: trimmedExe,
          sha256: trimmedSha,
          enabled,
          providers,
          args,
        });
      }
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : '保存插件失败');
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }

  return (
    <Modal
      title={isEdit ? `编辑插件 · ${plugin?.name}` : '注册插件'}
      onClose={() => !saving && onClose()}
      footer={
        <>
          <button
            type="button"
            class="btn"
            disabled={saving}
            onClick={onClose}
          >
            取消
          </button>
          <button
            type="submit"
            form="plugin-editor-form"
            class="btn btn-primary"
            disabled={saving}
          >
            {saving ? '保存中…' : isEdit ? '保存更改' : '注册并校验'}
          </button>
        </>
      }
    >
      <form id="plugin-editor-form" class="stack" onSubmit={handleSubmit}>
        <div class="grid-2">
          <div class="field">
            <label class="field-label" for="plugin-id-input">
              Plugin ID <span class="req">*</span>
            </label>
            <input
              id="plugin-id-input"
              class="input mono"
              value={id}
              disabled={isEdit}
              placeholder="opencode-codex"
              onInput={(e) => setId((e.currentTarget as HTMLInputElement).value)}
            />
          </div>
          <div class="field">
            <label class="field-label" for="plugin-name-input">
              显示名称
            </label>
            <input
              id="plugin-name-input"
              class="input"
              value={name}
              placeholder="OpenCode Bridge"
              onInput={(e) => setName((e.currentTarget as HTMLInputElement).value)}
            />
          </div>
        </div>

        <div class="field">
          <label class="field-label" for="plugin-exe-input">
            可执行文件路径 <span class="req">*</span>
          </label>
          <input
            id="plugin-exe-input"
            class="input mono"
            value={executable}
            placeholder="/path/to/pica-opencode-bridge.mjs"
            onInput={(e) =>
              setExecutable((e.currentTarget as HTMLInputElement).value)
            }
          />
          <span class="field-hint">
            支持独立原生二进制或带 shebang 的 ESM 脚本（如 OpenCode Bridge），仅以最小隔离环境变量启动。
          </span>
        </div>

        <div class="field">
          <span class="field-label">启动参数（可选）</span>
          <TagEditor
            values={args}
            onChange={setArgs}
            placeholder="逐项添加参数，如 --plugin 或 /abs/path/plugin.mjs"
            emptyHint="无额外启动参数"
          />
        </div>

        <div class="field">
          <span class="field-label">关联供应商 ID（可选）</span>
          <TagEditor
            values={providers}
            onChange={setProviders}
            placeholder="输入供应商 ID，如 opencode 或 workbuddy"
            emptyHint="未绑定固定供应商 ID"
          />
        </div>

        <div class="field">
          <div class="row-between">
            <label class="field-label" for="plugin-sha-input">
              SHA-256 摘要
            </label>
            {isEdit && (
              <label class="switch">
                <input
                  type="checkbox"
                  checked={recomputeSha}
                  onChange={(e) =>
                    setRecomputeSha((e.currentTarget as HTMLInputElement).checked)
                  }
                />
                <span class="switch-track" />
                <span class="switch-label">重新计算磁盘摘要</span>
              </label>
            )}
          </div>
          <input
            id="plugin-sha-input"
            class="input mono"
            value={recomputeSha ? '' : sha256}
            disabled={recomputeSha}
            placeholder={
              recomputeSha
                ? '保存时将重新读取可执行文件计算 SHA-256'
                : '留空则由服务端自动读取可执行文件计算 SHA-256'
            }
            onInput={(e) => setSha256((e.currentTarget as HTMLInputElement).value)}
          />
        </div>

        <label class="switch">
          <input
            type="checkbox"
            checked={enabled}
            onChange={(e) =>
              setEnabled((e.currentTarget as HTMLInputElement).checked)
            }
          />
          <span class="switch-track" />
          <span class="switch-label">注册后立即启用</span>
        </label>

        {error && (
          <div class="callout callout-danger" role="alert">
            {error}
          </div>
        )}
      </form>
    </Modal>
  );
}
