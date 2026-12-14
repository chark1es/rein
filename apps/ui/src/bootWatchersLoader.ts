const BOOT_WATCHER_RETRY_DELAYS_MS = [1_000, 3_000, 10_000];

/**
 * Loads and starts post-paint background watchers, retrying if the dynamic
 * import fails transiently (e.g. a brief network blip on `/app/`). Returns a
 * cleanup function that cancels any pending retry timer or online listener.
 */
export function loadBootWatchers(
  loader: () => Promise<{ startBootWatchers: () => void }> = () => import("./bootWatchers"),
  delays: readonly number[] = BOOT_WATCHER_RETRY_DELAYS_MS,
): () => void {
  let cancelled = false;
  let started = false;
  let attempt = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const clearTimer = () => {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  };

  const onOnline = () => {
    if (!started && !cancelled) void run();
  };

  const run = async () => {
    if (cancelled || started) return;
    clearTimer();
    try {
      const { startBootWatchers } = await loader();
      if (cancelled || started) return;
      started = true;
      if (typeof window !== "undefined") window.removeEventListener("online", onOnline);
      startBootWatchers();
    } catch {
      if (cancelled || started) return;
      const delay = delays[attempt];
      attempt += 1;
      if (delay !== undefined) {
        timer = setTimeout(() => void run(), delay);
      }
    }
  };

  if (typeof window !== "undefined") window.addEventListener("online", onOnline);
  void run();

  return () => {
    cancelled = true;
    clearTimer();
    if (typeof window !== "undefined") window.removeEventListener("online", onOnline);
  };
}
