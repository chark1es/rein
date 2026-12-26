/**
 * What the browser's tabs do (ADR-148): open, navigate, place and close the
 * shell's pages, follow what they load, pick elements and capture them.
 *
 * A thread's `localhost` means the thread's computer. On that computer the
 * tab loads it directly; from another computer it loads through a local
 * forward of the preview tunnel (ADR-158), only for a port the thread's
 * server list names, and the address bar keeps showing `localhost:<port>`.
 *
 * Each tab belongs to its thread's computer, and its pages may go only where
 * a navigation policy says (`NavPolicy`), which the shell holds and checks on
 * every navigation, not just the addresses typed here. When the shell
 * refuses a page's own move to `localhost` (`not_forwarded`), this routes it
 * through the thread's forward when the port is listed. History keeps the
 * thread's addresses (`localhost:<port>`), so Back and Reload find a live
 * forward even after the one a page used has closed.
 *
 * Where the shell can (WebView2, macOS 14+), a tab of a thread on another
 * computer skips per-page forwards: it is made with a proxy for loopback
 * names that goes to a SOCKS listener of the shell (ADR-216, `socks.ts`), so
 * its pages load at their own `localhost:<port>` address and every loopback
 * connection they make reaches the thread's listed servers. A Mac that
 * cannot prove the proxy works falls back to forwards for the session; a
 * listener that is merely gone is asked for again. A webview's proxy is fixed
 * when it is made, so a tab whose listener came back on another port, or not
 * at all, gets its page made again (`remake`).
 */

import { threadTrayKey } from "@/features/attachments/persistence";
import { addAttachmentFiles, requestAnnotate } from "@/features/attachments/use-attachments";
import { planFor, serverPreview, showForwardedPage } from "@/features/servers/openServer";
import { holdServers, latestServers, serversStatus } from "@/features/servers/serversStore";
import type { LocalServersView } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { type SocksBridge, shellSocksBridge } from "@/lib/platform/portForward";
import {
  appendToComposer,
  clientFor,
  frontMachine,
  getClient,
  sliceFor,
} from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import {
  type Forwarded,
  isPrivateUrl,
  loadUrl,
  logicalUrl,
  loopbackPort,
  normaliseAddress,
  proxiedUrl,
} from "./address";
import {
  type BrowserBridge,
  type NavPolicy,
  nativeBrowserBridge,
  refusalCode,
  type TabEvent,
  type TabLayout,
} from "./bridge";
import { demoBrowserBridge } from "./demoBridge";
import { noticeOverPage } from "./noticeCover";
import { ERROR_WATCH_SCRIPT, FORM_WATCH_SCRIPT, lockScript } from "./pageRuntime";
import {
  captureName,
  cropImage,
  cropRect,
  type PickedElement,
  pickedText,
  readPicked,
} from "./pick";
import {
  closeSocks,
  dropSocks,
  holdSocks,
  openSocks,
  resetSocksForTests,
  socksKey,
  socksPort,
  watchSocks,
} from "./socks";
import {
  type Appearance,
  addTab,
  type BrowserTab,
  findTab,
  frontTab,
  getTabs,
  newTabId,
  patchTab,
  removeTab,
  setTabs,
  type TabOwner,
  type TabProblem,
} from "./tabs";
import { placePage, type Rect, type Viewport } from "./viewport";

let cached: BrowserBridge | null | undefined;

/** The bridge for this app: the desktop shell's, demo mode's, or none. */
export function browserBridge(client: ReinClient = getClient()): BrowserBridge | null {
  if (cached !== undefined) return cached;
  cached = nativeBrowserBridge() ?? (client.isMock ? demoBrowserBridge() : null);
  if (cached) start(cached);
  return cached;
}

/** Test seam: use `bridge` from now on (null for none). */
export function setBrowserBridgeForTests(bridge: BrowserBridge | null | undefined): void {
  stopListening?.();
  stopListening = null;
  stopWatchingSocks?.();
  stopWatchingSocks = null;
  cached = bridge;
  releases.clear();
  placements.clear();
  forwardHistory.clear();
  agentPorts.clear();
  lockNonces.clear();
  arriving.clear();
  latestLoad.clear();
  requests.clear();
  proxies.clear();
  proxyPorts.clear();
  closing.clear();
  for (const letGo of socksHolds.values()) letGo();
  socksHolds.clear();
  proxyGone.clear();
  unproxied.clear();
  socksBroken = false;
  socksCapable = null;
  socksHosts = null;
  resetSocksForTests();
  stage = null;
  lastStage = null;
  if (bridge) start(bridge);
}

let stopListening: (() => void) | null = null;
let stopWatchingSocks: (() => void) | null = null;

function start(bridge: BrowserBridge): void {
  // A page left by an earlier load of the view (a reload, an interface
  // update) is closed: nothing here knows about it any more.
  void bridge.closeAll().catch(() => undefined);
  stopListening = bridge.listen(onShellEvent);
  stopWatchingSocks = watchSocks(onSocksRebound);
}

/** Each tab's forward use (ADR-158), released when the tab stops showing it. */
const releases = new Map<string, () => void>();
/** Each tab's last placement, kept while it is hidden. */
const placements = new Map<string, TabLayout>();
/**
 * Every forward each tab loaded through: its local origin and the server's
 * port. History and reload turn a page on one back into the thread's address.
 */
const forwardHistory = new Map<string, Map<string, number>>();
/** The loopback ports an agent's tab on its own computer may load: listed ones it asked for. */
const agentPorts = new Map<string, Set<number>>();
/** Each agent's tab's lock nonce, which its frames recognise each other by. */
const lockNonces = new Map<string, string>();
/**
 * Each tab's load in flight, until the shell reports its new document. The
 * shell reports a document's commit as `loading` (wry's `Started`: the
 * committed navigation on macOS, content loading on Windows), whatever its
 * origin: a server may redirect before anything commits, to a sign-in page
 * elsewhere. A completion (`loaded`) before that commit is the page before's.
 * `id` tells this load from an earlier one of the same tab that failed late.
 * `load` is null while the load still looks up where it goes (a server
 * list, a forward): the shell has not been told to go anywhere yet, so every
 * report meanwhile is about the page before.
 */
