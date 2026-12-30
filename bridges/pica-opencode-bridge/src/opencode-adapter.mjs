import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

import { extractSecretsFromAuth, maskSecret, scrubSecrets } from './auth-store.mjs';

const URL_SCHEME_RE = /^[a-zA-Z][a-zA-Z0-9+.-]+:/;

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

function collectPluginCandidates(mod, pluginPath) {
  if (!mod || typeof mod !== 'object') {
    throw new Error('Loaded module did not export an OpenCode plugin');
  }

  // Explicitly detect OpenCode v2 `Plugin.define({ id, setup })` exports before
  // scanning named exports so helper functions (e.g. URL normalizers) are never
  // accidentally invoked as plugin factories.
  if (
    mod.default &&
    typeof mod.default === 'object' &&
    !mod.default.auth &&
    typeof mod.default.setup === 'function'
  ) {
    throw new Error(
      `Plugin '${pluginPath}' uses the OpenCode v2 Plugin.define() / setup() API, which is not supported; only v1 @opencode-ai/plugin Provider auth hooks are supported`
    );
  }

  // Case 1: default export is a plugin factory or hooks object
  if (typeof mod.default === 'function') {
    return [{ kind: 'factory', name: 'default', fn: mod.default }];
  }
  if (mod.default && typeof mod.default === 'object') {
    if (mod.default.auth) {
      return [{ kind: 'hooks', name: 'default', hooks: mod.default }];
    }
    if (typeof mod.default.default === 'function') {
      return [{ kind: 'factory', name: 'default.default', fn: mod.default.default }];
    }
  }

  // Case 2: named `auth` hook exported directly
  if (mod.auth && typeof mod.auth === 'object') {
    return [{ kind: 'hooks', name: 'auth', hooks: { auth: mod.auth } }];
  }

  // Case 3: named exports (OpenCode convention: `export const MyPlugin = async (ctx) => ({ auth })`)
  // Prioritize direct hooks objects, then `*Plugin` factories, then other named functions.
  const hookObjects = [];
  const pluginFactories = [];
  const otherFactories = [];
  for (const [name, value] of Object.entries(mod)) {
    if (name === 'default') continue;
    if (value && typeof value === 'object' && value.auth) {
      hookObjects.push({ kind: 'hooks', name, hooks: value });
    } else if (typeof value === 'function') {
      if (/plugin/i.test(name)) {
        pluginFactories.push({ kind: 'factory', name, fn: value });
      } else {
        otherFactories.push({ kind: 'factory', name, fn: value });
      }
    }
  }

  const candidates = [...hookObjects, ...pluginFactories, ...otherFactories];
  if (candidates.length === 0) {
    throw new Error('OpenCode plugin module does not export a plugin factory or auth hook');
  }
  return candidates;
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
    const candidates = collectPluginCandidates(mod, this.pluginPath);

    const ctx = {
      directory: this.cwd,
      worktree: this.cwd,
      project: { id: 'pica-opencode-bridge', worktree: this.cwd },
      client: {
        auth: {
          set: async (input) => {
            const targetProvider = this.authProvider || this.providerOverride || input?.path?.id;
            if (targetProvider && input?.body) {
              this.authStore.setAuth(targetProvider, input.body);
            }
          },
        },
      },
    };

    let hooks = null;
    let lastFactoryError = null;
    for (const candidate of candidates) {
      if (candidate.kind === 'hooks') {
        hooks = candidate.hooks;
        break;
      }
      try {
        const res = await candidate.fn(ctx);
        if (res && typeof res === 'object' && res.auth && typeof res.auth === 'object') {
          hooks = res;
          break;
        }
        // Keep the first non-null result for accurate diagnostics if none provide `auth`.
        if (!hooks && res && typeof res === 'object') {
          hooks = res;
        }
      } catch (err) {
        lastFactoryError = err;
        // If this was the sole or default candidate, propagate its error directly.
        if (candidates.length === 1 || candidate.name === 'default') {
          throw err;
        }
      }
    }

    if (!hooks && lastFactoryError) {
      throw lastFactoryError;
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

  hasAuthMethods() {
    return Array.isArray(this.authHook?.methods) && this.authHook.methods.length > 0;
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
    try {
      const record = this.authStore.getAuth(this.authProvider);
      return scrubSecrets(text, extractSecretsFromAuth(record));
    } catch {
      return scrubSecrets(text);
    }
  }

  #formatMethodsSummary() {
    const methods = Array.isArray(this.authHook?.methods) ? this.authHook.methods : [];
    if (methods.length === 0) return '';
    const items = methods.map((m, idx) => {
      const label = m?.label ? String(m.label) : m?.type ? String(m.type) : 'method';
      const type = m?.type ? String(m.type) : 'unknown';
      return `[${idx}] ${label} (${type})`;
    });
    return ` (methods: ${items.join(', ')})`;
  }

  async getAuthStatus() {
    await this.init();
    const record = await this.getAuth();
    if (!record || typeof record !== 'object') {
      return {
        authenticated: false,
        account_label: null,
        details: `Not authenticated for provider '${this.authProvider}'${this.#formatMethodsSummary()}`,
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
      let expiresIso = '';
      if (
        typeof record.expires === 'number' &&
        Number.isFinite(record.expires) &&
        record.expires > 0
      ) {
        const d = new Date(record.expires);
        if (!Number.isNaN(d.getTime())) {
          expiresIso = d.toISOString();
        }
      }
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

    let methodIndex;
    if (params && Number.isInteger(params.method_index)) {
      methodIndex = params.method_index;
    } else if (typeof params?.api_key === 'string' && params.api_key.trim()) {
      const apiIdx = methods.findIndex((m) => m?.type === 'api');
      methodIndex = apiIdx >= 0 ? apiIdx : 0;
    } else if (
      typeof params?.code === 'string' &&
      params.code.trim() &&
      this.pendingOAuth.size === 1
    ) {
      methodIndex = this.pendingOAuth.keys().next().value;
    } else {
      methodIndex = 0;
    }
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

      const pending = this.pendingOAuth.get(methodIndex);
      let authRes;
      if (!startOnly && pending && (Boolean(code) || pending.method === 'auto')) {
        authRes = pending;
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
      const { type: _t, ...extra } = cbRes;
      await this.setAuth({
        ...extra,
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
