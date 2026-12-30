import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

import { AuthStore, resolveStateDir, scrubSecrets } from './auth-store.mjs';
import { executeHttpPassthrough } from './http-passthrough.mjs';
import { listBridgeModels } from './models-bridge.mjs';
import { OpenCodeAuthAdapter } from './opencode-adapter.mjs';

export const BRIDGE_VERSION = '0.1.2';
export const PROTOCOL_VERSION = 1;

const CLI_VALUE_FLAGS = {
  '--plugin': 'plugin',
  '--id': 'id',
  '--provider': 'provider',
  '--state-dir': 'stateDir',
  '--config': 'config',
};

export function parseBridgeArgs(argv = []) {
  const opts = {
    plugin: '',
    id: '',
    provider: '',
    stateDir: '',
    config: '',
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (!arg.startsWith('--')) continue;

    const eqIdx = arg.indexOf('=');
    const flag = eqIdx >= 0 ? arg.slice(0, eqIdx) : arg;
    const key = Object.hasOwn(CLI_VALUE_FLAGS, flag) ? CLI_VALUE_FLAGS[flag] : null;
    if (!key) {
      throw new Error(`Unknown CLI flag: ${arg}`);
    }
    if (eqIdx >= 0) {
      opts[key] = arg.slice(eqIdx + 1);
    } else {
      if (i + 1 >= argv.length) {
        throw new Error(`Missing value for ${arg}`);
      }
      opts[key] = argv[++i];
    }
  }

  return opts;
}

function loadOptionalBridgeConfig(opts, bridgeRootDir) {
  const explicit = opts.config ? path.resolve(opts.config) : '';
  const fallback = bridgeRootDir ? path.join(bridgeRootDir, 'bridge.json') : '';
  const target = explicit || (fallback && fs.existsSync(fallback) ? fallback : '');
  if (!target) return {};
  if (!fs.existsSync(target)) {
    throw new Error(`Bridge config file not found: ${target}`);
  }
  const raw = JSON.parse(fs.readFileSync(target, 'utf8'));
  return raw && typeof raw === 'object' ? raw : {};
}

export function createBridgeRuntime(rawOptions = {}) {
  const env = rawOptions.env || process.env;
  const cwd = rawOptions.cwd || process.cwd();
  const bridgeRootDir = rawOptions.bridgeRootDir || '';
  const fileCfg = loadOptionalBridgeConfig(rawOptions, bridgeRootDir);

  const pluginId = String(
    rawOptions.id || fileCfg.id || env.PICA_PLUGIN_ID || 'pica-opencode-bridge'
  ).trim();
  const pluginPath = String(rawOptions.plugin || fileCfg.plugin || '').trim();
  const providerOverride = String(rawOptions.provider || fileCfg.provider || '').trim();
  const stateDirInput = String(rawOptions.stateDir || fileCfg.stateDir || '').trim();

  const stateDir = resolveStateDir({
    pluginId,
    stateDir: stateDirInput,
    env,
  });
  const authStore = new AuthStore(stateDir);

  let adapter = null;
  async function ensureAdapter() {
    if (!adapter) {
      adapter = new OpenCodeAuthAdapter({
        pluginPath,
        authStore,
        providerOverride,
        cwd,
      });
    }
    await adapter.init();
    return adapter;
  }

  const scrub = (text) => (adapter ? adapter.scrub(text) : scrubSecrets(text));

  async function handleRequest(req, writeFrame) {
    const id = req?.id ?? null;
    const method = req?.method;
    const params = req?.params ?? {};

    const sendResult = async (result) => {
      await writeFrame({ jsonrpc: '2.0', id, result });
    };
    const sendError = async (code, message, alreadyScrubbed = false) => {
      const safeMessage = alreadyScrubbed ? String(message ?? '') : scrub(message);
      await writeFrame({ jsonrpc: '2.0', id, error: { code, message: safeMessage } });
    };

    if (!req || req.jsonrpc !== '2.0' || typeof method !== 'string') {
      return sendError(-32600, 'Invalid JSON-RPC 2.0 request');
    }

    try {
      const activeAdapter = await ensureAdapter();

      switch (method) {
        case 'plugin.manifest': {
          const authProvider = activeAdapter.getAuthProvider();
          return sendResult({
            id: pluginId,
            name: `OpenCode Bridge (${authProvider})`,
            version: BRIDGE_VERSION,
            protocol_version: PROTOCOL_VERSION,
            providers: activeAdapter.getAdvertisedProviders(),
            supports_quota: false,
            supports_login: activeAdapter.hasAuthMethods(),
            supports_http_fetch: true,
          });
        }

        case 'auth.status':
          return sendResult(await activeAdapter.getAuthStatus());

        case 'auth.login':
          return sendResult(await activeAdapter.performLogin(params || {}));

        case 'models.list':
          return sendResult(await listBridgeModels(activeAdapter, params || {}));

        case 'quota.fetch':
          return sendResult([]);

        case 'http.fetch': {
          const emitHttpChunk = (chunkParams) =>
            writeFrame({
              jsonrpc: '2.0',
              method: 'http.chunk',
              params: chunkParams,
            });
          const result = await executeHttpPassthrough(params, activeAdapter, emitHttpChunk);
          return sendResult(result);
        }

        case 'chat.send':
          return sendError(
            -32601,
            'chat.send is disabled; this bridge advertises supports_http_fetch=true and expects http.fetch'
          );

        default:
          return sendError(-32601, `method not found: ${method}`);
      }
    } catch (err) {
      const rawMsg = err instanceof Error ? err.message : String(err);
      const safeMsg = scrub(rawMsg);
      if (rawOptions.stderr) {
        rawOptions.stderr.write(`[${pluginId}] error in ${method}: ${safeMsg}\n`);
      }
      return sendError(-32000, safeMsg, true);
    }
  }

  return {
    pluginId,
    stateDir,
    authStore,
    ensureAdapter,
    scrub,
    handleRequest,
  };
}