type Arriving = { id: number; load: string | null };
const arriving = new Map<string, Arriving>();
/** Each tab's latest load: only it may settle the tab, by success or failure. */
const latestLoad = new Map<string, number>();
/**
 * Each tab's latest request: the load someone asked for (an agent, or the
 * person by typing, reloading, Back or Forward). A load the page's own
 * redirect started through a forward continues the request before it; any
 * other replaces it, so whoever waits on the one before hears it was
 * superseded rather than taking another load's page for its own.
 */
const requests = new Map<string, number>();
let loadCount = 0;
/**
 * Each tab whose loopback names go to a SOCKS listener (ADR-216): the
 * listener's key, fixed when the shell made the tab's page.
 */
const proxies = new Map<string, string>();
/** The port of the listener each proxied tab's page was made with. */
const proxyPorts = new Map<string, number>();
/** Tabs whose page the shell is closing, to be made again (`remake`). */
const closing = new Map<string, Promise<void>>();
/**
 * Each proxied tab's hold of its thread on its listener, for the tab's whole
 * life: a page it shows on a public address may fetch the thread's
 * `localhost` as much as one it shows there.
 */
const socksHolds = new Map<string, () => void>();
/** Tabs whose listener the shell said was gone once; a second time, they use forwards. */
const proxyGone = new Set<string>();
/** Tabs that use forwards because their listener kept going away. */
const unproxied = new Set<string>();
/** This shell could not prove a tab's proxy (a Mac's WebKit): forwards for the session. */
let socksBroken = false;
/** Whether the shell's tabs can take a proxy, asked once. */
let socksCapable: Promise<boolean> | null = null;
/** The only loopback names a proxied tab may load (a Mac), or null for every one. */
let socksHosts: readonly string[] | null = null;

/** The tab's latest request (`requests`), or undefined once the tab is gone. */
export function requestOf(tabId: string): number | undefined {
  return requests.get(tabId);
}

/** The person moved a tab without a load of its own (Back, Forward, a plain reload). */
function supersede(tabId: string): void {
  if (!findTab(getTabs(), tabId)) return;
  loadCount += 1;
  requests.set(tabId, loadCount);
  // The load in flight is no longer the tab's latest: a lookup it still waits
  // on lets go of its forward and sends the shell nowhere, and the page the
  // person moves to is the tab's page, not the page before's.
  latestLoad.set(tabId, loadCount);
  arriving.delete(tabId);
  // Wakes whoever waits on the request before.
  setTabs((state) => patchTab(state, tabId, {}));
}

function release(tabId: string): void {
  releases.get(tabId)?.();
  releases.delete(tabId);
}

/** Ends a tab's use of its SOCKS listener; an agent's own listener stops with it. */
function unproxy(tabId: string): void {
  socksHolds.get(tabId)?.();
  socksHolds.delete(tabId);
  const proxy = proxies.get(tabId);
  proxies.delete(tabId);
  proxyPorts.delete(tabId);
  // An agent's tab's listener is its own; a person's is its computer's.
  if (proxy?.startsWith("agent:")) closeSocks(proxy);
}

function forgetTab(tabId: string): void {
  release(tabId);
  unproxy(tabId);
  proxyGone.delete(tabId);
  unproxied.delete(tabId);
  placements.delete(tabId);
  forwardHistory.delete(tabId);
  agentPorts.delete(tabId);
  lockNonces.delete(tabId);
  arriving.delete(tabId);
  latestLoad.delete(tabId);
  requests.delete(tabId);
}

/** Holds `lease` as the tab's forward use, letting go of the one it replaces. */
function commitLease(tabId: string, lease: () => void): void {
  const previous = releases.get(tabId);
  releases.set(tabId, lease);
  if (previous !== lease) previous?.();
}

type Target = {
  load: string;
  shown: string;
  forwarded: Forwarded | null;
  policy: NavPolicy;
  /**
   * The forward use this load took. The load holds it only if it is still
   * the tab's current load once the forward opened; otherwise it lets go.
   */
  lease: (() => void) | null;
};

class Unreachable extends Error {
  constructor(readonly problem: TabProblem) {
    super(problem.kind);
  }
}

/** The client of a tab's computer, or null when it is no longer connected. */
function clientOf(tab: Pick<BrowserTab, "machine">): ReinClient | null {
  return tab.machine === null ? getClient() : clientFor(tab.machine);
}

/** The thread's server list, waiting a few seconds for a first answer. */
function serversView(client: ReinClient, threadId: string): Promise<LocalServersView | null> {
  const known = latestServers(client, threadId);
  if (known) return Promise.resolve(known);
  return new Promise((resolve) => {
    let done = false;
    let letGo: (() => void) | null = null;
    const finish = (view: LocalServersView | null) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      queueMicrotask(() => letGo?.());
      resolve(view);
    };
    const timer = setTimeout(() => finish(null), 6000);
    letGo = holdServers(client, threadId, (view) => finish(view));
    if (done) queueMicrotask(() => letGo?.());
  });
}

/** The thread's server list, or why there is none (`port` is the one asked about). */
async function serverList(
  client: ReinClient,
  threadId: string,
  port: number,
): Promise<LocalServersView> {
  const view = await serversView(client, threadId);
  if (view) return view;
  const status = serversStatus(client, threadId);
  if (status.status === "error" && status.error) {
    throw new Unreachable({ kind: "failed", message: errorWords(status.error).message });
  }
  throw new Unreachable({ kind: "unreachable", reason: "noList", port });
}

function requireListed(view: LocalServersView, port: number): void {
  if (!view.servers.some((server) => server.port === port)) {
    throw new Unreachable({ kind: "unreachable", reason: "notListed", port });
  }
}

