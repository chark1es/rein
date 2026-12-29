import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";

import { refreshPresenceSoon, useRemote } from "@/features/remote/remoteStore";
import {
  type ConnectionProblem,
  diagnoseConnection,
  problemDelayMs,
  problemNeedsPerson,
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
  waiting: boolean;
} {
  // Only the desktop banner and the phone's status icon drive presence
  // reads and wakes; a reader that just needs the answer (the sidebar) passes `effects: false`.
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
    waiting,
    name: remote.name ?? localName,
  };
}

/** How long rein reconnects on its own before the app says that it can't. */
export const RECONNECT_GRACE_MS = 10_000;

/** Whether time has reached `at`; re-renders when it does. Null is never due. */
export function useDeadline(at: number | null): boolean {
  const [tick, setTick] = useState(0);
  const due = at !== null && Date.now() >= at;
  // `tick` re-arms a timer that fired a moment early.
  // biome-ignore lint/correctness/useExhaustiveDependencies: tick re-runs it on purpose
  useEffect(() => {
    if (at === null || due) return;
    const timer = setTimeout(() => setTick((each) => each + 1), Math.max(0, at - Date.now()));
    return () => clearTimeout(timer);
  }, [at, due, tick]);
  return due;
}

/**
 * When `active` began: when it was first seen, or `datedAt` if that is
 * earlier. A first dial that fails gets its date only then, and that does not
 * start the wait over; a date that changes is another outage and does.
 */
export function useSince(active: boolean, datedAt: number | null): number | null {
  const began = useRef<{ at: number; datedAt: number | null } | null>(null);
  const last = began.current;
  if (!active) {
    began.current = null;
  } else if (last === null || (last.datedAt !== null && last.datedAt !== datedAt)) {
    began.current = { at: datedAt ?? Date.now(), datedAt };
  } else if (last.datedAt === null && datedAt !== null) {
    began.current = { at: Math.min(last.at, datedAt), datedAt };
  }
  return began.current?.at ?? null;
}

/** A problem rein is working on right now, so it reads as loading rather than as an error. */
export function isReconnecting(problem: ConnectionProblem | null): boolean {
  return problem !== null && problem.reason !== "network" && !problemNeedsPerson(problem);
}

/**
 * Whether the desktop still treats this problem as loading: rein has been
 * reconnecting for less than `RECONNECT_GRACE_MS`. The loading toast speaks
 * while this is true and the banner once it is not, so never both.
 */
export function useReconnectGrace(problem: ConnectionProblem | null): boolean {
  const reconnecting = isReconnecting(problem);
  const since = useSince(reconnecting, problem?.downSince ?? null);
  const over = useDeadline(since === null ? null : since + RECONNECT_GRACE_MS);
  return reconnecting && !over;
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
