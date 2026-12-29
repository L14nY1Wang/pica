import { useState } from 'preact/hooks';
import type { CustomRule, RedactConfig } from '../../lib/types';
import { TagEditor } from '../../ui/TagEditor';
import { PlusIcon, TrashIcon } from '../../ui/icons';
import styles from './redact.module.css';

export interface RedactRulesPanelProps {
  config: RedactConfig;
  dirty: boolean;
  onPatchConfig: (patch: Partial<RedactConfig>) => void;
}

export function RedactRulesPanel({
  config,
  dirty,
  onPatchConfig,
}: RedactRulesPanelProps) {
  const [ruleMode, setRuleMode] = useState<'prefix' | 'regex'>('prefix');
  const [ruleName, setRuleName] = useState('');
  const [rulePrefix, setRulePrefix] = useState('');
  const [rulePattern, setRulePattern] = useState('');
  const [ruleKind, setRuleKind] = useState('custom');

  function addCustomRule() {
    const name = ruleName.trim();
    if (!name) return;
    const kind = ruleKind.trim() || 'custom';
    let rule: CustomRule;
    if (ruleMode === 'prefix') {
      const prefix = rulePrefix.trim();
      if (prefix.length < 3 || prefix.length > 64) return;
      rule = {
        name,
        kind,
        prefix,
        pattern: '',
        enabled: true,
      };
    } else {
      const pattern = rulePattern.trim();
      if (!pattern) return;
      rule = {
        name,
        kind,
        prefix: null,
        pattern,
        enabled: true,
      };
    }
    onPatchConfig({ custom_regexes: [...config.custom_regexes, rule] });
    setRuleName('');
    setRulePrefix('');
    setRulePattern('');
    setRuleKind('custom');
  }

  return (
    <section class="panel-flat">
      <div class="panel-head">
        <h2 class="section-title">规则</h2>
        <span class="tiny-text">{dirty ? '未保存' : '已同步'}</span>
      </div>

      <div class="panel-body stack">
        <div class={styles.settingsPanel}>
          <div class={styles.settingsRow}>
            <div class={styles.settingsRowLabel}>密钥与令牌</div>
            <div class={styles.settingsRowControl} style={{ alignItems: 'flex-end' }}>
              <label class="switch">
                <input
                  type="checkbox"
                  checked={config.detect_secrets}
                  onChange={(e) =>
                    onPatchConfig({
                      detect_secrets: (e.currentTarget as HTMLInputElement).checked,
                    })
                  }
                />
                <span class="switch-track" />
              </label>
            </div>
          </div>

          <div class={styles.settingsRow}>
            <div class={styles.settingsRowLabel}>敏感 PII</div>
            <div class={styles.settingsRowControl} style={{ alignItems: 'flex-end' }}>
              <label class="switch">
                <input
                  type="checkbox"
                  checked={config.detect_pii}
                  onChange={(e) =>
                    onPatchConfig({
                      detect_pii: (e.currentTarget as HTMLInputElement).checked,
                    })
                  }
                />
                <span class="switch-track" />
              </label>
            </div>
          </div>

          <div class={styles.settingsRow}>
            <div class={styles.settingsRowLabel}>内网 IP · RFC1918</div>
            <div class={styles.settingsRowControl} style={{ alignItems: 'flex-end' }}>
              <label class="switch">
                <input
                  type="checkbox"
                  checked={config.detect_private_ips !== false}
                  onChange={(e) =>
                    onPatchConfig({
                      detect_private_ips: (e.currentTarget as HTMLInputElement).checked,
                    })
                  }
                />
                <span class="switch-track" />
              </label>
            </div>
          </div>

          <div class={styles.settingsRow}>
            <div class={styles.settingsRowLabel}>本机用户路径</div>
            <div class={styles.settingsRowControl} style={{ alignItems: 'flex-end' }}>
              <label class="switch">
                <input
                  type="checkbox"
                  checked={Boolean(config.detect_file_paths)}
                  onChange={(e) =>
                    onPatchConfig({
                      detect_file_paths: (e.currentTarget as HTMLInputElement).checked,
                    })
                  }
                />
                <span class="switch-track" />
              </label>
            </div>
          </div>

          <div class={styles.settingsRow}>
            <div class={styles.settingsRowLabel}>
              <label for="redact-ttl">会话 TTL</label>
            </div>
            <div class={styles.settingsRowControl}>
              <div class="input-inline">
                <input
                  id="redact-ttl"
                  type="number"
                  min={60}
                  class="input mono ttl-input"
                  value={config.session_ttl_secs}
                  onInput={(e) =>
                    onPatchConfig({
                      session_ttl_secs: Math.max(
                        60,
                        Number((e.currentTarget as HTMLInputElement).value) || 3600
                      ),
                    })
                  }
                />
                <span class="tiny-text">秒</span>
              </div>
            </div>
          </div>
        </div>

        <details class={styles.configDetails} open>
          <summary>
            <span>自定义词</span>
            <span class="tiny-text mono">{config.custom_terms.length}</span>
          </summary>
          <div class={styles.detailsBody}>
            <TagEditor
              values={config.custom_terms}
              onChange={(next) => onPatchConfig({ custom_terms: next })}
              placeholder="加入敏感词条"
              emptyHint="无"
            />
          </div>
        </details>

        <details class={styles.configDetails} open={config.custom_regexes.length > 0}>
          <summary>
            <span>自定义前缀 / 正则</span>
            <span class="tiny-text mono">{config.custom_regexes.length}</span>
          </summary>
          <div class={`${styles.detailsBody} stack`} style={{ gap: '8px' }}>
            {config.custom_regexes.length === 0 ? (
              <span class="field-hint">无</span>
            ) : (
              config.custom_regexes.map((r, idx) => {
                const prefixVal = (r.prefix || '').trim();
                return (
                  <div key={`${r.name}:${idx}`} class={styles.regexRow}>
                    <div style={{ minWidth: 0, flex: 1 }}>
                      <div class="row-wrap" style={{ gap: '6px' }}>
                        <strong style={{ fontSize: '12.5px' }}>{r.name}</strong>
                        <span class="tiny-text mono">{r.kind}</span>
                      </div>
                      <div class={styles.ruleBadgeWrap}>
                        {prefixVal ? (
                          <span class={`${styles.ruleKindBadge} ${styles.prefix} mono`}>
                            前缀 {prefixVal}*
                          </span>
                        ) : (
                          <span class={`${styles.ruleKindBadge} ${styles.regex} mono`}>
                            正则 /{r.pattern}/
                          </span>
                        )}
                      </div>
                    </div>
                    <label class="switch">
                      <input
                        type="checkbox"
                        checked={r.enabled}
                        onChange={(e) => {
                          const checked = (e.currentTarget as HTMLInputElement).checked;
                          onPatchConfig({
                            custom_regexes: config.custom_regexes.map((item, i) =>
                              i === idx ? { ...item, enabled: checked } : item
                            ),
                          });
                        }}
                      />
                      <span class="switch-track" />
                    </label>
                    <button
                      type="button"
                      class="icon-btn danger"
                      title="移除"
                      aria-label="移除"
                      onClick={() =>
                        onPatchConfig({
                          custom_regexes: config.custom_regexes.filter((_, i) => i !== idx),
                        })
                      }
                    >
                      <TrashIcon size={13} />
                    </button>
                  </div>
                );
              })
            )}

            <div class={`${styles.regexAdder} stack`} style={{ gap: '7px' }}>
              <div class={styles.ruleModeRow}>
                <div class="seg-group" role="tablist" aria-label="规则匹配方式">
                  <button
                    type="button"
                    role="tab"
                    aria-selected={ruleMode === 'prefix'}
                    class={ruleMode === 'prefix' ? 'seg-btn active' : 'seg-btn'}
                    onClick={() => setRuleMode('prefix')}
                  >
                    前缀匹配（免写正则）
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={ruleMode === 'regex'}
                    class={ruleMode === 'regex' ? 'seg-btn active' : 'seg-btn'}
                    onClick={() => setRuleMode('regex')}
                  >
                    正则表达式
                  </button>
                </div>
              </div>
              <div class="grid-2">
                <input
                  class="input"
                  placeholder="名称"
                  value={ruleName}
                  onInput={(e) => setRuleName((e.currentTarget as HTMLInputElement).value)}
                />
                <input
                  class="input"
                  placeholder="类型"
                  value={ruleKind}
                  onInput={(e) => setRuleKind((e.currentTarget as HTMLInputElement).value)}
                />
              </div>
              <div class="input-inline">
                {ruleMode === 'prefix' ? (
                  <input
                    class="input mono"
                    placeholder="前缀，如 mycorp_（至少 3 位）"
                    minLength={3}
                    maxLength={64}
                    value={rulePrefix}
                    onInput={(e) => setRulePrefix((e.currentTarget as HTMLInputElement).value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault();
                        addCustomRule();
                      }
                    }}
                  />
                ) : (
                  <input
                    class="input mono"
                    placeholder="正则，如 INT-[0-9]{6}"
                    value={rulePattern}
                    onInput={(e) => setRulePattern((e.currentTarget as HTMLInputElement).value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault();
                        addCustomRule();
                      }
                    }}
                  />
                )}
                <button
                  type="button"
                  class="btn btn-sm"
                  disabled={
                    !ruleName.trim() ||
                    (ruleMode === 'prefix'
                      ? rulePrefix.trim().length < 3 || rulePrefix.trim().length > 64
                      : !rulePattern.trim())
                  }
                  onClick={addCustomRule}
                >
                  <PlusIcon size={11} />
                  <span>添加</span>
                </button>
              </div>
              {ruleMode === 'prefix' &&
                rulePrefix.trim().length > 0 &&
                rulePrefix.trim().length < 3 && (
                  <span class="tiny-text status-text warn">前缀至少需要 3 个字符</span>
                )}
            </div>
          </div>
        </details>

        <details class={styles.configDetails}>
          <summary>
            <span>白名单</span>
            <span class="tiny-text mono">{config.never_redact.length}</span>
          </summary>
          <div class={styles.detailsBody}>
            <TagEditor
              values={config.never_redact}
              onChange={(next) => onPatchConfig({ never_redact: next })}
              placeholder="域名 / 精确值 / 通配，如 acme.com、192.168.1.*"
              emptyHint="无"
            />
          </div>
        </details>
      </div>
    </section>
  );
}
