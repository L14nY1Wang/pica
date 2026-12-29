import { useEffect, useRef, useState } from 'preact/hooks';

export interface PollingScheduler {
  now: () => number;
  setInterval: (cb: () => void, ms: number) => unknown;
  clearInterval: (id: unknown) => void;
}

const DEFAULT_SCHEDULER: PollingScheduler = {
  now: () => Date.now(),
  setInterval: (cb, ms) => globalThis.setInterval(cb, ms),
  clearInterval: (id) =>
    globalThis.clearInterval(id as ReturnType<typeof setInterval>),
};

export function shouldCatchUpOnVisible(
  lastSuccessAt: number | null,
  nowMs: number,
  intervalMs: number
): boolean {
  if (intervalMs <= 0) return false;
  if (lastSuccessAt === null) return true;
  return nowMs - lastSuccessAt >= intervalMs;
}

export interface PollingController {
  sync: (enabled: boolean, intervalMs: number, visible: boolean) => void;
  dispose: () => void;
  getLastSuccessAt: () => number | null;
}

export function createPollingController(
  getFn: () => (signal: AbortSignal) => void | Promise<void>,
  initialVisible = true,
  scheduler: PollingScheduler = DEFAULT_SCHEDULER
): PollingController {
  let lastSuccessAt: number | null = scheduler.now();
  let wasHidden = !initialVisible;
  let stopSession: (() => void) | null = null;

  const stop = () => {
    if (stopSession) {
      stopSession();
      stopSession = null;
    }
  };

  const sync = (enabled: boolean, intervalMs: number, visible: boolean) => {
    stop();
    if (!enabled || intervalMs <= 0) return;
    if (!visible) {
      wasHidden = true;
      return;
    }

    let disposed = false;
    let inFlight = false;
    let controller: AbortController | null = null;

    const run = async () => {
      if (disposed || inFlight) return;
      inFlight = true;
      const ac = new AbortController();
      controller = ac;
      try {
        await getFn()(ac.signal);
        if (!ac.signal.aborted) {
          lastSuccessAt = scheduler.now();
        }
      } catch {
        // Callers handle errors; prevent unhandled rejections on abort
      } finally {
        if (controller === ac) controller = null;
        inFlight = false;
      }
    };

    const returningFromHidden = wasHidden;
    wasHidden = false;

    if (
      returningFromHidden &&
      shouldCatchUpOnVisible(lastSuccessAt, scheduler.now(), intervalMs)
    ) {
      void run();
    }

    const timerId = scheduler.setInterval(() => void run(), intervalMs);

    stopSession = () => {
      disposed = true;
      scheduler.clearInterval(timerId);
      controller?.abort();
      controller = null;
    };
  };

  return {
    sync,
    dispose: stop,
    getLastSuccessAt: () => lastSuccessAt,
  };
}

function readDocumentVisible(): boolean {
  return typeof document === 'undefined' || document.visibilityState !== 'hidden';
}

export function useMountedRef(): { readonly current: boolean } {
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);
  return mountedRef;
}

function useDocumentVisible(): boolean {
  const [visible, setVisible] = useState<boolean>(readDocumentVisible);

  useEffect(() => {
    if (typeof document === 'undefined') return;
    const onVisibilityChange = () =>
      setVisible(document.visibilityState !== 'hidden');
    document.addEventListener('visibilitychange', onVisibilityChange);
    return () =>
      document.removeEventListener('visibilitychange', onVisibilityChange);
  }, []);

  return visible;
}

export function usePolling(
  fn: (signal: AbortSignal) => void | Promise<void>,
  intervalMs: number,
  enabled = true
): void {
  const visible = useDocumentVisible();
  const fnRef = useRef(fn);
  fnRef.current = fn;
  const controllerRef = useRef<PollingController | null>(null);
  if (!controllerRef.current) {
    controllerRef.current = createPollingController(() => fnRef.current, visible);
  }

  useEffect(() => {
    const ctrl = controllerRef.current!;
    ctrl.sync(enabled, intervalMs, visible);
    return () => ctrl.dispose();
  }, [enabled, intervalMs, visible]);
}
