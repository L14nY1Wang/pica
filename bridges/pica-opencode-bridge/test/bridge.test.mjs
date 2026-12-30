import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { EventEmitter } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { PassThrough } from 'node:stream';
import { afterEach, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  AuthStore,
  resolveStateDir,
  sanitizePluginId,
  scrubSecrets,
} from '../src/auth-store.mjs';
import { createBridgeRuntime, parseBridgeArgs, runStdioBridge } from '../src/bridge.mjs';
import { MAX_BODY_CHUNK_BYTES, mergeBaseUrl } from '../src/http-passthrough.mjs';
import { validateLocalPluginPath } from '../src/opencode-adapter.mjs';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const BRIDGE_BIN = path.resolve(__dirname, '../bin/pica-opencode-bridge.mjs');

const tempDirs = [];
function makeTempDir(prefix = 'pica-bridge-test-') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

function writePluginFixture(dir, filename, code) {
  const fp = path.join(dir, filename);
  fs.writeFileSync(fp, code, 'utf8');
  return fp;
}

async function startTestServer(handler) {
  const server = http.createServer(handler);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const addr = server.address();
  const url = `http://127.0.0.1:${addr.port}`;
  return {
    url,
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

function callRuntime(runtime, method, params = null, id = 1) {
  const frames = [];
  return runtime
    .handleRequest({ jsonrpc: '2.0', id, method, params }, (frame) => frames.push(frame))
    .then(() => ({
      frames,
      chunks: frames.filter((f) => f.method === 'http.chunk').map((f) => f.params),
      response: frames.find((f) => f.id === id),
    }));
}

describe('pica-opencode-bridge', () => {
  it('enforces state-dir precedence, 0700/0600 permissions, multi-provider isolation, and never touches ~/.config/opencode', async () => {
    const root = makeTempDir();
    const fakeHome = path.join(root, 'home');
    const picaHome = path.join(root, 'pica-home');
    const xdgHome = path.join(root, 'xdg-home');
    const explicitDir = path.join(root, 'explicit-state');
    fs.mkdirSync(fakeHome, { recursive: true });

    assert.equal(
      resolveStateDir({ pluginId: 'demo', stateDir: explicitDir, env: { PICA_HOME: picaHome }, homeDir: fakeHome }),
      explicitDir
    );
    assert.equal(
      resolveStateDir({ pluginId: 'demo', env: { PICA_HOME: picaHome, XDG_CONFIG_HOME: xdgHome }, homeDir: fakeHome }),
      path.join(picaHome, 'plugins', 'demo')
    );
    assert.equal(
      resolveStateDir({ pluginId: 'demo', env: { PICA_HOME: '', XDG_CONFIG_HOME: xdgHome }, homeDir: fakeHome }),
      path.join(xdgHome, 'pica-plugins', 'demo')
    );
    assert.equal(
      resolveStateDir({ pluginId: 'demo', env: {}, homeDir: fakeHome }),
      path.join(fakeHome, '.config', 'pica-plugins', 'demo')
    );

    const storeDir = resolveStateDir({ pluginId: 'iso-test', env: { PICA_HOME: picaHome }, homeDir: fakeHome });
    const store = new AuthStore(storeDir);
    store.setAuth('provider-a', { type: 'api', key: 'sk-alpha-123456789' });
    store.setAuth('provider-b', { type: 'oauth', access: 'tok-beta-987654321', refresh: 'ref-b', expires: 9999999 });

    const dirMode = fs.statSync(storeDir).mode & 0o777;
    const fileMode = fs.statSync(store.authFile).mode & 0o777;
    assert.equal(dirMode, 0o700);
    assert.equal(fileMode, 0o600);

    assert.equal(store.getAuth('provider-a').key, 'sk-alpha-123456789');
    assert.equal(store.getAuth('provider-b').access, 'tok-beta-987654321');
    assert.equal(fs.existsSync(path.join(fakeHome, '.config', 'opencode')), false);
  });

  it('rejects remote URLs, npm specifiers, relative traversal, missing files, and non-auth plugins cleanly', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');

    const badPaths = [
      'https://evil.example/plugin.mjs',
      'http://evil.example/plugin.mjs',
      'npm:@evil/opencode-plugin',
      'file:///tmp/plugin.mjs',
      '../outside/plugin.mjs',
      path.join(root, 'does-not-exist.mjs'),
    ];

    for (const plugin of badPaths) {
      const runtime = createBridgeRuntime({ plugin, id: 'bad-path', stateDir });
      const { response } = await callRuntime(runtime, 'plugin.manifest');
      assert.ok(response.error, `expected error for plugin=${plugin}`);
      assert.equal(response.error.code, -32000);
    }

    const noAuthPlugin = writePluginFixture(
      root,
      'no-auth.mjs',
      `export default async function() { return { tool: { ping: () => 'pong' } }; }`
    );
    const runtime = createBridgeRuntime({ plugin: noAuthPlugin, id: 'no-auth', stateDir });
    const { response } = await callRuntime(runtime, 'plugin.manifest');
    assert.ok(response.error);
    assert.match(response.error.message, /auth/i);
  });

  it('supports API-key login, secret masking in auth.status, models.list, and ignores unsupported OpenCode hooks', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');
    const rawSecret = 'sk-test-secret-value-987654321';

    const pluginFile = writePluginFixture(
      root,
      'api-plugin.mjs',
      `export default async function() {
        return {
          tui: { unsupported: true },
          tool: { unsupported: true },
          auth: {
            provider: 'acme-ai',
            methods: [{ type: 'api', label: 'Acme API Key' }],
            async loader(getAuth, provider) {
              const auth = await getAuth();
              provider.models['acme-fast'] = {
                id: 'acme-fast',
                name: 'Acme Fast',
                limit: { context: 128000, output: 8192 },
                modalities: { input: ['text', 'image'], output: ['text'] },
                reasoning: true,
              };
              return {
                apiKey: auth?.key || '',
                baseURL: 'https://api.acme.example/v1',
              };
            },
          },
        };
      }`
    );

    const runtime = createBridgeRuntime({ plugin: pluginFile, id: 'acme', stateDir });

    const manifestRes = await callRuntime(runtime, 'plugin.manifest');
    assert.equal(manifestRes.response.result.supports_http_fetch, true);
    assert.equal(manifestRes.response.result.supports_login, true);
    assert.deepEqual(manifestRes.response.result.providers, ['acme-ai']);

    const unauth = await callRuntime(runtime, 'auth.status');
    assert.equal(unauth.response.result.authenticated, false);

    const promptLogin = await callRuntime(runtime, 'auth.login', {});
    assert.equal(promptLogin.response.result.authenticated, false);
    assert.match(promptLogin.response.result.details, /api_key/i);

    const okLogin = await callRuntime(runtime, 'auth.login', { api_key: rawSecret });
    assert.equal(okLogin.response.result.authenticated, true);
    assert.equal(JSON.stringify(okLogin.response.result).includes(rawSecret), false);

    const status = await callRuntime(runtime, 'auth.status');
    assert.equal(status.response.result.authenticated, true);
    assert.equal(JSON.stringify(status.response.result).includes(rawSecret), false);
    assert.match(status.response.result.account_label, /sk-t\.\.\.4321/);

    const models = await callRuntime(runtime, 'models.list');
    assert.equal(models.response.result.length, 1);
    assert.deepEqual(models.response.result[0], {
      id: 'acme-fast',
      display_name: 'Acme Fast',
      context_window: 128000,
      max_output_tokens: 8192,
      supports_vision: true,
      supports_reasoning: true,
    });
  });

  it('supports OAuth code two-step flow and OAuth auto flow without blocking', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');

    const pluginFile = writePluginFixture(
      root,
      'oauth-plugin.mjs',
      `export default async function() {
        let issuedVerifier = 'pkce-verifier-xyz';
        return {
          auth: {
            provider: 'oauth-pro',
            methods: [
              {
                type: 'oauth',
                label: 'OAuth Code Flow',
                async authorize() {
                  return {
                    url: 'https://auth.example/authorize?state=1',
                    instructions: 'Paste code from browser',
                    method: 'code',
                    async callback(code) {
                      if (code !== 'good-code') return { type: 'failed', error: 'bad code' };
                      return {
                        type: 'success',
                        access: 'access-secret-' + issuedVerifier,
                        refresh: 'refresh-secret-token',
                        expires: 1893456000000,
                        accountId: 'acct_42',
                      };
                    },
                  };
                },
              },
              {
                type: 'oauth',
                label: 'OAuth Auto Flow',
                async authorize() {
                  return {
                    url: 'https://auth.example/device',
                    instructions: 'Confirm in browser',
                    method: 'auto',
                    async callback() {
                      return {
                        type: 'success',
                        access: 'auto-access-token-123456',
                        refresh: 'auto-refresh-token-654321',
                        expires: 1893456000000,
                      };
                    },
                  };
                },
              },
            ],
            async loader() { return {}; },
          },
        };
      }`
    );

    const runtime = createBridgeRuntime({ plugin: pluginFile, id: 'oauth-test', stateDir });

    // Step 1: OAuth code without code returns instructions immediately
    const step1 = await callRuntime(runtime, 'auth.login', { method_index: 0 });
    assert.equal(step1.response.result.authenticated, false);
    assert.match(step1.response.result.details, /https:\/\/auth\.example\/authorize/);

    // Step 2: OAuth code with code persists tokens
    const step2 = await callRuntime(runtime, 'auth.login', { method_index: 0, code: 'good-code' });
    assert.equal(step2.response.result.authenticated, true);
    assert.equal(step2.response.result.account_label, 'oauth-pro:acct_42');
    assert.equal(JSON.stringify(step2.response.result).includes('access-secret-'), false);

    // OAuth auto: start_only returns pending, full call persists
    const autoPending = await callRuntime(runtime, 'auth.login', { method_index: 1, start_only: true });
    assert.equal(autoPending.response.result.authenticated, false);
    assert.match(autoPending.response.result.details, /https:\/\/auth\.example\/device/);

    const autoDone = await callRuntime(runtime, 'auth.login', { method_index: 1 });
    assert.equal(autoDone.response.result.authenticated, true);
    assert.equal(JSON.stringify(autoDone.response.result).includes('auto-access-token-123456'), false);
  });

  it('merges baseURL and request URL without duplicating /v1 or /v1beta prefixes and honors versionless AI SDK baseURLs', () => {
    assert.equal(
      mergeBaseUrl('https://api.example.com/custom/v1', 'https://plugin.local/v1/chat/completions?stream=true').toString(),
      'https://api.example.com/custom/v1/chat/completions?stream=true'
    );
    assert.equal(
      mergeBaseUrl('https://generativelanguage.googleapis.com/v1beta', 'https://plugin.local/v1beta/models/gemini-2.5:generateContent?alt=sse').toString(),
      'https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5:generateContent?alt=sse'
    );
    assert.equal(
      mergeBaseUrl('https://chatgpt.com/backend-api', 'https://plugin.local/v1/responses').toString(),
      'https://chatgpt.com/backend-api/responses'
    );
    assert.equal(
      mergeBaseUrl('https://api.githubcopilot.com', 'https://plugin.local/v1/chat/completions').toString(),
      'https://api.githubcopilot.com/chat/completions'
    );
    assert.equal(
      mergeBaseUrl('https://api.example.com/proxy', 'https://plugin.local/v1/custom/endpoint').toString(),
      'https://api.example.com/proxy/v1/custom/endpoint'
    );
  });

  it('streams http.fetch with custom fetch, chunked >64KiB slicing, SSRF checks, redirect=manual, and secret scrubbing', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');
    const apiKeySecret = 'sk-live-secret-token-abcdef123456';
    const largeText = 'A'.repeat(MAX_BODY_CHUNK_BYTES * 2 + 1234);

    let receivedPath = '';
    let receivedAuth = '';
    let receivedCustomHeader = '';
    const upstream = await startTestServer((req, res) => {
      receivedPath = req.url || '';
      receivedAuth = String(req.headers.authorization || '');
      receivedCustomHeader = String(req.headers['x-signed-by'] || '');

      if (req.url?.startsWith('/v1/redirect')) {
        res.writeHead(302, { Location: 'http://127.0.0.1:9/leak-target' });
        res.end();
        return;
      }

      if (req.url?.startsWith('/v1/ratelimited')) {
        res.writeHead(429, {
          'content-type': 'application/json',
          'retry-after': '12',
        });
        res.end(JSON.stringify({ error: { message: 'too many requests' } }));
        return;
      }

      if (req.url?.startsWith('/v1/large')) {
        res.writeHead(200, { 'content-type': 'application/octet-stream' });
        res.end(Buffer.from(largeText, 'utf8'));
        return;
      }

      res.writeHead(200, {
        'content-type': 'text/event-stream',
        'x-ratelimit-remaining-requests': '42',
      });
      res.write('data: {"chunk":1}\n\n');
      res.end('data: [DONE]\n\n');
    });

    try {
      // 1. Custom fetch + /v1 deduplication + SSE + >64KiB slicing
      const pluginFile = writePluginFixture(
        root,
        'http-plugin.mjs',
        `export default async function() {
          return {
            auth: {
              provider: 'signed-pro',
              methods: [{ type: 'api', label: 'Key' }],
              async loader(getAuth) {
                const auth = await getAuth();
                return {
                  apiKey: auth?.key,
                  baseURL: ${JSON.stringify(`${upstream.url}/v1`)},
                  async fetch(url, init) {
                    const h = new Headers(init.headers);
                    h.set('x-signed-by', 'opencode-loader');
                    return globalThis.fetch(url, { ...init, headers: h });
                  },
                };
              },
            },
          };
        }`
      );

      const runtime = createBridgeRuntime({ plugin: pluginFile, id: 'http-ok', stateDir });
      await callRuntime(runtime, 'auth.login', { api_key: apiKeySecret });

      const sseRes = await callRuntime(runtime, 'http.fetch', {
        provider_id: 'signed-pro',
        model: 'm1',
        method: 'POST',
        url: 'https://plugin.local/v1/chat/completions?foo=bar',
        headers: { 'content-type': 'application/json' },
        body_base64: Buffer.from('{"hello":"world"}').toString('base64'),
        stream: true,
      });

      assert.equal(receivedPath, '/v1/chat/completions?foo=bar');
      assert.equal(receivedAuth, `Bearer ${apiKeySecret}`);
      assert.equal(receivedCustomHeader, 'opencode-loader');
      assert.equal(sseRes.response.result.ok, true);
      assert.equal(sseRes.chunks[0].type, 'head');
      assert.equal(sseRes.chunks[0].status, 200);
      assert.equal(sseRes.chunks[0].headers['x-ratelimit-remaining-requests'], '42');
      assert.equal(sseRes.chunks.at(-1).type, 'end');
      const decodedSse = Buffer.concat(
        sseRes.chunks.filter((c) => c.type === 'body_chunk').map((c) => Buffer.from(c.data_base64, 'base64'))
      ).toString('utf8');
      assert.equal(decodedSse, 'data: {"chunk":1}\n\ndata: [DONE]\n\n');

      // Large body (>64KiB) must be sliced into <= 64 KiB chunks
      const largeRes = await callRuntime(runtime, 'http.fetch', {
        provider_id: 'signed-pro',
        model: 'm1',
        method: 'GET',
        url: 'https://plugin.local/v1/large',
        headers: {},
        body_base64: '',
        stream: false,
      });
      const bodyChunks = largeRes.chunks.filter((c) => c.type === 'body_chunk');
      assert.ok(bodyChunks.length >= 3);
      for (const chunk of bodyChunks) {
        const rawLen = Buffer.from(chunk.data_base64, 'base64').length;
        assert.ok(rawLen > 0 && rawLen <= MAX_BODY_CHUNK_BYTES);
      }
      const reassembled = Buffer.concat(
        bodyChunks.map((c) => Buffer.from(c.data_base64, 'base64'))
      ).toString('utf8');
      assert.equal(reassembled, largeText);

      // SSRF scheme check
      const ssrfRes = await callRuntime(runtime, 'http.fetch', {
        provider_id: 'signed-pro',
        model: 'm1',
        method: 'GET',
        url: 'file:///etc/passwd',
        headers: {},
        body_base64: '',
      });
      assert.equal(ssrfRes.response.result.ok, false);
      assert.equal(ssrfRes.chunks[0].type, 'error');
      assert.equal(ssrfRes.chunks[0].status_code, 400);

      // 2. globalThis.fetch fallback uses redirect: 'manual' and scrubs caught errors
      const stderrChunks = [];
      const fallbackPlugin = writePluginFixture(
        root,
        'fallback-plugin.mjs',
        `export default async function() {
          return {
            auth: {
              provider: 'fallback-pro',
              methods: [{ type: 'api', label: 'Key' }],
              async loader(getAuth) {
                const auth = await getAuth();
                return {
                  apiKey: auth?.key,
                  baseURL: ${JSON.stringify(`${upstream.url}/v1`)},
                };
              },
            },
          };
        }`
      );
      const fallbackRuntime = createBridgeRuntime({
        plugin: fallbackPlugin,
        id: 'fallback',
        stateDir,
        stderr: { write: (s) => stderrChunks.push(s) },
      });
      await callRuntime(fallbackRuntime, 'auth.login', { api_key: apiKeySecret });
      const redirectRes = await callRuntime(fallbackRuntime, 'http.fetch', {
        provider_id: 'fallback-pro',
        model: 'm1',
        method: 'GET',
        url: 'https://plugin.local/v1/redirect',
        headers: {},
        body_base64: '',
      });
      assert.equal(redirectRes.chunks[0].type, 'head');
      assert.equal(redirectRes.chunks[0].status, 302);

      // 2b. Non-2xx upstream status (e.g. 429) streams head + body_chunk + end cleanly for pica failover
      const rlRes = await callRuntime(fallbackRuntime, 'http.fetch', {
        provider_id: 'fallback-pro',
        model: 'm1',
        method: 'POST',
        url: 'https://plugin.local/v1/ratelimited',
        headers: { 'content-type': 'application/json' },
        body_base64: Buffer.from('{}').toString('base64'),
      });
      assert.equal(rlRes.response.result.ok, true);
      assert.equal(rlRes.chunks[0].type, 'head');
      assert.equal(rlRes.chunks[0].status, 429);
      assert.equal(rlRes.chunks[0].headers['retry-after'], '12');
      assert.equal(rlRes.chunks.at(-1).type, 'end');

      // 3. Missing baseURL + plugin.local fails closed with 400
      const noBasePlugin = writePluginFixture(
        root,
        'nobase-plugin.mjs',
        `export default async function() {
          return {
            auth: {
              provider: 'nobase',
              methods: [{ type: 'api', label: 'Key' }],
              async loader() { return { apiKey: 'sk-only' }; },
            },
          };
        }`
      );
      const noBaseRuntime = createBridgeRuntime({ plugin: noBasePlugin, id: 'nobase', stateDir });
      const noBaseRes = await callRuntime(noBaseRuntime, 'http.fetch', {
        provider_id: 'nobase',
        model: 'm1',
        method: 'POST',
        url: 'https://plugin.local/v1/chat/completions',
        headers: {},
        body_base64: '',
      });
      assert.equal(noBaseRes.response.result.ok, false);
      assert.equal(noBaseRes.chunks[0].type, 'error');
      assert.equal(noBaseRes.chunks[0].status_code, 400);

      // 4. Secret scrubbing in caught fetch errors
      const leakingPlugin = writePluginFixture(
        root,
        'leak-err-plugin.mjs',
        `export default async function() {
          return {
            auth: {
              provider: 'leak-test',
              methods: [{ type: 'api', label: 'Key' }],
              async loader(getAuth) {
                const auth = await getAuth();
                return {
                  apiKey: auth?.key,
                  baseURL: 'https://api.example.com/v1',
                  async fetch() {
                    throw new Error('upstream failed with Bearer ' + auth.key + ' at https://x?api_key=leak999');
                  },
                };
              },
            },
          };
        }`
      );
      const leakRuntime = createBridgeRuntime({ plugin: leakingPlugin, id: 'leak', stateDir });
      await callRuntime(leakRuntime, 'auth.login', { api_key: apiKeySecret });
      const leakRes = await callRuntime(leakRuntime, 'http.fetch', {
        provider_id: 'leak-test',
        model: 'm1',
        method: 'POST',
        url: 'https://plugin.local/v1/chat/completions',
        headers: {},
        body_base64: '',
      });
      assert.equal(leakRes.chunks[0].type, 'error');
      assert.equal(leakRes.chunks[0].message.includes(apiKeySecret), false);
      assert.equal(leakRes.chunks[0].message.includes('leak999'), false);
      assert.match(leakRes.chunks[0].message, /\[REDACTED\]/);
    } finally {
      await upstream.close();
    }
  });

  it('runs end-to-end as an NDJSON stdio subprocess using $PICA_HOME isolation', async () => {
    const root = makeTempDir();
    const picaHome = path.join(root, 'pica-home');
    const fakeHome = path.join(root, 'home');
    fs.mkdirSync(fakeHome, { recursive: true });

    const upstream = await startTestServer((req, res) => {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ id: 'resp_1', url: req.url }));
    });

    try {
      const pluginFile = writePluginFixture(
        root,
        'stdio-plugin.mjs',
        `export default async function() {
          return {
            auth: {
              provider: 'stdio-pro',
              methods: [{ type: 'api', label: 'Key' }],
              async loader(getAuth) {
                const auth = await getAuth();
                return {
                  apiKey: auth?.key,
                  baseURL: ${JSON.stringify(`${upstream.url}/v1`)},
                };
              },
            },
          };
        }`
      );

      const child = spawn(
        process.execPath,
        [BRIDGE_BIN, '--plugin', pluginFile, '--id', 'stdio-bridge'],
        {
          env: {
            PATH: process.env.PATH || '',
            HOME: fakeHome,
            PICA_HOME: picaHome,
          },
          stdio: ['pipe', 'pipe', 'pipe'],
        }
      );

      let stdout = '';
      let stderr = '';
      child.stdout.on('data', (d) => {
        stdout += d.toString('utf8');
      });
      child.stderr.on('data', (d) => {
        stderr += d.toString('utf8');
      });

      const requests = [
        { jsonrpc: '2.0', id: 1, method: 'plugin.manifest', params: null },
        { jsonrpc: '2.0', id: 2, method: 'auth.login', params: { api_key: 'sk-stdio-secret-123456' } },
        { jsonrpc: '2.0', id: 3, method: 'http.fetch', params: {
          provider_id: 'stdio-pro',
          model: 'm1',
          method: 'POST',
          url: 'https://plugin.local/v1/chat/completions',
          headers: {},
          body_base64: Buffer.from('{}').toString('base64'),
          stream: false,
        } },
      ];

      for (const req of requests) {
        child.stdin.write(`${JSON.stringify(req)}\n`);
      }
      child.stdin.end();

      const exitCode = await new Promise((resolve) => child.on('close', resolve));
      assert.equal(exitCode, 0, `stderr was: ${stderr}`);
      assert.equal(stderr.includes('sk-stdio-secret-123456'), false);

      const frames = stdout
        .trim()
        .split('\n')
        .map((line) => JSON.parse(line));

      const manifestResp = frames.find((f) => f.id === 1);
      assert.equal(manifestResp.result.id, 'stdio-bridge');
      assert.equal(manifestResp.result.supports_http_fetch, true);

      const loginResp = frames.find((f) => f.id === 2);
      assert.equal(loginResp.result.authenticated, true);

      const chunks = frames.filter((f) => f.method === 'http.chunk').map((f) => f.params);
      assert.equal(chunks[0].type, 'head');
      assert.equal(chunks[0].status, 200);
      assert.equal(chunks.at(-1).type, 'end');
      const bodyJson = JSON.parse(
        Buffer.from(chunks.find((c) => c.type === 'body_chunk').data_base64, 'base64').toString('utf8')
      );
      assert.equal(bodyJson.url, '/v1/chat/completions');

      const expectedAuthFile = path.join(picaHome, 'plugins', 'stdio-bridge', 'opencode-auth.json');
      assert.equal(fs.existsSync(expectedAuthFile), true);
      assert.equal(fs.statSync(expectedAuthFile).mode & 0o777, 0o600);
      assert.equal(fs.existsSync(path.join(fakeHome, '.config', 'opencode')), false);
    } finally {
      await upstream.close();
    }
  });

  it('rejects symlinked --plugin paths to prevent symlink traversal outside intended plugin files', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');
    const targetPlugin = writePluginFixture(
      root,
      'real-target.mjs',
      `export default async function() {
        return {
          auth: {
            provider: 'sym-target',
            methods: [{ type: 'api', label: 'Key' }],
            async loader() { return {}; },
          },
        };
      }`
    );
    const symlinkPlugin = path.join(root, 'symlink-plugin.mjs');
    fs.symlinkSync(targetPlugin, symlinkPlugin);

    const runtime = createBridgeRuntime({ plugin: symlinkPlugin, id: 'sym-test', stateDir });
    const { response } = await callRuntime(runtime, 'plugin.manifest');
    assert.ok(response.error, 'expected symlinked --plugin path to be rejected');
    assert.equal(response.error.code, -32000);
    assert.match(response.error.message, /symlink/i);
  });

  it('deduplicates concurrent startup init() calls so the plugin factory runs only once', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');
    const countFile = path.join(root, 'init-count.txt');
    const pluginFile = writePluginFixture(
      root,
      'slow-init-plugin.mjs',
      `import fs from 'node:fs';
      let calls = 0;
      export default async function() {
        calls += 1;
        fs.writeFileSync(${JSON.stringify(countFile)}, String(calls), 'utf8');
        await new Promise((r) => setTimeout(r, 30));
        return {
          auth: {
            provider: 'single-init-' + calls,
            methods: [{ type: 'api', label: 'Key' }],
            async loader() { return {}; },
          },
        };
      }`
    );

    const runtime = createBridgeRuntime({ plugin: pluginFile, id: 'single-init', stateDir });
    const [manifestRes, statusRes] = await Promise.all([
      callRuntime(runtime, 'plugin.manifest', null, 1),
      callRuntime(runtime, 'auth.status', null, 2),
    ]);

    assert.equal(manifestRes.response.result.providers[0], 'single-init-1');
    assert.match(statusRes.response.result.details, /single-init-1/);
    assert.equal(fs.readFileSync(countFile, 'utf8'), '1');
  });

  it('passes UTF-8 string body for JSON and plain object headers for spread compatibility, preserving Buffer for binary', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');

    let lastSeen = null;
    const upstream = await startTestServer((req, res) => {
      const chunks = [];
      req.on('data', (c) => chunks.push(c));
      req.on('end', () => {
        lastSeen = {
          headers: { ...req.headers },
          body: Buffer.concat(chunks).toString('utf8'),
        };
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ ok: true }));
      });
    });

    try {
      const pluginFile = writePluginFixture(
        root,
        'spread-headers-body.mjs',
        `export default async function() {
          return {
            auth: {
              provider: 'copilot-like',
              methods: [{ type: 'api', label: 'Key' }],
              async loader() {
                return {
                  baseURL: ${JSON.stringify(upstream.url)},
                  async fetch(url, init) {
                    const bodyWasString = typeof init.body === 'string';
                    const bodyWasBuffer = Buffer.isBuffer(init.body);
                    // Object spread like opencode-copilot-auth must preserve content-type & custom headers
                    const headers = {
                      ...init.headers,
                      'x-body-type': bodyWasString ? 'string' : bodyWasBuffer ? 'buffer' : typeof init.body,
                    };
                    let body = init.body;
                    if (bodyWasString) {
                      const parsed = JSON.parse(body);
                      parsed.transformed = true;
                      body = JSON.stringify(parsed);
                    }
                    return globalThis.fetch(url, { ...init, headers, body });
                  },
                };
              },
            },
          };
        }`
      );

      const rt = createBridgeRuntime({ plugin: pluginFile, id: 'spread-test', stateDir });

      // JSON request: body must be UTF-8 string and object-spread headers must keep content-type & x-custom
      const jsonRes = await callRuntime(rt, 'http.fetch', {
        provider_id: 'copilot-like',
        model: 'gpt-4o',
        method: 'POST',
        url: 'https://plugin.local/v1/chat/completions',
        headers: { 'Content-Type': 'application/json', 'Accept': 'application/json', 'X-Custom': 'kept' },
        body_base64: Buffer.from(JSON.stringify({ hello: 'world' })).toString('base64'),
      });
      assert.equal(jsonRes.response.result.ok, true);
      assert.equal(lastSeen.headers['x-body-type'], 'string');
      assert.equal(lastSeen.headers['content-type'], 'application/json');
      assert.equal(lastSeen.headers['x-custom'], 'kept');
      assert.deepEqual(JSON.parse(lastSeen.body), { hello: 'world', transformed: true });

      // Binary octet-stream request: body remains Buffer
      const binRes = await callRuntime(rt, 'http.fetch', {
        provider_id: 'copilot-like',
        model: 'gpt-4o',
        method: 'POST',
        url: 'https://plugin.local/v1/chat/completions',
        headers: { 'content-type': 'application/octet-stream' },
        body_base64: Buffer.from([0x00, 0x01, 0xff]).toString('base64'),
      });
      assert.equal(binRes.response.result.ok, true);
      assert.equal(lastSeen.headers['x-body-type'], 'buffer');
    } finally {
      await upstream.close();
    }
  });

  it('auto-selects API key method when --api-key is passed, falls back to stored API key when loader returns {}, and handles unauthenticated loader crashes cleanly', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');

    const capturedHeaders = [];
    const upstream = await startTestServer((req, res) => {
      capturedHeaders.push({ url: req.url, headers: { ...req.headers } });
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: true }));
    });

    try {
      // Plugin mimics real opencode-anthropic-auth / opencode-openai-codex-auth / opencode-gemini-auth:
      // - OAuth is method[0], API key is method[1]
      // - loader dereferences `auth.type` directly (crashes if unauthenticated)
      // - loader returns `{}` for `auth.type === 'api'`
      const mkPlugin = (filename, providerName) =>
        writePluginFixture(
          root,
          filename,
          `export async function ${providerName}AuthPlugin() {
            return {
              auth: {
                provider: ${JSON.stringify(providerName)},
                methods: [
                  {
                    type: 'oauth',
                    label: 'OAuth Login',
                    async authorize() {
                      return { url: 'https://auth.example/oauth', instructions: 'code', method: 'code', async callback() { return { type: 'failed' }; } };
                    },
                  },
                  { type: 'api', label: 'Manual API Key' },
                ],
                async loader(getAuth) {
                  const auth = await getAuth();
                  if (auth.type === 'oauth') {
                    return { apiKey: '', async fetch(u, i) { return globalThis.fetch(u, i); } };
                  }
                  return {};
                },
              },
            };
          }`
        );

      // 1. Anthropic: unauth models.list -> [], unauth http.fetch -> 401, --api-key auto-picks index 1, injects x-api-key
      const anthPlugin = mkPlugin('anth-real.mjs', 'anthropic');
      const anthRt = createBridgeRuntime({ plugin: anthPlugin, id: 'anth-real', stateDir: path.join(stateDir, 'anth') });

      const unauthStatus = await callRuntime(anthRt, 'auth.status');
      assert.equal(unauthStatus.response.result.authenticated, false);
      assert.match(unauthStatus.response.result.details, /\[0\] OAuth Login \(oauth\)/);
      assert.match(unauthStatus.response.result.details, /\[1\] Manual API Key \(api\)/);

      const unauthModels = await callRuntime(anthRt, 'models.list');
      assert.deepEqual(unauthModels.response.result, []);

      const unauthFetch = await callRuntime(anthRt, 'http.fetch', {
        provider_id: 'anthropic',
        model: 'claude-sonnet-4-5',
        method: 'POST',
        url: `${upstream.url}/v1/messages`,
        headers: { 'content-type': 'application/json', 'anthropic-version': '2023-06-01' },
        body_base64: Buffer.from('{}').toString('base64'),
      });
      assert.equal(unauthFetch.response.result.ok, false);
      assert.equal(unauthFetch.chunks[0].status_code, 401);

      // Omit method_index with api_key -> automatically selects index 1 (type: 'api')
      const anthLogin = await callRuntime(anthRt, 'auth.login', { api_key: 'sk-ant-fallback-123456' });
      assert.equal(anthLogin.response.result.authenticated, true);

      capturedHeaders.length = 0;
      const anthFetch = await callRuntime(anthRt, 'http.fetch', {
        provider_id: 'anthropic',
        model: 'claude-sonnet-4-5',
        method: 'POST',
        url: `${upstream.url}/v1/messages`,
        headers: { 'content-type': 'application/json', 'anthropic-version': '2023-06-01' },
        body_base64: Buffer.from('{}').toString('base64'),
      });
      assert.equal(anthFetch.response.result.ok, true);
      assert.equal(capturedHeaders[0].headers['x-api-key'], 'sk-ant-fallback-123456');
      assert.equal(capturedHeaders[0].headers.authorization, undefined);

      // 2. Google/Gemini: fallback injects x-goog-api-key
      const gemPlugin = mkPlugin('gem-real.mjs', 'google');
      const gemRt = createBridgeRuntime({ plugin: gemPlugin, id: 'gem-real', stateDir: path.join(stateDir, 'gem') });
      await callRuntime(gemRt, 'auth.login', { api_key: 'AIzaFallbackKey1234567890' });
      capturedHeaders.length = 0;
      const gemFetch = await callRuntime(gemRt, 'http.fetch', {
        provider_id: 'google',
        model: 'gemini-2.5-pro',
        method: 'POST',
        url: `${upstream.url}/v1beta/models/gemini-2.5-pro:generateContent`,
        headers: { 'content-type': 'application/json' },
        body_base64: Buffer.from('{}').toString('base64'),
      });
      assert.equal(gemFetch.response.result.ok, true);
      assert.equal(capturedHeaders[0].headers['x-goog-api-key'], 'AIzaFallbackKey1234567890');

      // 3. OpenAI: fallback injects Authorization: Bearer
      const oaiPlugin = mkPlugin('oai-real.mjs', 'openai');
      const oaiRt = createBridgeRuntime({ plugin: oaiPlugin, id: 'oai-real', stateDir: path.join(stateDir, 'oai') });
      await callRuntime(oaiRt, 'auth.login', { api_key: 'sk-openai-fallback-123456' });
      capturedHeaders.length = 0;
      const oaiFetch = await callRuntime(oaiRt, 'http.fetch', {
        provider_id: 'openai',
        model: 'gpt-5',
        method: 'POST',
        url: `${upstream.url}/v1/responses`,
        headers: { 'content-type': 'application/json' },
        body_base64: Buffer.from('{}').toString('base64'),
      });
      assert.equal(oaiFetch.response.result.ok, true);
      assert.equal(capturedHeaders[0].headers.authorization, 'Bearer sk-openai-fallback-123456');
    } finally {
      await upstream.close();
    }
  });

  it('rejects OpenCode v2 Plugin.define exports cleanly and prioritizes *Plugin named factories over helper exports', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');

    // OpenCode v2 plugin with an alphabetical helper export that throws if called with ctx
    const v2Plugin = writePluginFixture(
      root,
      'v2-plugin.mjs',
      `export function aNormalizeUrl(value) { return value.trim(); }
      export default { id: 'v2-gitlab', async setup() {} };`
    );
    const v2Rt = createBridgeRuntime({ plugin: v2Plugin, id: 'v2-test', stateDir });
    const v2Res = await callRuntime(v2Rt, 'plugin.manifest');
    assert.ok(v2Res.response.error);
    assert.match(v2Res.response.error.message, /OpenCode v2/i);
    assert.doesNotMatch(v2Res.response.error.message, /trim is not a function/i);

    // v1 plugin with alphabetical helper export before *Plugin factory
    const helperFirstPlugin = writePluginFixture(
      root,
      'helper-first.mjs',
      `export function aHelperThatThrows(value) { return value.trim(); }
      export async function ZebraAuthPlugin() {
        return {
          auth: {
            provider: 'zebra',
            methods: [{ type: 'api', label: 'Zebra Key' }],
            async loader() { return {}; },
          },
        };
      }`
    );
    const helperRt = createBridgeRuntime({ plugin: helperFirstPlugin, id: 'helper-first', stateDir });
    const helperRes = await callRuntime(helperRt, 'plugin.manifest');
    assert.equal(helperRes.response.error, undefined);
    assert.deepEqual(helperRes.response.result.providers, ['zebra']);
  });

  it('redirects bridged plugin console.log to scrubbed stderr without corrupting NDJSON stdout', async () => {
    const root = makeTempDir();
    const picaHome = path.join(root, 'pica-home');
    const fakeHome = path.join(root, 'home');
    fs.mkdirSync(fakeHome, { recursive: true });

    const pluginFile = writePluginFixture(
      root,
      'noisy-plugin.mjs',
      `console.log('module-load Authorization: Basic dXNlcjpwYXNz secret=sk-noisy-console-123456789');
      export default async function() {
        console.log('init-log gho_1234567890abcdef');
        return {
          auth: {
            provider: 'noisy-pro',
            methods: [{ type: 'api', label: 'Key' }],
            async loader() {
              console.log('loader-log x-api-key: my-noisy-secret');
              return { models: ['noisy-1'] };
            },
          },
        };
      }`
    );

    const child = spawn(
      process.execPath,
      [BRIDGE_BIN, '--plugin', pluginFile, '--id', 'noisy-bridge'],
      {
        env: {
          PATH: process.env.PATH || '',
          HOME: fakeHome,
          PICA_HOME: picaHome,
        },
        stdio: ['pipe', 'pipe', 'pipe'],
      }
    );

    let stdout = '';
    let stderr = '';
    child.stdout.on('data', (d) => {
      stdout += d.toString('utf8');
    });
    child.stderr.on('data', (d) => {
      stderr += d.toString('utf8');
    });

    const requests = [
      { jsonrpc: '2.0', id: 1, method: 'plugin.manifest', params: null },
      { jsonrpc: '2.0', id: 2, method: 'models.list', params: null },
    ];
    for (const req of requests) {
      child.stdin.write(`${JSON.stringify(req)}\n`);
    }
    child.stdin.end();

    const exitCode = await new Promise((resolve) => child.on('close', resolve));
    assert.equal(exitCode, 0, `stderr was: ${stderr}`);

    const lines = stdout.trim().split('\n');
    assert.equal(lines.length, 2, `stdout should only contain 2 JSON-RPC frames, got: ${stdout}`);
    const frames = lines.map((line) => JSON.parse(line));
    assert.equal(frames.find((f) => f.id === 1).result.id, 'noisy-bridge');
    assert.deepEqual(frames.find((f) => f.id === 2).result, [
      { id: 'noisy-1', display_name: 'noisy-1' },
    ]);

    assert.match(stderr, /module-load/);
    assert.match(stderr, /init-log/);
    assert.match(stderr, /loader-log/);
    assert.equal(stderr.includes('dXNlcjpwYXNz'), false);
    assert.equal(stderr.includes('sk-noisy-console-123456789'), false);
    assert.equal(stderr.includes('gho_1234567890abcdef'), false);
    assert.equal(stderr.includes('my-noisy-secret'), false);
  });

  it('reuses pending state for two-step start_only OAuth auto flow so authorize() runs only once', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');

    const pluginFile = writePluginFixture(
      root,
      'stateful-auto-oauth.mjs',
      `let authorizeCalls = 0;
      export default async function() {
        return {
          auth: {
            provider: 'device-pro',
            methods: [
              {
                type: 'oauth',
                label: 'Device Flow',
                async authorize() {
                  authorizeCalls += 1;
                  const deviceSession = 'sess-' + authorizeCalls;
                  return {
                    url: 'https://auth.example/device?s=' + deviceSession,
                    instructions: 'Enter code for ' + deviceSession,
                    method: 'auto',
                    async callback() {
                      return {
                        type: 'success',
                        access: 'tok-' + deviceSession + '-secret123456',
                        refresh: 'ref-' + deviceSession + '-secret123456',
                        expires: 1893456000000,
                        accountId: deviceSession + ':calls=' + authorizeCalls,
                      };
                    },
                  };
                },
              },
            ],
            async loader() { return {}; },
          },
        };
      }`
    );

    const runtime = createBridgeRuntime({ plugin: pluginFile, id: 'auto-stateful', stateDir });

    const step1 = await callRuntime(runtime, 'auth.login', { method_index: 0, start_only: true });
    assert.equal(step1.response.result.authenticated, false);
    assert.match(step1.response.result.details, /sess-1/);

    const step2 = await callRuntime(runtime, 'auth.login', { method_index: 0 });
    assert.equal(step2.response.result.authenticated, true);
    assert.equal(step2.response.result.account_label, 'device-pro:sess-1:calls=1');
  });

  it('routes ctx.client.auth.set refreshes to auth.provider when req.provider_id differs and preserves extra OAuth fields', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');

    const pluginFile = writePluginFixture(
      root,
      'oauth-refresh-extra.mjs',
      `export default async function(ctx) {
        return {
          auth: {
            provider: 'github-copilot',
            methods: [
              {
                type: 'oauth',
                label: 'Copilot Enterprise OAuth',
                async authorize() {
                  return {
                    url: 'https://ghe.example/device',
                    instructions: 'Confirm',
                    method: 'auto',
                    async callback() {
                      return {
                        type: 'success',
                        access: 'old-access-secret-111111',
                        refresh: 'keep-refresh-secret-222222',
                        expires: 1893456000000,
                        accountId: 'octocat',
                        enterpriseUrl: 'https://ghe.corp.example',
                        projectId: 'proj-enterprise-42',
                      };
                    },
                  };
                },
              },
            ],
            async loader(getAuth, provider) {
              const auth = await getAuth();
              return {
                baseURL: 'https://api.example.com',
                async fetch() {
                  await ctx.client.auth.set({
                    path: { id: provider.id },
                    body: {
                      ...auth,
                      access: 'new-refreshed-secret-999999',
                      expires: 1993456000000,
                    },
                  });
                  return new Response(JSON.stringify({ enterpriseUrl: auth.enterpriseUrl, projectId: auth.projectId }), {
                    status: 200,
                    headers: { 'content-type': 'application/json' },
                  });
                },
              };
            },
          },
        };
      }`
    );

    const runtime = createBridgeRuntime({ plugin: pluginFile, id: 'copilot-refresh', stateDir });
    const loginRes = await callRuntime(runtime, 'auth.login', { method_index: 0 });
    assert.equal(loginRes.response.result.authenticated, true);

    const initialStored = runtime.authStore.getAuth('github-copilot');
    assert.equal(initialStored.enterpriseUrl, 'https://ghe.corp.example');
    assert.equal(initialStored.projectId, 'proj-enterprise-42');

    // Call http.fetch with a different provider_id alias than auth.provider
    const fetchRes = await callRuntime(runtime, 'http.fetch', {
      provider_id: 'my-custom-alias',
      model: 'gpt-4o',
      method: 'POST',
      url: 'https://plugin.local/v1/chat/completions',
      headers: { 'content-type': 'application/json' },
      body_base64: Buffer.from('{}').toString('base64'),
      stream: false,
    });
    assert.equal(fetchRes.response.result.ok, true);

    const refreshedStored = runtime.authStore.getAuth('github-copilot');
    assert.equal(refreshedStored.access, 'new-refreshed-secret-999999');
    assert.equal(refreshedStored.enterpriseUrl, 'https://ghe.corp.example');
    assert.equal(refreshedStored.projectId, 'proj-enterprise-42');
    assert.equal(runtime.authStore.getAuth('my-custom-alias'), undefined);
    assert.equal(
      runtime.scrub('leak new-refreshed-secret-999999'),
      'leak [REDACTED]'
    );
  });

  it('enforces idle vs total timeouts, cancels readers on stream error, validates HTTP status & model limits, merges overlapping/versioned URLs, and allows Windows drive paths', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');
    const cancelMarker = path.join(root, 'cancel-called.txt');

    const pluginFile = writePluginFixture(
      root,
      'edge-http-models.mjs',
      `import fs from 'node:fs';
      export default async function() {
        return {
          auth: {
            provider: 'edge-pro',
            methods: [{ type: 'api', label: 'Key' }],
            async loader(getAuth, provider) {
              provider.models['bad-limits'] = {
                id: 'bad-limits',
                name: 'Bad Limits',
                limit: { context: -100, output: -1 },
              };
              provider.models['zero-and-float'] = {
                id: 'zero-and-float',
                name: 'Zero Float',
                limit: { context: 0, output: 4096.4 },
              };
              return {
                baseURL: 'https://edge.example',
                async fetch(url) {
                  const u = new URL(url);
                  if (u.pathname === '/drip') {
                    const enc = new TextEncoder();
                    const stream = new ReadableStream({
                      async start(ctrl) {
                        for (let i = 0; i < 4; i += 1) {
                          await new Promise((r) => setTimeout(r, 60));
                          ctrl.enqueue(enc.encode('chunk-' + i + '\\n'));
                        }
                        ctrl.close();
                      },
                    });
                    return new Response(stream, {
                      status: 200,
                      headers: { 'content-type': 'text/plain' },
                    });
                  }
                  if (u.pathname === '/stall') {
                    const enc = new TextEncoder();
                    let timerId;
                    const stream = new ReadableStream({
                      start(ctrl) {
                        ctrl.enqueue(enc.encode('first'));
                        timerId = setTimeout(() => {
                          try { ctrl.close(); } catch {}
                        }, 2000);
                        timerId.unref?.();
                      },
                      cancel() {
                        clearTimeout(timerId);
                        fs.writeFileSync(${JSON.stringify(cancelMarker)}, 'cancelled', 'utf8');
                      },
                    });
                    return new Response(stream, {
                      status: 200,
                      headers: { 'content-type': 'text/plain' },
                    });
                  }
                  if (u.pathname === '/response-error') {
                    return Response.error();
                  }
                  if (u.pathname === '/bad-err-code') {
                    const e = new Error('weird upstream error');
                    e.statusCode = 0;
                    throw e;
                  }
                  return new Response('ok', { status: 200 });
                },
              };
            },
          },
        };
      }`
    );

    const runtime = createBridgeRuntime({ plugin: pluginFile, id: 'edge-http', stateDir });

    // 1. Streaming idle timeout resets per chunk (4 chunks x 60ms = 240ms > 150ms, but inter-chunk < 150ms)
    const streamOk = await callRuntime(runtime, 'http.fetch', {
      provider_id: 'edge-pro',
      method: 'GET',
      url: 'https://plugin.local/drip',
      headers: {},
      stream: true,
      timeout_ms: 150,
    });
    assert.equal(streamOk.response.result.ok, true);
    assert.equal(streamOk.chunks[0].type, 'head');
    assert.equal(streamOk.chunks.at(-1).type, 'end');

    // 2. Non-streaming uses a single total deadline (240ms > 150ms -> 504)
    const nonStreamTimeout = await callRuntime(runtime, 'http.fetch', {
      provider_id: 'edge-pro',
      method: 'GET',
      url: 'https://plugin.local/drip',
      headers: {},
      stream: false,
      timeout_ms: 150,
    });
    assert.equal(nonStreamTimeout.response.result.ok, false);
    assert.equal(nonStreamTimeout.chunks.at(-1).type, 'error');
    assert.equal(nonStreamTimeout.chunks.at(-1).status_code, 504);

    // 3. Stalled streaming response times out with 504 and calls reader.cancel()
    const stallTimeout = await callRuntime(runtime, 'http.fetch', {
      provider_id: 'edge-pro',
      method: 'GET',
      url: 'https://plugin.local/stall',
      headers: {},
      stream: true,
      timeout_ms: 80,
    });
    assert.equal(stallTimeout.response.result.ok, false);
    assert.equal(stallTimeout.chunks.at(-1).type, 'error');
    assert.equal(stallTimeout.chunks.at(-1).status_code, 504);
    assert.equal(fs.readFileSync(cancelMarker, 'utf8'), 'cancelled');

    // 4. Response.error() (status 0) rejected as 502 with NO head chunk emitted
    const respErr = await callRuntime(runtime, 'http.fetch', {
      provider_id: 'edge-pro',
      method: 'GET',
      url: 'https://plugin.local/response-error',
      headers: {},
    });
    assert.equal(respErr.response.result.ok, false);
    assert.equal(respErr.chunks.length, 1);
    assert.equal(respErr.chunks[0].type, 'error');
    assert.equal(respErr.chunks[0].status_code, 502);

    // 5. Invalid err.statusCode (0) normalized to 502
    const badErrCode = await callRuntime(runtime, 'http.fetch', {
      provider_id: 'edge-pro',
      method: 'GET',
      url: 'https://plugin.local/bad-err-code',
      headers: {},
    });
    assert.equal(badErrCode.response.result.ok, false);
    assert.equal(badErrCode.chunks[0].type, 'error');
    assert.equal(badErrCode.chunks[0].status_code, 502);

    // 6. Negative model limits are omitted; 0 & floats are normalized to non-negative ints
    const modelsRes = await callRuntime(runtime, 'models.list');
    const badLimits = modelsRes.response.result.find((m) => m.id === 'bad-limits');
    assert.deepEqual(badLimits, { id: 'bad-limits', display_name: 'Bad Limits' });
    const zeroFloat = modelsRes.response.result.find((m) => m.id === 'zero-and-float');
    assert.deepEqual(zeroFloat, {
      id: 'zero-and-float',
      display_name: 'Zero Float',
      context_window: 0,
      max_output_tokens: 4096,
    });

    // 7. mergeBaseUrl overlapping basePath and /v4 vs synthetic /v1
    assert.equal(
      mergeBaseUrl('https://open.bigmodel.cn/api/paas/v4', 'https://plugin.local/v1/chat/completions').toString(),
      'https://open.bigmodel.cn/api/paas/v4/chat/completions'
    );
    assert.equal(
      mergeBaseUrl('https://open.bigmodel.cn/api/paas/v4', 'https://open.bigmodel.cn/api/paas/v4/chat/completions').toString(),
      'https://open.bigmodel.cn/api/paas/v4/chat/completions'
    );
    assert.equal(
      mergeBaseUrl('https://chatgpt.com/backend-api', 'https://chatgpt.com/backend-api/responses').toString(),
      'https://chatgpt.com/backend-api/responses'
    );
    assert.equal(
      mergeBaseUrl('https://api.example.com/custom/v1', 'https://plugin.local/v1/files').toString(),
      'https://api.example.com/custom/v1/files'
    );

    // 8. Windows drive-letter paths pass URL scheme validation (reach file existence check)
    assert.throws(
      () => validateLocalPluginPath('C:\\plugins\\my-plugin.mjs'),
      /Plugin file not found/
    );
    assert.throws(
      () => validateLocalPluginPath('D:/plugins/my-plugin.mjs'),
      /Plugin file not found/
    );
    assert.throws(
      () => validateLocalPluginPath('data:text/javascript,export default {}'),
      /Remote URLs and package specifiers are not allowed/
    );
  });

  it('handles corrupted opencode-auth.json cleanly with JSON-RPC error instead of crashing', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');
    fs.mkdirSync(stateDir, { recursive: true });
    fs.writeFileSync(path.join(stateDir, 'opencode-auth.json'), '{corrupted-json!!!', 'utf8');

    const pluginFile = writePluginFixture(
      root,
      'corrupt-auth-plugin.mjs',
      `export default async function() {
        return {
          auth: {
            provider: 'corrupt-pro',
            methods: [{ type: 'api', label: 'Key' }],
            async loader() { return {}; },
          },
        };
      }`
    );

    const stdin = new PassThrough();
    const stdout = new PassThrough();
    const stderr = new PassThrough();
    let outText = '';
    let errText = '';
    stdout.on('data', (d) => {
      outText += d.toString('utf8');
    });
    stderr.on('data', (d) => {
      errText += d.toString('utf8');
    });

    const bridgePromise = runStdioBridge(
      ['--plugin', pluginFile, '--id', 'corrupt-test', '--state-dir', stateDir],
      { stdin, stdout, stderr }
    );

    stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'auth.status', params: null })}\n`);
    stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'plugin.manifest', params: null })}\n`);
    stdin.end();

    await bridgePromise;

    const frames = outText
      .trim()
      .split('\n')
      .map((line) => JSON.parse(line));
    const statusErr = frames.find((f) => f.id === 1);
    assert.ok(statusErr.error, 'expected JSON-RPC error for corrupted auth store');
    assert.equal(statusErr.error.code, -32000);
    assert.match(errText, /error in auth\.status/);

    const manifestOk = frames.find((f) => f.id === 2);
    assert.equal(manifestOk.result.id, 'corrupt-test');
  });

  it('covers secret scrubbing variants, safe expires formatting, loader-only supports_login, string-array models, prototype-safe getAuth, CLI arg errors, versionless Gemini headers, and backpressure drain', async () => {
    const root = makeTempDir();
    const stateDir = path.join(root, 'state');

    // 1. Secret scrubbing variants
    const scrubbed = scrubSecrets(
      [
        'Authorization: Basic dXNlcjpwYXNz',
        'Authorization: Token tok_secret_98765',
        'Authorization: ApiKey key_secret_54321',
        'x-api-key: ant-secret-value',
        'x-goog-api-key: goog-secret-value',
        'gho_1234567890abcdef',
        'github_pat_11ABCDEFG_0123456789abcdef',
      ].join(' | ')
    );
    assert.match(scrubbed, /Authorization: Basic \[REDACTED\]/);
    assert.match(scrubbed, /Authorization: Token \[REDACTED\]/);
    assert.match(scrubbed, /Authorization: ApiKey \[REDACTED\]/);
    assert.match(scrubbed, /x-api-key: \[REDACTED\]/);
    assert.match(scrubbed, /x-goog-api-key: \[REDACTED\]/);
    assert.equal(scrubbed.includes('dXNlcjpwYXNz'), false);
    assert.equal(scrubbed.includes('tok_secret_98765'), false);
    assert.equal(scrubbed.includes('key_secret_54321'), false);
    assert.equal(scrubbed.includes('ant-secret-value'), false);
    assert.equal(scrubbed.includes('goog-secret-value'), false);
    assert.equal(scrubbed.includes('gho_1234567890abcdef'), false);
    assert.equal(scrubbed.includes('github_pat_11ABCDEFG_0123456789abcdef'), false);

    // 2. sanitizePluginId('.') and prototype-safe AuthStore.getAuth('toString')
    assert.throws(() => sanitizePluginId('.'), /Invalid plugin id/);
    const store = new AuthStore(path.join(stateDir, 'proto'));
    store.setAuth('real-provider', { type: 'api', key: 'sk-real-12345678' });
    assert.equal(store.getAuth('toString'), undefined);
    assert.equal(store.getAuth('constructor'), undefined);

    // 3. parseBridgeArgs missing value errors
    assert.throws(() => parseBridgeArgs(['--plugin']), /Missing value for --plugin/);
    assert.throws(() => parseBridgeArgs(['--state-dir']), /Missing value for --state-dir/);
    assert.throws(() => parseBridgeArgs(['--unknown']), /Unknown CLI flag: --unknown/);

    // 4. Loader-only plugin: supports_login=false, string-array models, safe expires: 0 and out-of-range
    const loaderOnlyPlugin = writePluginFixture(
      root,
      'loader-only.mjs',
      `export default async function() {
        return {
          auth: {
            provider: 'loader-only-pro',
            async loader() {
              return { models: ['str-model-1', 'str-model-2'] };
            },
          },
        };
      }`
    );

    const loaderRt = createBridgeRuntime({
      plugin: loaderOnlyPlugin,
      id: 'loader-only',
      stateDir: path.join(stateDir, 'loader-only'),
    });
    const manifest = await callRuntime(loaderRt, 'plugin.manifest');
    assert.equal(manifest.response.result.supports_login, false);

    const models = await callRuntime(loaderRt, 'models.list');
    assert.deepEqual(models.response.result, [
      { id: 'str-model-1', display_name: 'str-model-1' },
      { id: 'str-model-2', display_name: 'str-model-2' },
    ]);

    loaderRt.authStore.setAuth('loader-only-pro', {
      type: 'oauth',
      access: 'tok-zero-exp-123456',
      refresh: 'ref-zero-exp-123456',
      expires: 0,
    });
    const statusZero = await callRuntime(loaderRt, 'auth.status');
    assert.equal(statusZero.response.result.authenticated, true);
    assert.equal(statusZero.response.result.details.includes('1970-01-01'), false);
    assert.equal(statusZero.response.result.details.includes('expires='), false);

    loaderRt.authStore.setAuth('loader-only-pro', {
      type: 'oauth',
      access: 'tok-huge-exp-123456',
      refresh: 'ref-huge-exp-123456',
      expires: 1e20,
    });
    const statusHuge = await callRuntime(loaderRt, 'auth.status');
    assert.equal(statusHuge.response.result.authenticated, true);
    assert.equal(statusHuge.response.result.details.includes('expires='), false);

    // 5. Versionless Gemini /models/ path injects x-goog-api-key even when provider_id is generic
    let seenHeaders = null;
    const upstream = await startTestServer((req, res) => {
      seenHeaders = { ...req.headers };
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end('{}');
    });
    try {
      const gemVersionlessPlugin = writePluginFixture(
        root,
        'gem-versionless.mjs',
        `export default async function() {
          return {
            auth: {
              provider: 'custom-proxy',
              methods: [{ type: 'api', label: 'Key' }],
              async loader(getAuth) {
                const auth = await getAuth();
                return { apiKey: auth?.key, baseURL: ${JSON.stringify(upstream.url)} };
              },
            },
          };
        }`
      );
      const gemRt = createBridgeRuntime({
        plugin: gemVersionlessPlugin,
        id: 'gem-vl',
        stateDir: path.join(stateDir, 'gem-vl'),
      });
      await callRuntime(gemRt, 'auth.login', { api_key: 'AIzaVersionlessKey1234567' });
      const gemRes = await callRuntime(gemRt, 'http.fetch', {
        provider_id: 'custom-proxy',
        method: 'POST',
        url: 'https://plugin.local/v1beta/models/gemini-2.5-pro:generateContent',
        headers: { 'content-type': 'application/json' },
        body_base64: Buffer.from('{}').toString('base64'),
      });
      assert.equal(gemRes.response.result.ok, true);
      assert.equal(seenHeaders['x-goog-api-key'], 'AIzaVersionlessKey1234567');
    } finally {
      await upstream.close();
    }

    // 6. Backpressure: writeFrame awaits 'drain' when stdout.write returns false
    const bpStdin = new PassThrough();
    const bpStderr = new PassThrough();
    const bpStdout = new EventEmitter();
    const writtenLines = [];
    let drainWaits = 0;
    bpStdout.write = (line) => {
      writtenLines.push(line);
      if (writtenLines.length === 1) {
        drainWaits += 1;
        setTimeout(() => bpStdout.emit('drain'), 15);
        return false;
      }
      return true;
    };

    const bpBridge = runStdioBridge(
      ['--plugin', loaderOnlyPlugin, '--id', 'bp-test', '--state-dir', path.join(stateDir, 'bp')],
      { stdin: bpStdin, stdout: bpStdout, stderr: bpStderr }
    );
    bpStdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'plugin.manifest', params: null })}\n`);
    bpStdin.end();
    await bpBridge;

    assert.equal(drainWaits, 1);
    assert.equal(writtenLines.length, 1);
    assert.equal(JSON.parse(writtenLines[0]).result.id, 'bp-test');
  });
});
