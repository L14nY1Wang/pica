import { scrubSecrets } from './auth-store.mjs';

export const MAX_BODY_CHUNK_BYTES = 64 * 1024;
const ALLOWED_SCHEMES = new Set(['http:', 'https:']);
const VERSION_SUFFIX_RE = /(\/v\d+(?:(?:alpha|beta)\d*)?)$/i;
// OpenCode's Vercel AI SDK providers append resource paths directly to `baseURL`
// without prepending `/v1` or `/v1beta`, whereas `pica-gateway` always synthesizes
// a leading version prefix (e.g. `https://plugin.local/v1/responses`).
const SYNTHETIC_LLM_VERSION_PATH_RE =
  /^(\/v\d+(?:(?:alpha|beta)\d*)?)(\/(?:chat\/completions|responses|messages|models(?:\/|$)).*)$/i;

/**
 * Validates that `rawUrl` parses as an `http:` or `https:` URL.
 */
export function validateHttpUrl(rawUrl, label = 'URL') {
  if (typeof rawUrl !== 'string' || !rawUrl.trim()) {
    const err = new Error(`${label} must be a non-empty http(s) URL`);
    err.statusCode = 400;
    throw err;
  }
  let parsed;
  try {
    parsed = new URL(rawUrl.trim());
  } catch {
    const err = new Error(`Invalid ${label}: ${rawUrl}`);
    err.statusCode = 400;
    throw err;
  }
  if (!ALLOWED_SCHEMES.has(parsed.protocol.toLowerCase())) {
    const err = new Error(
      `Disallowed ${label} scheme '${parsed.protocol}'; only http: and https: are allowed`
    );
    err.statusCode = 400;
    throw err;
  }
  return parsed;
}

/**
 * Merges a loader-supplied `baseURL` with the incoming `req.url` following OpenCode /
 * Vercel AI SDK semantics:
 * - Never duplicates trailing/leading API version prefixes (`/v1`, `/v1beta`, `/v1alpha`).
 * - Strips synthetic leading API version prefixes before standard LLM endpoints
 *   (`/chat/completions`, `/responses`, `/messages`, `/models/...`) when `baseURL`
 *   intentionally omits a version segment (e.g. `https://chatgpt.com/backend-api` or
 *   `https://api.githubcopilot.com`).
 */
export function mergeBaseUrl(baseUrlStr, requestUrlStr) {
  const base = validateHttpUrl(baseUrlStr, 'baseURL');
  const reqUrl = validateHttpUrl(requestUrlStr, 'request url');

  const basePath = base.pathname.replace(/\/+$/, '');
  const reqPath = reqUrl.pathname.startsWith('/') ? reqUrl.pathname : `/${reqUrl.pathname}`;

  let effectiveReqPath = reqPath;
  if (basePath && (effectiveReqPath === basePath || effectiveReqPath.startsWith(`${basePath}/`))) {
    effectiveReqPath = effectiveReqPath.slice(basePath.length);
  }

  const syntheticMatch = effectiveReqPath.match(SYNTHETIC_LLM_VERSION_PATH_RE);
  if (syntheticMatch) {
    effectiveReqPath = syntheticMatch[2];
  } else {
    const verMatch = basePath.match(VERSION_SUFFIX_RE);
    if (verMatch) {
      const ver = verMatch[1];
      const verLower = ver.toLowerCase();
      const reqLower = effectiveReqPath.toLowerCase();
      if (reqLower === verLower) {
        effectiveReqPath = '';
      } else if (reqLower.startsWith(`${verLower}/`)) {
        effectiveReqPath = effectiveReqPath.slice(ver.length);
      }
    }
  }

  const merged = new URL(base.origin);
  const joinedPath = `${basePath}${effectiveReqPath}`;
  merged.pathname = joinedPath || '/';

  const mergedParams = new URLSearchParams(base.search);
  for (const key of new Set(reqUrl.searchParams.keys())) {
    mergedParams.delete(key);
  }
  for (const [key, value] of reqUrl.searchParams.entries()) {
    mergedParams.append(key, value);
  }
  const qs = mergedParams.toString();
  merged.search = qs ? `?${qs}` : '';
  return merged;
}

function isTextContentType(contentType) {
  if (!contentType) return true;
  const mime = String(contentType).split(';')[0].trim().toLowerCase();
  return (
    mime === 'application/json' ||
    mime.endsWith('+json') ||
    mime.startsWith('text/') ||
    mime === 'application/x-www-form-urlencoded' ||
    mime === 'application/xml' ||
    mime.endsWith('+xml')
  );
}

function detectApiKeyHeader(headers, targetUrl, providerId) {
  const provider = String(providerId || '').toLowerCase();
  const pathname = targetUrl?.pathname || '';
  if (
    Object.hasOwn(headers, 'anthropic-version') ||
    provider === 'anthropic' ||
    /\/messages$/i.test(pathname)
  ) {
    return { name: 'x-api-key', format: (key) => key };
  }
  if (
    provider === 'google' ||
    provider === 'gemini' ||
    /\/(?:v1(?:beta|alpha)?\/)?models\//i.test(pathname)
  ) {
    return { name: 'x-goog-api-key', format: (key) => key };
  }
  return { name: 'authorization', format: (key) => `Bearer ${key}` };
}

