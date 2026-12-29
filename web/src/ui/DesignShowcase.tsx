import { useState } from 'preact/hooks';
import { CopyButton } from './CopyButton';
import { EmptyState } from './EmptyState';
import { Modal } from './Modal';
import { StatusBannerStack, type StatusBannerItem } from './StatusBanner';
import { GearIcon, MoonIcon, PlusIcon, RefreshIcon, SunIcon, TrashIcon } from './icons';
import styles from './DesignShowcase.module.css';

export interface DesignShowcaseProps {
  theme?: 'dark' | 'light';
  onToggleTheme?: () => void;
  onNotify?: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
}

const TOKEN_SWATCHES = [
  ['--bg', 'Canvas'],
  ['--surface', 'Surface'],
  ['--surface-subtle', 'Subtle Surface'],
  ['--ink-solid', 'Solid Ink'],
  ['--ok', 'Signal OK'],
  ['--warn', 'Signal Warn'],
  ['--danger', 'Signal Danger'],
  ['--border', 'Hairline Border'],
  ['--text', 'Primary Text'],
  ['--text-muted', 'Muted Text'],
  ['--text-subtle', 'Subtle Text'],
] as const;

const KPI_DEMOS = [
  { label: 'Active Agents', value: '06', sub: '全部已接管', tone: 'ok' },
  { label: 'Providers', value: '12', sub: '3 个协议栈', tone: '' },
  { label: '24h Requests', value: '1.4K', sub: 'P95 1.8s', tone: 'warn' },
  { label: 'Errors', value: '02', sub: '0.14% 失败率', tone: 'danger' },
] as const;

const QUOTA_DEMOS: Array<{ label: string; pct: number; pace: number; tone: 'ok' | 'warn' | 'danger' }> = [
  { label: '5h Window · 正常节拍', pct: 42, pace: 50, tone: 'ok' },
  { label: 'Weekly Window · 偏快预警', pct: 78, pace: 60, tone: 'warn' },
  { label: 'Burst Limit · 临近耗尽', pct: 94, pace: 72, tone: 'danger' },
];

const SAMPLE_CURL = 'curl http://127.0.0.1:3426/v1/models -H "Authorization: Bearer $PICA_KEY"';

