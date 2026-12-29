import { useState } from 'preact/hooks';
import { api } from '../../lib/api';
import { Modal } from '../../ui/Modal';

export interface DeclarativeAgentModalProps {
  editingYamlId: string | null;
  initialYaml: string;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  onSaved: () => Promise<void>;
  onClose: () => void;
}

export function DeclarativeAgentModal({
  editingYamlId,
  initialYaml,
  onNotify,
  onSaved,
  onClose,
}: DeclarativeAgentModalProps) {
  const [yamlDraft, setYamlDraft] = useState(initialYaml);
  const [saving, setSaving] = useState(false);

  async function handleSave(e: Event) {
    e.preventDefault();
    if (!yamlDraft.trim()) return;
    setSaving(true);
    try {
      if (editingYamlId) {
        const updated = await api.updateDeclarativeAgent(editingYamlId, yamlDraft);
        onNotify(`已更新「${updated.name}」`, 'ok');
      } else {
        const created = await api.createDeclarativeAgent(yamlDraft);
        onNotify(`已创建「${created.name}」`, 'ok');
      }
      onClose();
      await onSaved();
    } catch (err) {
      onNotify(
        err instanceof Error ? err.message : editingYamlId ? '保存失败' : '创建失败',
        'danger'
      );
    } finally {
      setSaving(false);
    }
  }

  return (
    <Modal
      title={editingYamlId ? `编辑 YAML 适配器 · ${editingYamlId}` : '自定义 YAML 适配器'}
      wide
      onClose={onClose}
      footer={
        <>
          <button
            type="button"
            class="btn"
            onClick={onClose}
            disabled={saving}
          >
            取消
          </button>
          <button
            type="submit"
            form="add-yaml-form"
            class="btn btn-primary"
            disabled={saving || !yamlDraft.trim()}
          >
            {editingYamlId
              ? saving
                ? '保存中…'
                : '保存'
              : saving
                ? '创建中…'
                : '创建'}
          </button>
        </>
      }
    >
      <form id="add-yaml-form" class="stack" onSubmit={(e) => void handleSave(e)}>
        <div class="field">
          <label class="field-label" for="yaml-editor">
            YAML
          </label>
          <textarea
            id="yaml-editor"
            class="textarea mono"
            style={{ minHeight: '260px' }}
            value={yamlDraft}
            onInput={(e) => setYamlDraft((e.currentTarget as HTMLTextAreaElement).value)}
          />
          <span class="tiny-text mono">
            {'{{gateway_url}}'} · {'{{api_key}}'} · {'{{model}}'} · {'{{models}}'}
          </span>
        </div>
      </form>
    </Modal>
  );
}

export interface DeleteDeclarativeModalProps {
  target: { id: string; name: string };
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  onDeleted: () => Promise<void>;
  onClose: () => void;
}

export function DeleteDeclarativeModal({
  target,
  onNotify,
  onDeleted,
  onClose,
}: DeleteDeclarativeModalProps) {
  async function handleConfirm() {
    try {
      await api.deleteDeclarativeAgent(target.id);
      onNotify(`已删除「${target.name}」`, 'ok');
      onClose();
      await onDeleted();
    } catch (err) {
      onNotify(err instanceof Error ? err.message : '删除失败', 'danger');
    }
  }

  return (
    <Modal
      title="删除自定义适配器"
      small
      onClose={onClose}
      footer={
        <>
          <button type="button" class="btn" onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            class="btn btn-danger"
            onClick={() => void handleConfirm()}
          >
            删除
          </button>
        </>
      }
    >
      <p style={{ margin: 0 }}>
        删除 <strong>{target.name}</strong>（<code class="mono">{target.id}</code>）？
      </p>
    </Modal>
  );
}