/**
 * Builds a plain lowercase-keyed header object (NOT a `Headers` instance) so
 * real OpenCode plugins using `{ ...init.headers }` object spread preserve
 * `content-type`, `accept`, and custom headers alongside `new Headers(init.headers)`.
 */
function buildRequestHeaders(incomingHeaders, apiKey, targetUrl, providerId) {
  const headers = {};
  if (incomingHeaders && typeof incomingHeaders === 'object') {
    for (const [k, v] of Object.entries(incomingHeaders)) {
      if (v === undefined || v === null) continue;
      const lower = String(k).toLowerCase();
      // Never forward hop-by-hop host/content-length headers across URL rewrite.
      if (lower === 'host' || lower === 'content-length') continue;
      headers[lower] = String(v);
    }
  }
  if (
    typeof apiKey === 'string' &&
    apiKey.trim() &&
    !Object.hasOwn(headers, 'authorization') &&
    !Object.hasOwn(headers, 'x-api-key') &&
    !Object.hasOwn(headers, 'x-goog-api-key')
  ) {
    const { name, format } = detectApiKeyHeader(headers, targetUrl, providerId);
    headers[name] = format(apiKey.trim());
  }
  return headers;
}

function headersToObject(headers) {
  const out = {};
  if (!headers) return out;
  if (typeof headers.forEach === 'function') {
    headers.forEach((value, key) => {
      const lower = String(key).toLowerCase();
      if (Object.hasOwn(out, lower)) {
        out[lower] = `${out[lower]}, ${value}`;
      } else {
        out[lower] = String(value);
      }
    });
    return out;
  }
  if (typeof headers === 'object') {
    for (const [k, v] of Object.entries(headers)) {
      out[String(k).toLowerCase()] = String(v);
    }
  }
  return out;
}

async function emitSlicedBuffer(buf, emitChunk) {
  if (!buf || buf.length === 0) return;
  for (let offset = 0; offset < buf.length; offset += MAX_BODY_CHUNK_BYTES) {
    const slice = buf.subarray(offset, Math.min(offset + MAX_BODY_CHUNK_BYTES, buf.length));
    await emitChunk({
      type: 'body_chunk',
      data_base64: slice.toString('base64'),
    });
  }
}

/**
 * Executes `http.fetch` via the OpenCode `auth.loader` hook and streams `http.chunk` frames:
 * `head` -> bounded `<= 64 KiB` raw `body_chunk` slices -> `end` -> `{ ok: true }`.
 */
