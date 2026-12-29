import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

import { extractSecretsFromAuth, maskSecret, scrubSecrets } from './auth-store.mjs';

const URL_SCHEME_RE = /^[a-zA-Z][a-zA-Z0-9+.-]*:/;

/**
 * Validates that `rawPath` is an explicit local file path.
 * Rejects remote URLs (`http:`, `https:`), package specifiers (`npm:`, `jsr:`),
 * `file:`/`data:`/`node:` schemes, NUL bytes, and `..` relative traversal.
 */
export function validateLocalPluginPath(rawPath, cwd = process.cwd()) {
  if (typeof rawPath !== 'string' || !rawPath.trim()) {
    throw new Error('Explicit local plugin path is required (--plugin <path>)');
  }
  const trimmed = rawPath.trim();
  if (trimmed.includes('\0')) {
    throw new Error('Plugin path must not contain NUL bytes');
  }
  if (URL_SCHEME_RE.test(trimmed)) {
    throw new Error(`Remote URLs and package specifiers are not allowed for --plugin: ${trimmed}`);
  }
  const segments = trimmed.split(/[/\\]+/);
  if (segments.includes('..')) {
    throw new Error(`Relative path traversal ('..') is not allowed in --plugin: ${trimmed}`);
  }

  const resolved = path.isAbsolute(trimmed)
    ? path.normalize(trimmed)
    : path.resolve(cwd, trimmed);

  let stat;
  try {
    stat = fs.lstatSync(resolved);
  } catch (err) {
    throw new Error(`Plugin file not found at '${resolved}': ${err.message}`);
  }
  if (stat.isSymbolicLink()) {
    throw new Error(`Plugin path must not be a symlink: ${resolved}`);
  }
  if (!stat.isFile()) {
    throw new Error(`Plugin path is not a regular file: ${resolved}`);
  }
  return resolved;
}

function extractHooksFromModule(mod) {
  if (!mod || typeof mod !== 'object') {
    throw new Error('Loaded module did not export an OpenCode plugin');
  }

  // Case 1: default export is a plugin factory or hooks object
  if (typeof mod.default === 'function') {
    return { kind: 'factory', fn: mod.default };
  }
  if (mod.default && typeof mod.default === 'object') {
    if (mod.default.auth) {
      return { kind: 'hooks', hooks: mod.default };
    }
    if (typeof mod.default.default === 'function') {
      return { kind: 'factory', fn: mod.default.default };
    }
  }

  // Case 2: named `auth` hook exported directly
  if (mod.auth && typeof mod.auth === 'object') {
    return { kind: 'hooks', hooks: { auth: mod.auth } };
  }

  // Case 3: first named function export (OpenCode convention: `export const MyPlugin = async (ctx) => ({ auth })`)
  for (const [name, value] of Object.entries(mod)) {
    if (name === 'default') continue;
    if (typeof value === 'function') {
      return { kind: 'factory', fn: value };
    }
    if (value && typeof value === 'object' && value.auth) {
      return { kind: 'hooks', hooks: value };
    }
  }

  throw new Error('OpenCode plugin module does not export a plugin factory or auth hook');
}

function formatOAuthPrompt(authRes, needsCode) {
  const url = authRes?.url ? String(authRes.url) : '';
  const instructions = authRes?.instructions ? String(authRes.instructions) : '';
  const parts = [];
  if (url) parts.push(`Authorize at ${url}`);
  if (instructions) parts.push(`(${instructions})`);
  if (needsCode) parts.push('and submit code');
  return parts.join(' ').trim() || (needsCode ? 'Authorization code required' : 'Authorization pending');
}

export class OpenCodeAuthAdapter {
  constructor({ pluginPath, authStore, providerOverride, cwd = process.cwd() }) {
    this.pluginPath = validateLocalPluginPath(pluginPath, cwd);
    this.authStore = authStore;
    this.providerOverride = providerOverride ? String(providerOverride).trim() : '';
    this.cwd = cwd;
    this.hooks = null;
    this.authHook = null;
    this.authProvider = '';
    this.pendingOAuth = new Map();
    this.initPromise = null;
  }

