import { useEffect, useState } from 'preact/hooks';
import { ApiError, api } from './api';

// ---------- Website Favicon Cache ----------

const webIconCache = new Map<string, string | null>();
const inFlight = new Map<string, Promise<void>>();
const listeners = new Set<() => void>();

function notifyWebIconListeners(): void {
  for (const fn of listeners) fn();
}

function ensureProviderWebIcon(providerId: string): void {
  if (!providerId) return;
  if (webIconCache.has(providerId)) return;
  if (inFlight.has(providerId)) return;

  const task = api
    .getProviderIcon(providerId)
    .then((res) => {
      const url = res && res.found && res.data_url ? res.data_url : null;
      webIconCache.set(providerId, url);
    })
    .catch((err) => {
      if (!(err instanceof ApiError && err.status === 401)) {
        webIconCache.set(providerId, null);
      }
    })
    .finally(() => {
      inFlight.delete(providerId);
      notifyWebIconListeners();
    });

  inFlight.set(providerId, task);
}

export function invalidateProviderWebIcon(
  providerId: string,
  dataUrl?: string | null
): void {
  const id = (providerId || '').trim();
  if (!id) return;
  if (dataUrl === undefined) {
    webIconCache.delete(id);
    inFlight.delete(id);
  } else {
    webIconCache.set(id, dataUrl || null);
    inFlight.delete(id);
  }
  notifyWebIconListeners();
}

export function useProviderWebIcon(providerId: string, enabled = true): string | null {
  const [, setTick] = useState(0);
  const id = (providerId || '').trim();

  useEffect(() => {
    if (!enabled || !id) return;
    let active = true;
    const onChange = () => {
      if (active) setTick((t) => t + 1);
    };
    listeners.add(onChange);
    if (!webIconCache.has(id)) {
      ensureProviderWebIcon(id);
    }
    return () => {
      active = false;
      listeners.delete(onChange);
    };
  }, [id, enabled]);

  if (!enabled || !id) return null;
  return webIconCache.get(id) ?? null;
}
