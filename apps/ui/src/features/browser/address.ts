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
 *
 * Loopback means every name this desktop answers to, the way the shell's
 * policy (`browser_url.rs`) reads it: `localhost`, `*.localhost`, 127/8,
 * `0.0.0.0`, `::1`, `::` and IPv4-mapped forms. Parsing goes through `URL`,
 * which already turns `127.1` or `0x7f000001` into `127.0.0.1`.
 */

export type AddressRefusal = "empty" | "notAddress" | "scheme";

export type AddressResult = { ok: true; url: string } | { ok: false; reason: AddressRefusal };

/** The four numbers of a dotted IPv4 address, or null. */
function ipv4(host: string): number[] | null {
  const match = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
  if (!match) return null;
  const parts = match.slice(1).map(Number);
  return parts.every((part) => part <= 255) ? parts : null;
}

/** The IPv4 address an IPv4-mapped IPv6 address (`::ffff:7f00:1`) carries. */
function mappedIpv4(host: string): number[] | null {
  const dotted = /^::ffff:(\d{1,3}(?:\.\d{1,3}){3})$/.exec(host);
  if (dotted?.[1]) return ipv4(dotted[1]);
  const hex = /^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(host);
  if (!hex?.[1] || !hex[2]) return null;
  const high = Number.parseInt(hex[1], 16);
  const low = Number.parseInt(hex[2], 16);
  return [high >> 8, high & 255, low >> 8, low & 255];
}

/** `host` as a URL gives it, lowercase, without brackets or a trailing dot. */
function bareHost(host: string): string {
  return host
    .toLowerCase()
    .replace(/^\[(.*)\]$/, "$1")
    .replace(/\.+$/, "");
}

function ipv4Kind(parts: number[]): HostKind {
  const [a = 0, b = 0] = parts;
  if (a === 127 || parts.every((part) => part === 0)) return "loopback";
  if (
    a === 10 ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 169 && b === 254) ||
    (a === 100 && b >= 64 && b <= 127) ||
    parts.every((part) => part === 255)
  ) {
    return "private";
  }
  return "public";
}

/** What a host is to this desktop: itself, its private networks, or elsewhere. */
export type HostKind = "loopback" | "private" | "public";

/** What `host` (as a URL gives it) is to this desktop. */
export function hostKind(host: string): HostKind {
  const bare = bareHost(host);
  if (bare === "localhost" || bare.endsWith(".localhost")) return "loopback";
  const v4 = ipv4(bare) ?? mappedIpv4(bare);
  if (v4) return ipv4Kind(v4);
  if (bare === "::1" || bare === "::") return "loopback";
  if (/^f[cd][0-9a-f]{0,2}:/.test(bare) || /^fe[89ab][0-9a-f]?:/.test(bare)) return "private";
  return "public";
}

/** Whether `host` (as a URL gives it) is this computer's loopback, by any name. */
export function isLoopbackHost(host: string): boolean {
  return hostKind(host) === "loopback";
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

/** Whether `raw` is a page on a private or link-local address. */
export function isPrivateUrl(raw: string): boolean {
  const url = parse(raw);
  return !!url && hostKind(url.hostname) === "private";
}

/**
 * The address a loopback URL means for the thread: `localhost:<port>` with
 * its scheme, path, query and hash, whatever loopback name it used. A URL on
 * a forward this tab used (`forwards`, origin to the server's port) reads as
 * that server's address again, even after the forward closed.
 */
export function logicalUrl(raw: string, forwards: ReadonlyMap<string, number> = new Map()): string {
  const url = parse(raw);
  if (!url) return raw;
  const port = forwards.get(url.origin);
  if (port !== undefined) return `http://localhost:${port}${url.pathname}${url.search}${url.hash}`;
  const loopback = loopbackPort(raw);
  if (loopback === null) return raw;
  return `${url.protocol}//localhost:${loopback}${url.pathname}${url.search}${url.hash}`;
}

/**
 * What a tab whose loopback names go to the shell's SOCKS listener (ADR-216)
 * loads for `raw`: the same address, except that `0.0.0.0` and `::`, which
 * would bypass the proxy, become `localhost`. With `names` (a Mac's shell
 * proves only these go through its proxy), so does any other loopback name.
 */
export function proxiedUrl(raw: string, names?: readonly string[] | null): string {
  const url = parse(raw);
  if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return raw;
  const host = bareHost(url.hostname);
  const unspecified =
    host === "0.0.0.0" || host === "::" || host === "::ffff:0.0.0.0" || host === "::ffff:0:0";
  const unproved = !!names && isLoopbackHost(host) && !names.includes(host);
  if (!unspecified && !unproved) return raw;
  url.hostname = "localhost";
  return url.href;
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
