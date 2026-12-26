/**
 * Demo mode's browser (ADR-148): no shell, so the Browser tab draws demo
 * pages itself, in a shadow root inside the pane, and runs the same page
 * runtime against them. A thread's `localhost` shows ADR-158's demo server
 * page; any other address shows a page that says the demo loads no real
 * sites. Nothing is fetched.
 */

import { demoServerPage } from "@/features/servers/demoPage";
import { i18n } from "@/lib/i18n";
import { loopbackPort } from "./address";
import type { BrowserBridge, TabEvent } from "./bridge";
import { demoPageApi, type PageApi } from "./pageRuntime";

type DemoTab = { history: string[]; index: number; host: HTMLElement | null; api: PageApi | null };

const tabs = new Map<string, DemoTab>();
const listeners = new Set<(event: TabEvent) => void>();
const hostListeners = new Set<() => void>();

function emit(event: TabEvent): void {
  for (const listener of [...listeners]) listener(event);
}

function escapeHtml(text: string): string {
  return text.replace(
    /[&<>"]/g,
    (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c] ?? c,
  );
}

/** The demo page for `url`, as a full HTML document. */
export function demoDocument(url: string): string {
  const port = loopbackPort(url);
  if (port !== null) return demoServerPage(port);
  const t = i18n.getFixedT(null, "browser");
  return `<!doctype html><html><head><title>${escapeHtml(t("demo.title"))}</title><style>
:root{color-scheme:light;font:14px/1.5 ui-sans-serif,system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;color:#1d2433;background:#fff}
body{margin:0;display:grid;place-items:center;min-height:100%}
main{max-width:420px;padding:40px 24px;text-align:center}
h1{font-size:17px;margin:0 0 6px}p{margin:0;color:#6b7385}code{font:12px ui-monospace,monospace;color:#1d2433}
</style></head><body><main><h1>${escapeHtml(t("demo.title"))}</h1><p>${escapeHtml(t("demo.body"))}</p><p><code>${escapeHtml(url)}</code></p></main></body></html>`;
}

/**
 * Splits a demo document into what a shadow root can hold: its styles, with
 * `:root` and `body` aimed at the root's host and wrapper, and its body.
 */
export function shadowParts(html: string): { css: string; body: string; title: string } {
  const css = [...html.matchAll(/<style>([\s\S]*?)<\/style>/g)]
    .map((match) => match[1] ?? "")
    .join("\n")
    // A host's own styles lose to the app's, so the page's root rules go on
    // the wrapper with its body's.
    .replace(/:root\s*\{/g, ".page{")
    .replace(/(^|[}\s])body\s*\{/g, "$1.page{");
  const body = /<body[^>]*>([\s\S]*?)<\/body>/.exec(html)?.[1] ?? "";
  const title = /<title>([\s\S]*?)<\/title>/.exec(html)?.[1] ?? "";
  return { css, body, title };
}

function current(tab: DemoTab): string {
  return tab.history[tab.index] ?? "about:blank";
}

function show(id: string, tab: DemoTab): void {
  const url = current(tab);
  queueMicrotask(() => {
    emit({ kind: "loading", tab: id, url });
    const { title } = shadowParts(demoDocument(url));
    emit({ kind: "title", tab: id, title: title.replace(/&amp;/g, "&") });
    emit({ kind: "loaded", tab: id, url });
  });
  for (const listener of [...hostListeners]) listener();
}

/** What the pane draws for a demo tab: its URL (the pane renders the parts). */
export function demoTabUrl(id: string): string | null {
  const tab = tabs.get(id);
  return tab ? current(tab) : null;
}

/** Re-renders demo pages when a tab's page changes. */
export function onDemoPages(listener: () => void): () => void {
  hostListeners.add(listener);
  return () => {
    hostListeners.delete(listener);
  };
}

/** The pane hands over the element a demo tab's page is drawn in. */
export function attachDemoHost(
  id: string,
  host: HTMLElement | null,
  root: ShadowRoot | null,
): void {
  const tab = tabs.get(id);
  if (!tab) return;
  tab.host = host;
  tab.api = host && root ? demoPageApi(root, host) : null;
}

/** Draws a demo page's shadow content onto a PNG, as the shell would capture it. */
async function capture(host: HTMLElement): Promise<Blob> {
  const width = Math.max(1, host.clientWidth);
  const height = Math.max(1, host.clientHeight);
  const root = host.shadowRoot;
  const markup = new XMLSerializer().serializeToString(
    Object.assign(document.createElement("div"), {
      innerHTML: root?.innerHTML.replace(/:host\{/g, ".host{") ?? "",
    }),
  );
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}"><foreignObject width="100%" height="100%"><div xmlns="http://www.w3.org/1999/xhtml" class="host" style="width:${width}px;height:${height}px;overflow:hidden;background:#fff">${markup}</div></foreignObject></svg>`;
  const image = new Image();
  image.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
  await image.decode();
  const scale = window.devicePixelRatio || 1;
  const canvas = document.createElement("canvas");
  canvas.width = Math.round(width * scale);
  canvas.height = Math.round(height * scale);
  const context = canvas.getContext("2d");
  // i18n-ignore-next-line: a developer-facing failure
  if (!context) throw new Error("no 2D canvas");
  context.scale(scale, scale);
  context.drawImage(image, 0, 0, width, height);
  const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  // i18n-ignore-next-line: a developer-facing failure
  if (!blob) throw new Error("the demo page could not be captured");
  return blob;
}

export function demoBrowserBridge(): BrowserBridge {
  const tabOf = (id: string): DemoTab => {
    const tab = tabs.get(id);
    // i18n-ignore-next-line: a developer-facing failure
    if (!tab) throw new Error("that tab is closed");
    return tab;
  };
  return {
    kind: "demo",
    capabilities: async () => ({ supported: true, screenshots: true, private_tabs: true }),
    open: async (id, url) => {
      const tab: DemoTab = { history: [url], index: 0, host: null, api: null };
      tabs.set(id, tab);
      show(id, tab);
    },
    layout: async () => undefined,
    policy: async () => undefined,
    navigate: async (id, url) => {
      const tab = tabOf(id);
      tab.history = [...tab.history.slice(0, tab.index + 1), url];
      tab.index = tab.history.length - 1;
      show(id, tab);
    },
    go: async (id, step) => {
      const tab = tabOf(id);
      const next = tab.index + step;
      if (next < 0 || next >= tab.history.length) return;
      tab.index = next;
      show(id, tab);
    },
    reload: async (id) => show(id, tabOf(id)),
    focus: async () => undefined,
    call: async (id, method, args) => {
      const api = tabOf(id).api;
      if (!api) return { error: "not_shown" };
      return api[method](args);
    },
    // Demo mode has no agents, and its pages open no dialogs.
    evaluate: async () => ({ error: "no_script" }),
    dialog: async () => undefined,
    appearance: async () => undefined,
    screenshot: async (id) => {
      const host = tabOf(id).host;
      // i18n-ignore-next-line: a developer-facing failure
      if (!host) throw new Error("the demo page is not on screen");
      return capture(host);
    },
    find: async () => null,
    keys: async () => undefined,
    showDownload: async () => undefined,
    close: async (id) => {
      tabs.delete(id);
    },
    closeAll: async () => {
      tabs.clear();
    },
    listen: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}