/** Anything at all: a person's tab on a thread of this computer, or demo mode. */
const OPEN_POLICY: NavPolicy = { any_loopback: true, loopback_ports: [], private: true };

function agentPolicy(tabId: string): NavPolicy {
  return { any_loopback: false, loopback_ports: [...(agentPorts.get(tabId) ?? [])], private: true };
}

/** A thread on another computer: none of this desktop's own, except `forward`. */
function remotePolicy(forward: number | null): NavPolicy {
  return {
    any_loopback: false,
    loopback_ports: forward === null ? [] : [forward],
    private: false,
  };
}

/**
 * A tab whose loopback names go to a SOCKS listener: the thread's listed
 * ports load by their own address; `0.0.0.0` and `::` come back to be sent to
 * `localhost` (the shell refuses them, since they would bypass the proxy).
 */
function proxiedPolicy(view: LocalServersView | null): NavPolicy {
  return {
    any_loopback: false,
    loopback_ports: view ? view.servers.map((server) => server.port) : [],
    private: false,
    proxied: true,
  };
}

function socksSupported(bridge: BrowserBridge): Promise<boolean> {
  socksCapable ??= bridge.capabilities().then(
    (capabilities) => {
      socksHosts = capabilities.socks_hosts ?? null;
      return capabilities.socks === true;
    },
    () => false,
  );
  return socksCapable;
}

/**
 * The SOCKS listener a new tab's loopback names go to: for a tab of a thread
 * on another computer, in a desktop shell that can (ADR-216). Null means the
 * tab uses a forward per page (ADR-158): on this computer, a WSL distro, demo
 * mode, an older shell, or a Mac that could not prove the proxy.
 */
function socksCandidate(bridge: BrowserBridge, tab: BrowserTab): SocksBridge | null {
  if (socksBroken || unproxied.has(tab.id) || bridge.kind !== "native") return null;
  const client = clientOf(tab);
  if (!client || client.isMock || client.sameComputer) return null;
  return shellSocksBridge();
}

async function proxyFor(
  bridge: BrowserBridge,
  socks: SocksBridge,
  tab: BrowserTab,
): Promise<{ key: string; port: number } | null> {
  if (!(await socksSupported(bridge))) return null;
  const key = socksKey({ ...tab, machine: tab.machine ?? frontMachine() });
  try {
    return { key, port: await openSocks(socks, key) };
  } catch {
    return null;
  }
}

/**
 * A listener the shell lost while tabs held it was asked for again
 * (`socks.ts`). A tab whose page was made with its port keeps working when
 * it came back on that port (the shell's aim); one whose listener moved, or
 * could not be made, gets its page made again.
 */
function onSocksRebound(key: string, port: number | null): void {
  const moved: string[] = [];
  for (const [tabId, proxy] of proxies) {
    if (proxy !== key) continue;
    if (!findTab(getTabs(), tabId)?.live) {
      // Its page is still being made, with the listener there is then.
      if (port !== null) proxyPorts.set(tabId, port);
      continue;
    }
    if (port === null || proxyPorts.get(tabId) !== port) moved.push(tabId);
  }
  for (const tabId of moved) {
    const tab = findTab(getTabs(), tabId);
    if (tab) void remake(tabId, tab.url, port);
  }
}

/**
 * Makes a proxied tab's page again, at `shown`: a webview's proxy is fixed
 * when it is made, and its listener now listens on `port`, or nowhere (null:
 * the tab uses forwards from now on).
 */
async function remake(tabId: string, shown: string, port: number | null): Promise<void> {
  const bridge = browserBridge();
  if (!bridge || !findTab(getTabs(), tabId)) return;
  if (port === null) {
    unproxy(tabId);
    proxyGone.add(tabId);
    unproxied.add(tabId);
  } else {
    proxyPorts.set(tabId, port);
  }
  release(tabId);
  setTabs((state) => patchTab(state, tabId, { live: false, forwarded: null }));
  const closed = bridge.close(tabId).catch(() => undefined);
  closing.set(tabId, closed);
  await closed;
  if (closing.get(tabId) === closed) closing.delete(tabId);
  await load(tabId, shown, { follows: true });
}

/**
 * Whether a proxied tab's page still has its listener's port: waits for a
 * listener the shell lost to be made again (asking for it when nobody has).
 * True for a tab with no listener.
 */
async function proxyHolds(tabId: string): Promise<{ holds: boolean; port: number | null }> {
  const proxy = proxies.get(tabId);
  const socks = proxy ? shellSocksBridge() : null;
  if (!proxy || !socks) return { holds: true, port: null };
  const port = await socksPort(socks, proxy);
  // Unproxied or remade meanwhile: whoever did that decided.
  if (proxies.get(tabId) !== proxy) return { holds: true, port };
  return { holds: port !== null && proxyPorts.get(tabId) === port, port };
}

function forwardPort(forwarded: Forwarded): number | null {
  try {
    const port = new URL(forwarded.origin).port;
    return port ? Number(port) : null;
  } catch {
    return null;
  }
}

/**
 * Where `shown` loads for `tab` and the policy its pages get, opening a
 * forward when the thread is on another computer.
 */
