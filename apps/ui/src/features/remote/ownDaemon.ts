/**
 * This desktop's own daemon, proven rather than assumed (ADR-142).
 *
 * "This computer" in Settings (network access, direct pairings, pairing
 * confirmations, the QR's admin warning) acts on the daemon the desktop
 * runs, and on nothing else. `LOCAL_MACHINE` is only this device's own way
 * in: on a desktop that also pinned a direct pairing, it can be another
 * computer on the LAN, and a computer added over SSH can be in front. So a
 * client counts as this computer's daemon only when both hold:
 *
 * - the local connector made it: the daemon token the shell gave the page,
 *   over a loopback WebSocket (`isLoopbackConnector`); and
 * - its hello's journal id is the one the desktop shell read from the daemon
 *   it runs (`own_daemon`, through `reind journal-id`).
 *
 * Anything else, including a shell or daemon too old to say, is not this
 * computer: the controls hide and nothing is sent.
 */

import { useEffect, useSyncExternalStore } from "react";

import { isDemoMode } from "@/features/demo/demoMode";
import type { ReinClient } from "@/lib/client/client";
import { isLoopbackConnector, isMockConnector } from "@/lib/client/config";
import { tauriInternals } from "@/lib/platform/tauri";
import { clientFor, connectedMachines, getState, sliceFor, useApp } from "@/lib/store/appStore";
import { LOCAL_MACHINE } from "@/lib/store/machines";

import { shellKind } from "./remoteStore";

/**
 * Asks the desktop shell which journal its own daemon keeps. `seen` is the id
 * the local connection's hello named: a shell that kept another one reads it
 * again (the daemon's data folder was reset while the app ran).
 */
export type OwnDaemonShell = (seen: string) => Promise<{ journal_id: string | null }>;

let shellOverride: OwnDaemonShell | null = null;

/** Tests put a fake shell answer here. */
export function setOwnDaemonShellForTests(shell: OwnDaemonShell | null): void {
  shellOverride = shell;
  resetOwnDaemonForTests();
}

function ownDaemonShell(): OwnDaemonShell | null {
  if (shellOverride) return shellOverride;
  if (shellKind() !== "desktop" || isDemoMode()) return null;
  const shell = tauriInternals();
  if (!shell) return null;
  return (seen) => shell.invoke<{ journal_id: string | null }>("own_daemon", { seen });
}

/** The journal id the shell reported, or `undefined` until it answered. */
let proven: string | null | undefined;
/** The client journal ids a proof was already asked for. */
const askedFor = new Set<string>();
let asking: Promise<void> | null = null;
let version = 0;
const listeners = new Set<() => void>();

function notify(): void {
  version += 1;
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Clears the proof between tests. */
export function resetOwnDaemonForTests(): void {
  proven = undefined;
  askedFor.clear();
  asking = null;
  notify();
}

/** The connected client of this device's own way in, if any. */
function localWayIn(): ReinClient | null {
  if (!connectedMachines(getState()).includes(LOCAL_MACHINE)) return null;
  return clientFor(LOCAL_MACHINE);
}

/** The connected client of this device's own way in, if it is the local connector's. */
function connectorClient(): ReinClient | null {
  const client = localWayIn();
  return client !== null && isLoopbackConnector(client) ? client : null;
}

/**
 * The client of the daemon this desktop runs, or null unless that is
 * proven: the local connector's client, whose hello named the journal the
 * shell reported. Every "this computer" request goes to it alone. The demo's
 * and the dev mock's own mock daemon reaches no computer, so it is theirs by
 * construction.
 */
export function ownDaemonClient(): ReinClient | null {
  const wayIn = localWayIn();
  if (wayIn !== null && isMockConnector(wayIn)) return wayIn;
  if (!shellOverride && (shellKind() !== "desktop" || isDemoMode())) return null;
  const client = connectorClient();
  if (!client) return null;
  const { journalId } = client.cursor();
  if (journalId === null || proven === undefined || proven === null) return null;
  return journalId === proven ? client : null;
}

/**
 * Asks the shell for its daemon's journal once per journal the local
 * connector reached, so a daemon that only just made its journal (a first
 * start) is proven at its next hello. Resolves when the answer is in.
 */
export function proveOwnDaemon(): Promise<void> {
  const client = connectorClient();
  const journalId = client?.cursor().journalId ?? null;
  if (journalId === null || journalId === proven || askedFor.has(journalId)) {
    return asking ?? Promise.resolve();
  }
  const shell = ownDaemonShell();
  if (!shell) return Promise.resolve();
  askedFor.add(journalId);
  const run = (async () => {
    try {
      const answer = await shell(journalId);
      proven = typeof answer?.journal_id === "string" ? answer.journal_id : null;
    } catch {
      proven ??= null;
    } finally {
      asking = null;
      notify();
    }
  })();
  asking = run;
  return run;
}

/** This computer's own daemon, as "This computer" in Settings shows it. */
export type OwnDaemonView = {
  client: ReinClient;
  /** Its connection's transport and status. */
  transport: string;
  status: string;
  /** The host name its own hello reported, for the QR and its warning. */
  hostName: string | null;
};

/**
 * This desktop's own daemon, re-rendering as its connection and the proof
 * change; null while it is not proven (and always on the phone, the web,
 * in demo mode, or for any other computer in front).
 */
export function useOwnDaemon(): OwnDaemonView | null {
  useSyncExternalStore(subscribe, () => version);
  const status = useApp((state) => sliceFor(LOCAL_MACHINE, state)?.connection.status);
  const transport = useApp((state) => sliceFor(LOCAL_MACHINE, state)?.connection.transport);
  const hostName = useApp((state) => {
    const slice = sliceFor(LOCAL_MACHINE, state);
    const hostId = slice?.localHostId ?? null;
    return hostId ? (slice?.hosts[hostId]?.name ?? null) : null;
  });
  useEffect(() => {
    if (status === "online") void proveOwnDaemon();
  }, [status]);
  const client = status === "online" ? ownDaemonClient() : null;
  if (!client || transport === undefined || status === undefined) return null;
  return { client, transport, status, hostName };
}
