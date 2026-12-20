export type Route =
  | { kind: "inbox" }
  | { kind: "thread"; threadId: string }
  | { kind: "hosts" }
  | { kind: "ide" }
  | { kind: "placeholder"; surface: string; path: string };

/**
 * Surfaces that are not yet backed by daemon data. They render static,
 * mock-mode-friendly shells while the protocol catches up. The key is the
 * first path segment (or explicit settings section) and the value is the
 * surface name the shell switches on.
 */
const SURFACES: Record<string, string> = {
  library: "library",
  usage: "usage",
  pulls: "pulls",
  issues: "issues",
  settings: "settings",
  pairing: "pairing",
  memory: "memory",
  add: "add",
  welcome: "welcome",
  approve: "approve",
};

/** The Add a computer screen (ADR-083): rein-connect, a QR, or a link or code. */
export const ADD_COMPUTER_ROUTE: Route = { kind: "placeholder", surface: "add", path: "/add" };

/**
 * Settings with no section. A phone shows the list of sections here; a wider
 * screen has that list in the sidebar and shows Hosts & devices.
 */
export const SETTINGS_ROUTE: Route = {
  kind: "placeholder",
  surface: "settings",
  path: "/settings",
};

/**
 * Whether a route is one of Settings' pages: its sections, Hosts, the tools
 * library (MCP servers, Skills, Workflows) and Memory, which have no button
 * of their own (ADR-166). These show the Settings sidebar and close on Esc.
 */
export function isSettingsRoute(route: Route): boolean {
  return (
    route.kind === "hosts" ||
    (route.kind === "placeholder" &&
      (route.surface === "settings" || route.surface === "library" || route.surface === "memory"))
  );
}

export function parseRoute(pathname: string): Route {
  const path = pathname.replace(/\/+$/, "") || "/";
  if (path === "/") return { kind: "inbox" };
  if (path === "/hosts") return { kind: "hosts" };
  if (path === "/ide") return { kind: "ide" };
  const thread = /^\/t\/([^/]+)$/.exec(path);
  if (thread?.[1]) return { kind: "thread", threadId: decodeURIComponent(thread[1]) };
  const key = path.slice(1).split("/")[0] ?? "";
  if (key === "settings") {
    const section = path.slice(1).split("/")[1];
    return section
      ? { kind: "placeholder", surface: "settings", path: `/settings/${section}` }
      : { ...SETTINGS_ROUTE };
  }
  // Own keys only: `/constructor` must not read `Object.prototype`.
  return {
    kind: "placeholder",
    surface: (Object.hasOwn(SURFACES, key) && SURFACES[key]) || "rein",
    path,
  };
}

export function routePath(route: Route): string {
  switch (route.kind) {
    case "inbox":
      return "/";
    case "thread":
      return `/t/${encodeURIComponent(route.threadId)}`;
    case "hosts":
      return "/hosts";
    case "ide":
      return "/ide";
    case "placeholder":
      return route.path;
  }
}

/**
 * The path the app is served under, without a trailing slash: "" for the
 * apps, "/demo" when the website embeds the mock build under `/demo/`.
 */
const BASE = (import.meta.env.BASE_URL ?? "/").replace(/\/+$/, "");

/** Strips the serving base so routes stay base-independent. */
export function stripBase(pathname: string): string {
  if (!BASE) return pathname;
  if (pathname === BASE) return "/";
  return pathname.startsWith(`${BASE}/`) ? pathname.slice(BASE.length) : pathname;
}

/** A route path as the browser sees it, under the serving base. */
export function withBase(path: string): string {
  return BASE ? `${BASE}${path === "/" ? "/" : path}` : path;
}

/**
 * The address of a thread on this page's origin, under the serving base:
 * what Copy link puts on the clipboard. `https://relay/app/t/<id>` in the
 * hosted app, `<origin>/t/<id>` in a build served at the root.
 */
export function threadUrl(threadId: string): string {
  const origin = typeof window === "undefined" ? "" : window.location.origin;
  return `${origin}${withBase(routePath({ kind: "thread", threadId }))}`;
}

/** The route a browser sign-in returns through (ADR-011), before the base. */
export const AUTH_CALLBACK_ROUTE = "/auth/callback";

/** Whether `pathname` is this build's sign-in callback, base included. */
export function isAuthCallbackPath(pathname: string): boolean {
  return pathname.replace(/\/+$/, "") === withBase(AUTH_CALLBACK_ROUTE);
}

/**
 * Where a finished sign-in may send the page: a path inside this build's
 * base on this origin, never the callback itself, another base on the same
 * origin (the website's `/demo/` beside `/app/`) or another origin. The value
 * is parsed as a URL against the page's origin first, so dot segments
 * (`/app/../demo/`, `/app/%2e%2e/demo/`) and backslashes are judged by where
 * they lead, and the normalised path, query and fragment are returned.
 * Anything else lands on the base's root.
 */
export function safeReturnTo(value: string | null | undefined): string {
  const root = withBase("/");
  if (!value) return root;
  const origin =
    typeof window !== "undefined" && window.location?.origin && window.location.origin !== "null"
      ? window.location.origin
      : "http://localhost";
  let url: URL;
  try {
    url = new URL(value, origin);
  } catch {
    return root;
  }
  if (url.origin !== origin) return root;
  const pathname = url.pathname;
  if (BASE && pathname !== BASE && !pathname.startsWith(`${BASE}/`)) return root;
  if (isAuthCallbackPath(pathname)) return root;
  return `${pathname}${url.search}${url.hash}`;
}

export function readRoute(): Route {
  if (typeof window === "undefined") return { kind: "inbox" };
  return parseRoute(stripBase(window.location.pathname));
}

export function pushRoute(route: Route): void {
  if (typeof window === "undefined") return;
  const path = withBase(routePath(route));
  if (window.location.pathname === path) return;
  // Keep boot parameters such as `?token=` and `?daemon=` across navigation;
  // the desktop and phone shells rely on them (a browser tab strips both, ADR-230).
  window.history.pushState({}, "", `${path}${window.location.search}`);
}

/** Rewrite the current entry, e.g. when a temp thread id resolves to the real one. */
export function replaceRoute(route: Route): void {
  if (typeof window === "undefined") return;
  const path = withBase(routePath(route));
  if (window.location.pathname === path) return;
  window.history.replaceState({}, "", `${path}${window.location.search}`);
}
