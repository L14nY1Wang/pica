import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { AuthStore, resolveStateDir } from '../src/auth-store.mjs';
import { createBridgeRuntime } from '../src/bridge.mjs';
import { MAX_BODY_CHUNK_BYTES, mergeBaseUrl } from '../src/http-passthrough.mjs';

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

  it('merges baseURL and request URL without duplicating /v1 or /v1beta prefixes', () => {
    assert.equal(
      mergeBaseUrl('https://api.example.com/custom/v1', 'https://plugin.local/v1/chat/completions?stream=true').toString(),
      'https://api.example.com/custom/v1/chat/completions?stream=true'
    );
    assert.equal(
      mergeBaseUrl('https://generativelanguage.googleapis.com/v1beta', 'https://plugin.local/v1beta/models/gemini-2.5:generateContent?alt=sse').toString(),
      'https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5:generateContent?alt=sse'
    );
    assert.equal(
      mergeBaseUrl('https://api.example.com/proxy', 'https://plugin.local/v1/responses').toString(),
      'https://api.example.com/proxy/v1/responses'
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
});
