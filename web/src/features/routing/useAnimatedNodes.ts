import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { type AnimatedNode, mergeAnimatedNodes } from './routingGraph';

export function useAnimatedNodes<T extends { id: string }>(
  items: T[],
  exitMs = 280,
  enterMs = 380
): AnimatedNode<T>[] {
  const [nodes, setNodes] = useState<AnimatedNode<T>[]>(() =>
    items.map((item) => ({ id: item.id, item, phase: 'present' }))
  );
  const exitTimersRef = useRef<Map<string, number>>(new Map());
  const enterTimersRef = useRef<Map<string, number>>(new Map());
  const mountedRef = useRef(false);

  useEffect(() => {
    if (!mountedRef.current) {
      mountedRef.current = true;
      setNodes(items.map((item) => ({ id: item.id, item, phase: 'present' })));
      return;
    }
    setNodes((prev) => mergeAnimatedNodes(prev, items));
  }, [items]);

  const phaseSignature = useMemo(
    () => nodes.map((n) => `${n.id}:${n.phase}`).join('|'),
    [nodes]
  );

  useEffect(() => {
    const activeIds = new Set(nodes.map((n) => n.id));

    for (const [id, tid] of exitTimersRef.current) {
      if (!activeIds.has(id)) {
        window.clearTimeout(tid);
        exitTimersRef.current.delete(id);
      }
    }
    for (const [id, tid] of enterTimersRef.current) {
      if (!activeIds.has(id)) {
        window.clearTimeout(tid);
        enterTimersRef.current.delete(id);
      }
    }

    for (const n of nodes) {
      if (n.phase === 'exiting') {
        const enterTid = enterTimersRef.current.get(n.id);
        if (enterTid !== undefined) {
          window.clearTimeout(enterTid);
          enterTimersRef.current.delete(n.id);
        }
        if (!exitTimersRef.current.has(n.id)) {
          const tid = window.setTimeout(() => {
            exitTimersRef.current.delete(n.id);
            setNodes((prev) =>
              prev.filter((x) => !(x.id === n.id && x.phase === 'exiting'))
            );
          }, exitMs);
          exitTimersRef.current.set(n.id, tid);
        }
      } else if (n.phase === 'entering') {
        const exitTid = exitTimersRef.current.get(n.id);
        if (exitTid !== undefined) {
          window.clearTimeout(exitTid);
          exitTimersRef.current.delete(n.id);
        }
        if (!enterTimersRef.current.has(n.id)) {
          const tid = window.setTimeout(() => {
            enterTimersRef.current.delete(n.id);
            setNodes((prev) =>
              prev.map((x) =>
                x.id === n.id && x.phase === 'entering' ? { ...x, phase: 'present' } : x
              )
            );
          }, enterMs);
          enterTimersRef.current.set(n.id, tid);
        }
      } else {
        const exitTid = exitTimersRef.current.get(n.id);
        if (exitTid !== undefined) {
          window.clearTimeout(exitTid);
          exitTimersRef.current.delete(n.id);
        }
        const enterTid = enterTimersRef.current.get(n.id);
        if (enterTid !== undefined) {
          window.clearTimeout(enterTid);
          enterTimersRef.current.delete(n.id);
        }
      }
    }
  }, [phaseSignature, exitMs, enterMs]);

  useEffect(() => {
    return () => {
      for (const tid of exitTimersRef.current.values()) window.clearTimeout(tid);
      for (const tid of enterTimersRef.current.values()) window.clearTimeout(tid);
      exitTimersRef.current.clear();
      enterTimersRef.current.clear();
    };
  }, []);

  return nodes;
}
