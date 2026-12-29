import { useEffect, useRef, useState } from 'preact/hooks';
import { formatTokenSize, parseTokenSize } from '../../lib/utils/index.ts';
import styles from './providers.module.css';

export function ModelTestSpinner({ size = 12 }: { size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="2.2"
      stroke-linecap="round"
      class="spin"
      aria-hidden="true"
    >
      <path d="M21 12a9 9 0 1 1-6.219-8.56" />
    </svg>
  );
}

export function CustomReasoningLevelInput({
  modelId,
  onAdd,
}: {
  modelId: string;
  onAdd: (level: string) => void;
}) {
  const [draft, setDraft] = useState('');

  function submit() {
    const next = draft.trim().toLowerCase();
    setDraft('');
    if (next) onAdd(next);
  }

  return (
    <input
      type="text"
      class={`${styles.reasoningCustomInput} mono`}
      value={draft}
      placeholder="+ 档位"
      aria-label={`${modelId} 添加自定义推理档位`}
      title="输入自定义推理档位（如 auto、ultra），回车添加"
      onInput={(e) => setDraft((e.currentTarget as HTMLInputElement).value)}
      onKeyDown={(e) => {
        if (e.key === 'Enter') {
          e.preventDefault();
          submit();
        } else if (e.key === 'Escape') {
          e.preventDefault();
          setDraft('');
          (e.currentTarget as HTMLInputElement).blur();
        }
      }}
    />
  );
}

interface DraftInputProps {
  value: number;
  format: (v: number) => string;
  parse: (raw: string) => number | null;
  onCommit: (next: number) => void;
  ariaLabel: string;
  placeholder?: string;
  className?: string;
  title?: string;
  inputMode?: 'text' | 'decimal';
  selectOnFocus?: boolean;
  stopPropagation?: boolean;
}

function DraftInput({
  value,
  format,
  parse,
  onCommit,
  ariaLabel,
  placeholder,
  className,
  title,
  inputMode,
  selectOnFocus,
  stopPropagation,
}: DraftInputProps) {
  const [draft, setDraft] = useState(() => format(value));
  const [focused, setFocused] = useState(false);
  const [invalid, setInvalid] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    if (!focused) setDraft(format(value));
  }, [value, focused]);

  useEffect(
    () => () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    },
    []
  );

  function flashInvalid() {
    setInvalid(true);
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => {
      setInvalid(false);
      timerRef.current = null;
    }, 900);
  }

  function commit() {
    const parsed = parse(draft);
    if (parsed !== null) {
      setInvalid(false);
      if (parsed !== value) onCommit(parsed);
      setDraft(format(parsed));
    } else {
      const formatted = format(value);
      if (draft.trim() !== formatted) flashInvalid();
      setDraft(formatted);
    }
  }

  const cls = [className || 'input mono', invalid ? styles.isInvalid : '']
    .filter(Boolean)
    .join(' ');

  return (
    <input
      type="text"
      inputMode={inputMode}
      class={cls}
      value={draft}
      placeholder={placeholder}
      aria-label={ariaLabel}
      title={title}
      onClick={stopPropagation ? (e) => e.stopPropagation() : undefined}
      onFocus={(e) => {
        setFocused(true);
        if (selectOnFocus) (e.currentTarget as HTMLInputElement).select();
      }}
      onInput={(e) => {
        setDraft((e.currentTarget as HTMLInputElement).value);
        if (invalid) setInvalid(false);
      }}
      onBlur={() => {
        setFocused(false);
        commit();
      }}
      onKeyDown={(e) => {
        if (e.key === 'Enter') {
          e.preventDefault();
          commit();
          (e.currentTarget as HTMLInputElement).blur();
        } else if (e.key === 'Escape') {
          e.preventDefault();
          setInvalid(false);
          setDraft(format(value));
          (e.currentTarget as HTMLInputElement).blur();
        }
      }}
    />
  );
}

function parseNonNegativeDecimal(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return 0;
  const n = Number(trimmed);
  return Number.isFinite(n) && n >= 0 ? n : null;
}

function formatPriceDraft(v: number): string {
  return Number.isFinite(v) && v > 0 ? String(v) : '';
}

export function TokenSizeInput(props: {
  value: number;
  onCommit: (next: number) => void;
  placeholder?: string;
  ariaLabel: string;
  className?: string;
  title?: string;
  stopPropagation?: boolean;
}) {
  return (
    <DraftInput
      {...props}
      format={formatTokenSize}
      parse={parseTokenSize}
      selectOnFocus
    />
  );
}

export function DecimalInput(props: {
  value: number;
  onCommit: (next: number) => void;
  ariaLabel: string;
  placeholder?: string;
}) {
  return (
    <DraftInput
      {...props}
      placeholder={props.placeholder ?? '0'}
      format={formatPriceDraft}
      parse={parseNonNegativeDecimal}
      inputMode="decimal"
    />
  );
}
