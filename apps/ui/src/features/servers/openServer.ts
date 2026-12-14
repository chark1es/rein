/**
 * How a dev server's page opens on this device (ADR-139).
 *
 * - The same computer (the plain loopback connection): `http://localhost:<port>/`.
 * - Another computer, from the desktop or phone app: through a local forward
 *   in the shell, `http://127.0.0.1:<local port>/`, which carries the page's
 *   connections through preview tunnels.
 * - The hosted web app and the browser build have no shell to listen on a
 *   port, so they say where the page can be opened instead.
 * - Demo mode shows a demo page.
 */

import type { LocalServer, LocalServersView } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { isHostedWeb } from "@/lib/platform/hosted";
import { type ForwardBridge, shellForwardBridge } from "@/lib/platform/portForward";
import type { ServerPreview } from "@/lib/store/appStore";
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
  demo,
  hosted,
  bridge,
}: {
  view: Pick<LocalServersView, "tunnel" | "discovery">;
  sameComputer: boolean;
  demo: boolean;
  hosted: boolean;
  bridge: ForwardBridge | null;
}): OpenPlan {
  if (view.discovery === "off_by_environment") return { kind: "blocked", reason: "discoveryOff" };
  if (view.discovery === "unsupported") return { kind: "blocked", reason: "unsupportedOs" };
  if (demo) return { kind: "demo" };
  if (sameComputer) return { kind: "local" };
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
    demo: client.isMock,
    hosted: isHostedWeb(),
    bridge: shellForwardBridge(),
  });
}

/**
 * Open forwards, per client and `thread|port`, so a second Open reuses one.
 *
 * A forward lives on its own, apart from any list on screen: a page opened in
 * the system browser keeps using it after the panel closes. So it is stopped
 * by what ends its use, whether or not a view watches the thread:
 *
 * - its server is gone from the thread's list (`stopGoneForwards`, while a
 *   view watches), or the computer refuses a tunnel to it outright;
 * - the computer turns the tunnel off (a watched view says so, or any of the
 *   client's tunnels closes as `turned_off`);
 * - the client stops (its computer was removed or replaced);
 * - the page reloads or the interface updates: the shell's forwards are
 *   stopped when the bridge first starts (`shellForwardBridge`).
 */
type ClientForwards = {
  open: Map<string, Promise<ActiveForward>>;
  /** Unsubscribes from the client's stop and tunnel-close events. */
  off: () => void;
};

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
    if (reason.kind === "turned_off") stopAllForwards(client);
  });
  entry = {
    open: new Map(),
    off: () => {
      offStop();
      offClosed();
    },
  };
  forwards.set(client, entry);
  return entry;
}

/** Stops one forward, if it is still the one registered under `id`. */
function stopForward(client: ReinClient, id: string, started: Promise<ActiveForward>): void {
  const entry = forwards.get(client);
  if (!entry || entry.open.get(id) !== started) return;
  entry.open.delete(id);
  stopStarted(started);
}

/** Where the page for `server` loads, starting a forward when it needs one. */
export async function serverPreview(
  client: ReinClient,
  threadId: string,
  server: LocalServer,
  plan: OpenPlan,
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
      const { open } = forwardsOf(client);
      const id = key(threadId, server.port);
      let started = open.get(id);
      if (!started) {
        const mine: Promise<ActiveForward> = startForward({
          link: linkFor(client),
          bridge: plan.bridge,
          threadId,
          port: server.port,
          onRefused: () => stopForward(client, id, mine),
        });
        started = mine;
        open.set(id, mine);
        // A forward that failed to start is not kept for the next Open.
        mine.catch(() => {
          if (open.get(id) === mine) open.delete(id);
        });
      }
      const forward = await started;
      return { port: server.port, url: `http://127.0.0.1:${forward.localPort}/`, via: "tunnel" };
    }
  }
}

/** Stops the forwards of `threadId`'s servers that are no longer listed. */
export function stopGoneForwards(client: ReinClient, threadId: string, ports: number[]): void {
  const entry = forwards.get(client);
  if (!entry) return;
  const listed = new Set(ports.map((port) => key(threadId, port)));
  for (const [id, started] of entry.open) {
    if (!id.startsWith(`${threadId}|`) || listed.has(id)) continue;
    entry.open.delete(id);
    stopStarted(started);
  }
}

/** Stops every forward of `client`'s servers (a turned-off tunnel, a stopped client). */
export function stopAllForwards(client: ReinClient): void {
  const entry = forwards.get(client);
  if (!entry) return;
  forwards.delete(client);
  entry.off();
  for (const started of entry.open.values()) stopStarted(started);
}

/** Test seam: the forwards `client` holds, by `thread|port`. */
export function openForwardKeys(client: ReinClient): string[] {
  return [...(forwards.get(client)?.open.keys() ?? [])];
}