export function DesignShowcase({ theme, onToggleTheme, onNotify }: DesignShowcaseProps) {
  const [localTheme, setLocalTheme] = useState<'dark' | 'light'>(() =>
    typeof document !== 'undefined' && document.documentElement.dataset.theme === 'light' ? 'light' : 'dark'
  );
  const [segment, setSegment] = useState<'all' | 'gateway' | 'local'>('all');
  const [switchA, setSwitchA] = useState(true);
  const [switchB, setSwitchB] = useState(false);
  const [inputVal, setInputVal] = useState('openai/gpt-5');
  const [selectVal, setSelectVal] = useState('smart');
  const [dismissed, setDismissed] = useState<string[]>([]);
  const [modalOpen, setModalOpen] = useState(false);

  const currentTheme = theme ?? localTheme;
  const toggleTheme = () => {
    if (onToggleTheme) return onToggleTheme();
    const next = currentTheme === 'dark' ? 'light' : 'dark';
    setLocalTheme(next);
    if (typeof document !== 'undefined') document.documentElement.dataset.theme = next;
  };

  const allBanners: StatusBannerItem[] = [
    {
      id: 'warn', tone: 'warn', title: '网关监听配置已修改',
      detail: '重启 pica 后应用 0.0.0.0:3426 监听地址。', actionLabel: '立即重启',
      onAction: () => onNotify?.('已触发示例重启操作', 'info'),
      onDismiss: () => setDismissed((p) => [...p, 'warn']),
    },
    {
      id: 'danger', tone: 'danger', title: '上游密钥校验失败',
      detail: 'openai-prod 返回 401 Unauthorized，已自动跳过该密钥。', actionLabel: '查看日志',
      onAction: () => onNotify?.('打开诊断详情', 'danger'),
      onDismiss: () => setDismissed((p) => [...p, 'danger']),
    },
    {
      id: 'info', tone: 'info', title: '本地模型目录已同步',
      detail: '发现 3 个新模型并更新定价缓存。',
      onDismiss: () => setDismissed((p) => [...p, 'info']),
    },
  ];
  const banners = allBanners.filter((item) => !dismissed.includes(item.id));

  return (
    <div class="page-stack">
      <div class="page-head">
        <div>
          <h1 class="page-title">设计系统</h1>
          <span class="page-head-meta">Minimals Obsidian Slate · 开发态组件预览</span>
        </div>
        <div class="page-head-actions">
          <button type="button" class="btn btn-secondary btn-sm" onClick={toggleTheme}>
            {currentTheme === 'dark' ? <SunIcon size={14} /> : <MoonIcon size={14} />}
            <span>{currentTheme === 'dark' ? '切换浅色' : '切换深色'}</span>
          </button>
          <button type="button" class="btn btn-primary btn-sm" onClick={() => setModalOpen(true)}>预览弹窗</button>
        </div>
      </div>

      <section class="panel-flat">
        <div class="panel-head">
          <h2 class="section-title">Color Tokens</h2>
          <span class="badge badge-mono">{currentTheme}</span>
        </div>
        <div class="panel-body">
          <div class={styles.swatchGrid}>
            {TOKEN_SWATCHES.map(([token, label]) => (
              <div key={token} class={styles.swatchCard}>
                <div class={styles.swatchChip} style={{ background: `var(${token})` }} />
                <div class={styles.swatchMeta}>
                  <span class={styles.swatchToken}>{token}</span>
                  <span class={styles.swatchCaption}>{label}</span>
                </div>
              </div>
            ))}
          </div>
        </div>
      </section>

      <section class="panel-flat">
        <div class="panel-head"><h2 class="section-title">Buttons, Controls &amp; Status</h2></div>
        <div class={`panel-body ${styles.demoGroup}`}>
          <div class={styles.demoRow}>
            <span class={styles.demoLabel}>Variants</span>
            <button type="button" class="btn">Default</button>
            <button type="button" class="btn btn-primary"><PlusIcon size={13} />Primary</button>
            <button type="button" class="btn btn-secondary">Secondary</button>
            <button type="button" class="btn btn-danger"><TrashIcon size={13} />Danger</button>
            <button type="button" class="btn btn-ghost">Ghost</button>
            <button type="button" class="btn btn-primary" disabled>Disabled</button>
          </div>
          <div class={styles.demoRow}>
            <span class={styles.demoLabel}>Sizes</span>
            <button type="button" class="btn btn-sm">Small</button>
            <button type="button" class="btn btn-xs">Extra Small</button>
            <button type="button" class="icon-btn" aria-label="刷新"><RefreshIcon size={14} /></button>
            <button type="button" class="icon-btn active" aria-label="设置"><GearIcon size={14} /></button>
            <button type="button" class="icon-btn danger" aria-label="删除"><TrashIcon size={14} /></button>
            <button type="button" class="icon-btn" disabled aria-label="禁用"><RefreshIcon size={14} /></button>
          </div>
          <div class={styles.demoRow}>
            <span class={styles.demoLabel}>Badges</span>
            <span class="badge">Default</span>
            <span class="badge badge-mono">openai_responses</span>
            <span class="badge badge-info">HTTP 透传</span>
            <span class="badge">OAuth 登录</span>
            <span class="badge">配额查询</span>
            <span class="badge badge-warn">Warn</span>
            <span class="badge badge-danger">Danger</span>
            <span class="tag-pill primary">Primary</span>
            <span class="tag-pill">Tag Pill</span>
            <span class="tag-pill muted">Muted</span>
          </div>
          <div class={styles.demoRow}>
            <span class={styles.demoLabel}>Status</span>
            <span class="status-inline"><span class="status-dot ok" /><span class="status-text ok">在线</span></span>
            <span class="status-inline"><span class="status-dot warn" /><span class="status-text warn">降级</span></span>
            <span class="status-inline"><span class="status-dot danger" /><span class="status-text danger">异常</span></span>
            <span class="status-inline"><span class="status-dot muted" /><span class="status-text muted">未启用</span></span>
          </div>
          <div class={styles.demoRow}>
            <span class={styles.demoLabel}>Controls</span>
            <div class="seg-group">
              {([['all', '全部'], ['gateway', '网关'], ['local', '本地']] as const).map(([id, text]) => (
                <button key={id} type="button" class={segment === id ? 'seg-btn active' : 'seg-btn'} onClick={() => setSegment(id)}>{text}</button>
              ))}
            </div>
            <label class="switch">
              <input type="checkbox" checked={switchA} onChange={(e) => setSwitchA((e.currentTarget as HTMLInputElement).checked)} />
              <span class="switch-track" /><span class="switch-label">启用路由</span>
            </label>
            <label class="switch">
              <input type="checkbox" checked={switchB} onChange={(e) => setSwitchB((e.currentTarget as HTMLInputElement).checked)} />
              <span class="switch-track" /><span class="switch-label">严格校验</span>
            </label>
            <label class="switch">
              <input type="checkbox" checked disabled />
              <span class="switch-track" /><span class="switch-label">禁用</span>
            </label>
          </div>
        </div>
      </section>

      <section class="panel-flat">
        <div class="panel-head"><h2 class="section-title">Forms, Callouts &amp; Code Box</h2></div>
        <div class="panel-body stack">
          <div class="grid-2">
            <div class="field">
              <label class="field-label" for="ds-input">默认模型</label>
              <input id="ds-input" class="input mono" value={inputVal} onInput={(e) => setInputVal((e.currentTarget as HTMLInputElement).value)} />
            </div>
            <div class="field">
              <label class="field-label" for="ds-select">调度策略</label>
              <select id="ds-select" class="select" value={selectVal} onChange={(e) => setSelectVal((e.currentTarget as HTMLSelectElement).value)}>
                <option value="smart">智能调度 (smart)</option>
                <option value="pace">节拍均摊 (pace)</option>
                <option value="order">顺序回退 (order)</option>
              </select>
            </div>
          </div>
          <div class="grid-3">
            <div class="callout">默认 Callout：用于补充说明网关上下文。</div>
            <div class="callout callout-warn">告警 Callout：当前节点接近配额阈值。</div>
            <div class="callout callout-danger">危险 Callout：目标端点不可达或密钥失效。</div>
          </div>
          <div class="code-box">
            <code>{SAMPLE_CURL}</code>
            <CopyButton text={SAMPLE_CURL} iconOnly />
          </div>
        </div>
      </section>

      <div class="kpi-strip">
        {KPI_DEMOS.map((k) => (
          <div key={k.label} class="kpi-cell">
            <span class="kpi-label">{k.label}</span>
            <span class="kpi-value">{k.value}</span>
            <span class={k.tone ? `kpi-sub ${k.tone}` : 'kpi-sub'}>{k.sub}</span>
          </div>
        ))}
      </div>

      <section class="panel-flat">
        <div class="panel-head"><h2 class="section-title">Quota Bars &amp; Pace Tick</h2></div>
        <div class={`panel-body ${styles.quotaStack}`}>
          {QUOTA_DEMOS.map((q) => (
            <div key={q.label} class={styles.quotaRow}>
              <div class={styles.quotaMeta}>
                <span>{q.label}</span>
                <span class="mono">{q.pct}% · 基准 {q.pace}%</span>
              </div>
              <div class="quota-bar-row">
                <div class="quota-bar-track">
                  <div class="progress-track">
                    <div class={`quota-bar-fill ${q.tone}`} style={{ width: `${q.pct}%` }} />
                  </div>
                  <span class="quota-pace-tick" style={{ left: `${q.pace}%` }} title={`时间进度 ${q.pace}%`} />
                </div>
              </div>
            </div>
          ))}
        </div>
      </section>

      <section class="panel-flat">
        <div class="panel-head">
          <h2 class="section-title">StatusBannerStack</h2>
          {dismissed.length > 0 && (
            <button type="button" class="btn btn-ghost btn-xs" onClick={() => setDismissed([])}>恢复全部</button>
          )}
        </div>
        <div class={`panel-body ${styles.bannerSection}`}>
          {banners.length > 0 ? <StatusBannerStack items={banners} /> : <EmptyState variant="compact" title="所有示例横幅已关闭" />}
        </div>
      </section>

      <div class={styles.emptyGrid}>
        <EmptyState
          variant="art"
          title="暂无路由组"
          description="创建路由组以编排多供应商模型、配额节拍调度与自动故障转移。"
          action={<button type="button" class="btn btn-primary btn-sm" onClick={() => setModalOpen(true)}><PlusIcon size={12} /><span>新建路由组</span></button>}
        />
        <EmptyState
          variant="compact"
          title="暂无匹配记录"
          description="当前筛选条件下没有符合要求的数据项。"
          action={<button type="button" class="btn btn-ghost btn-xs" onClick={() => setSegment('all')}>重置筛选</button>}
        />
      </div>

      {modalOpen && (
        <Modal
          title="设计系统预览弹窗"
          small
          onClose={() => setModalOpen(false)}
          footer={
            <>
              <button type="button" class="btn btn-ghost btn-sm" onClick={() => setModalOpen(false)}>取消</button>
              <button type="button" class="btn btn-primary btn-sm" onClick={() => { setModalOpen(false); onNotify?.('已确认弹窗操作', 'ok'); }}>确认</button>
            </>
          }
        >
          <p class="muted-text" style={{ margin: 0 }}>支持 Esc 键关闭、焦点恢复与背景遮罩点击关闭，暗色与浅色主题共享同一套语义 Token。</p>
          <div class="callout">当前主题：<span class="mono">{currentTheme}</span></div>
        </Modal>
      )}
    </div>
  );
}
