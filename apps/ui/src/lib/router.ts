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

/**
 * What rein keeps in each of its history entries: the computer in front, since
 * a thread's id means something only there, and rein's own entries behind it,
 * oldest first. Kept in the entry, so a reload does not lose it. An entry
 * without it (the page's first, a sign-in's return, a rewritten address) counts
 * as the first: whatever lies behind it may not be rein's, and Back must not go
 * there.
 */
type Place = { machine: string | null; trail: Screen[] };

/** A path, and the computer it was shown on, when known. */
type Screen = { path: string; machine: string | null };

function isScreen(value: unknown): value is Screen {
  return (
    typeof value === "object" &&
    value !== null &&
    "path" in value &&
    typeof value.path === "string" &&
    "machine" in value &&
    (value.machine === null || typeof value.machine === "string")
  );
}

/** Two computers can each have a thread of one id; every other path is one screen. */
function sameScreen(a: Screen, b: Screen): boolean {
  if (a.path !== b.path) return false;
  if (!a.path.startsWith("/t/") || a.machine === null || b.machine === null) return true;
  return a.machine === b.machine;
}

/** As many entries as a browser keeps for one tab. */
const MAX_TRAIL = 50;

function readPlace(): Place {
  const state: unknown = window.history.state;
  const place = typeof state === "object" && state !== null && "rein" in state ? state.rein : null;
  if (typeof place !== "object" || place === null) return { machine: null, trail: [] };
  const trail: unknown[] = "trail" in place && Array.isArray(place.trail) ? place.trail : [];
  return {
    machine: "machine" in place && typeof place.machine === "string" ? place.machine : null,
    trail: trail.filter(isScreen),
  };
}

/** The computer whose screen this entry shows, when known. */
export function entryMachine(): string | null {
  return typeof window === "undefined" ? null : readPlace().machine;
}

/** Notes whose screen the current entry shows, for an entry that does not say yet. */
export function stampEntry(machine: string | null): void {
  if (typeof window === "undefined" || machine === null) return;
  const place = readPlace();
  if (place.machine !== null) return;
  window.history.replaceState({ rein: { ...place, machine } }, "", window.location.href);
}

/** The screen this entry shows. */
function shownScreen(): Screen {
  return { path: routePath(readRoute()), machine: readPlace().machine };
}

/**
 * The last screen of rein's behind this one, and how many entries back it is.
 * Null when this is the first. Entries that show the same screen as this one (a
 * finished screen replaced by the inbox it was opened from) are passed over:
 * going back to one would look like nothing.
 */
export function entryBehind(): { steps: number; screen: Screen } | null {
  if (typeof window === "undefined") return null;
  const { trail } = readPlace();
  const shown = shownScreen();
  for (let at = trail.length - 1; at >= 0; at -= 1) {
    const screen = trail[at];
    if (screen && !sameScreen(screen, shown)) return { steps: trail.length - at, screen };
  }
  return null;
}

/** How many entries back `route` is, when it is the screen before this one. */
export function stepsBackTo(route: Route): number | null {
  const behind = entryBehind();
  if (!behind) return null;
  const wanted: Screen = { path: routePath(route), machine: readPlace().machine };
  return sameScreen(behind.screen, wanted) ? behind.steps : null;
}

/** Whether the current entry is already `route`, on `machine` when it matters. */
function showsAlready(route: Route, machine: string | null): boolean {
  if (window.location.pathname !== withBase(routePath(route))) return false;
  return sameScreen(shownScreen(), { path: routePath(route), machine });
}

/** Marks this entry as the first: nothing behind it is there, or worth going back to. */
export function forgetBehind(): void {
  if (typeof window === "undefined") return;
  const place: Place = { machine: readPlace().machine, trail: [] };
  window.history.replaceState({ rein: place }, "", window.location.href);
}

/** Opens a screen as a new entry. `machine` is the computer in front, whose screen it is. */
export function pushRoute(route: Route, machine: string | null = null): void {
  if (typeof window === "undefined") return;
  if (showsAlready(route, machine)) return;
  const path = withBase(routePath(route));
  stampEntry(machine);
  const left = readPlace();
  const place: Place = {
    machine,
    trail: [...left.trail, shownScreen()].slice(-MAX_TRAIL),
  };
  // Keep boot parameters such as `?token=` and `?daemon=` across navigation;
  // the desktop and phone shells rely on them (a browser tab strips both, ADR-230).
  window.history.pushState({ rein: place }, "", `${path}${window.location.search}`);
}

/**
 * Rewrite the current entry, e.g. when a temp thread id resolves to the real
 * one. What is behind it stays, and so does its computer unless one is given.
 */
export function replaceRoute(route: Route, machine: string | null = null): void {
  if (typeof window === "undefined") return;
  if (showsAlready(route, machine)) return;
  const path = withBase(routePath(route));
  const left = readPlace();
  const place: Place = { machine: machine ?? left.machine, trail: left.trail };
  window.history.replaceState({ rein: place }, "", `${path}${window.location.search}`);
}

const INBOX_ROUTE: Route = { kind: "inbox" };

/**
 * The screen one level up, where Back goes when nothing of rein's is behind
 * (an alert or a link opened this one). The same screen the on-screen back
 * control names. Null for the inbox, the root.
 *
 * On a phone Settings is a list its pages open from; a wider screen has that
 * list in the sidebar, whose own back control goes to the inbox.
 */
export function parentRoute(route: Route, phone: boolean): Route | null {
  if (route.kind === "inbox") return null;
  if (route.kind !== "placeholder") return INBOX_ROUTE;
  const { surface, path } = route;
  switch (surface) {
    case "settings":
      // Hosts is a phone tab of its own, not a page of the list.
      return phone && path !== "/settings" && path !== "/settings/hosts"
        ? SETTINGS_ROUTE
        : INBOX_ROUTE;
    case "library":
      if (path.startsWith("/library/workflows/")) {
        return { kind: "placeholder", surface: "library", path: "/library/workflows" };
      }
      return phone ? SETTINGS_ROUTE : INBOX_ROUTE;
    case "memory":
      if (path !== "/memory") return { kind: "placeholder", surface: "memory", path: "/memory" };
      return phone
        ? { kind: "placeholder", surface: "settings", path: "/settings/memory" }
        : INBOX_ROUTE;
    case "add":
      return path === "/add" ? INBOX_ROUTE : ADD_COMPUTER_ROUTE;
    // The code check: Add a computer offers the way back to it.
    case "pairing":
      return ADD_COMPUTER_ROUTE;
    case "approve":
      return { kind: "placeholder", surface: "settings", path: "/settings/account" };
    default:
      return INBOX_ROUTE;
  }
}
