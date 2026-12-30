import type {
  AgentStatus,
  DeclarativeAgentManifest,
  ProviderWithStatus,
  RoutingGroup,
} from '../../lib/types';
import {
  PRIMARY_AGENT_IDS,
  copyTextToClipboard,
  describeTargetModel,
  shortenHomePath,
} from '../../lib/utils/index.ts';
import { CopyButton } from '../../ui/CopyButton';
import {
  AgentBrandIcon,
  ChevronDownIcon,
  CopyIcon,
  ProviderBrandIcon,
  TrashIcon,
} from '../../ui/icons';
import { isAgentDrifted } from './helpers';
import styles from './agents.module.css';

export interface AgentRowProps {
  agent: AgentStatus;
  groups: RoutingGroup[];
  providers: ProviderWithStatus[];
  yamlManifest?: DeclarativeAgentManifest;
  effectiveModel: string;
  effectiveModelList: string[];
  busy: string | null | undefined;
  drawerOpen: boolean;
  gatewayHost?: string;
  gatewayPort?: number;
  onNotify: (msg: string, kind?: 'ok' | 'danger' | 'info') => void;
  onOpenPicker: (agent: AgentStatus, e?: MouseEvent) => void;
  onToggleDrawer: (agentId: string) => void;
  onConnect: (agent: AgentStatus) => void;
  onDisconnect: (agent: AgentStatus) => void;
  onEditYaml: (manifest: DeclarativeAgentManifest) => void;
  onRequestDeleteYaml: (target: { id: string; name: string }) => void;
}

