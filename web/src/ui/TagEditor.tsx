import { useState } from 'preact/hooks';
import { PlusIcon, XIcon } from './icons';

export interface TagEditorProps {
  values: string[];
  onChange: (next: string[]) => void;
  placeholder?: string;
  emptyHint?: string;
  mono?: boolean;
}

export function TagEditor({
  values,
  onChange,
  placeholder = '添加',
  emptyHint = '无',
  mono = true,
}: TagEditorProps) {
  const [draft, setDraft] = useState('');

  function commit() {
    const trimmed = draft.trim();
    if (!trimmed) return;
    if (!values.includes(trimmed)) {
      onChange([...values, trimmed]);
    }
    setDraft('');
  }

  return (
    <div class="stack" style={{ gap: '7px' }}>
      <div class="tag-list">
        {values.length === 0 ? (
          <span class="field-hint">{emptyHint}</span>
        ) : (
          values.map((item) => (
            <span key={item} class={mono ? 'tag-chip mono' : 'tag-chip'}>
              <span>{item}</span>
              <button
                type="button"
                class="tag-remove"
                aria-label={`移除 ${item}`}
                onClick={() => onChange(values.filter((v) => v !== item))}
              >
                <XIcon size={11} />
              </button>
            </span>
          ))
        )}
      </div>
      <div class="input-inline">
        <input
          class={mono ? 'input mono' : 'input'}
          value={draft}
          placeholder={placeholder}
          onInput={(e) => setDraft((e.currentTarget as HTMLInputElement).value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              commit();
            }
          }}
        />
        <button type="button" class="btn btn-sm" onClick={commit} disabled={!draft.trim()}>
          <PlusIcon size={12} />
          <span>添加</span>
        </button>
      </div>
    </div>
  );
}
