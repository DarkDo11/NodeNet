import { useEffect } from "react";

/** Schedule the next poll after the previous request settles, never on top of it. */
export function useSerialPoll(task: () => Promise<void>, intervalMs: number, enabled: boolean) {
  useEffect(() => {
    if (!enabled) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const run = async () => {
      try { await task(); }
      catch { /* Polling actions expose errors in their stores; keep retry scheduling alive. */ }
      finally { if (!stopped) timer = setTimeout(() => void run(), intervalMs); }
    };
    void run();
    return () => { stopped = true; clearTimeout(timer); };
  }, [enabled, intervalMs, task]);
}
