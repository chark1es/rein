/**
 * Whether the interface has drawn without a caught render error.
 *
 * The app and region error boundaries report every failure they catch here.
 * The phone uses it to confirm a downloaded interface (ADR-120) only once the
 * shell has run for a few seconds without one: a bundle that draws its first
 * frame and then fails as data arrives stays on probation, so the next launch
 * goes back to the interface that worked.
 */

let crashes = 0;
const listeners = new Set<() => void>();

/** Called by an error boundary that caught a render error. */
export function noteRenderCrash(): void {
  crashes += 1;
  for (const listener of [...listeners]) listener();
}

/** How many render errors were caught since the page loaded. */
export function renderCrashCount(): number {
  return crashes;
}

/** How long the shell must run without a caught render error to count as healthy. */
export const HEALTHY_AFTER_MS = 5_000;

/**
 * Resolves once `ms` pass with no render error caught; rejects as soon as one
 * is, or at once when one already was.
 */
export function waitForQuietRender(ms: number = HEALTHY_AFTER_MS): Promise<void> {
  return new Promise((resolve, reject) => {
    if (crashes > 0) {
      // i18n-ignore-next-line: a developer-facing reason, never shown
      reject(new Error("a render error was caught"));
      return;
    }
    const onCrash = () => {
      window.clearTimeout(timer);
      listeners.delete(onCrash);
      // i18n-ignore-next-line: a developer-facing reason, never shown
      reject(new Error("a render error was caught"));
    };
    const timer = window.setTimeout(() => {
      listeners.delete(onCrash);
      resolve();
    }, ms);
    listeners.add(onCrash);
  });
}

export function resetRenderHealthForTests(): void {
  crashes = 0;
  listeners.clear();
}
