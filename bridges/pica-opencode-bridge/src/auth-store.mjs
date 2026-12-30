import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export const AUTH_FILE_NAME = 'opencode-auth.json';

/**
 * Validates a plugin identifier so it cannot escape the state parent directory.
 */
export function sanitizePluginId(pluginId) {
  const id = String(pluginId || '').trim();
  if (
    !id ||
    id === '.' ||
    id.includes('/') ||
    id.includes('\\') ||
    id.includes('..') ||
    id.includes('\0')
  ) {
    throw new Error(`Invalid plugin id: ${JSON.stringify(pluginId)}`);
  }
  return id;
}

/**
 * Resolves the isolated state directory for storing `opencode-auth.json`.
 *
 * Precedence:
 * 1. Explicit `--state-dir`
 * 2. `$PICA_HOME/plugins/<plugin_id>` (when non-empty)
 * 3. `$XDG_CONFIG_HOME/pica-plugins/<plugin_id>` (when non-empty)
 * 4. `~/.config/pica-plugins/<plugin_id>`
 */
export function resolveStateDir({ pluginId, stateDir, env = process.env, homeDir = os.homedir() }) {
  if (stateDir && String(stateDir).trim()) {
    return path.resolve(String(stateDir).trim());
  }
  const safeId = sanitizePluginId(pluginId);
  const picaHome = env.PICA_HOME?.trim();
  if (picaHome) {
    return path.join(path.resolve(picaHome), 'plugins', safeId);
  }
  const xdgConfig = env.XDG_CONFIG_HOME?.trim();
  if (xdgConfig) {
    return path.join(path.resolve(xdgConfig), 'pica-plugins', safeId);
  }
  return path.join(path.resolve(homeDir), '.config', 'pica-plugins', safeId);
}

/**
 * Masks a credential so at most a short non-sensitive prefix/suffix is shown.
 */
export function maskSecret(secret) {
  if (typeof secret !== 'string' || !secret.trim()) {
    return '';
  }
  const s = secret.trim();
  if (s.length <= 8) {
    return `${s.slice(0, 2)}***`;
  }
  return `${s.slice(0, 4)}...${s.slice(-4)}`;
}

/**
 * Scrubs known credential patterns and explicit secret strings from error/log text.
 */
export function scrubSecrets(text, knownSecrets = []) {
  let out = String(text ?? '');
  for (const secret of knownSecrets) {
    if (typeof secret === 'string' && secret.length >= 6) {
      out = out.split(secret).join('[REDACTED]');
    }
  }
  // Bearer tokens, Authorization headers & API key headers
  out = out.replace(/(Bearer\s+)[A-Za-z0-9._~+/=-]{6,}/gi, '$1[REDACTED]');
  out = out.replace(
    /(authorization["']?\s*[:=]\s*["']?(?:(?:Bearer|Basic|Token|ApiKey)\s+)?)[^\s"',;]+/gi,
    '$1[REDACTED]'
  );
  out = out.replace(/(x-(?:goog-)?api-key["']?\s*[:=]\s*["']?)[^\s"',;]+/gi, '$1[REDACTED]');
  // Common provider/API secret token shapes
  out = out.replace(
    /\b(sk-[A-Za-z0-9_-]{8,}|(?:gh[pousr]_|github_pat_)[A-Za-z0-9_]{8,}|AIza[0-9A-Za-z_-]{10,})\b/g,
    '[REDACTED]'
  );
  // Query-string credentials (?key=..., &api_key=..., &token=..., &access_token=...)
  out = out.replace(/([?&](?:key|api_key|apikey|token|access_token|secret|auth)=)[^&\s"'<>]+/gi, '$1[REDACTED]');
  return out;
}

/**
 * Collects secret values from an auth record for error/stderr scrubbing.
 */
export function extractSecretsFromAuth(record) {
  if (!record || typeof record !== 'object') return [];
  const secrets = [];
  for (const field of ['key', 'apiKey', 'access', 'refresh', 'token', 'secret']) {
    if (typeof record[field] === 'string' && record[field].trim()) {
      secrets.push(record[field].trim());
    }
  }
  return secrets;
}

/**
 * Isolated `0700`/`0600` credential store keyed by OpenCode `auth.provider`.
 * Never writes to `~/.config/opencode/`.
 */
export class AuthStore {
  constructor(stateDir) {
    this.stateDir = path.resolve(stateDir);
    this.authFile = path.join(this.stateDir, AUTH_FILE_NAME);
  }

  #ensureDir() {
    fs.mkdirSync(this.stateDir, { recursive: true, mode: 0o700 });
    fs.chmodSync(this.stateDir, 0o700);
  }

  #readAll() {
    if (!fs.existsSync(this.authFile)) {
      return { version: 1, providers: {} };
    }
    const raw = fs.readFileSync(this.authFile, 'utf8');
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object') {
      return { version: 1, providers: {} };
    }
    const providers = parsed.providers && typeof parsed.providers === 'object' ? parsed.providers : {};
    return { version: 1, providers };
  }

  #writeAllAtomic(data) {
    this.#ensureDir();
    const tmpName = `.${AUTH_FILE_NAME}.tmp-${process.pid}-${crypto.randomBytes(6).toString('hex')}`;
    const tmpPath = path.join(this.stateDir, tmpName);
    const payload = `${JSON.stringify(data, null, 2)}\n`;
    try {
      fs.writeFileSync(tmpPath, payload, { encoding: 'utf8', mode: 0o600, flag: 'wx' });
      fs.chmodSync(tmpPath, 0o600);
      fs.renameSync(tmpPath, this.authFile);
    } catch (err) {
      try {
        if (fs.existsSync(tmpPath)) fs.unlinkSync(tmpPath);
      } catch {
        // Ignore cleanup failure
      }
      throw err;
    }
  }

  getAuth(providerKey) {
    const key = String(providerKey || '').trim();
    if (!key) return undefined;
    const all = this.#readAll();
    if (!Object.hasOwn(all.providers, key)) return undefined;
    const record = all.providers[key];
    return record ? structuredClone(record) : undefined;
  }

  setAuth(providerKey, record) {
    const key = String(providerKey || '').trim();
    if (!key) {
      throw new Error('auth.provider key must be non-empty');
    }
    const all = this.#readAll();
    if (record === null || record === undefined) {
      delete all.providers[key];
    } else {
      all.providers[key] = structuredClone(record);
    }
    this.#writeAllAtomic(all);
  }
}
