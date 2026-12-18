import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";

import { refreshPresenceSoon, useRemote } from "@/features/remote/remoteStore";
import {
  type ConnectionProblem,
  diagnoseConnection,
  problemDelayMs,
  type RemoteConnectionFacts,
} from "@/lib/client/connectionStatus";
import type { ConnectionSnapshot } from "@/lib/client/types";
import { getClient, useApp } from "@/lib/store/appStore";

/** While the link is down, rein-connect's presence is re-read this often. */
const PRESENCE_WHILE_DOWN_MS = 15_000;

function subscribeNetwork(onChange: () => void): () => void {
  if (typeof window === "undefined" || typeof window.addEventListener !== "function") {
    return () => undefined;
  }
  window.addEventListener("online", onChange);
  window.addEventListener("offline", onChange);
  return () => {
    window.removeEventListener("online", onChange);
    window.removeEventListener("offline", onChange);
  };
}

function readNetwork(): boolean {
  // Only an explicit `false` means offline: browsers report `true` whenever
  // they cannot tell.
  return typeof navigator === "undefined" || navigator.onLine !== false;
}

/** `navigator.onLine`, kept current by the browser's online/offline events. */
export function useDeviceOnline(): boolean {
  return useSyncExternalStore(subscribeNetwork, readNetwork, () => true);
}

function timeOf(value: string | null | undefined): number | null {
  if (!value) return null;
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? ms : null;
}

/** What rein-connect and the account say about the active computer. */
function useRemoteFacts(): { facts: RemoteConnectionFacts | null; name: string | null } {
  const active = useRemote((state) => state.active);
  const phase = useRemote((state) => state.phase);
  const removed = useRemote((state) => state.error?.kind === "deviceRemoved");
  const relayReachable = useRemote((state) => state.relayReachable);
  const machine = useRemote((state) => {
    const id = state.active?.machineId;
    if (!id) return null;
    return (
      state.linkedMachines.find((each) => each.id === id) ??
      state.machines.find((each) => each.id === id) ??
      null
    );
  });
  const approvalPending = useRemote(
    (state) =>
      state.sasConfirm?.waiting === true &&
      state.sasConfirm.active.machineId === state.active?.machineId,
  );
  return useMemo(() => {
    if (!active) return { facts: null, name: null };
    return {
      name: machine?.name ?? active.machineName,
      facts: {
        viaRelay: active.relay,
        signedIn: phase === "signed_out" ? false : phase === "signed_in" ? true : null,
        deviceRemoved: removed,
        hostOnline: machine ? machine.online : null,
        hostLastSeenAt:
          machine && !machine.online
            ? (timeOf(machine.last_seen_at) ?? timeOf(machine.last_seen))
            : null,
        relayReachable,
        approvalPending,
      },
    };
  }, [active, phase, removed, relayReachable, machine, approvalPending]);
}

/**
 * The connection problem the shell should show right now, or null.
 *
 * A link that heals within about a second never shows anything; a problem
 * the person must fix, or a device with no network, shows at once
 * (`problemDelayMs`). While a rein-connect computer is unreachable its
 * presence is re-read every 15 s, and a computer coming back online wakes
 * the client at once instead of waiting out its backoff.
 */
export function useConnectionProblem(options: { effects?: boolean } = {}): {
  problem: ConnectionProblem | null;
  name: string | null;
} {
  // Only the desktop banner and the phone's reconnect toast drive presence
  // reads and wakes; a reader that just needs the answer (the sidebar, the
  // phone's bar) passes `effects: false`.
  const effects = options.effects !== false;
  const snapshot = useApp((state) => state.connection);
  const noComputer = useApp((state) => state.noComputer);
  const localName = useApp((state) =>
    state.localHostId ? (state.hosts[state.localHostId]?.name ?? null) : null,
  );
  const deviceOnline = useDeviceOnline();
  const remote = useRemoteFacts();

  const problem = useMemo(
    () =>
      noComputer ? null : diagnoseConnection({ snapshot, deviceOnline, remote: remote.facts }),
    [snapshot, deviceOnline, remote.facts, noComputer],
  );

  // Anti-flicker: count from when the link went down (or when this problem
  // first appeared, for one the client did not date).
  const firstSeen = useRef<number | null>(null);
  if (problem === null) firstSeen.current = null;
  else if (firstSeen.current === null) firstSeen.current = Date.now();
  const since = problem ? (problem.downSince ?? firstSeen.current ?? Date.now()) : 0;
  const dueAt = problem ? since + problemDelayMs(problem) : 0;
  const [, setTick] = useState(0);
  const waiting = problem !== null && Date.now() < dueAt;
  useEffect(() => {
    if (!waiting) return;
    const timer = setTimeout(() => setTick((tick) => tick + 1), Math.max(0, dueAt - Date.now()));
    return () => clearTimeout(timer);
  }, [waiting, dueAt]);

  // Fresh presence while a rein-connect computer is unreachable.
  const down =
    effects && problem !== null && remote.facts !== null && problem.severity === "transient";
  useEffect(() => {
    if (!down) return;
    refreshPresenceSoon();
    const timer = setInterval(refreshPresenceSoon, PRESENCE_WHILE_DOWN_MS);
    return () => clearInterval(timer);
  }, [down]);

  // The computer came back: retry now rather than at the next backoff step.
  const hostOnline = remote.facts?.hostOnline ?? null;
  const wasOnline = useRef(hostOnline);
  useEffect(() => {
    const before = wasOnline.current;
    wasOnline.current = hostOnline;
    if (effects && before === false && hostOnline === true && snapshot.status !== "online") {
      getClient().wakeForPresence();
    }
  }, [effects, hostOnline, snapshot.status]);

  return {
    problem: problem && !waiting ? problem : null,
    name: remote.name ?? localName,
  };
}

/**
 * Whether the sidebar's own notice speaks for this problem beside the thread
 * list: only a connection the client stopped retrying for a reason retrying
 * could fix. A blocked reason (sign in, refused device, switched off, old
 * version) always shows in the banner with its action and Details, and the
 * sidebar's generic notice stands down, so the reason is said in one place.
 */
export function sidebarSpeaksFor(
  problem: ConnectionProblem | null,
  status: ConnectionSnapshot["status"],
): boolean {
  return status === "offline" && problem?.severity !== "blocked";
}

/** Only the offline notice decision can change the thread list. Blocked
 * problems have no display delay, so this needs no banner timer. */
export function useSidebarOfflineNotice(): boolean {
  const deviceOnline = useDeviceOnline();
  const { facts } = useRemoteFacts();
  return useApp(
    ({ connection: snapshot }) =>
      snapshot.status === "offline" &&
      sidebarSpeaksFor(
        diagnoseConnection({ snapshot, deviceOnline, remote: facts }),
        snapshot.status,
      ),
  );
}

/**
 * When the threads on screen were saved, while they come from this device's
 * cache and no live daemon has reconciled them yet (`AppState.savedData`,
 * ADR-094). Read defensively: an app store without the field has none.
 */
export function useSavedAt(): number | null {
  return useApp((state) => {
    const saved = (state as { savedData?: { savedAt?: unknown } | null }).savedData;
    return typeof saved?.savedAt === "number" ? saved.savedAt : null;
  });
}
