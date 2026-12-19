/**
 * How a dev server's page opens on this device (ADR-158).
 *
 * - A daemon whose `localhost` is this device's (the plain loopback
 *   connection): `http://localhost:<port>/`.
 * - Another computer, or a WSL distro with a loopback of its own (ADR-205),
 *   from the desktop or phone app: through a local forward in the shell,
 *   which carries the page's connections through preview tunnels. The forward
 *   takes the server's own port when nothing here serves it, and keeps the
 *   port it got for its `thread|port` while the app runs, so the page keeps
 *   its origin (and its storage) when the forward is made again.
 * - The hosted web app and the browser build have no shell to listen on a
 *   port, so they say where the page can be opened instead.
 * - Demo mode shows a demo page.
 */

import type { LocalServer, LocalServersView } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { isHostedWeb } from "@/lib/platform/hosted";
import { type ForwardBridge, shellForwardBridge } from "@/lib/platform/portForward";
import type { ServerPreview } from "@/lib/store/appStore";
import { holdServers, latestServers } from "./serversStore";
import { type ActiveForward, linkFor, startForward } from "./tunnelForward";

/** Why a server cannot open here. */
export type BlockedReason =
  | "hosted"
  | "noShell"
  | "turnedOff"
  | "notPermitted"
  | "discoveryOff"
  | "unsupportedOs";

export type OpenPlan =
  | { kind: "local" }
  | { kind: "tunnel"; bridge: ForwardBridge }
  | { kind: "demo" }
  | { kind: "blocked"; reason: BlockedReason };

/** Decides how this device opens the servers in `view`. */
export function openPlan({
  view,
  sameComputer,
  sharesLoopback = sameComputer,
  demo,
  hosted,
  bridge,
}: {
  view: Pick<LocalServersView, "tunnel" | "discovery">;
  /** The daemon runs on this device (a WSL distro does). */
  sameComputer: boolean;
  /** `localhost` here is the daemon's `localhost`; by default, `sameComputer`. */
  sharesLoopback?: boolean;
  demo: boolean;
  hosted: boolean;
  bridge: ForwardBridge | null;
}): OpenPlan {
  if (view.discovery === "off_by_environment") return { kind: "blocked", reason: "discoveryOff" };
  if (view.discovery === "unsupported") return { kind: "blocked", reason: "unsupportedOs" };
  if (demo) return { kind: "demo" };
  if (sharesLoopback) return { kind: "local" };
  // The same computer behind its own loopback (WSL): the tunnel when it can,
  // else this device's localhost relay, as before ADR-205.
  if (sameComputer) {
    return view.tunnel === "available" && bridge ? { kind: "tunnel", bridge } : { kind: "local" };
  }
  if (hosted) return { kind: "blocked", reason: "hosted" };
  if (view.tunnel === "turned_off") return { kind: "blocked", reason: "turnedOff" };
  if (view.tunnel === "not_permitted") return { kind: "blocked", reason: "notPermitted" };
  if (!bridge) return { kind: "blocked", reason: "noShell" };
  return { kind: "tunnel", bridge };
}

/** The plan for the client in front. */
export function planFor(client: ReinClient, view: LocalServersView): OpenPlan {
  return openPlan({
    view,
    sameComputer: client.sameComputer,
    sharesLoopback: client.sharesLoopback,
    demo: client.isMock,
    hosted: isHostedWeb(),
    bridge: shellForwardBridge(),
  });
}

/**
 * Open forwards, per client and `thread|port`, so a second Open reuses one.
 *
 * A forward lives apart from any list on screen: a page opened in the system
 * browser keeps using it after the panel closes. Its life follows what lasts,
 * never a single sample:
 *
 * - it holds its own watch of its thread (`holdServers`), so it hears its
 *   server and the tunnel whether or not a panel is open;
 * - a server missing from the list, or a tunnel the computer refuses
 *   (`forbidden`), starts a grace period ([`GONE_GRACE_MS`]); the forward
 *   stops only if the port is still not listed when it ends, so a dev server
 *   that restarts on save keeps its page;
 * - it stops at once when the computer says the tunnel is turned off or not
 *   permitted (the views that show its page stay counted, so the forward a
 *   page starts again once the tunnel is back is kept while it shows), when
 *   the client stops (its computer was removed or replaced),
 *   or when the page reloads or the interface updates (the shell's forwards
 *   are stopped when the bridge first starts, `shellForwardBridge`);
 * - a forward opened in the app retires once no view shows its page; one
 *   handed to the system browser is kept until its server is gone or the
 *   tunnel is off.
 */
