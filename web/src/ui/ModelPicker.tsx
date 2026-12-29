import type { CSSProperties } from 'preact';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { ProviderWithStatus, RoutingGroup } from '../lib/types';
import {
  BoltIcon,
  CheckIcon,
  ChevronDownIcon,
  GridIcon,
  ProviderBrandIcon,
  SearchIcon,
  XIcon,
} from './icons';
import {
  PROTOCOL_SHORT,
  STRATEGY_META,
  formatContextWindow,
} from '../lib/utils/index.ts';

export interface ModelPickerProps {
  anchorRect: { top: number; bottom: number; left: number; right: number; width: number } | null;
  groups: RoutingGroup[];
  providers: ProviderWithStatus[];
  currentValue: string;
  onSelect: (modelRef: string) => void;
  multi?: boolean;
  selectedValues?: string[];
  onConfirmMulti?: (modelRefs: string[]) => void;
  onClose: () => void;
}

interface PickerOption {
  value: string;
  title: string;
  sub: string;
  brandId: string;
  section: string;
  providerId?: string;
  isGroup?: boolean;
}

export function ModelPicker({
  anchorRect,
  groups,
  providers,
  currentValue,
  onSelect,
  multi = false,
  selectedValues,
  onConfirmMulti,
  onClose,
}: ModelPickerProps) {
  const [query, setQuery] = useState('');
  const [railFilter, setRailFilter] = useState<string>('all');
  const [draft, setDraft] = useState<string[]>(() =>
    multi ? Array.from(new Set((selectedValues || []).filter(Boolean))) : []
  );
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (multi) {
      setDraft(Array.from(new Set((selectedValues || []).filter(Boolean))));
    }
  }, [multi, selectedValues]);

  const draftSet = useMemo(() => new Set(draft), [draft]);

  function toggleValue(val: string) {
    setDraft((prev) => (prev.includes(val) ? prev.filter((v) => v !== val) : [...prev, val]));
  }

  function handleSelectVisible() {
    const visibleVals = filtered.map((o) => o.value);
    if (visibleVals.length === 0) return;
    setDraft((prev) => {
      const next = new Set(prev);
      const allVisibleSelected = visibleVals.every((v) => next.has(v));
      if (allVisibleSelected) {
        for (const v of visibleVals) next.delete(v);
      } else {
        for (const v of visibleVals) next.add(v);
      }
      return Array.from(next);
    });
  }

  useEffect(() => {
    const timer = window.setTimeout(() => inputRef.current?.focus(), 30);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('keydown', onKey);
    };
  }, [onClose]);

  const providerMap = useMemo(() => {
    const m = new Map<string, ProviderWithStatus>();
    for (const p of providers) m.set(p.id, p);
    return m;
  }, [providers]);

  const railProviders = useMemo(
    () => providers.filter((p) => p.models.some((m) => m.enabled !== false)),
    [providers]
  );

  const allOptions = useMemo<PickerOption[]>(() => {
    const out: PickerOption[] = [];
    for (const g of groups) {
      if (g.enabled === false) continue;
      const meta = STRATEGY_META[g.strategy] || { short: g.strategy, desc: '' };
      out.push({
        value: `group/${g.id}`,
        title: g.name,
        sub: `${meta.short} · ${g.members.length} 成员`,
        brandId: 'group',
        section: '路由组',
        isGroup: true,
      });
    }
    for (const p of providers) {
      if (!p.models.length) continue;
      for (const m of p.models) {
        if (m.enabled === false) continue;
        const ctx = formatContextWindow(m.context_window);
        const subParts = [p.name];
        if (ctx) subParts.push(ctx);
        out.push({
          value: `${p.id}/${m.id}`,
          title: m.display_name || m.id,
          sub: subParts.join(' · '),
          brandId: p.id,
          section: p.name,
          providerId: p.id,
        });
      }
    }
    return out;
  }, [groups, providers]);

  const q = query.trim().toLowerCase();

  const filtered = useMemo(() => {
    return allOptions.filter((opt) => {
      if (railFilter === 'groups' && !opt.isGroup) return false;
      if (railFilter !== 'all' && railFilter !== 'groups' && opt.providerId !== railFilter) {
        return false;
      }
      if (!q) return true;
      return (
        opt.title.toLowerCase().includes(q) ||
        opt.value.toLowerCase().includes(q) ||
        opt.sub.toLowerCase().includes(q)
      );
    });
  }, [allOptions, railFilter, q]);

  const sections = useMemo(() => {
    const map = new Map<string, PickerOption[]>();
    for (const opt of filtered) {
      const arr = map.get(opt.section) || [];
      arr.push(opt);
      map.set(opt.section, arr);
    }
    return Array.from(map.entries());
  }, [filtered]);

  const exactKnown = useMemo(() => {
    if (!q) return false;
    return allOptions.some(
      (o) =>
        o.value.toLowerCase() === q ||
        o.title.toLowerCase() === q ||
        o.value.toLowerCase().endsWith(`/${q}`)
    );
  }, [allOptions, q]);

  const style: CSSProperties = useMemo(() => {
    const panelW = 520;
    const panelH = multi ? 470 : 420;
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1200;
    const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
    if (!anchorRect) {
      return {
        position: 'fixed',
        top: '64px',
        right: '16px',
        width: `min(${panelW}px, calc(100vw - 24px))`,
      };
    }
    const left = Math.max(12, Math.min(anchorRect.right - panelW, vw - panelW - 12));
    const preferredBelow = anchorRect.bottom + 8;
    const top =
      preferredBelow + panelH > vh - 12
        ? Math.max(12, anchorRect.top - panelH - 8)
        : preferredBelow;
    return {
      position: 'fixed',
      top: `${top}px`,
      left: `${Math.max(12, left)}px`,
      width: `min(${panelW}px, calc(100vw - 24px))`,
    };
  }, [anchorRect, multi]);

  const rawQuery = query.trim();
  const customRef = useMemo(() => {
    if (!rawQuery) return '';
    if (rawQuery.startsWith('group/') || rawQuery.includes('/')) return rawQuery;
    if (railFilter !== 'all' && railFilter !== 'groups') return `${railFilter}/${rawQuery}`;
    return rawQuery;
  }, [rawQuery, railFilter]);

  function handleSearchKeyDown(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      if (!rawQuery) return;
      const lower = rawQuery.toLowerCase();
      const hit = filtered.find(
        (o) =>
          o.value.toLowerCase() === lower ||
          o.value.toLowerCase().endsWith(`/${lower}`)
      );
      const target = hit ? hit.value : filtered.length > 0 ? filtered[0].value : customRef || rawQuery;
      if (multi) {
        toggleValue(target);
      } else {
        onSelect(target);
      }
    }
  }

  const allVisibleSelected =
    multi && filtered.length > 0 && filtered.every((o) => draftSet.has(o.value));

  return (
    <>
      <div
        class="popover-backdrop"
        onClick={(e) => {
          e.stopPropagation();
          onClose();
        }}
      />
      <div
        class={multi ? 'picker-popover multi' : 'picker-popover'}
        style={style}
        role="dialog"
        aria-label={multi ? '选择注入模型' : '选择模型'}
      >
        <div class="picker-search">
          <SearchIcon size={14} class="picker-search-icon" />
          <input
            ref={inputRef}
            type="text"
            class="input picker-search-input"
            placeholder="搜索或输入模型 ID"
            value={query}
            onInput={(e) => setQuery((e.currentTarget as HTMLInputElement).value)}
            onKeyDown={handleSearchKeyDown}
          />
          {query && (
            <button
              type="button"
              class="icon-btn"
              style={{ width: 24, height: 24 }}
              onClick={() => setQuery('')}
              aria-label="清除"
            >
              <XIcon size={12} />
            </button>
          )}
        </div>

        <div class="picker-body">
          <div class="picker-rail" role="tablist" aria-label="筛选">
            <button
              type="button"
              class={railFilter === 'all' ? 'rail-btn active' : 'rail-btn'}
              title="全部"
              onClick={() => setRailFilter('all')}
            >
              <GridIcon size={17} />
            </button>
            {groups.length > 0 && (
              <button
                type="button"
                class={railFilter === 'groups' ? 'rail-btn active' : 'rail-btn'}
                title="路由组"
                onClick={() => setRailFilter('groups')}
              >
                <BoltIcon size={17} />
              </button>
            )}
            {railProviders.length > 0 && <div class="rail-sep" />}
            {railProviders.map((p) => (
              <button
                key={p.id}
                type="button"
                class={railFilter === p.id ? 'rail-btn active' : 'rail-btn'}
                title={p.name}
                onClick={() => setRailFilter(p.id)}
              >
                <ProviderBrandIcon
                  id={p.id}
                  baseUrl={p.base_url}
                  iconUrl={p.icon_url}
                  name={p.name}
                  size={22}
                />
              </button>
            ))}
          </div>

          <div class="picker-list">
            {customRef && !exactKnown && (
              <button
                type="button"
                class="picker-item custom"
                onClick={() => (multi ? toggleValue(customRef) : onSelect(customRef))}
              >
                <ProviderBrandIcon id="custom" size={20} allowWebFetch={false} />
                <div class="picker-item-text">
                  <div class="picker-item-title">
                    {multi
                      ? draftSet.has(customRef)
                        ? `取消「${customRef}」`
                        : `添加「${customRef}」`
                      : `使用「${customRef}」`}
                  </div>
                </div>
                {multi ? (
                  <span class={draftSet.has(customRef) ? 'picker-checkbox checked' : 'picker-checkbox'}>
                    {draftSet.has(customRef) && <CheckIcon size={11} />}
                  </span>
                ) : (
                  <ChevronDownIcon size={13} />
                )}
              </button>
            )}

            {sections.length === 0 && !customRef ? (
              <div class="picker-empty">无匹配模型</div>
            ) : (
              sections.map(([section, opts]) => {
                const sampleProviderId = opts[0]?.providerId;
                const sampleProv = sampleProviderId
                  ? providerMap.get(sampleProviderId)
                  : undefined;
                const protoBadge = sampleProv
                  ? PROTOCOL_SHORT[sampleProv.protocol] || sampleProv.protocol
                  : '';
                return (
                  <div key={section} class="picker-section">
                    <div class="picker-section-head">
                      <span>{section}</span>
                      {protoBadge && <span class="picker-section-proto">{protoBadge}</span>}
                    </div>
                    {opts.map((opt) => {
                      const active = multi ? draftSet.has(opt.value) : opt.value === currentValue;
                      const itemProv = opt.providerId
                        ? providerMap.get(opt.providerId)
                        : undefined;
                      return (
                        <button
                          key={opt.value}
                          type="button"
                          class={active ? 'picker-item active' : 'picker-item'}
                          onClick={() => (multi ? toggleValue(opt.value) : onSelect(opt.value))}
                        >
                          <ProviderBrandIcon
                            id={opt.brandId}
                            baseUrl={itemProv?.base_url}
                            iconUrl={itemProv?.icon_url}
                            name={itemProv?.name}
                            size={20}
                          />
                          <div class="picker-item-text">
                            <div class="picker-item-title">{opt.title}</div>
                            <div class="picker-item-sub tabular">{opt.sub}</div>
                          </div>
                          {multi ? (
                            <span class={active ? 'picker-checkbox checked' : 'picker-checkbox'}>
                              {active && <CheckIcon size={11} />}
                            </span>
                          ) : (
                            active && (
                              <span class="picker-check">
                                <CheckIcon size={13} />
                              </span>
                            )
                          )}
                        </button>
                      );
                    })}
                  </div>
                );
              })
            )}
          </div>
        </div>

        {multi && (
          <div class="picker-footer">
            <div class="picker-footer-meta">
              <span class="picker-footer-count">
                {draft.length > 0 ? `已选 ${draft.length} 个模型` : '未选模型（不注入）'}
              </span>
              {filtered.length > 0 && (
                <button
                  type="button"
                  class="btn btn-ghost btn-xs"
                  onClick={handleSelectVisible}
                >
                  {allVisibleSelected ? '取消当前' : '全选当前'}
                </button>
              )}
              {draft.length > 0 && (
                <button
                  type="button"
                  class="btn btn-ghost btn-xs"
                  onClick={() => setDraft([])}
                >
                  清空
                </button>
              )}
            </div>
            <div class="picker-footer-actions">
              <button type="button" class="btn btn-ghost btn-xs" onClick={onClose}>
                取消
              </button>
              <button
                type="button"
                class="btn btn-primary btn-xs"
                onClick={() => onConfirmMulti?.(draft)}
              >
                保存
              </button>
            </div>
          </div>
        )}
      </div>
    </>
  );
}