async function target(tab: BrowserTab, shown: string): Promise<Target> {
  const client = clientOf(tab);
  const port = loopbackPort(shown);
  if (!client) {
    throw new Unreachable({ kind: "unreachable", reason: "computerGone", port: port ?? 0 });
  }
  if (client.isMock) {
    return { load: shown, shown, forwarded: null, policy: OPEN_POLICY, lease: null };
  }
  const remote = !client.sameComputer;
  const proxy = proxies.get(tab.id) ?? null;
  if (port === null) {
    if (remote && isPrivateUrl(shown))
      throw new Unreachable({ kind: "refused", reason: "private" });
    // A proxied tab's hold of its thread outlives this page (`socksHolds`),
    // so the page's own fetches of the thread's `localhost` still go through.
    const policy = remote
      ? proxy
        ? proxiedPolicy(null)
        : remotePolicy(null)
      : tab.owner === "agent"
        ? agentPolicy(tab.id)
        : OPEN_POLICY;
    return { load: shown, shown, forwarded: null, policy, lease: null };
  }
  const local = async (): Promise<Target> => {
    // On its own computer a person's tab opens any localhost; an agent's
    // only the servers its thread started.
    if (tab.owner === "person") {
      return { load: shown, shown, forwarded: null, policy: OPEN_POLICY, lease: null };
    }
    requireListed(await serverList(client, tab.threadId, port), port);
    const ports = agentPorts.get(tab.id) ?? new Set<number>();
    ports.add(port);
    agentPorts.set(tab.id, ports);
    return { load: shown, shown, forwarded: null, policy: agentPolicy(tab.id), lease: null };
  };
  // A WSL distro is this computer with a loopback of its own: its localhost
  // goes through a forward like another computer's (ADR-205).
  if (client.sharesLoopback) return local();
  if (proxy) {
    // Through the tab's SOCKS listener: the page keeps its own address, and
    // HTTPS works too (the tunnel carries any TCP).
    const view = await serverList(client, tab.threadId, port);
    const plan = planFor(client, view);
    if (plan.kind === "blocked") {
      throw new Unreachable({ kind: "unreachable", reason: plan.reason, port });
    }
    requireListed(view, port);
    // The tab holds its thread on the listener for its life (`socksHolds`).
    return {
      load: proxiedUrl(shown, socksHosts),
      shown,
      forwarded: null,
      policy: proxiedPolicy(view),
      lease: null,
    };
  }
  // Forwards carry plain HTTP; an HTTPS page is refused, never rewritten.
  if (new URL(shown).protocol !== "http:") {
    // A WSL distro's HTTPS server keeps loading through the localhost relay.
    if (client.sameComputer) return local();
    throw new Unreachable({ kind: "unreachable", reason: "https", port });
  }
  // A person's tab on a WSL thread keeps any localhost port the forward
  // cannot serve, through the relay as before: a server rein did not see
  // start (the person's own terminal) is not the thread's to forward, a
  // listed page's link to it arrives here from `onBlocked`, and a missing
  // list or a blocked forward (discovery off) is no reason to refuse it.
  // An agent's tab stays with its listed ports.
  const relayed = client.sameComputer && tab.owner === "person";
  let view: LocalServersView;
  try {
    view = await serverList(client, tab.threadId, port);
  } catch (caught) {
    if (relayed) return local();
    throw caught;
  }
  const plan = planFor(client, view);
  if (plan.kind === "blocked") {
    if (relayed) return local();
    throw new Unreachable({ kind: "unreachable", reason: plan.reason, port });
  }
  // The distro's tunnel is off: this device's localhost relay, as before.
  if (plan.kind === "local") return local();
  if (relayed && !view.servers.some((server) => server.port === port)) return local();
  requireListed(view, port);
  const preview = await serverPreview(client, tab.threadId, { port }, plan);
  const forwarded: Forwarded = { port, origin: new URL(preview.url).origin };
  // Taken at once, so the forward cannot retire before the load decides
  // whether it still wants it (`load` commits or lets go of it).
  const lease = showForwardedPage(client, tab.threadId, port);
  const history = forwardHistory.get(tab.id) ?? new Map<string, number>();
  history.set(forwarded.origin, port);
  forwardHistory.set(tab.id, history);
  return {
    load: loadUrl(shown, forwarded),
    shown,
    forwarded,
    policy: remotePolicy(forwardPort(forwarded)),
    lease,
  };
}

function problemOf(caught: unknown): TabProblem {
  if (caught instanceof Unreachable) return caught.problem;
  const code = refusalCode(caught);
  if (
    code === "scheme" ||
    code === "app_origin" ||
    code === "invalid" ||
    code === "private" ||
    code === "private_storage"
  ) {
    return { kind: "refused", reason: code };
  }
  const words = errorWords(toProtoError(caught));
  return { kind: "failed", message: words.hint ? `${words.message} ${words.hint}` : words.message };
}

/** A page size worth laying out and capturing before a tab is first on screen. */
const DEFAULT_SIZE = { width: 1280, height: 800 };
/** The last place the Browser tab showed a page, kept after it hides. */
let lastStage: Rect | null = null;

/**
 * Where a tab sits while hidden: its last place, or the Browser tab's last
 * page area (else 1280 × 800), so an agent's page in the background lays out
 * and captures at a real size. Visibility is apart from geometry.
 */
function hiddenLayout(tabId: string): TabLayout {
  const previous = placements.get(tabId);
  if (previous) return { ...previous, visible: false };
  const room = lastStage ?? { x: 0, y: 0, ...DEFAULT_SIZE };
  const viewport = findTab(getTabs(), tabId)?.viewport ?? "fill";
  // Out of sight a page still lays out at the viewport it was given.
  const place = viewport === "fill" ? { ...room, zoom: 1 } : placePage(room, viewport);
  return { ...place, visible: false };
}

/**
 * Loads `shown` in a tab, opening its page in the shell the first time.
 * `follows`: the page's own redirect, which continues the request before.
 */