type Forward = {
  threadId: string;
  port: number;
  started: Promise<ActiveForward>;
  /** Handed to the system browser: kept without a view. */
  external: boolean;
  /** The port went missing; the forward stops if it still is when this fires. */
  missing: ReturnType<typeof setTimeout> | null;
  retire: ReturnType<typeof setTimeout> | null;
  /** Releases the forward's watch of its thread. */
  release: () => void;
};

type ClientForwards = {
  open: Map<string, Forward>;
  /**
   * The local port each `thread|port` forward last had, asked for again when
   * it is made again, so its page keeps its origin (ADR-205).
   */
  ports: Map<string, number>;
  /** Views showing each `thread|port` page; outlives the forward behind it. */
  uses: Map<string, number>;
  /** Unsubscribes from the client's stop and tunnel-close events. */
  off: () => void;
};

/** How long a port may be missing before its forward stops. */
export const GONE_GRACE_MS = 10_000;
/** How long an in-app forward waits for a view before it retires. */
export const RETIRE_MS = 3_000;

const forwards = new WeakMap<ReinClient, ClientForwards>();

function key(threadId: string, port: number): string {
  return `${threadId}|${port}`;
}

function stopStarted(started: Promise<ActiveForward>): void {
  void started.then((forward) => forward.stop()).catch(() => undefined);
}

function forwardsOf(client: ReinClient): ClientForwards {
  let entry = forwards.get(client);
  if (entry) return entry;
  const offStop = client.onStop(() => stopAllForwards(client));
  const offClosed = client.onTunnelClosed(({ reason }) => {
    // The pages still on screen keep their views: one that resolves its
    // forward again once the tunnel is back holds it as before.
    if (reason.kind === "turned_off") stopOpenForwards(client);
  });
  entry = {
    open: new Map(),
    ports: new Map(),
    uses: new Map(),
    off: () => {
      offStop();
      offClosed();
    },
  };
  forwards.set(client, entry);
  return entry;
}

function clearTimers(forward: Forward): void {
  if (forward.missing) clearTimeout(forward.missing);
  if (forward.retire) clearTimeout(forward.retire);
  forward.missing = null;
  forward.retire = null;
}

/** Stops one forward, if it is still the one registered under its key. */
function stopForward(client: ReinClient, forward: Forward): void {
  const entry = forwards.get(client);
  const id = key(forward.threadId, forward.port);
  if (!entry || entry.open.get(id) !== forward) return;
  entry.open.delete(id);
  clearTimers(forward);
  forward.release();
  stopStarted(forward.started);
}

function listed(view: LocalServersView | null, port: number): boolean {
  return !!view && view.servers.some((server) => server.port === port);
}

/** The port is missing (or refused): stop when the grace ends, unless it is back. */
function startGrace(client: ReinClient, forward: Forward): void {
  if (forward.missing) return;
  forward.missing = setTimeout(() => {
    forward.missing = null;
    const view = latestServers(client, forward.threadId);
    // No answer yet (a reconnect): the next one decides.
    if (!view) return;
    if (view.tunnel !== "available" || !listed(view, forward.port)) stopForward(client, forward);
  }, GONE_GRACE_MS);
}

function heard(client: ReinClient, forward: Forward, view: LocalServersView): void {
  if (view.tunnel !== "available") {
    // Turned off or not permitted: the computer said so, not a sample.
    stopForward(client, forward);
    return;
  }
  if (listed(view, forward.port)) {
    if (forward.missing) clearTimeout(forward.missing);
    forward.missing = null;
  } else {
    startGrace(client, forward);
  }
}

/** Retires an in-app forward that no view shows, after a short wait. */
function scheduleRetire(client: ReinClient, forward: Forward): void {
  if (forward.external || forward.retire) return;
  forward.retire = setTimeout(() => {
    forward.retire = null;
    const entry = forwards.get(client);
    const id = key(forward.threadId, forward.port);
    if (forward.external || (entry?.uses.get(id) ?? 0) > 0) return;
    stopForward(client, forward);
  }, RETIRE_MS);
}

