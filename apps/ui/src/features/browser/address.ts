/**
 * What the browser's address bar accepts, and how a thread's `localhost`
 * reaches another computer (ADR-148).
 *
 * The address bar takes a URL (`https://example.com/a`), a host
 * (`example.com`, `localhost:5173`, `127.0.0.1:8000/api`) or a bare port
 * (`5173`, `:5173`). Loopback hosts and `.localhost`, `.local` and `.test`
 * names get `http:`; anything else gets `https:`. Text that is not an address
 * is refused with a reason: the browser has no search engine.
 *
 * A tab loads plain web pages only, the same rule the desktop shell enforces
 * (`browser_url.rs`): `file:`, `data:`, `javascript:` and every other scheme
 * are refused here, before the shell refuses them again.
 *
 * A thread's dev server on another computer is reached through a local
 * forward (ADR-158): the tab loads `http://127.0.0.1:<forward>/path` while the
 * address bar and the agent keep seeing `http://localhost:<port>/path`.
 */

export type AddressRefusal = "empty" | "notAddress" | "scheme";

export type AddressResult = { ok: true; url: string } | { ok: false; reason: AddressRefusal };

const LOOPBACK = new Set(["localhost", "127.0.0.1", "[::1]", "::1"]);

/** Whether `host` (as a URL gives it) is this computer's loopback. */
export function isLoopbackHost(host: string): boolean {
  return LOOPBACK.has(host.toLowerCase());
}

/** Hosts that are plain-HTTP by habit: loopback, private names and bare IPs. */
function plainHttpHost(host: string): boolean {
  const lower = host.toLowerCase();
  return (
    isLoopbackHost(lower) ||
    /\.(localhost|local|test|internal)$/.test(lower) ||
    /^\d{1,3}(\.\d{1,3}){3}$/.test(lower) ||
    lower.startsWith("[")
  );
}

function parse(raw: string): URL | null {
  try {
    return new URL(raw);
  } catch {
    return null;
  }
}

/** Turns what the person typed into a URL a tab may load, or says why not. */
export function normaliseAddress(input: string): AddressResult {
  const text = input.trim();
  if (!text) return { ok: false, reason: "empty" };
  if (text === "about:blank") return { ok: true, url: text };
  // A bare port is this thread's server: `5173` or `:5173`.
  const port = /^:?(\d{2,5})$/.exec(text);
  if (port) {
    const number = Number(port[1]);
    if (number > 0 && number < 65536) return { ok: true, url: `http://localhost:${number}/` };
    return { ok: false, reason: "notAddress" };
  }
  if (/\s/.test(text)) return { ok: false, reason: "notAddress" };
  const scheme = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(text)?.[1]?.toLowerCase();
  // `localhost:5173` looks like a scheme followed by a port; a real scheme
  // is never followed by digits alone.
  const hostPort = /^[^/:?#]+:\d{1,5}(?:[/?#]|$)/.test(text);
  if (scheme && !hostPort) {
    if (scheme !== "http" && scheme !== "https") return { ok: false, reason: "scheme" };
    const url = parse(text);
    if (!url?.hostname) return { ok: false, reason: "notAddress" };
    return { ok: true, url: url.href };
  }
  const host = text.split(/[/?#]/, 1)[0] ?? "";
  const name = host.replace(/:\d+$/, "");
  const looksLikeHost =
    isLoopbackHost(name) || name.includes(".") || name.startsWith("[") || /\.localhost$/.test(name);
  if (!looksLikeHost) return { ok: false, reason: "notAddress" };
  const url = parse(`${plainHttpHost(name) ? "http" : "https"}://${text}`);
  if (!url?.hostname) return { ok: false, reason: "notAddress" };
  return { ok: true, url: url.href };
}

/** The port of a loopback `http:` or `https:` URL, or null for any other page. */
export function loopbackPort(raw: string): number | null {
  const url = parse(raw);
  if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return null;
  if (!isLoopbackHost(url.hostname)) return null;
  if (url.port) return Number(url.port);
  return url.protocol === "https:" ? 443 : 80;
}

/** One forwarded port: the server's port on its computer and the local origin. */
export type Forwarded = { port: number; origin: string };

/** What the tab loads for `shown`: the forward's origin for a forwarded port. */
export function loadUrl(shown: string, forwarded: Forwarded | null): string {
  if (!forwarded) return shown;
  const url = parse(shown);
  const local = parse(forwarded.origin);
  if (!url || !local || loopbackPort(shown) !== forwarded.port) return shown;
  return `${local.origin}${url.pathname}${url.search}${url.hash}`;
}

/**
 * What the address bar shows for a page the tab loaded: a page on the
 * forward reads as the server's own `localhost:<port>` address again.
 */
export function shownUrl(loaded: string, forwarded: Forwarded | null): string {
  if (!forwarded) return loaded;
  const url = parse(loaded);
  const local = parse(forwarded.origin);
  if (!url || !local || url.origin !== local.origin) return loaded;
  return `http://localhost:${forwarded.port}${url.pathname}${url.search}${url.hash}`;
}

/** A short label for a tab with no title yet: the host, or the address. */
export function hostLabel(raw: string): string {
  const url = parse(raw);
  if (!url) return raw;
  if (url.protocol === "about:") return raw;
  return url.host || raw;
}