  async init() {
    if (this.authHook) return;
    if (!this.initPromise) {
      this.initPromise = this.#doInit().catch((err) => {
        this.initPromise = null;
        throw err;
      });
    }
    return this.initPromise;
  }

  async #doInit() {
    if (this.authHook) return;

    const modUrl = pathToFileURL(this.pluginPath).href;
    const mod = await import(modUrl);
    const extracted = extractHooksFromModule(mod);

    let hooks;
    if (extracted.kind === 'factory') {
      const ctx = {
        directory: this.cwd,
        worktree: this.cwd,
        project: { id: 'pica-opencode-bridge', worktree: this.cwd },
        client: {
          auth: {
            set: async (input) => {
              const targetProvider = input?.path?.id || this.authProvider || this.providerOverride;
              if (targetProvider && input?.body) {
                this.authStore.setAuth(targetProvider, input.body);
              }
            },
          },
        },
      };
      hooks = await extracted.fn(ctx);
    } else {
      hooks = extracted.hooks;
    }

    if (!hooks || typeof hooks !== 'object' || !hooks.auth || typeof hooks.auth !== 'object') {
      throw new Error(
        `Plugin '${this.pluginPath}' does not export an 'auth' hook (only @opencode-ai/plugin Provider auth subset is supported)`
      );
    }

    const authHook = hooks.auth;
    const hasLoader = typeof authHook.loader === 'function';
    const hasMethods = Array.isArray(authHook.methods) && authHook.methods.length > 0;
    if (!hasLoader && !hasMethods) {
      throw new Error(
        `Plugin '${this.pluginPath}' auth hook must provide auth.loader or auth.methods`
      );
    }

    this.hooks = hooks;
    this.authHook = authHook;
    this.authProvider =
      String(authHook.provider || this.providerOverride || 'opencode-provider').trim();
  }

  getAuthProvider() {
    return this.authProvider;
  }

  getAdvertisedProviders() {
    const set = new Set();
    if (this.providerOverride) set.add(this.providerOverride);
    if (this.authProvider) set.add(this.authProvider);
    return Array.from(set);
  }

  async getAuth() {
    await this.init();
    return this.authStore.getAuth(this.authProvider);
  }

  async setAuth(record) {
    await this.init();
    this.authStore.setAuth(this.authProvider, record);
  }

  scrub(text) {
    const record = this.authStore.getAuth(this.authProvider);
    return scrubSecrets(text, extractSecretsFromAuth(record));
  }

  async getAuthStatus() {
    await this.init();
    const record = await this.getAuth();
    if (!record || typeof record !== 'object') {
      return {
        authenticated: false,
        account_label: null,
        details: `Not authenticated for provider '${this.authProvider}'`,
      };
    }

    if (record.type === 'api' || typeof record.key === 'string' || typeof record.apiKey === 'string') {
      const rawKey = record.key || record.apiKey || '';
      const masked = maskSecret(rawKey);
      return {
        authenticated: Boolean(rawKey),
        account_label: masked ? `${this.authProvider}:${masked}` : this.authProvider,
        details: masked
          ? `API key configured (${masked}) in isolated 0600 store`
          : `Empty API key for '${this.authProvider}'`,
      };
    }

    if (record.type === 'oauth' || typeof record.access === 'string' || typeof record.refresh === 'string') {
      const hasToken = Boolean(record.access || record.refresh);
      const maskedAccess = record.access ? maskSecret(record.access) : '';
      const expiresIso =
        typeof record.expires === 'number' && Number.isFinite(record.expires)
          ? new Date(record.expires).toISOString()
          : '';
      const label = record.accountId
        ? `${this.authProvider}:${String(record.accountId)}`
        : maskedAccess
          ? `${this.authProvider}:${maskedAccess}`
          : this.authProvider;
      const parts = ['OAuth configured in isolated 0600 store'];
      if (maskedAccess) parts.push(`access=${maskedAccess}`);
      if (expiresIso) parts.push(`expires=${expiresIso}`);
      return {
        authenticated: hasToken,
        account_label: label,
        details: parts.join(', '),
      };
    }

    return {
      authenticated: true,
      account_label: this.authProvider,
      details: `Auth record present for '${this.authProvider}'`,
    };
  }

  async performLogin(params = {}) {
    await this.init();
    const methods = Array.isArray(this.authHook.methods) ? this.authHook.methods : [];
    if (methods.length === 0) {
      throw new Error(`Plugin '${this.authProvider}' does not declare any auth.methods`);
    }

    const methodIndex =
      params && Number.isInteger(params.method_index) ? params.method_index : 0;
    if (methodIndex < 0 || methodIndex >= methods.length) {
      throw new Error(
        `Invalid method_index ${methodIndex}; plugin declares ${methods.length} auth method(s)`
      );
    }

    const method = methods[methodIndex];
    if (method.type === 'api') {
      const apiKey = typeof params?.api_key === 'string' ? params.api_key.trim() : '';
      if (!apiKey) {
        return {
          authenticated: false,
          account_label: null,
          details: 'API key required; provide api_key',
        };
      }
      if (typeof method.validate === 'function') {
        const validation = await method.validate(apiKey);
        if (validation === false || (validation && validation.valid === false)) {
          return {
            authenticated: false,
            account_label: null,
            details: this.scrub(validation?.message || 'API key validation failed'),
          };
        }
      }
      await this.setAuth({
        type: 'api',
        key: apiKey,
        updated_at: new Date().toISOString(),
      });
      return this.getAuthStatus();
    }

    if (method.type === 'oauth') {
      if (typeof method.authorize !== 'function') {
        throw new Error(`OAuth method ${methodIndex} is missing authorize()`);
      }

      const inputs = params?.inputs && typeof params.inputs === 'object' ? params.inputs : {};
      const code = typeof params?.code === 'string' ? params.code.trim() : '';
      const startOnly = params?.start_only === true;

      let authRes;
      if (code && this.pendingOAuth.has(methodIndex)) {
        authRes = this.pendingOAuth.get(methodIndex);
      } else {
        authRes = await method.authorize(inputs);
      }

      if (!authRes || typeof authRes !== 'object') {
        throw new Error('OAuth authorize() returned an invalid response');
      }

      if (authRes.method === 'code') {
        if (!code) {
          this.pendingOAuth.set(methodIndex, authRes);
          return {
            authenticated: false,
            account_label: null,
            details: formatOAuthPrompt(authRes, true),
          };
        }
        this.pendingOAuth.delete(methodIndex);
        if (typeof authRes.callback !== 'function') {
          throw new Error('OAuth code flow is missing callback(code)');
        }
        const cbRes = await authRes.callback(code);
        return this.#persistOAuthResult(cbRes);
      }

      if (authRes.method === 'auto') {
        if (startOnly) {
          this.pendingOAuth.set(methodIndex, authRes);
          return {
            authenticated: false,
            account_label: null,
            details: formatOAuthPrompt(authRes, false),
          };
        }
        this.pendingOAuth.delete(methodIndex);
        if (typeof authRes.callback !== 'function') {
          throw new Error('OAuth auto flow is missing callback()');
        }
        const cbRes = await authRes.callback();
        return this.#persistOAuthResult(cbRes);
      }

      throw new Error(`Unsupported OAuth authorization method: ${String(authRes.method)}`);
    }

    throw new Error(`Unsupported OpenCode auth method type: ${String(method.type)}`);
  }

  async #persistOAuthResult(cbRes) {
    if (!cbRes || cbRes.type !== 'success') {
      const reason = cbRes?.error ? String(cbRes.error) : 'OAuth authorization failed';
      return {
        authenticated: false,
        account_label: null,
        details: this.scrub(reason),
      };
    }

    if (typeof cbRes.key === 'string' && cbRes.key.trim()) {
      await this.setAuth({
        type: 'api',
        key: cbRes.key.trim(),
        updated_at: new Date().toISOString(),
      });
    } else {
      await this.setAuth({
        type: 'oauth',
        refresh: cbRes.refresh ?? '',
        access: cbRes.access ?? '',
        expires: cbRes.expires ?? 0,
        ...(cbRes.accountId ? { accountId: cbRes.accountId } : {}),
        updated_at: new Date().toISOString(),
      });
    }
    return this.getAuthStatus();
  }

  async resolveLoaderConfig(providerObj) {
    await this.init();
    if (typeof this.authHook.loader !== 'function') {
      return {};
    }
    const targetProvider = providerObj || {
      id: this.authProvider,
      name: this.authProvider,
      models: {},
    };
    const result = await this.authHook.loader(() => this.getAuth(), targetProvider);
    return result && typeof result === 'object' ? result : {};
  }
}
