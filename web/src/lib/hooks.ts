import { useCallback, useEffect, useRef, useState } from 'preact/hooks';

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

export function useDocumentVisible(): boolean {
  const [visible, setVisible] = useState<boolean>(readDocumentVisible);

  useEffect(() => {
    if (typeof document === 'undefined') return;
    const onVisibilityChange = () => setVisible(document.visibilityState !== 'hidden');
    document.addEventListener('visibilitychange', onVisibilityChange);
    return () => document.removeEventListener('visibilitychange', onVisibilityChange);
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
  const lastRunAtRef = useRef<number>(Date.now());
  const wasHiddenRef = useRef<boolean>(!visible);

  useEffect(() => {
    if (!enabled || intervalMs <= 0) return;
    if (!visible) {
      wasHiddenRef.current = true;
      return;
    }

    let disposed = false;
    let inFlight = false;
    let controller: AbortController | null = null;

    const run = async () => {
      if (disposed || inFlight) return;
      inFlight = true;
      lastRunAtRef.current = Date.now();
      const ac = new AbortController();
      controller = ac;
      try {
        await fnRef.current(ac.signal);
      } catch {
        // Callers handle errors; prevent unhandled rejections on abort
      } finally {
        if (controller === ac) controller = null;
        inFlight = false;
      }
    };

    const returningFromHidden = wasHiddenRef.current;
    wasHiddenRef.current = false;

    if (returningFromHidden && Date.now() - lastRunAtRef.current >= intervalMs) {
      void run();
    }

    const timerId = window.setInterval(() => void run(), intervalMs);

    return () => {
      disposed = true;
      window.clearInterval(timerId);
      controller?.abort();
      controller = null;
    };
  }, [enabled, intervalMs, visible]);
}

export function useAsyncAction<T extends (...args: any[]) => Promise<any>>(fn: T): {
  run: (...args: Parameters<T>) => Promise<Awaited<ReturnType<T>> | undefined>;
  pending: boolean;
} {
  const [pending, setPending] = useState(false);
  const mountedRef = useMountedRef();
  const inFlightRef = useRef(false);
  const fnRef = useRef(fn);
  fnRef.current = fn;

  const run = useCallback(
    async (...args: Parameters<T>): Promise<Awaited<ReturnType<T>> | undefined> => {
      if (inFlightRef.current) return undefined;
      inFlightRef.current = true;
      setPending(true);
      try {
        return (await fnRef.current(...args)) as Awaited<ReturnType<T>>;
      } finally {
        inFlightRef.current = false;
        if (mountedRef.current) setPending(false);
      }
    },
    [mountedRef]
  );

  return { run, pending };
}