async function load(
  tabId: string,
  shown: string,
  { follows = false }: { follows?: boolean } = {},
): Promise<void> {
  const bridge = browserBridge();
  const tab = findTab(getTabs(), tabId);
  if (!bridge || !tab) return;
  loadCount += 1;
  const id = loadCount;
  // At once, before the lookup: the page before's reports meanwhile are not
  // this load's, and the request before is replaced before anyone hears of it.
  latestLoad.set(tabId, id);
  if (!follows || !requests.has(tabId)) requests.set(tabId, id);
  arriving.set(tabId, { id, load: null });
  setTabs((state) =>
    patchTab(state, tabId, { url: shown, loading: true, problem: null, download: null }),
  );
  const latest = () => latestLoad.get(tabId) === id;
  try {
    // A tab's proxy is chosen once, when the shell first makes its page.
    const socks = !tab.live && !proxies.has(tabId) ? socksCandidate(bridge, tab) : null;
    if (socks) {
      const proxy = await proxyFor(bridge, socks, tab);
      if (proxy && !findTab(getTabs(), tabId)) {
        // Closed while the shell made the listener: an agent's own goes too.
        if (proxy.key.startsWith("agent:")) closeSocks(proxy.key);
        return;
      }
      const client = clientOf(tab);
      if (proxy && client && !proxies.has(tabId)) {
        proxies.set(tabId, proxy.key);
        proxyPorts.set(tabId, proxy.port);
        socksHolds.set(tabId, holdSocks(proxy.key, client, tab.threadId));
      }
    } else if (tab.live && proxies.has(tabId)) {
      // A link or an address typed: the page's listener must be there, on
      // the port the page was made with, or the page is made again.
      const { holds, port } = await proxyHolds(tabId);
      if (!holds) {
        if (latest() && findTab(getTabs(), tabId)?.live) void remake(tabId, shown, port);
        return;
      }
    }
    const next = await target(tab, shown);
    // Closed or moved on while the forward opened: this load holds nothing.
    const current = findTab(getTabs(), tabId);
    if (!current || !latest() || current.url !== shown) {
      next.lease?.();
      if (current && latest()) arriving.delete(tabId);
      return;
    }
    // The tab shows this page now: it holds this forward (or none) while it does.
    if (next.lease) commitLease(tabId, next.lease);
    else release(tabId);
    arriving.set(tabId, { id, load: next.load });
    // Before the page loads: the shell's first load event can arrive before
    // its open answers, and it must already read as the server's address.
    setTabs((state) => patchTab(state, tabId, { forwarded: next.forwarded }));
    if (current.live) {
      // The policy first: the page may only then go where it is told.
      await bridge.policy(tabId, next.policy);
      await bridge.navigate(tabId, next.load);
    } else {
      // A page being made again (`remake`) is closed first.
      await closing.get(tabId);
      const layout = hiddenLayout(tabId);
      placements.set(tabId, layout);
      await bridge.open(tabId, next.load, layout, {
        ephemeral: current.owner === "agent",
        policy: next.policy,
        initScript: tabScript(tabId, current.owner),
        proxy: proxies.get(tabId) ?? null,
      });
      // Closed while the shell opened its page: nothing is left behind.
      if (!findTab(getTabs(), tabId)) {
        void bridge.close(tabId).catch(() => undefined);
        return;
      }
    }
    setTabs((state) => patchTab(state, tabId, { live: true }));
    if (!current.live) {
      // A page made again starts with the desktop's own scheme.
      const { appearance } = findTab(getTabs(), tabId) ?? current;
      if (appearance !== "system") {
        await bridge.appearance(tabId, appearance).catch(() => undefined);
      }
      relayout();
    }
  } catch (caught) {
    // A load the shell refused never arrives; a later load keeps its own,
    // and an earlier one that failed late says nothing about the tab now.
    if (!latest()) return;
    const proxy = proxies.get(tabId);
    const refusal = refusalCode(caught);
    if (refusal === "proxy" && proxy) {
      // The shell could not prove this tab's proxy (a Mac's WebKit did not
      // send loopback through it): this tab and later ones use forwards.
      socksBroken = true;
      unproxy(tabId);
      release(tabId);
      void load(tabId, shown, { follows: true });
      return;
    }
    if (refusal === "proxy_gone" && proxy) {
      // The listener is gone (the OS took it), which says nothing about the
      // proxy: ask for a new one, once; after that this tab uses forwards.
      dropSocks(proxy);
      unproxy(tabId);
      release(tabId);
      if (proxyGone.has(tabId)) unproxied.add(tabId);
      proxyGone.add(tabId);
      void load(tabId, shown, { follows: true });
      return;
    }
    if (arriving.get(tabId)?.id === id) arriving.delete(tabId);
    setTabs((state) => patchTab(state, tabId, { loading: false, problem: problemOf(caught) }));
  }
}

export type OpenResult = { ok: true; tabId: string } | { ok: false; reason: "address" | "full" };

/**
 * Opens a tab for `threadId` on `address` (what the person typed or an agent
 * asked for). `machine` is the thread's computer: the one in front unless an
 * agent's host says otherwise.
 */
export function openTab(
  threadId: string,
  address: string,
  {
    owner = "person",
    front = true,
    machine = frontMachine(),
  }: { owner?: TabOwner; front?: boolean; machine?: MachineKey | null } = {},
): OpenResult {
  const parsed = normaliseAddress(address);
  if (!parsed.ok) return { ok: false, reason: "address" };
  const id = newTabId();
  const next = addTab(getTabs(), { id, threadId, owner, machine, url: parsed.url }, { front });
  if (!next) return { ok: false, reason: "full" };
  setTabs(next);
  void load(id, parsed.url);
  return { ok: true, tabId: id };
}

/** Loads what the person typed in a tab's address bar. */
export function navigateTab(tabId: string, address: string): boolean {
  const parsed = normaliseAddress(address);
  if (!parsed.ok) return false;
  void load(tabId, parsed.url);
  return true;
}

export function closeTab(tabId: string): void {
  const bridge = browserBridge();
  forgetTab(tabId);
  setTabs((state) => removeTab(state, tabId));
  void bridge?.close(tabId).catch(() => undefined);
  relayout();
}

export function selectTab(tabId: string): void {
  setTabs((state) => frontTab(state, tabId));
  relayout();
}

export async function goBack(tabId: string): Promise<void> {
  supersede(tabId);
  await browserBridge()
    ?.go(tabId, -1)
    .catch(() => undefined);
}

export async function goForward(tabId: string): Promise<void> {
  supersede(tabId);
  await browserBridge()
    ?.go(tabId, 1)
    .catch(() => undefined);
}

