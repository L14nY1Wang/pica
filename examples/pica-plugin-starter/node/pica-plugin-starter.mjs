#!/usr/bin/env node
/**
 * pica-plugin 标准脚手架（Node.js 20+ 原生 ESM，零 npm 依赖）
 *
 * 用法：
 *   chmod +x pica-plugin-starter.mjs
 *   pica plugin add starter-node /abs/path/to/pica-plugin-starter.mjs --providers starter-node --enable
 *
 * 注意：所有日志只能写 process.stderr，严禁向 process.stdout 打印非 JSON-RPC 内容。
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';

const PLUGIN_ID = process.env.PICA_PLUGIN_ID || 'starter-node';
const PLUGIN_NAME = 'Starter Demo Plugin (Node.js)';
const PLUGIN_VERSION = '0.1.0';
const PROVIDERS = ['starter-node'];

const MODEL_CATALOG = [
  {
    id: 'node-fast',
    display_name: 'Node Starter Fast',
    context_window: 128000,
    max_output_tokens: 8192,
  },
  {
    id: 'node-pro',
    display_name: 'Node Starter Pro',
    context_window: 200000,
    max_output_tokens: 16384,
  },
];

function configFilePath() {
  return path.join(os.homedir(), '.config', 'pica-plugins', PLUGIN_ID, 'config.json');
}

function loadConfig() {
  const fp = configFilePath();
  if (!fs.existsSync(fp)) return {};
  try {
    return JSON.parse(fs.readFileSync(fp, 'utf8'));
  } catch (err) {
    process.stderr.write(`[${PLUGIN_ID}] warning: failed reading ${fp}: ${err}\n`);
    return {};
  }
}

function writeFrame(obj) {
  process.stdout.write(`${JSON.stringify(obj)}\n`);
}

function sendResult(id, result) {
  writeFrame({ jsonrpc: '2.0', id, result });
}

function sendError(id, code, message) {
  writeFrame({ jsonrpc: '2.0', id, error: { code, message } });
}

function emitStreamChunk(params) {
  writeFrame({ jsonrpc: '2.0', method: 'stream.chunk', params });
}

function extractLastUserText(messages = []) {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const msg = messages[i];
    if (msg?.role !== 'user') continue;
    if (typeof msg.content === 'string') return msg.content;
    if (Array.isArray(msg.content)) {
      const texts = msg.content
        .filter((p) => p && typeof p === 'object' && p.type === 'text')
        .map((p) => String(p.text ?? ''));
      if (texts.length) return texts.join('\n');
    }
  }
  return '';
}

async function handleRequest(req) {
  const { id, method, params } = req;
  try {
    switch (method) {
      case 'plugin.manifest':
        return sendResult(id, {
          id: PLUGIN_ID,
          name: PLUGIN_NAME,
          version: PLUGIN_VERSION,
          providers: PROVIDERS,
          supports_quota: true,
          supports_login: true,
        });

      case 'auth.status': {
        const cfg = loadConfig();
        return sendResult(id, {
          authenticated: true,
          account_label: cfg.account_label || 'node-demo@local',
          details: `ready (config: ${configFilePath()})`,
        });
      }

      case 'auth.login': {
        const fp = configFilePath();
        fs.mkdirSync(path.dirname(fp), { recursive: true, mode: 0o700 });
        const payload = {
          account_label: 'node-demo@local',
          logged_in_at: new Date().toISOString(),
        };
        fs.writeFileSync(fp, JSON.stringify(payload, null, 2), { mode: 0o600 });
        return sendResult(id, {
          authenticated: true,
          account_label: payload.account_label,
          details: 'saved local demo config (0600)',
        });
      }

      case 'models.list':
        return sendResult(id, MODEL_CATALOG);

      case 'quota.fetch': {
        const now = new Date();
        const reset5h = new Date(now.getTime() + 120 * 60 * 1000).toISOString();
        return sendResult(id, [
          {
            member_key: `${PROVIDERS[0]}:node-fast`,
            window_name: '5h',
            remaining_pct: 84.0,
            resets_at: reset5h,
            remaining_usd: null,
            updated_at: now.toISOString(),
          },
        ]);
      }

      case 'chat.send': {
        if (!params || typeof params !== 'object') {
          return sendError(id, -32602, 'chat.send requires object params');
        }
        const model = String(params.model || 'node-fast');
        const userText = extractLastUserText(params.messages);
        const reply = `[${PLUGIN_ID}/${model}] Echo: ${userText || '(empty)'}`;

        for (let i = 0; i < reply.length; i += 16) {
          emitStreamChunk({ type: 'text_delta', text: reply.slice(i, i + 16) });
        }
        emitStreamChunk({
          type: 'usage',
          input_tokens: Math.max(1, Math.floor(userText.length / 4)),
          output_tokens: Math.max(1, Math.floor(reply.length / 4)),
          cache_read_tokens: 0,
          reasoning_tokens: 0,
        });
        emitStreamChunk({ type: 'done', stop_reason: 'end_turn' });
        return sendResult(id, { ok: true });
      }

      default:
        return sendError(id, -32601, `method not found: ${method}`);
    }
  } catch (err) {
    process.stderr.write(`[${PLUGIN_ID}] error in ${method}: ${err}\n`);
    return sendError(id, -32000, err instanceof Error ? err.message : String(err));
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try {
    req = JSON.parse(trimmed);
  } catch (err) {
    sendError(null, -32700, `parse error: ${err}`);
    return;
  }
  void handleRequest(req);
});