export async function executeHttpPassthrough(req, adapter, emitChunk) {
  const extraSecrets = [];
  let loaderResult = {};
  let timer = null;
  let controller = null;
  let abortListener = null;
  let timedOut = false;

  const clearTimer = () => {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  };

  try {
    if (!req || typeof req !== 'object') {
      const err = new Error('http.fetch requires object params');
      err.statusCode = 400;
      throw err;
    }

    const reqParsed = validateHttpUrl(req.url, 'request url');
    const providerId = String(req.provider_id || adapter.getAuthProvider() || 'opencode-provider');
    const providerObj = {
      id: providerId,
      name: providerId,
      models: {},
    };

    const storedAuth = await adapter.getAuth();
    try {
      loaderResult = await adapter.resolveLoaderConfig(providerObj);
    } catch (loaderErr) {
      if (!storedAuth) {
        const msg = loaderErr instanceof Error ? loaderErr.message : String(loaderErr);
        const err = new Error(
          `Not authenticated for provider '${providerId}'; run 'pica plugin login' first (${msg})`
        );
        err.statusCode = 401;
        throw err;
      }
      throw loaderErr;
    }

    const customFetch =
      typeof loaderResult?.fetch === 'function' ? loaderResult.fetch : null;

    let effectiveApiKey = '';
    if (typeof loaderResult?.apiKey === 'string' && loaderResult.apiKey.trim()) {
      effectiveApiKey = loaderResult.apiKey.trim();
    } else if (
      loaderResult?.apiKey === undefined &&
      !customFetch &&
      storedAuth &&
      (storedAuth.type === 'api' ||
        (storedAuth.type !== 'oauth' &&
          (typeof storedAuth.key === 'string' || typeof storedAuth.apiKey === 'string')))
    ) {
      effectiveApiKey = String(storedAuth.key || storedAuth.apiKey || '').trim();
    }
    if (effectiveApiKey) {
      extraSecrets.push(effectiveApiKey);
    }

    const targetUrl =
      typeof loaderResult?.baseURL === 'string' && loaderResult.baseURL.trim()
        ? mergeBaseUrl(loaderResult.baseURL, reqParsed.toString())
        : reqParsed;

    if (targetUrl.hostname.toLowerCase() === 'plugin.local') {
      const err = new Error(
        "Target URL host resolved to 'plugin.local'; configure provider base_url or return baseURL from OpenCode auth.loader"
      );
      err.statusCode = 400;
      throw err;
    }

    const method = String(req.method || 'POST').trim().toUpperCase();
    if (!/^[A-Z]+$/.test(method)) {
      const err = new Error(`Invalid HTTP method: ${method}`);
      err.statusCode = 400;
      throw err;
    }
    const headers = buildRequestHeaders(req.headers, effectiveApiKey, targetUrl, providerId);
    const hasBody =
      method !== 'GET' &&
      method !== 'HEAD' &&
      typeof req.body_base64 === 'string' &&
      req.body_base64.length > 0;
    let body;
    if (hasBody) {
      const rawBody = Buffer.from(req.body_base64, 'base64');
      body = isTextContentType(headers['content-type'])
        ? rawBody.toString('utf8')
        : rawBody;
    }

    const fetchFn = customFetch || globalThis.fetch;

    const fetchInit = {
      method,
      headers,
      redirect: 'manual',
    };
    if (body !== undefined) {
      fetchInit.body = body;
    }

    const timeoutMs =
      typeof req.timeout_ms === 'number' && Number.isFinite(req.timeout_ms) && req.timeout_ms > 0
        ? Math.trunc(req.timeout_ms)
        : 0;
    const isStream = req.stream === true;

    let abortPromise = null;
    const armTimer = () => {
      if (timeoutMs <= 0 || !controller) return;
      clearTimer();
      timer = setTimeout(() => {
        timedOut = true;
        const timeoutErr = new Error(`http.fetch timed out after ${timeoutMs}ms`);
        timeoutErr.name = 'TimeoutError';
        controller.abort(timeoutErr);
      }, timeoutMs);
      timer.unref?.();
    };

    if (timeoutMs > 0) {
      controller = new AbortController();
      fetchInit.signal = controller.signal;
      abortPromise = new Promise((_, reject) => {
        abortListener = () => {
          const reason = controller.signal.reason;
          reject(
            reason instanceof Error
              ? reason
              : Object.assign(new Error(`http.fetch timed out after ${timeoutMs}ms`), {
                  name: 'TimeoutError',
                })
          );
        };
        controller.signal.addEventListener('abort', abortListener, { once: true });
      });
      abortPromise.catch(() => {});
      armTimer();
    }

    const fetchPromise = Promise.resolve().then(() => fetchFn(targetUrl.toString(), fetchInit));
    if (abortPromise) fetchPromise.catch(() => {});
    const response = abortPromise
      ? await Promise.race([fetchPromise, abortPromise])
      : await fetchPromise;

    const status = Number(response?.status);
    if (!Number.isInteger(status) || status < 100 || status > 599) {
      const err = new Error(
        `Upstream returned invalid HTTP status code: ${String(response?.status)}`
      );
      err.statusCode = 502;
      throw err;
    }

    if (isStream) {
      armTimer();
    }

    await emitChunk({
      type: 'head',
      status,
      headers: headersToObject(response.headers),
    });

    if (response.body && typeof response.body.getReader === 'function') {
      const reader = response.body.getReader();
      try {
        while (true) {
          const readPromise = reader.read();
          if (abortPromise) readPromise.catch(() => {});
          const { done, value } = abortPromise
            ? await Promise.race([readPromise, abortPromise])
            : await readPromise;
          if (done) break;
          if (isStream) {
            armTimer();
          }
          if (value && value.byteLength > 0) {
            const buf = Buffer.from(value.buffer, value.byteOffset, value.byteLength);
            await emitSlicedBuffer(buf, emitChunk);
          }
        }
      } catch (streamErr) {
        await reader.cancel().catch(() => {});
        throw streamErr;
      } finally {
        try {
          reader.releaseLock();
        } catch {
          // Ignore lock release errors
        }
      }
    } else if (typeof response.arrayBuffer === 'function') {
      const abPromise = response.arrayBuffer();
      if (abortPromise) abPromise.catch(() => {});
      const ab = abortPromise
        ? await Promise.race([abPromise, abortPromise])
        : await abPromise;
      if (ab && ab.byteLength > 0) {
        await emitSlicedBuffer(Buffer.from(ab), emitChunk);
      }
    }

    await emitChunk({ type: 'end' });
    return { ok: true };
  } catch (err) {
    const rawMsg = err instanceof Error ? err.message : String(err);
    const scrubbed = scrubSecrets(adapter.scrub(rawMsg), extraSecrets);
    const isTimeout = timedOut || err?.name === 'TimeoutError' || err?.name === 'AbortError';
    const rawCode = err?.statusCode;
    const statusCode =
      Number.isInteger(rawCode) && rawCode >= 100 && rawCode <= 599
        ? rawCode
        : isTimeout
          ? 504
          : 502;
    await emitChunk({
      type: 'error',
      message: scrubbed,
      status_code: statusCode,
    });
    return { ok: false };
  } finally {
    clearTimer();
    if (controller && abortListener) {
      controller.signal.removeEventListener('abort', abortListener);
    }
  }
}
