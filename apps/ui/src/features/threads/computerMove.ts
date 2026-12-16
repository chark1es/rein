/** The dialog and navigation use scoped IDs. The daemon owns every transition. */
import { useSyncExternalStore } from "react";
import type { ComputerMove, ThreadSummary } from "@/gen";
import { harnessLabel } from "@/lib/entities";
import { hostEnabled } from "@/lib/host-switch";
import { i18n } from "@/lib/i18n";
import {
  type AppState,
  connectedMachines,
  getState,
  sliceFor,
  summaryOf,
  useApp,
} from "@/lib/store/appStore";
import { machineIdOf, machineOfRow, stableThreadId } from "@/lib/store/machines";

let dialog: string | null = null;
const listeners = new Set<() => void>();
export function showComputerMove(id: string | null) {
  dialog = id === null ? null : stableThreadId(id, getState().focus);
  for (const notify of listeners) notify();
}
export function useComputerMove() {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => dialog,
    () => null,
  );
}

/** Require the app's live connection too. A cached row is not reachable. */
export function reachableMachines(state: AppState) {
  return connectedMachines(state).flatMap((key) => {
    const slice = sliceFor(key, state);
    if (slice?.connection.status !== "online") return [];
    const host = slice.localHostId ? slice.hosts[slice.localHostId] : undefined;
    if (host && (!hostEnabled(host) || !host.online)) return [];
    const id = slice.daemonMachineId ?? machineIdOf(key);
    return id ? [{ id, key }] : [];
  });
}

export function moveAvailability(thread: ThreadSummary, state: AppState) {
  const key = machineOfRow(thread.thread_id, state.focus);
  const source = key === state.focus ? state : state.elsewhere?.[key ?? ""];
  if (
    !source?.threadMoves ||
    thread.chat ||
    thread.side_chat_of ||
    thread.parent_thread_id ||
    (thread.computer_move && thread.computer_move.phase.state !== "failed")
  )
    return "hidden";
  const connected = reachableMachines(state);
  return connected.some((m) => m.key === key) && connected.some((m) => m.key !== key)
    ? "ready"
    : "offline";
}

export function moveBlockReason(move?: ComputerMove) {
  if (move?.phase.state === "departing" || move?.phase.state === "departed") {
    return i18n.t(`sidebar:computerMove.${move.phase.state}`, { computer: move.name });
  }
  return null;
}

export function useMoveHarness(id: string) {
  return useApp((state) => {
    const thread = summaryOf(id, state);
    return thread ? harnessLabel(thread.harness) : "";
  });
}
