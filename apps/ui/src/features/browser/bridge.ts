/**
 * The desktop shell's browser tabs (ADR-148): child webviews of the main
 * window that the view places over the Browser tab. The phone, the hosted web
 * app and the plain browser build have no such shell; demo mode draws its
 * pages itself (`features/browser/demoBridge.ts`).
 */

import { secretShell } from "@/lib/platform/secrets";
import { listenOnShell, tauriInternals } from "@/lib/platform/tauri";
import { evaluateCall, type PageMethod, pageCall } from "./pageRuntime";
import type { Appearance, PageDialog, TabDownload } from "./tabs";

/** Where a tab's page sits, in the view's CSS pixels. */
export type TabLayout = {
  x: number;
  y: number;
  width: number;
  height: number;
  zoom: number;
  visible: boolean;
};

/** News about a tab from the shell. */
export type TabEvent =
  | { kind: "loading"; tab: string; url: string }
  | { kind: "loaded"; tab: string; url: string }
  | { kind: "title"; tab: string; title: string }
  | { kind: "new_window"; tab: string; url: string }
  /** An agent's page opened a dialog and waits for `dialog` with this `id`. */
  | {
      kind: "dialog";
      tab: string;
      id: number;
      dialog: PageDialog["kind"];
      message: string;
      default_text?: string | null;
    }
  /**
   * A navigation the shell cancelled. `top` is whether it was the page's own
   * navigation: true on Windows, unknown (null) on macOS, which asks about
   * every frame's.
   */
  | { kind: "blocked"; tab: string; url: string; reason: string; top?: boolean | null }
  /** The page sent a file (ADR-259); `id` names it once the shell saves it. */
  | { kind: "download"; tab: string; state: TabDownload["state"]; name: string; id: number | null }
  /** The person pressed one of the chords `keys` asked for while the page had the keyboard. */
  | { kind: "key"; tab: string; chord: string }
  /** How many matches `find`'s text has now, and which one shows, from 1 (Windows, ADR-271). */
  | { kind: "found"; tab: string; current: number | null; total: number };

/**
 * Where a tab's pages may go, held and enforced by the shell on every
 * navigation (`browser_url.rs` `Policy`).
 */
export type NavPolicy = {
  /** Any loopback port (a person's tab on a thread of this same computer). */
  any_loopback: boolean;
  /** Otherwise, the loopback ports it may load: the thread's forwards, or an agent's listed ports. */
  loopback_ports: number[];
  /** Private and link-local addresses (never for a thread on another computer). */
  private: boolean;
  /**
   * The tab's loopback names go to the shell's SOCKS listener (ADR-216):
   * `0.0.0.0` and `::` are then refused as not forwarded, for the view to send
   * to `localhost`. Older shells ignore it, and never get such a tab.
   */
  proxied?: boolean;
};

export type BrowserCapabilities = {
  supported: boolean;
  screenshots: boolean;
  /** Whether an agent's tab can be kept from storing anything; agents are hosted only then. */
  private_tabs?: boolean;
  /** Whether an agent's page's dialogs wait for an answer (`dialog`, ADR-275). */
  dialogs?: boolean;
  /** Whether an agent's tab can be shown light or dark (`appearance`, ADR-275). */
  appearance?: boolean;
  /** Whether a tab can send its loopback names to a SOCKS listener (ADR-216). */
  socks?: boolean;
  /**
   * The only loopback names a proxied tab may load (a Mac: the two its probe
   * proves); any other loads as `localhost`. Absent: every loopback name.
   */
  socks_hosts?: string[] | null;
  /** Whether `find` works (ADR-271); an older shell and demo mode have none. */
  find?: boolean;
};

/** How a tab opens: whose it is, where its pages may go, and its document-start script. */
export type OpenOptions = {
  /** Keeps nothing between page visits (an agent's tab). */
  ephemeral: boolean;
  policy: NavPolicy;
  /** Runs at the start of every document in every frame (an agent's input lock). */
  initScript?: string | null;
  /** The shell's SOCKS listener its loopback names go to (`socks.ts`), if any. */
  proxy?: string | null;
};

