import { api, getStoredToken } from './api';
import { buildRestartRedirectUrl } from './utils/index.ts';

const RESTART_INITIAL_DELAY_MS = 250;
const RESTART_POLL_INTERVAL_MS = 300;
const RESTART_TIMEOUT_MS = 15_000;
const RESTART_OLD_PORT_DRAIN_WAIT_MS = 6_000;
const RESTART_NEW_PORT_SETTLE_MS = 500;

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

export interface RestartCallbacks {
  onStatus?: (message: string, kind?: 'ok' | 'danger' | 'info') => void;
}

/**
 * Calls `POST /api/restart`, waits until the replacement process becomes healthy with a new
 * `instance_id` (or until the old port closes before redirecting on port changes), and
 * reloads/redirects the Web Console cleanly.
 */
export async function restartGatewayAndWait({ onStatus }: RestartCallbacks = {}): Promise<void> {
  const res = await api.restart();
  const redirectUrl = buildRestartRedirectUrl(
    window.location.href,
    res.port,
    getStoredToken()
  );

  if (redirectUrl) {
    onStatus?.(`正在重启 Pica，等待旧端口关闭并跳转至端口 ${res.port}…`, 'info');
    await sleep(RESTART_INITIAL_DELAY_MS);
    const drainDeadline = Date.now() + RESTART_OLD_PORT_DRAIN_WAIT_MS;
    while (Date.now() < drainDeadline) {
      try {
        await api.health();
      } catch {
        break;
      }
      await sleep(RESTART_POLL_INTERVAL_MS);
    }
    await sleep(RESTART_NEW_PORT_SETTLE_MS);
    window.location.assign(redirectUrl);
    return;
  }

  onStatus?.('正在重启 Pica，等待服务恢复…', 'info');
  await sleep(RESTART_INITIAL_DELAY_MS);

  const deadline = Date.now() + RESTART_TIMEOUT_MS;
  let sawDisconnect = false;

  while (Date.now() < deadline) {
    try {
      const health = await api.health();
      const hasBothIds = Boolean(res.instance_id) && Boolean(health.instance_id);
      const restarted = hasBothIds
        ? health.instance_id !== res.instance_id
        : sawDisconnect;
      if (health.ok && restarted) {
        onStatus?.('Pica 已重启，正在刷新界面…', 'ok');
        window.location.reload();
        return;
      }
    } catch {
      sawDisconnect = true;
    }
    await sleep(RESTART_POLL_INTERVAL_MS);
  }

  throw new Error('等待 Pica 重启超时，请检查终端日志确认服务状态');
}
