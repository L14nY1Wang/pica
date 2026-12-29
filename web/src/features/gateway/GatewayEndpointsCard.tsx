import { CopyButton } from '../../ui/CopyButton';
import { formatHostForUrl } from './gatewayHelpers.ts';
import styles from './gateway.module.css';

export interface GatewayEndpointsCardProps {
  localHost: string;
  lanAddresses: string[];
  effectiveHost: string;
  effectivePort: number;
  lanEnabled: boolean;
  onSelectHost: (host: string) => void;
}

export function GatewayEndpointsCard({
  localHost,
  lanAddresses,
  effectiveHost,
  effectivePort,
  lanEnabled,
  onSelectHost,
}: GatewayEndpointsCardProps) {
  const isLanHostSelected = effectiveHost !== localHost;
  const selectedBaseUrl = `http://${formatHostForUrl(effectiveHost)}:${effectivePort}`;

  const envSnippet = [
    `export OPENAI_BASE_URL=${selectedBaseUrl}/v1`,
    `export ANTHROPIC_BASE_URL=${selectedBaseUrl}`,
    `export GOOGLE_GEMINI_BASE_URL=${selectedBaseUrl}`,
  ].join('\n');

  const protocolEndpoints = [
    {
      id: 'openai',
      title: 'OpenAI Chat / Responses',
      envVar: 'OPENAI_BASE_URL',
      url: `${selectedBaseUrl}/v1`,
      paths: 'POST /v1/chat/completions · /v1/responses · GET /v1/models',
    },
    {
      id: 'anthropic',
      title: 'Anthropic Messages',
      envVar: 'ANTHROPIC_BASE_URL',
      url: selectedBaseUrl,
      paths: 'POST /v1/messages',
    },
    {
      id: 'gemini',
      title: 'Google Gemini',
      envVar: 'GOOGLE_GEMINI_BASE_URL',
      url: selectedBaseUrl,
      paths: 'POST /v1beta/models/{model}:generateContent',
    },
  ];

  return (
    <section class={`card ${styles.gwCard}`}>
      <div class={styles.gwSectionHead}>
        <h2 class="section-title">接入地址</h2>
        <CopyButton text={envSnippet} label="复制环境变量" compact />
      </div>

      <div class={styles.gwHostSwitcher}>
        <div class={styles.gwHostPills} role="radiogroup" aria-label="选择接入地址主机">
          <button
            type="button"
            role="radio"
            aria-checked={!isLanHostSelected}
            class={
              !isLanHostSelected
                ? `${styles.gwHostPill} ${styles.active}`
                : styles.gwHostPill
            }
            onClick={() => onSelectHost(localHost)}
          >
            <span class="status-dot ok" />
            <span>
              本机 · <span class="mono">{localHost}</span>
            </span>
          </button>

          {lanAddresses.map((ip, idx) => {
            const active = effectiveHost === ip;
            return (
              <button
                key={ip}
                type="button"
                role="radio"
                aria-checked={active}
                class={active ? `${styles.gwHostPill} ${styles.active}` : styles.gwHostPill}
                onClick={() => onSelectHost(ip)}
              >
                <span class={lanEnabled ? 'status-dot ok' : 'status-dot muted'} />
                {idx === 0 ? (
                  <span>
                    局域网 · <span class="mono">{ip}</span>
                  </span>
                ) : (
                  <span class="mono">{ip}</span>
                )}
              </button>
            );
          })}
        </div>

        {isLanHostSelected && !lanEnabled && (
          <div class={styles.gwHostNote}>
            <span class="status-dot warn" />
            <span>开启局域网共享并重启后外部可访问</span>
          </div>
        )}
      </div>

      <div class={styles.gwEndpointList}>
        {protocolEndpoints.map((ep) => (
          <div key={ep.id} class={styles.gwEndpointItem}>
            <div class={styles.gwEndpointHead}>
              <span class={styles.gwEndpointTitle}>{ep.title}</span>
              <span class={`${styles.gwEndpointEnv} mono`}>{ep.envVar}</span>
            </div>
            <div class={styles.gwEndpointUrlRow}>
              <code class={`${styles.gwEndpointUrl} mono`}>{ep.url}</code>
              <CopyButton text={ep.url} label="复制" compact />
            </div>
            <div class={`${styles.gwEndpointPaths} mono`}>{ep.paths}</div>
          </div>
        ))}
      </div>
    </section>
  );
}
