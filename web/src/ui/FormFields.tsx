import type { ComponentChildren } from 'preact';
import type { ProxyMode } from '../lib/types';
import { EyeIcon, EyeOffIcon } from './icons';

export interface ProxyModeFieldProps {
  value: ProxyMode;
  onChange: (next: ProxyMode) => void;
  label?: string;
  ariaLabel?: string;
  urlClassName?: string;
  trailing?: ComponentChildren;
}

export function ProxyModeField({
  value,
  onChange,
  label,
  ariaLabel = '代理地址',
  urlClassName,
  trailing,
}: ProxyModeFieldProps) {
  const segmented = (
    <div class="seg-group">
      <button
        type="button"
        class={value.mode === 'inherit' ? 'seg-btn active' : 'seg-btn'}
        onClick={() => onChange({ mode: 'inherit' })}
      >
        继承
      </button>
      <button
        type="button"
        class={value.mode === 'direct' ? 'seg-btn active' : 'seg-btn'}
        onClick={() => onChange({ mode: 'direct' })}
      >
        直连
      </button>
      <button
        type="button"
        class={value.mode === 'custom' ? 'seg-btn active' : 'seg-btn'}
        onClick={() =>
          onChange({
            mode: 'custom',
            url: value.mode === 'custom' ? value.url : '',
          })
        }
      >
        独立代理
      </button>
    </div>
  );

  const segmentedRow = label ? (
    <div class="key-proxy-row">
      <span class="key-row-label">{label}</span>
      {segmented}
    </div>
  ) : trailing ? (
    <div class="row-between">
      {segmented}
      {trailing}
    </div>
  ) : (
    segmented
  );

  return (
    <>
      {segmentedRow}
      {value.mode === 'custom' && (
        <input
          class={
            urlClassName
              ? `input mono privacy-sensitive ${urlClassName}`
              : 'input mono privacy-sensitive'
          }
          value={value.url}
          placeholder="socks5h://127.0.0.1:7890"
          aria-label={ariaLabel}
          onInput={(e) =>
            onChange({
              mode: 'custom',
              url: (e.currentTarget as HTMLInputElement).value,
            })
          }
        />
      )}
    </>
  );
}

export interface SecretKeyInputProps {
  id: string;
  value: string;
  onInput: (value: string) => void;
  show: boolean;
  onToggleShow: () => void;
  placeholder?: string;
  onEnter?: () => void;
}

export function SecretKeyInput({
  id,
  value,
  onInput,
  show,
  onToggleShow,
  placeholder = '粘贴 API Key',
  onEnter,
}: SecretKeyInputProps) {
  return (
    <div class="input-with-btn">
      <input
        id={id}
        type={show ? 'text' : 'password'}
        class="input mono"
        autoComplete="off"
        value={value}
        placeholder={placeholder}
        onInput={(e) => onInput((e.currentTarget as HTMLInputElement).value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' && onEnter) {
            e.preventDefault();
            onEnter();
          }
        }}
      />
      <button
        type="button"
        class="icon-btn"
        title={show ? '隐藏' : '显示'}
        aria-label={show ? '隐藏' : '显示'}
        onClick={onToggleShow}
      >
        {show ? <EyeOffIcon size={14} /> : <EyeIcon size={14} />}
      </button>
    </div>
  );
}
