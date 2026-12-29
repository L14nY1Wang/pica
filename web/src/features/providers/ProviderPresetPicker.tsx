import { useMemo } from 'preact/hooks';
import type { ProviderPreset, ProviderPresetCategory } from '../../lib/types';
import { extractDomain, getPresetBaseUrl } from '../../lib/utils/index.ts';
import { ProviderBrandIcon, SearchIcon } from '../../ui/icons';
import styles from './providers.module.css';

const CATEGORY_META: Array<{ id: ProviderPresetCategory; label: string }> = [
  { id: 'official', label: '官方' },
  { id: 'aggregator', label: '中转' },
  { id: 'local', label: '本地' },
  { id: 'custom', label: '自定义' },
];

function inferCategory(preset: ProviderPreset): ProviderPresetCategory {
  if (preset.category) return preset.category;
  const id = preset.id.toLowerCase();
  if (preset.kind.type === 'local' || id === 'ollama' || id === 'lmstudio') return 'local';
  if (
    id.includes('compat') ||
    id.includes('proxy') ||
    id.includes('relay') ||
    id.includes('gateway')
  ) {
    return 'custom';
  }
  if (
    id === 'openrouter' ||
    id === 'siliconflow' ||
    id === 'together' ||
    id === 'fireworks' ||
    id === 'groq'
  ) {
    return 'aggregator';
  }
  return 'official';
}

export interface ProviderPresetPickerProps {
  presets: ProviderPreset[];
  existingProviderIds: Set<string>;
  search: string;
  onSearchChange: (next: string) => void;
  onSelectPreset: (preset: ProviderPreset) => void;
  onSelectCustom: () => void;
}

export function ProviderPresetPicker({
  presets,
  existingProviderIds,
  search,
  onSearchChange,
  onSelectPreset,
  onSelectCustom,
}: ProviderPresetPickerProps) {
  const q = search.trim().toLowerCase();

  const categorized = useMemo(() => {
    const map = new Map<ProviderPresetCategory, ProviderPreset[]>();
    for (const c of CATEGORY_META) map.set(c.id, []);
    for (const pr of presets) {
      if (q) {
        const hay = `${pr.id} ${pr.name} ${getPresetBaseUrl(pr)}`.toLowerCase();
        if (!hay.includes(q)) continue;
      }
      const cat = inferCategory(pr);
      map.get(cat)!.push(pr);
    }
    return map;
  }, [presets, q]);

  return (
    <>
      <div class={styles.addProviderSearch}>
        <SearchIcon size={14} class="picker-search-icon" />
        <input
          type="text"
          class="input"
          style={{ paddingLeft: '32px' }}
          placeholder="搜索供应商"
          value={search}
          onInput={(e) => onSearchChange((e.currentTarget as HTMLInputElement).value)}
          autoFocus
        />
      </div>

      <div class={styles.presetCategories}>
        {CATEGORY_META.map((cat) => {
          const items = categorized.get(cat.id) || [];
          const showBlankCustom = cat.id === 'custom' && !q;
          if (items.length === 0 && !showBlankCustom) return null;
          return (
            <section key={cat.id} class={styles.presetCategory}>
              <div class={styles.presetCatTitle}>{cat.label}</div>
              <div class={styles.presetTiles}>
                {items.map((pr) => {
                  const exists = existingProviderIds.has(pr.id);
                  const domain = extractDomain(getPresetBaseUrl(pr));
                  return (
                    <button
                      key={pr.id}
                      type="button"
                      class={
                        exists
                          ? `${styles.presetTile} ${styles.exists}`
                          : styles.presetTile
                      }
                      onClick={() => onSelectPreset(pr)}
                    >
                      <ProviderBrandIcon
                        id={pr.id}
                        baseUrl={getPresetBaseUrl(pr)}
                        name={pr.name}
                        size={28}
                        allowWebFetch={false}
                      />
                      <div class={styles.presetTileInfo}>
                        <div class={styles.presetTileName}>
                          <span>{pr.name}</span>
                          {exists && (
                            <span
                              class="status-dot ok"
                              title="已添加 · 点击可添加多账号"
                              aria-label="已添加，可添加多账号"
                            />
                          )}
                        </div>
                        <div class={`${styles.presetTileDomain} mono`}>
                          {domain || '自定义'}
                        </div>
                      </div>
                    </button>
                  );
                })}
                {showBlankCustom && (
                  <button
                    type="button"
                    class={styles.presetTile}
                    onClick={onSelectCustom}
                  >
                    <ProviderBrandIcon
                      id="custom"
                      name="自定义接口"
                      size={28}
                      allowWebFetch={false}
                    />
                    <div class={styles.presetTileInfo}>
                      <div class={styles.presetTileName}>
                        <span>自定义接口</span>
                      </div>
                      <div class={`${styles.presetTileDomain} mono`}>手动配置</div>
                    </div>
                  </button>
                )}
              </div>
            </section>
          );
        })}
        {presets.length === 0 && !q && <div class="empty-state">暂无预设</div>}
      </div>
    </>
  );
}