/**
 * Reloads a tab. A page on another computer's server loads again through a
 * live forward (the one it used may have closed), and one whose page never
 * opened is loaded again from scratch.
 */
export async function reloadTab(tabId: string): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  if (!tab) return;
  if (!tab.live || tab.problem?.kind === "unreachable" || tab.forwarded) {
    await load(tabId, tab.url);
    return;
  }
  // A proxied page whose listener the shell lost reloads once it is back,
  // or is made again where it moved (`load`).
  if (proxies.has(tabId) && !(await proxyHolds(tabId)).holds) {
    await load(tabId, tab.url);
    return;
  }
  supersede(tabId);
  setTabs((state) => patchTab(state, tabId, { problem: null }));
  await browserBridge()
    ?.reload(tabId)
    .catch(() => undefined);
}

export function setViewport(tabId: string, viewport: Viewport): void {
  setTabs((state) => patchTab(state, tabId, { viewport }));
  // A page out of sight is laid out anew too, not left at its last size.
  placements.delete(tabId);
  relayout();
}

/** Shows an agent's page light, dark, or as the desktop is (ADR-275). */
export async function setAppearance(tabId: string, appearance: Appearance): Promise<void> {
  await browserBridge()?.appearance(tabId, appearance);
  setTabs((state) => patchTab(state, tabId, { appearance }));
}

/**
 * Answers the dialog a tab has open, when it is still the one meant (`id`).
 * False when that dialog is gone.
 */
export async function answerDialog(
  tabId: string,
  id: number,
  accept: boolean,
  text: string | null = null,
): Promise<boolean> {
  const bridge = browserBridge();
  if (!bridge || findTab(getTabs(), tabId)?.dialog?.id !== id) return false;
  // Gone here first: the page runs on at once, and may open the next one
  // before the shell's answer is back.
  setTabs((state) => patchTab(state, tabId, { dialog: null }));
  await bridge.dialog(tabId, id, accept, text);
  return true;
}

// Placing pages.

/** Where the Browser tab shows its page now: the thread in front and its page area. */
type Stage = { threadId: string; rect: Rect; covered: boolean } | null;
let stage: Stage = null;

/**
 * The Browser tab's page area moved, resized, showed or hid (null: no
 * Browser tab on screen). `covered` hides the page while one of rein's own
 * dialogs or menus is open over it: a native page would draw on top.
 */
export function setStage(next: Stage): void {
  stage = next;
  if (next) lastStage = next.rect;
  relayout();
}

function sameLayout(a: TabLayout | undefined, b: TabLayout): boolean {
  return (
    !!a &&
    a.x === b.x &&
    a.y === b.y &&
    a.width === b.width &&
    a.height === b.height &&
    a.zoom === b.zoom &&
    a.visible === b.visible
  );
}

/** Shows the front tab of the thread on stage where the stage is, hides every other. */
function relayout(): void {
  const bridge = browserBridge();
  if (!bridge) return;
  const state = getTabs();
  for (const tab of state.tabs) {
    if (!tab.live) continue;
    const shown =
      !!stage &&
      !stage.covered &&
      tab.threadId === stage.threadId &&
      state.active[tab.threadId] === tab.id &&
      !tab.problem?.kind.startsWith("unreach");
    const previous = placements.get(tab.id);
    const placed = shown && stage ? placePage(stage.rect, tab.viewport) : null;
    // A notice card over the page itself (not just the panel) hides it.
    const layout: TabLayout =
      placed && !noticeOverPage(placed) ? { ...placed, visible: true } : hiddenLayout(tab.id);
    if (sameLayout(previous, layout)) continue;
    placements.set(tab.id, layout);
    void bridge.layout(tab.id, layout).catch(() => undefined);
  }
}

// What the shell reports.

/** The thread's address for a page the tab loaded, through any forward it used. */
function shownFor(tab: BrowserTab, loaded: string): string {
  const history = forwardHistory.get(tab.id);
  if (!history) return loaded;
  const url = (() => {
    try {
      return new URL(loaded);
    } catch {
      return null;
    }
  })();
  if (!url || !history.has(url.origin)) return loaded;
  return logicalUrl(loaded, history);
}

/** The address a tab's own page reports, as the thread knows it. */
export function threadAddress(tabId: string, loaded: string): string {
  const tab = findTab(getTabs(), tabId);
  return tab ? shownFor(tab, loaded) : loaded;
}

function originOf(url: string): string | null {
  try {
    return new URL(url).origin;
  } catch {
    return null;
  }
}

/**
 * Whether a report of a document at `url` is about the tab's page now: a
 * commit always is, and settles the load in flight. A completion while a
 * load is in flight is the page before's, unless it is at the very address
 * the load asked for (a shell that reported no commit). While the load
 * still looks up where it goes, every report is the page before's.
 */
function current(tab: BrowserTab, kind: "loading" | "loaded", url: string): boolean {
  const pending = arriving.get(tab.id);
  if (!pending) return true;
  if (pending.load === null) return false;
  if (kind === "loaded" && url !== pending.load) return false;
  arriving.delete(tab.id);
  return true;
}

/**
 * The tab's page is now at `url`. A page off the tab's forward means the tab
 * moved away from it (a link, a redirect, Back, or a redirect before its
 * first page): the tab lets go of the forward, and its pages may no longer
 * reach it. History keeps the thread's address, so coming back opens a live
 * forward again (`onBlocked`).
 */
function noteArrival(tab: BrowserTab, url: string): void {
  const origin = originOf(url);
  if (!tab.forwarded || origin === tab.forwarded.origin) return;
  release(tab.id);
  setTabs((state) => patchTab(state, tab.id, { forwarded: null }));
  void browserBridge()
    ?.policy(tab.id, remotePolicy(null))
    .catch(() => undefined);
}