/** Where the page for `server` loads, starting a forward when it needs one. */
export async function serverPreview(
  client: ReinClient,
  threadId: string,
  server: Pick<LocalServer, "port">,
  plan: OpenPlan,
  where: "here" | "browser" = "here",
): Promise<ServerPreview> {
  switch (plan.kind) {
    case "local":
      return { port: server.port, url: `http://localhost:${server.port}/`, via: "local" };
    case "demo":
      return { port: server.port, url: `http://localhost:${server.port}/`, via: "demo" };
    case "blocked":
      // i18n-ignore-next-line: a programming error, never shown; the list disables Open first
      throw new Error(`a server cannot open here: ${plan.reason}`);
    case "tunnel": {
      const entry = forwardsOf(client);
      const id = key(threadId, server.port);
      let forward = entry.open.get(id);
      if (!forward) {
        const created: Forward = {
          threadId,
          port: server.port,
          external: false,
          missing: null,
          retire: null,
          release: () => undefined,
          started: startForward({
            link: linkFor(client),
            bridge: plan.bridge,
            threadId,
            port: server.port,
            prefer: entry.ports.get(id) ?? server.port,
            onRefused: () => startGrace(client, created),
            // The OS took the shell's listener: the next Open makes a new
            // one, on the same port when it can.
            onLost: () => stopForward(client, created),
          }),
        };
        forward = created;
        entry.open.set(id, created);
        created.release = holdServers(client, threadId, (view) => heard(client, created, view));
        // A forward that failed to start is not kept for the next Open.
        created.started.then(
          (started) => entry.ports.set(id, started.localPort),
          () => stopForward(client, created),
        );
      }
      if (where === "browser") {
        forward.external = true;
        if (forward.retire) clearTimeout(forward.retire);
        forward.retire = null;
      } else if ((entry.uses.get(id) ?? 0) === 0) {
        // The view that shows it takes its use when it mounts.
        scheduleRetire(client, forward);
      }
      const started = await forward.started;
      return { port: server.port, url: `${started.origin}/`, via: "tunnel" };
    }
  }
}

/**
 * A view shows the page of `threadId`'s server on `port`: its forward stays
 * while any view does. Returns the release.
 */
export function showForwardedPage(client: ReinClient, threadId: string, port: number): () => void {
  const entry = forwardsOf(client);
  const id = key(threadId, port);
  entry.uses.set(id, (entry.uses.get(id) ?? 0) + 1);
  const forward = entry.open.get(id);
  if (forward?.retire) {
    clearTimeout(forward.retire);
    forward.retire = null;
  }
  let used = true;
  return () => {
    if (!used) return;
    used = false;
    const count = (entry.uses.get(id) ?? 1) - 1;
    if (count > 0) entry.uses.set(id, count);
    else entry.uses.delete(id);
    const current = forwards.get(client)?.open.get(id);
    if (count <= 0 && current) scheduleRetire(client, current);
  };
}

/** The page of `threadId`'s server on `port` is also open in the system browser. */
export function keepForBrowser(client: ReinClient, threadId: string, port: number): void {
  const forward = forwards.get(client)?.open.get(key(threadId, port));
  if (!forward) return;
  forward.external = true;
  if (forward.retire) clearTimeout(forward.retire);
  forward.retire = null;
}

/**
 * Stops every forward of `client`'s servers (a turned-off tunnel) but keeps
 * the count of views that show each page, which outlives the forwards.
 */
function stopOpenForwards(client: ReinClient): void {
  const entry = forwards.get(client);
  if (!entry) return;
  const open = [...entry.open.values()];
  entry.open.clear();
  for (const forward of open) {
    clearTimers(forward);
    forward.release();
    stopStarted(forward.started);
  }
}

/** Stops every forward of `client`'s servers and forgets the client (it stopped). */
export function stopAllForwards(client: ReinClient): void {
  const entry = forwards.get(client);
  if (!entry) return;
  stopOpenForwards(client);
  forwards.delete(client);
  entry.off();
}

/** Test seam: the forwards `client` holds, by `thread|port`. */
export function openForwardKeys(client: ReinClient): string[] {
  return [...(forwards.get(client)?.open.keys() ?? [])];
}