export function AgentRow({
  agent,
  groups,
  providers,
  yamlManifest,
  effectiveModel,
  effectiveModelList,
  busy,
  drawerOpen,
  gatewayHost,
  gatewayPort,
  onNotify,
  onOpenPicker,
  onToggleDrawer,
  onConnect,
  onDisconnect,
  onEditYaml,
  onRequestDeleteYaml,
}: AgentRowProps) {
  const drifted = isAgentDrifted(agent, gatewayHost, gatewayPort);
  const isWired = agent.wired && !drifted;
  const isConnected = isWired || drifted;
  const isPrimary = PRIMARY_AGENT_IDS.includes(agent.id);
  const isYaml = agent.source === 'declarative_yaml';
  const isMulti = Boolean(agent.supports_multi_model);
  const multiList = isMulti ? effectiveModelList : [];
  const effective = isMulti ? multiList[0] || '' : effectiveModel;
  const desc = describeTargetModel(effective, groups, providers);

  const pillTitle = isMulti
    ? multiList.length === 0
      ? '未选模型'
      : multiList.length === 1
        ? desc.title
        : `已选 ${multiList.length} 个模型`
    : desc.title;

  const pillTooltip = isMulti
    ? multiList.length > 0
      ? `已选模型 (${multiList.length})：\n${multiList.join('\n')}`
      : '点击勾选要注入的模型（默认不注入）'
    : desc.raw
      ? `模型：${desc.raw}`
      : '选择模型';

  const hasDrawer =
    Boolean(agent.launch_hint) ||
    agent.config_paths.length > 0 ||
    Boolean(yamlManifest) ||
    Boolean(drifted && agent.wired_gateway_url);

  const drawerLabel =
    agent.launch_hint && agent.config_paths.length === 0 ? '启动命令' : '配置路径';

  const pillProv =
    desc.kind === 'provider'
      ? providers.find((p) => p.id === desc.brandId)
      : undefined;

  return (
    <div class={isWired ? `${styles.agentRow} ${styles.wired}` : styles.agentRow}>
      <div class={styles.agentRowMain}>
        <div class={styles.agentLeft}>
          <div class="brand-tile">
            <AgentBrandIcon id={agent.id} name={agent.name} size={30} />
          </div>
          <div class={styles.agentInfo}>
            <div class={styles.agentTitleLine}>
              <span class={styles.agentName}>{agent.name}</span>
              {isYaml && <span class="tag-pill yaml">YAML</span>}
              {isPrimary && !agent.installed && <span class="tag-pill muted">未安装</span>}
            </div>

            {(drifted || busy || (isWired && agent.launch_hint)) && (
              <div class={styles.agentStatusLine}>
                {drifted ? (
                  <>
                    <span class="status-dot warn" />
                    <span class="status-text warn">端口漂移</span>
                    {agent.wired_gateway_url && (
                      <span
                        class={`${styles.agentDriftUrl} mono`}
                        title={`当前配置指向旧网关地址：${agent.wired_gateway_url}`}
                      >
                        {agent.wired_gateway_url}
                      </span>
                    )}
                  </>
                ) : busy ? (
                  <span class="status-text muted">
                    {busy === 'disconnect' ? '断开中…' : '接入中…'}
                  </span>
                ) : (
                  isWired &&
                  agent.launch_hint && (
                    <button
                      type="button"
                      class={`${styles.launchChip} mono`}
                      title={`复制命令：${agent.launch_hint}`}
                      onClick={async (e) => {
                        e.stopPropagation();
                        const ok = await copyTextToClipboard(agent.launch_hint || '');
                        if (ok) onNotify(`已复制 ${agent.launch_hint}`, 'ok');
                      }}
                    >
                      <span>{agent.launch_hint}</span>
                      <CopyIcon size={10} />
                    </button>
                  )
                )}
              </div>
            )}
          </div>
        </div>

        <div class={styles.agentRight}>
          <div class={styles.agentPickerGroup}>
            <button
              type="button"
              class={isWired ? `${styles.modelPill} ${styles.active}` : styles.modelPill}
              title={pillTooltip}
              onClick={(e) => onOpenPicker(agent, e)}
            >
              <ProviderBrandIcon
                id={desc.brandId}
                baseUrl={pillProv?.base_url}
                iconUrl={pillProv?.icon_url}
                name={pillProv?.name}
                size={16}
                allowWebFetch={desc.kind !== 'none' && desc.kind !== 'custom'}
              />
              <span class={styles.modelPillText}>
                <span class={styles.modelPillTitle}>{pillTitle}</span>
              </span>
              <ChevronDownIcon size={12} class={styles.modelPillChev} />
            </button>
          </div>

          <div class="row-wrap" style={{ gap: '6px' }}>
            {hasDrawer && (
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onClick={() => onToggleDrawer(agent.id)}
              >
                <span>{drawerLabel}</span>
                <ChevronDownIcon size={11} class={drawerOpen ? 'flip' : ''} />
              </button>
            )}

            {isYaml && yamlManifest && (
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onClick={() => onEditYaml(yamlManifest)}
              >
                编辑 YAML
              </button>
            )}

            {isYaml && (
              <button
                type="button"
                class="icon-btn danger"
                title="删除 YAML"
                aria-label="删除 YAML"
                onClick={() => onRequestDeleteYaml({ id: agent.id, name: agent.name })}
              >
                <TrashIcon size={13} />
              </button>
            )}

            {drifted && (
              <button
                type="button"
                class="btn btn-secondary btn-xs"
                disabled={!!busy}
                onClick={() => onConnect(agent)}
              >
                {busy === 'wire' ? '同步中…' : '同步'}
              </button>
            )}

            <label
              class="switch"
              title={
                busy === 'wire'
                  ? '接入中…'
                  : busy === 'disconnect'
                    ? '断开中…'
                    : isWired
                      ? `已接入 · 点击断开 ${agent.name}`
                      : drifted
                        ? `端口漂移 · 关闭开关断开 ${agent.name}，或点击「同步」更新到当前网关`
                        : `未接入 · 开启开关接入 ${agent.name}`
              }
            >
              <input
                type="checkbox"
                checked={isConnected}
                disabled={!!busy}
                aria-label={isConnected ? `断开 ${agent.name}` : `接入 ${agent.name}`}
                onChange={(e) => {
                  const el = e.currentTarget as HTMLInputElement;
                  const checked = el.checked;
                  el.checked = isConnected;
                  if (checked) onConnect(agent);
                  else onDisconnect(agent);
                }}
              />
              <span class="switch-track" />
            </label>
          </div>
        </div>
      </div>

      {drawerOpen && hasDrawer && (
        <div class={styles.agentPathsDetail}>
          {drifted && agent.wired_gateway_url && (
            <div class={styles.pathBullet} title={agent.wired_gateway_url}>
              <span class="tiny-text nowrap status-text warn">旧网关地址</span>
              <code class={`mono ${styles.pathShort}`}>{agent.wired_gateway_url}</code>
              <CopyButton text={agent.wired_gateway_url} label="复制旧地址" iconOnly />
            </div>
          )}
          {agent.launch_hint && (
            <div class={styles.pathBullet} title={agent.launch_hint}>
              <span class="tiny-text nowrap">启动命令</span>
              <code class={`mono ${styles.pathShort}`}>{agent.launch_hint}</code>
              <CopyButton text={agent.launch_hint} label="复制命令" iconOnly />
            </div>
          )}
          {agent.config_paths.map((cp) => (
            <div key={cp} class={styles.pathBullet} title={cp}>
              <span class={styles.pathDot}>•</span>
              <code class={`mono ${styles.pathShort} privacy-sensitive`}>
                {shortenHomePath(cp)}
              </code>
              <CopyButton text={cp} label="复制路径" iconOnly />
            </div>
          ))}
          {yamlManifest && <pre class={`${styles.yamlPre} mono`}>{yamlManifest.yaml}</pre>}
        </div>
      )}
    </div>
  );
}
