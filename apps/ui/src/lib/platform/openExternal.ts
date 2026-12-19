import { noteHandOff } from "./otaSafeApply";

/**
 * Opens an absolute web link outside the app.
 *
 * The desktop and phone shells hand the URL to the OS browser through the
 * opener plugin; a plain browser opens a new tab with `noopener`. The preview
 * frame never navigates itself: it has an opaque origin and no popup grant.
 */
export async function openExternalUrl(url: string): Promise<void> {
  if (!/^https?:\/\//i.test(url)) return;
  if (typeof window === "undefined") return;
  // The person comes back to this page from the browser (a sign-in): the
  // phone must not switch interfaces on that return (`otaSafeApply.ts`).
  noteHandOff();

  const internals = (
    window as unknown as {
      __TAURI_INTERNALS__?: {
        invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
      };
    }
  ).__TAURI_INTERNALS__;

  if (internals) {
    try {
      await internals.invoke("plugin:opener|open_url", { url });
      return;
    } catch {
      // Fall through to a tab; the shell may not expose the plugin.
    }
  }
  window.open(url, "_blank", "noopener,noreferrer");
}

type Invoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

/** Schemes a new-window link hands to the system, as the opener plugin's own handler did. */
const SYSTEM_SCHEMES = new Set(["http:", "https:", "mailto:", "tel:"]);

/**
 * Hands the main view's new-window links (`target="_blank"`, or a
 * Ctrl/Shift-click) to the system browser through the opener plugin.
 *
 * The desktop shell turns the plugin's own injected click handler off: it
 * would run in every webview, the built-in browser's tabs too, and cancel
 * their new-tab links before asking for a permission tabs lack (ADR-148).
 * This does the same job in the main view alone. Like the plugin's, it
 * listens in the bubble phase, so a handler that already took the click wins.
 */
export function installExternalLinks(target: Window, invoke: Invoke): () => void {
  const onClick = (event: MouseEvent) => {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.altKey) return;
    const anchor = event
      .composedPath()
      .find(
        (node): node is HTMLAnchorElement =>
          typeof (node as Node).nodeName === "string" &&
          (node as Node).nodeName.toUpperCase() === "A",
      );
    if (!anchor?.href) return;
    const targetName =
      anchor.getAttribute("target") ??
      anchor.ownerDocument.querySelector("base[target]")?.getAttribute("target");
    if (targetName !== "_blank" && !event.ctrlKey && !event.shiftKey) return;
    let url: URL;
    try {
      url = new URL(anchor.href);
    } catch {
      return;
    }
    if (!SYSTEM_SCHEMES.has(url.protocol)) return;
    event.preventDefault();
    void invoke("plugin:opener|open_url", { url: url.href }).catch(() => undefined);
  };
  target.addEventListener("click", onClick);
  return () => target.removeEventListener("click", onClick);
}

/** Installs `installExternalLinks` in the desktop shell's main view; nothing elsewhere. */
export function bootExternalLinks(): void {
  if (typeof window === "undefined") return;
  const internals = (window as unknown as { __TAURI_INTERNALS__?: { invoke?: Invoke } })
    .__TAURI_INTERNALS__;
  if (typeof internals?.invoke !== "function") return;
  // The phone shell keeps the plugin's own handler; it has no browser tabs.
  if (/Android|iPhone|iPad|iPod/i.test(window.navigator.userAgent)) return;
  const invoke = internals.invoke.bind(internals);
  installExternalLinks(window, invoke);
}