function onShellEvent(event: TabEvent): void {
  const tab = findTab(getTabs(), event.tab);
  if (!tab) return;
  switch (event.kind) {
    case "loading":
      // The page before's while the next load looks up where it goes: the
      // tab already shows that load's address.
      if (current(tab, "loading", event.url)) {
        noteArrival(tab, event.url);
        // A new document is here, so nothing waits on the one before.
        setTabs((state) =>
          patchTab(state, tab.id, {
            loading: true,
            url: shownFor(tab, event.url),
            dialog: null,
            download: null,
          }),
        );
      }
      // A new document starts locked; the person who has control keeps it.
      if (tab.owner === "agent" && tab.control === "person") void applyLock(tab.id, false);
      return;
    case "loaded":
      // The page before finished after this tab's next load began: nothing
      // about the tab's page now, which is still loading.
      if (!current(tab, "loaded", event.url)) return;
      noteArrival(tab, event.url);
      setTabs((state) =>
        patchTab(state, tab.id, { loading: false, url: shownFor(tab, event.url) }),
      );
      void applyLock(tab.id, tab.owner === "agent" && tab.control === "agent");
      return;
    case "title":
      setTabs((state) => patchTab(state, tab.id, { title: event.title }));
      return;
    case "dialog":
      setTabs((state) =>
        patchTab(state, tab.id, {
          dialog: {
            id: event.id,
            kind: event.dialog,
            message: event.message,
            defaultText: event.default_text ?? null,
          },
        }),
      );
      return;
    case "new_window":
      // A page in an agent's tab opens no tabs of its own: the computer
      // knows only the tabs its agent opened, and a page could otherwise fill
      // the app's room with tabs nobody answers for. The agent opens tabs
      // itself (`browser_open`).
      if (tab.owner === "agent") return;
      void openPopup(tab, event.url);
      return;
    case "blocked":
      void onBlocked(tab, event);
      return;
    case "download":
      onDownload(tab, event);
      return;
  }
}

/**
 * The page sent a file. A load in flight that turned out to be one never
 * shows a page: the tab keeps the page it had and stops loading.
 */
function onDownload(tab: BrowserTab, event: Extract<TabEvent, { kind: "download" }>): void {
  const { state: outcome, name, id } = event;
  const instead = arriving.get(tab.id)?.load != null;
  if (instead) arriving.delete(tab.id);
  setTabs((state) =>
    patchTab(state, tab.id, {
      download: { state: outcome, name, id },
      ...(instead ? { loading: false } : {}),
    }),
  );
}

/** Shows a download the tab saved in the Finder or Explorer. */
export async function showDownload(id: number): Promise<void> {
  await browserBridge()
    ?.showDownload(id)
    .catch(() => undefined);
}

/** Puts away a tab's download line. */
export function dismissDownload(tabId: string): void {
  setTabs((state) => patchTab(state, tabId, { download: null }));
}

/**
 * Whether a cancelled navigation was the page's own: Windows says so; macOS
 * asks about every frame without saying whose, so a URL one of the page's
 * frames loads is taken as that frame's.
 */
async function isTopNavigation(tabId: string, url: string, top: boolean | null | undefined) {
  if (typeof top === "boolean") return top;
  try {
    const answer = (await browserBridge()?.call(tabId, "frameOf", { url })) as {
      frame?: boolean;
    } | null;
    return answer?.frame !== true;
  } catch {
    return true;
  }
}

/**
 * Whether a refused navigation to `url` was a plain GET, which can be sent
 * again through a forward. Neither engine tells the shell a navigation's
 * method (wry passes only its URL), so the page's own note of the forms it
 * sent decides: a form sent there with another method (a POST) is not.
 * The note is the page's word; a page that lies only changes how its own
 * form fails.
 */
async function sentPlainly(tabId: string, url: string): Promise<boolean> {
  try {
    const answer = (await browserBridge()?.call(tabId, "formSent", { url })) as {
      method?: string | null;
    } | null;
    // A page that did not answer (an error, no runtime) is not known to be a GET.
    if (!answer || typeof answer !== "object" || !("method" in answer)) return false;
    return answer.method === null || answer.method === "get";
  } catch {
    return false;
  }
}

/**
 * A person's link that asks for a new window opens a tab beside its page.
 * The shell opens it again by its URL, a GET, so a form sent to a new window
 * with another method (a POST) opens nothing rather than arrive without its
 * body.
 */
async function openPopup(tab: BrowserTab, url: string): Promise<void> {
  if (!(await sentPlainly(tab.id, url))) return;
  if (!findTab(getTabs(), tab.id)) return;
  openTab(tab.threadId, shownFor(tab, url), { machine: tab.machine });
}

async function onBlocked(tab: BrowserTab, event: Extract<TabEvent, { kind: "blocked" }>) {
  // A frame's refused load leaves the page as it is.
  if (!(await isTopNavigation(tab.id, event.url, event.top))) return;
  if (!findTab(getTabs(), tab.id)) return;
  if (event.reason === "not_forwarded") {
    // A proxied tab keeps the page's own address (only `0.0.0.0` and `::`
    // become `localhost`); a forwarded one goes back to the thread's.
    const shown = proxies.has(tab.id)
      ? proxiedUrl(event.url, socksHosts)
      : logicalUrl(event.url, forwardHistory.get(tab.id));
    // A link, redirect or history entry to the thread's `localhost`: route
    // it through the thread's forward when its server is listed. Only a
    // plain GET can be sent again: the shell cannot carry a form's body.
    if (!(await sentPlainly(tab.id, event.url))) {
      if (!findTab(getTabs(), tab.id)) return;
      setTabs((state) =>
        patchTab(state, tab.id, {
          loading: false,
          problem: { kind: "form", port: loopbackPort(shown) ?? 0 },
        }),
      );
      return;
    }
    await load(tab.id, shown, { follows: true });
    return;
  }
  const reason =
    event.reason === "app_origin" || event.reason === "private" || event.reason === "invalid"
      ? event.reason
      : "scheme";
  setTabs((state) =>
    patchTab(state, tab.id, { loading: false, problem: { kind: "refused", reason } }),
  );
}

// The agent's tabs.

