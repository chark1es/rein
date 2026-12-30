/**
 * The Tauri webview's IPC surface, as the view sees it.
 *
 * The view never imports `@tauri-apps/api`; the bundles are built from
 * `apps/ui` and served in a browser too. This module is the one place that
 * knows how to reach the shell: plain `invoke`, plus the event listener
 * handshake Tauri's core plugin expects.
 */

export type TauriInternals = {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
  transformCallback<T>(callback: (payload: T) => void, once?: boolean): number;
};

export function tauriInternals(): TauriInternals | null {
  if (typeof window === "undefined") return null;
  const candidate = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals })
    .__TAURI_INTERNALS__;
  return typeof candidate?.invoke === "function" &&
    typeof candidate.transformCallback === "function"
    ? candidate
    : null;
}

/** The iPhone or iPad app. An iPad may name itself a Mac, which has no touch screen. */
export function isIosApp(): boolean {
  if (!tauriInternals()) return false;
  const { userAgent, maxTouchPoints } = window.navigator;
  return /iPhone|iPad|iPod/.test(userAgent) || (/Macintosh/.test(userAgent) && maxTouchPoints > 1);
}

/** This page's webview label, as the shell set it, or null. */
function windowLabel(): string | null {
  const shell = (
    window as unknown as {
      __TAURI_INTERNALS__?: { metadata?: { currentWebview?: { label?: unknown } } };
    }
  ).__TAURI_INTERNALS__;
  const label = shell?.metadata?.currentWebview?.label;
  return typeof label === "string" ? label : null;
}

/**
 * Subscribes to a shell event; resolves to an unsubscribe function.
 *
 * Tauri delivers `{ event, payload }` to the callback, so listeners receive
 * the payload alone.
 *
 * A window that shows one conversation listens as itself, because a listener
 * for any target also hears what the shell sends the main view: sign-in
 * callbacks, notification taps and captures are the main window's to handle.
 */
export async function listenOnShell<T>(
  event: string,
  listener: (payload: T) => void,
): Promise<() => void> {
  const shell = tauriInternals();
  if (!shell) return () => undefined;
  const handler = shell.transformCallback<{ payload: T }>((message) => listener(message.payload));
  const label = windowLabel();
  const eventId = await shell.invoke<number>("plugin:event|listen", {
    event,
    target: label === null || label === "main" ? { kind: "Any" } : { kind: "AnyLabel", label },
    handler,
  });
  return () => {
    void shell.invoke("plugin:event|unlisten", { event, eventId }).catch(() => undefined);
  };
}
