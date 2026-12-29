import { useEffect, useRef, useState } from 'preact/hooks';
import { CheckIcon, CopyIcon } from './icons';
import { copyTextToClipboard } from '../lib/utils/index.ts';

export interface CopyButtonProps {
  text: string;
  label?: string;
  compact?: boolean;
  iconOnly?: boolean;
}

export function CopyButton({
  text,
  label = '复制',
  compact,
  iconOnly,
}: CopyButtonProps) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
    };
  }, []);

  async function handleCopy(e: MouseEvent) {
    e.stopPropagation();
    const ok = await copyTextToClipboard(text);
    if (ok) {
      setCopied(true);
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
      timerRef.current = window.setTimeout(() => {
        setCopied(false);
        timerRef.current = null;
      }, 1500);
    }
  }

  if (iconOnly) {
    return (
      <button
        type="button"
        class="icon-btn"
        title={copied ? '已复制' : label}
        aria-label={label}
        onClick={handleCopy}
      >
        {copied ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
      </button>
    );
  }

  return (
    <button
      type="button"
      class={compact ? 'btn btn-sm' : 'btn btn-ghost btn-sm'}
      onClick={handleCopy}
    >
      {copied ? <CheckIcon size={12} /> : <CopyIcon size={12} />}
      <span>{copied ? '已复制' : label}</span>
    </button>
  );
}