export async function runStdioBridge(argv = [], io = {}) {
  const stdin = io.stdin || process.stdin;
  const stdout = io.stdout || process.stdout;
  const stderr = io.stderr || process.stderr;
  const env = io.env || process.env;
  const bridgeRootDir = io.bridgeRootDir || '';

  const hijackProcessStdout = stdout === process.stdout;
  const origStdoutWrite = hijackProcessStdout ? process.stdout.write : null;
  const rawStdoutWrite = origStdoutWrite
    ? origStdoutWrite.bind(process.stdout)
    : stdout.write.bind(stdout);

  let runtime = null;
  const scrubText = (text) => (runtime ? runtime.scrub(text) : scrubSecrets(text));

  if (hijackProcessStdout) {
    process.stdout.write = (chunk, encoding, callback) => {
      const cb = typeof encoding === 'function' ? encoding : callback;
      const enc = typeof encoding === 'string' ? encoding : 'utf8';
      const raw =
        typeof chunk === 'string'
          ? chunk
          : chunk instanceof Uint8Array
            ? Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength).toString(enc)
            : String(chunk ?? '');
      const safe = scrubText(raw);
      return typeof cb === 'function' ? stderr.write(safe, cb) : stderr.write(safe);
    };
  }

  const writeFrame = async (frame) => {
    const ok = rawStdoutWrite(`${JSON.stringify(frame)}\n`);
    if (
      ok === false &&
      typeof stdout.once === 'function' &&
      !stdout.destroyed &&
      !stdout.writableEnded
    ) {
      await new Promise((resolve) => {
        const off = (ev, fn) => {
          if (typeof stdout.off === 'function') stdout.off(ev, fn);
          else if (typeof stdout.removeListener === 'function') stdout.removeListener(ev, fn);
        };
        const onDone = () => {
          off('drain', onDone);
          off('close', onDone);
          off('error', onDone);
          resolve();
        };
        stdout.once('drain', onDone);
        stdout.once('close', onDone);
        stdout.once('error', onDone);
      });
    }
  };

  try {
    let opts;
    try {
      opts = parseBridgeArgs(argv);
    } catch (err) {
      const msg = scrubSecrets(err instanceof Error ? err.message : String(err));
      stderr.write(`[pica-opencode-bridge] argument error: ${msg}\n`);
      process.exitCode = 2;
      return;
    }

    try {
      runtime = createBridgeRuntime({
        ...opts,
        env,
        stderr,
        bridgeRootDir,
      });
    } catch (err) {
      const msg = scrubSecrets(err instanceof Error ? err.message : String(err));
      stderr.write(`[pica-opencode-bridge] startup error: ${msg}\n`);
      process.exitCode = 1;
      return;
    }

    const rl = readline.createInterface({ input: stdin, crlfDelay: Infinity });
    const pending = new Set();

    rl.on('line', (line) => {
      const trimmed = line.trim();
      if (!trimmed) return;
      let req;
      try {
        req = JSON.parse(trimmed);
      } catch (err) {
        const errTask = Promise.resolve(
          writeFrame({
            jsonrpc: '2.0',
            id: null,
            error: { code: -32700, message: `parse error: ${err.message}` },
          })
        )
          .catch((writeErr) => {
            const msg = scrubText(writeErr instanceof Error ? writeErr.message : String(writeErr));
            stderr.write(`[pica-opencode-bridge] write error: ${msg}\n`);
          })
          .finally(() => {
            pending.delete(errTask);
          });
        pending.add(errTask);
        return;
      }

      const task = runtime
        .handleRequest(req, writeFrame)
        .catch((err) => {
          const msg = scrubText(err instanceof Error ? err.message : String(err));
          stderr.write(`[pica-opencode-bridge] unhandled request error: ${msg}\n`);
        })
        .finally(() => {
          pending.delete(task);
        });
      pending.add(task);
    });

    await new Promise((resolve) => {
      rl.once('close', () => resolve());
    });
    if (pending.size > 0) {
      await Promise.allSettled(Array.from(pending));
    }
  } finally {
    if (origStdoutWrite) {
      process.stdout.write = origStdoutWrite;
    }
  }
}
