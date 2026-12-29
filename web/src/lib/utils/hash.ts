/**
 * Extracts `token=<key>` from a URL hash while preserving route fragments such as `#/usage`.
 * Supports `#token=k`, `#/usage&token=k`, `#token=k&/usage`, `#/usage?token=k`.
 */
export function parseHashTokenAndRest(hash: string): {
  token: string | null;
  remainingHash: string;
} {
  if (!hash || hash === '#') return { token: null, remainingHash: '' };
  const raw = hash.startsWith('#') ? hash.slice(1) : hash;
  if (!raw) return { token: null, remainingHash: '' };

  let extracted: string | null = null;
  const decodeToken = (val: string): string | null => {
    const trimmed = val.trim();
    if (!trimmed) return null;
    try {
      return decodeURIComponent(trimmed);
    } catch {
      return trimmed;
    }
  };

  // Handle route with query string inside hash, e.g. `#/usage?token=abc&foo=1`
  const qIdx = raw.indexOf('?');
  if (qIdx >= 0 && raw.startsWith('/')) {
    const routePart = raw.slice(0, qIdx);
    const queryPart = raw.slice(qIdx + 1);
    const keptQuery: string[] = [];
    for (const pair of queryPart.split('&')) {
      if (!pair) continue;
      const eq = pair.indexOf('=');
      const k = eq >= 0 ? pair.slice(0, eq) : pair;
      const v = eq >= 0 ? pair.slice(eq + 1) : '';
      if (k.trim().toLowerCase() === 'token') {
        if (extracted === null) extracted = decodeToken(v);
      } else {
        keptQuery.push(pair);
      }
    }
    const rebuilt = keptQuery.length > 0 ? `${routePart}?${keptQuery.join('&')}` : routePart;
    return {
      token: extracted,
      remainingHash: rebuilt ? `#${rebuilt}` : '',
    };
  }

  const kept: string[] = [];
  for (const pair of raw.split('&')) {
    if (!pair) continue;
    const eq = pair.indexOf('=');
    const k = eq >= 0 ? pair.slice(0, eq) : pair;
    const v = eq >= 0 ? pair.slice(eq + 1) : '';
    if (k.trim().toLowerCase() === 'token') {
      if (extracted === null) extracted = decodeToken(v);
    } else {
      kept.push(pair);
    }
  }
  return {
    token: extracted,
    remainingHash: kept.length > 0 ? `#${kept.join('&')}` : '',
  };
}

/**
 * Computes the destination URL when a gateway restart changes the listening port;
 * returns `null` when the port is unchanged and a same-origin reload suffices.
 */
export function buildRestartRedirectUrl(
  currentHref: string,
  targetPort: number | null | undefined,
  token: string | null
): string | null {
  if (!targetPort || !Number.isInteger(targetPort) || targetPort < 1 || targetPort > 65535) {
    return null;
  }
  let url: URL;
  try {
    url = new URL(currentHref);
  } catch {
    return null;
  }
  const currentPort = url.port
    ? Number(url.port)
    : url.protocol === 'https:'
      ? 443
      : 80;
  if (currentPort === targetPort) {
    return null;
  }
  url.port = String(targetPort);

  const cleanToken = token?.trim() || null;
  if (cleanToken) {
    const { remainingHash } = parseHashTokenAndRest(url.hash);
    const encoded = encodeURIComponent(cleanToken);
    if (remainingHash.startsWith('#/')) {
      const sep = remainingHash.includes('?') ? '&' : '?';
      url.hash = `${remainingHash}${sep}token=${encoded}`;
    } else {
      url.hash = `#token=${encoded}`;
    }
  }
  return url.toString();
}

/**
 * Resolves a tab ID from a URL hash like `#/usage` or `#/quotas?foo=1`.
 */
export function parseTabFromHash<T extends string>(
  hash: string,
  validTabs: readonly T[],
  fallback: T
): T {
  const raw = (hash || '').replace(/^#/, '').trim();
  if (!raw) return fallback;
  const cleaned = raw.replace(/^\/+/, '').split(/[?&/]/)[0]?.trim().toLowerCase();
  if (!cleaned) return fallback;
  for (const t of validTabs) {
    if (t === cleaned) return t;
  }
  return fallback;
}
