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
    demo: client.getSnapshot().transport === "mock",
    hosted: isHostedWeb(),
    bridge: shellForwardBridge(),
  });
}

/** Open forwards, per client and `thread|port`, so a second Open reuses one. */
const forwards = new WeakMap<ReinClient, Map<string, Promise<ActiveForward>>>();

function key(threadId: string, port: number): string {
  return `${threadId}|${port}`;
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
      let open = forwards.get(client);
      if (!open) {
        open = new Map();
        forwards.set(client, open);
      }
      const id = key(threadId, server.port);
      let started = open.get(id);
      if (!started) {
        started = startForward({
          link: linkFor(client),
          bridge: plan.bridge,
          threadId,
          port: server.port,
        });
        open.set(id, started);
        // A forward that failed to start is not kept for the next Open.
        started.catch(() => open?.delete(id));
      }
      const forward = await started;
      return { port: server.port, url: `http://127.0.0.1:${forward.localPort}/`, via: "tunnel" };
    }
  }
}

/** Stops the forwards of `threadId`'s servers that are no longer listed. */
export function stopGoneForwards(client: ReinClient, threadId: string, ports: number[]): void {
  const open = forwards.get(client);
  if (!open) return;
  const listed = new Set(ports.map((port) => key(threadId, port)));
  for (const [id, started] of open) {
    if (!id.startsWith(`${threadId}|`) || listed.has(id)) continue;
    open.delete(id);
    void started.then((forward) => forward.stop()).catch(() => undefined);
  }
}

/** Stops every forward of `client`'s servers (a turned-off tunnel). */
export function stopAllForwards(client: ReinClient): void {
  const open = forwards.get(client);
  if (!open) return;
  forwards.delete(client);
  for (const started of open.values()) {
    void started.then((forward) => forward.stop()).catch(() => undefined);
  }
}
