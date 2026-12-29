import { useMemo, useState } from 'preact/hooks';
import type { ProviderWithStatus, RoutingGroup } from '../../lib/types';
import { ProviderBrandIcon, SearchIcon } from '../../ui/icons';
import { TagEditor } from '../../ui/TagEditor';
import styles from './gateway.module.css';

export interface ClientKeyScopePickerProps {
  providers: ProviderWithStatus[];
  groups: RoutingGroup[];
  allowedProviders: string[];
  allowedModels: string[];
  onAllowedProvidersChange: (next: string[]) => void;
  onAllowedModelsChange: (next: string[]) => void;
}

export function ClientKeyScopePicker({
  providers,
  groups,
  allowedProviders,
  allowedModels,
  onAllowedProvidersChange,
  onAllowedModelsChange,
}: ClientKeyScopePickerProps) {
  const [modelFilter, setModelFilter] = useState('');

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
    onAllowedProvidersChange(
      allowedProviders.includes(pid)
        ? allowedProviders.filter((x) => x !== pid)
        : [...allowedProviders, pid]
    );
  }

  function toggleAllowedModel(pattern: string) {
    onAllowedModelsChange(
      allowedModels.includes(pattern)
        ? allowedModels.filter((x) => x !== pattern)
        : [...allowedModels, pattern]
    );
  }

  return (
    <>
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
                onClick={() => onAllowedProvidersChange([])}
              >
                清空
              </button>
            )}
          </div>
        </div>
        {providerChoices.length === 0 ? (
          <span class="field-hint">尚未配置供应商</span>
        ) : (
          <div class={styles.scopePillGrid}>
            {providerChoices.map((p) => {
              const active = allowedProviders.includes(p.id);
              return (
                <button
                  key={p.id}
                  type="button"
                  class={active ? `${styles.scopePill} ${styles.active}` : styles.scopePill}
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
                  <span class={`${styles.scopePillId} mono`}>{p.id}</span>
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
                onClick={() => onAllowedModelsChange([])}
              >
                清空
              </button>
            )}
          </div>
        </div>

        {(groups.length > 0 || providers.length > 0) && (
          <>
            <div class={styles.scopeSearchWrap}>
              <SearchIcon size={13} class="picker-search-icon" />
              <input
                type="text"
                class={`input ${styles.scopeSearchInput}`}
                value={modelFilter}
                placeholder="筛选路由组、通配符或模型…"
                onInput={(e) => setModelFilter((e.currentTarget as HTMLInputElement).value)}
              />
            </div>

            <div class={styles.scopePalette}>
              {modelPalette.groupItems.length > 0 && (
                <div class={styles.scopePaletteGroup}>
                  <div class={styles.scopePaletteLabel}>路由组</div>
                  <div class={styles.scopePillGrid}>
                    {modelPalette.groupItems.map((item) => {
                      const active = allowedModels.includes(item.pattern);
                      return (
                        <button
                          key={item.pattern}
                          type="button"
                          class={
                            active
                              ? `${styles.scopePill} mono ${styles.active}`
                              : `${styles.scopePill} mono`
                          }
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
                <div class={styles.scopePaletteGroup}>
                  <div class={styles.scopePaletteLabel}>供应商通配</div>
                  <div class={styles.scopePillGrid}>
                    {modelPalette.wildcardItems.map((item) => {
                      const active = allowedModels.includes(item.pattern);
                      return (
                        <button
                          key={item.pattern}
                          type="button"
                          class={
                            active
                              ? `${styles.scopePill} mono ${styles.active}`
                              : `${styles.scopePill} mono`
                          }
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
                <div class={styles.scopePaletteGroup}>
                  <div class={styles.scopePaletteLabel}>已启用模型</div>
                  <div class={styles.scopePillGrid}>
                    {modelPalette.modelItems.map((item) => {
                      const active = allowedModels.includes(item.pattern);
                      return (
                        <button
                          key={item.pattern}
                          type="button"
                          class={
                            active
                              ? `${styles.scopePill} mono ${styles.active}`
                              : `${styles.scopePill} mono`
                          }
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
          onChange={onAllowedModelsChange}
          placeholder="手动添加模型或通配符，如 anthropic/claude-*"
          emptyHint="未限制（允许全部模型）"
        />
      </div>
    </>
  );
}
