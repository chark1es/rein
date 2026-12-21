/**
 * The browser's SOCKS listeners (ADR-216): how a tab of a thread on another
 * computer keeps its `localhost` origin.
 *
 * The desktop shell gives such a tab a proxy for loopback names only. Each
 * connection its pages make to `localhost:<port>` (the page, an API on
 * another port, a WebSocket) arrives at the shell's listener asking for that
 * port, and is carried through a preview tunnel to the thread's computer when
 * a thread holding the listener lists the port. Anything else is refused, so
 * a page never reaches this desktop's own servers or a port nobody listed.
 *
 * Listeners are named by key:
 *
 * - `computer:<machine>` is shared by a person's tabs of that computer, and
 *   kept (with its port) while the app runs: a webview's proxy is fixed when
 *   it is made. Its pages reach what any of those tabs' threads lists.
 * - `agent:<tab>` is an agent's tab's own, stopped when the tab closes: its
 *   pages reach only its own thread's servers.
 *
 * A tab holds its thread on its listener while it shows a page there
 * ([`holdSocks`]), which also keeps the thread's server list fresh.
 */

import { holdServers, latestServers } from "@/features/servers/serversStore";
import {
  type ActiveForward,
  linkFor,
  type Route,
  startSocks,
  type TunnelLink,
} from "@/features/servers/tunnelForward";
import type { ReinClient } from "@/lib/client/client";
import type { SocksBridge } from "@/lib/platform/portForward";

type Holder = { client: ReinClient; threadId: string };

type Gate = {
  started: Promise<ActiveForward>;
  holders: Map<number, Holder>;
};

const gates = new Map<string, Gate>();
/** One link per client, so a listener hears each computer's tunnels once. */
const links = new WeakMap<ReinClient, TunnelLink>();
let holderCount = 0;

function linkOf(client: ReinClient): TunnelLink {
  let link = links.get(client);
  if (!link) {
    link = linkFor(client);
    links.set(client, link);
  }
  return link;
}

/** The key of the listener a tab's loopback names go to. */
export function socksKey(tab: {
  id: string;
  owner: "person" | "agent";
  machine: string | null;
}): string {
  return tab.owner === "agent" ? `agent:${tab.id}` : `computer:${tab.machine ?? "front"}`;
}

/**
 * The thread (and its computer's link) a connection to `port` goes to: the
 * first holder whose computer says its tunnel is open and whose thread lists
 * the port, or null.
 */
export function routeFor(holders: Iterable<Holder>, port: number): Route | null {
  for (const { client, threadId } of holders) {
    const view = latestServers(client, threadId);
    if (view?.tunnel !== "available") continue;
    if (!view.servers.some((server) => server.port === port)) continue;
    return { link: linkOf(client), threadId, port };
  }
  return null;
}

/**
 * Makes sure the shell's listener `key` exists and is served by this page;
 * resolves once it listens. Rejects when the shell has none to give.
 */
export async function openSocks(bridge: SocksBridge, key: string): Promise<void> {
  let gate = gates.get(key);
  if (!gate) {
    const holders = new Map<number, Holder>();
    const created: Gate = {
      holders,
      started: startSocks({ bridge, key, route: (port) => routeFor(holders.values(), port) }),
    };
    gate = created;
    gates.set(key, created);
    // A listener that failed to start is asked for again next time.
    created.started.catch(() => {
      if (gates.get(key) === created) gates.delete(key);
    });
  }
  await gate.started;
}

/**
 * A tab of `threadId` on `client` shows a page through listener `key`: the
 * thread's servers are reachable through it, and its list kept fresh, until
 * the returned release.
 */
export function holdSocks(key: string, client: ReinClient, threadId: string): () => void {
  const gate = gates.get(key);
  if (!gate) return () => undefined;
  holderCount += 1;
  const id = holderCount;
  gate.holders.set(id, { client, threadId });
  const letGo = holdServers(client, threadId, () => undefined);
  let held = true;
  return () => {
    if (!held) return;
    held = false;
    gate.holders.delete(id);
    letGo();
  };
}

/** Stops listener `key` (an agent's tab closed); its connections end. */
export function closeSocks(key: string): void {
  const gate = gates.get(key);
  if (!gate) return;
  gates.delete(key);
  gate.holders.clear();
  void gate.started.then((active) => active.stop()).catch(() => undefined);
}

/** Test seam: forgets every listener this page served. */
export function resetSocksForTests(): void {
  gates.clear();
  holderCount = 0;
}