let lockLabel = "";

/** The words the lock shows over an agent's page (set by the pane in the active language). */
export function setLockLabel(label: string): void {
  lockLabel = label;
}

function nonce(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** The document-start lock of an agent's tab, made once per tab. */
function agentLock(tabId: string): string {
  const value = lockNonces.get(tabId) ?? nonce();
  lockNonces.set(tabId, value);
  return lockScript(value, lockLabel);
}

/**
 * What runs at the start of every document in a tab: the note of forms the
 * page sends (every tab), and for an agent's tab the note of its page's
 * errors and the lock.
 */
function tabScript(tabId: string, owner: TabOwner): string {
  if (owner !== "agent") return FORM_WATCH_SCRIPT;
  return [FORM_WATCH_SCRIPT, ERROR_WATCH_SCRIPT, agentLock(tabId)].join("\n");
}

async function applyLock(tabId: string, on: boolean): Promise<void> {
  await browserBridge()
    ?.call(tabId, "lock", { on, label: lockLabel })
    .catch(() => undefined);
}

/** The person takes an agent's tab: the agent's input is refused until they give it back. */
export async function takeControl(tabId: string): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  if (tab?.owner !== "agent" || tab.control === "person") return;
  setTabs((state) => patchTab(state, tabId, { control: "person", personUsed: true }));
  await applyLock(tabId, false);
  await browserBridge()
    ?.focus(tabId)
    .catch(() => undefined);
}

/** The person gives an agent's tab back. */
export async function releaseControl(tabId: string): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  if (tab?.owner !== "agent" || tab.control === "agent") return;
  setTabs((state) => patchTab(state, tabId, { control: "agent" }));
  await applyLock(tabId, true);
}

// Picking and capturing.

const PICK_POLL_MS = 200;
const PICK_LIMIT_MS = 5 * 60 * 1000;

/** Picks one element in a tab; null when the person cancels or the tab goes. */
export async function pickElement(
  tabId: string,
  signal: AbortSignal,
): Promise<PickedElement | null> {
  const bridge = browserBridge();
  if (!bridge) return null;
  await bridge.call(tabId, "pickStart");
  await bridge.focus(tabId).catch(() => undefined);
  const until = Date.now() + PICK_LIMIT_MS;
  try {
    while (!signal.aborted && Date.now() < until) {
      await new Promise((resolve) => setTimeout(resolve, PICK_POLL_MS));
      if (!findTab(getTabs(), tabId)) return null;
      const answer = (await bridge.call(tabId, "pickPoll")) as {
        state?: string;
        element?: unknown;
      };
      if (answer?.state === "done") return readPicked(answer.element);
      if (answer?.state === "cancelled" || answer?.state === "idle") return null;
    }
    return null;
  } finally {
    if (signal.aborted || Date.now() >= until) {
      await bridge.call(tabId, "pickCancel").catch(() => undefined);
    }
  }
}

/** The thread's computer changed (or went) while a capture ran: nothing was added. */
export class ComputerChanged extends Error {
  constructor() {
    super("computerChanged");
  }
}

/**
 * The computer a capture is for, bound when it starts: the tab's computer,
 * its client, and its thread's draft tray there. Null when the tab's
 * computer is not connected or not in front.
 */
type CaptureTarget = {
  machine: MachineKey;
  client: ReinClient;
  tray: string;
  threadId: string;
};

function captureTarget(tab: BrowserTab): CaptureTarget | null {
  const machine = tab.machine ?? frontMachine();
  const client = clientOf(tab);
  if (!client || machine !== frontMachine()) return null;
  const thread = sliceFor(machine)?.threads[tab.threadId];
  if (!thread) return null;
  return {
    machine,
    client,
    tray: threadTrayKey(thread.host, tab.threadId),
    threadId: tab.threadId,
  };
}

/** Whether the computer a capture started for is still connected, the same client, and in front. */
function stillThere(target: CaptureTarget): boolean {
  return clientFor(target.machine) === target.client && frontMachine() === target.machine;
}

/** A PNG of what the tab shows. */
export async function capture(tabId: string): Promise<Blob> {
  const bridge = browserBridge();
  // i18n-ignore-next-line: a developer-facing failure; the pane hides capture without a bridge
  if (!bridge) throw new Error("no browser");
  return bridge.screenshot(tabId);
}

/**
 * Adds a picked element to its thread's draft: a block of text naming it,
 * and a crop of the page around it when the page can be captured. Both go
 * to the computer the pick was for; if that computer went or another came
 * to the front meanwhile, nothing is added (`ComputerChanged`).
 */
export async function attachPicked(tabId: string, element: PickedElement): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  if (!tab) return;
  const bound = captureTarget(tab);
  if (!bound) throw new ComputerChanged();
  let file: File | null = null;
  try {
    const image = await capture(tabId);
    const bitmap = await createImageBitmap(image);
    const rect = cropRect(element, bitmap.width, bitmap.height);
    bitmap.close();
    if (rect) file = await cropImage(image, rect, captureName("element", tab.url));
  } catch {
    // The text alone still says which element was meant.
  }
  if (!stillThere(bound)) throw new ComputerChanged();
  appendToComposer(bound.threadId, pickedText(element, tab.forwarded));
  if (file) addAttachmentFiles(bound.tray, [file], bound.client);
}

/**
 * Adds a screenshot of the tab to its thread's draft and opens it to draw
 * on, on the computer the capture started for (`ComputerChanged` otherwise).
 */
export async function annotatePage(tabId: string): Promise<void> {
  const tab = findTab(getTabs(), tabId);
  if (!tab) return;
  const bound = captureTarget(tab);
  if (!bound) throw new ComputerChanged();
  const image = await capture(tabId);
  if (!stillThere(bound)) throw new ComputerChanged();
  const file = new File([image], captureName("page", tab.url), { type: "image/png" });
  const [key] = addAttachmentFiles(bound.tray, [file], bound.client);
  if (key) requestAnnotate(key);
}
