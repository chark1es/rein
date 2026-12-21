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
 * A tab holds its thread on its listener for as long as the tab is open
 * ([`holdSocks`]), whatever page it shows: a page on a public address may
 * fetch the thread's `localhost` too. The hold also keeps the thread's server
 * list fresh. Holders belong to the key, not to one listener, so a listener
 * the shell lost and made again still routes the tabs that held it.
 *
 * A listener the shell lost while tabs hold it is asked for again at once
 * ([`watchSocks`] hears how that went): their pages were made with its port,
 * and the shell makes it again on that port when it can, so they keep
 * working without a new tab to ask for it.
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

type Gate = { started: Promise<ActiveForward> };

const gates = new Map<string, Gate>();
/** Who hears a held listener made again after a loss (`watchSocks`). */
const watchers = new Set<(key: string, port: number | null) => void>();
/** Each listener key's holders, kept apart from its gate (see above). */
const holdersByKey = new Map<string, Map<number, Holder>>();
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
 * resolves with its port once it listens. Rejects when the shell has none to
 * give.
 */
export async function openSocks(bridge: SocksBridge, key: string): Promise<number> {
  let gate = gates.get(key);
  if (!gate) {
    const created: Gate = {
      started: startSocks({
        bridge,
        key,
        route: (port) => routeFor(holdersByKey.get(key)?.values() ?? [], port),
        // The OS took the listener away: the next tab asks the shell for a
        // new one rather than getting this stopped one back, and tabs that
        // hold it get one now (`rebind`).
        onLost: () => {
          if (gates.get(key) !== created) return;
          gates.delete(key);
          rebind(bridge, key);
        },
      }),
    };
    gate = created;
    gates.set(key, created);
    // A listener that failed to start is asked for again next time.
    created.started.catch(() => {
      if (gates.get(key) === created) gates.delete(key);
    });
  }
  return (await gate.started).localPort;
}

/**
 * Asks the shell again for lost listener `key` while tabs hold it: their
 * pages were made with its port, and a reload or a link reaches nothing
 * until a listener is there. The shell makes it on the same port when it can
 * (which Windows needs: a data folder's proxy is fixed); `watchSocks` hears
 * the port it got, or null when there is none.
 */
function rebind(bridge: SocksBridge, key: string): void {
  if (!holdersByKey.get(key)?.size) return;
  openSocks(bridge, key).then(
    (port) => tell(key, port),
    () => tell(key, null),
  );
}

function tell(key: string, port: number | null): void {
  for (const watcher of watchers) watcher(key, port);
}

/**
 * Hears each held listener the shell lost and was asked for again: its key,
 * and its new port, or null when the shell could not make it.
 */
export function watchSocks(watcher: (key: string, port: number | null) => void): () => void {
  watchers.add(watcher);
  return () => watchers.delete(watcher);
}

/**
 * The port listener `key` listens on now, asking the shell for it when it is
 * gone (lost, or never asked for this page); null when there is none.
 */
export function socksPort(bridge: SocksBridge, key: string): Promise<number | null> {
  return openSocks(bridge, key).catch(() => null);
}

/**
 * A tab of `threadId` on `client` goes through listener `key`: the thread's
 * servers are reachable through it, and its list kept fresh, until the
 * returned release (the tab closed).
 */
export function holdSocks(key: string, client: ReinClient, threadId: string): () => void {
  holderCount += 1;
  const id = holderCount;
  let holders = holdersByKey.get(key);
  if (!holders) {
    holders = new Map();
    holdersByKey.set(key, holders);
  }
  holders.set(id, { client, threadId });
  const letGo = holdServers(client, threadId, () => undefined);
  let held = true;
  return () => {
    if (!held) return;
    held = false;
    const current = holdersByKey.get(key);
    current?.delete(id);
    if (current?.size === 0) holdersByKey.delete(key);
    letGo();
  };
}

/** Stops listener `key` (an agent's tab closed); its connections end. */
export function closeSocks(key: string): void {
  holdersByKey.delete(key);
  dropSocks(key);
}

/**
 * Forgets listener `key`, which the shell says is gone, keeping its holders:
 * the next tab asks the shell for a new one.
 */
export function dropSocks(key: string): void {
  const gate = gates.get(key);
  if (!gate) return;
  gates.delete(key);
  void gate.started.then((active) => active.stop()).catch(() => undefined);
}

/** Test seam: forgets every listener this page served. */
export function resetSocksForTests(): void {
  gates.clear();
  holdersByKey.clear();
  holderCount = 0;
}