export interface BrowserBridge {
  readonly kind: "native" | "demo";
  capabilities(): Promise<BrowserCapabilities>;
  open(tab: string, url: string, layout: TabLayout, options: OpenOptions): Promise<void>;
  /** Sets where a tab's pages may go from now on. */
  policy(tab: string, policy: NavPolicy): Promise<void>;
  layout(tab: string, layout: TabLayout): Promise<void>;
  navigate(tab: string, url: string): Promise<void>;
  go(tab: string, step: -1 | 1): Promise<void>;
  reload(tab: string): Promise<void>;
  focus(tab: string): Promise<void>;
  /** Calls the page runtime (`pageRuntime.ts`) in the tab; resolves to its answer. */
  call(tab: string, method: PageMethod, args?: unknown): Promise<unknown>;
  /** Runs an agent's script in the tab, under the page runtime's guard. */
  evaluate(tab: string, script: string): Promise<unknown>;
  /** Answers the dialog `id` a page has open. */
  dialog(tab: string, id: number, accept: boolean, text: string | null): Promise<void>;
  /** Shows an agent's page light, dark, or as the desktop is. */
  appearance(tab: string, scheme: Appearance): Promise<void>;
  screenshot(tab: string): Promise<Blob>;
  /**
   * Finds `text` in the tab's page with the webview's own search (ADR-271): a
   * new search when `fresh`, else the next match, or with `back` the one
   * before; empty text ends it. Answers whether there is one, or null when
   * `found` events tell.
   */
  find(
    tab: string,
    text: string,
    options: { back: boolean; fresh: boolean },
  ): Promise<boolean | null>;
  /**
   * The chords (`formatChord`) the shell takes from a page that has the
   * keyboard and reports as `key` events (ADR-259); true gives the keyboard
   * back to rein's view first. An older shell takes none.
   */
  keys(chords: Record<string, boolean>): Promise<void>;
  /** Shows a saved download in the Finder or Explorer. */
  showDownload(id: number): Promise<void>;
  close(tab: string): Promise<void>;
  closeAll(): Promise<void>;
  listen(listener: (event: TabEvent) => void): () => void;
}

/** The shell's refusal for a URL it never loads (`refused:<code>`). */
export function refusalCode(error: unknown): string | null {
  const text = error instanceof Error ? error.message : String(error);
  const match = /^refused:([a-z_]+)$/.exec(text.trim());
  return match?.[1] ?? null;
}

/** The answer `browser_eval` gives: JSON text, or `null`/empty for nothing. */
export function parseEvalResult(text: string): unknown {
  if (!text) return null;
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

/** The desktop's bridge, or null off the desktop shell. */
export function nativeBrowserBridge(): BrowserBridge | null {
  if (typeof window === "undefined" || secretShell() !== "desktop") return null;
  const shell = tauriInternals();
  if (!shell) return null;
  return {
    kind: "native",
    capabilities: async () => {
      try {
        return await shell.invoke<BrowserCapabilities>("browser_capabilities");
      } catch {
        // An older shell has no browser.
        return { supported: false, screenshots: false, private_tabs: false };
      }
    },
    open: async (tab, url, layout, options) => {
      await shell.invoke("browser_open", {
        tab,
        url,
        layout,
        ephemeral: options.ephemeral,
        policy: options.policy,
        initScript: options.initScript ?? null,
        proxy: options.proxy ?? null,
      });
    },
    policy: async (tab, policy) => {
      await shell.invoke("browser_policy", { tab, policy });
    },
    layout: async (tab, layout) => {
      await shell.invoke("browser_layout", { tab, layout });
    },
    navigate: async (tab, url) => {
      await shell.invoke("browser_navigate", { tab, url });
    },
    go: async (tab, step) => {
      await shell.invoke("browser_go", { tab, step });
    },
    reload: async (tab) => {
      await shell.invoke("browser_reload", { tab });
    },
    focus: async (tab) => {
      await shell.invoke("browser_focus", { tab });
    },
    call: async (tab, method, args) =>
      parseEvalResult(
        await shell.invoke<string>("browser_eval", { tab, script: pageCall(method, args) }),
      ),
    evaluate: async (tab, script) =>
      parseEvalResult(
        await shell.invoke<string>("browser_eval", { tab, script: evaluateCall(script) }),
      ),
    dialog: async (tab, id, accept, text) => {
      await shell.invoke("browser_dialog", { tab, id, accept, text });
    },
    appearance: async (tab, scheme) => {
      await shell.invoke("browser_appearance", { tab, scheme });
    },
    screenshot: async (tab) => {
      const bytes = await shell.invoke<ArrayBuffer | number[]>("browser_screenshot", { tab });
      const data = Array.isArray(bytes) ? Uint8Array.from(bytes) : new Uint8Array(bytes);
      return new Blob([data], { type: "image/png" });
    },
    find: async (tab, text, { back, fresh }) =>
      shell.invoke<boolean | null>("browser_find", { tab, text, back, fresh }),
    keys: async (chords) => {
      await shell.invoke("browser_keys", { chords });
    },
    showDownload: async (id) => {
      await shell.invoke("browser_show_download", { id });
    },
    close: async (tab) => {
      await shell.invoke("browser_close", { tab });
    },
    closeAll: async () => {
      await shell.invoke("browser_close_all");
    },
    listen: (listener) => {
      let off: (() => void) | null = null;
      let stopped = false;
      void listenOnShell<TabEvent>("rein://browser", listener).then((unlisten) => {
        if (stopped) unlisten();
        else off = unlisten;
      });
      return () => {
        stopped = true;
        off?.();
      };
    },
  };
}
