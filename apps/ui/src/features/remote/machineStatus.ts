/**
 * Each connected computer's own state (ADR-115), for the sidebar footer, the
 * hosts menu and Settings → Hosts.
 *
 * Every computer has its own connection now, so its state is its own: the
 * one in front reads the store's `connection`, every other one its copy in
 * `elsewhere`. A computer that is often offline and not answering while
 * another one is up reads as asleep, never as a problem (T3's rule).
 */
import type { ConnectionSnapshot } from "@/lib/client/types";
import { type AppState, connectedMachines, useApp } from "@/lib/store/appStore";
import {
  LOCAL_MACHINE,
  type MachineKey,
  type MachinePresence,
  machineKeyFor,
  machinePresence,
} from "@/lib/store/machines";

/** A connected computer's connection, or null when it is not connected. */
export function connectionOf(state: AppState, key: MachineKey): ConnectionSnapshot | null {
  if (key === state.focus) return state.connection;
  return state.elsewhere[key]?.connection ?? null;
}

/** Whether any connected computer other than `except` answers. */
export function anotherOnline(state: AppState, except: MachineKey | null): boolean {
  return connectedMachines(state).some(
    (key) => key !== except && connectionOf(state, key)?.status === "online",
  );
}

/** How a connected computer is shown; null when it is not connected. */
export function presenceOf(state: AppState, key: MachineKey): MachinePresence | null {
  const connection = connectionOf(state, key);
  if (!connection) return null;
  return machinePresence(
    connection.status,
    state.machines[key]?.alwaysOn ?? null,
    anotherOnline(state, key),
  );
}

/**
 * The machine the desktop's own daemon is, from its hello; null on a phone,
 * or before it answered.
 */
export function ownMachineIdOf(state: AppState): string | null {
  if (state.focus === LOCAL_MACHINE) return state.daemonMachineId;
  return state.elsewhere[LOCAL_MACHINE]?.daemonMachineId ?? null;
}

/**
 * The key a machine on the account is connected under: this device's own
 * daemon is `local`, even though it is on the account too.
 */
export function keyForMachine(state: AppState, machineId: string): MachineKey {
  return ownMachineIdOf(state) === machineId &&
    connectedMachines(state).includes(LOCAL_MACHINE)
    ? LOCAL_MACHINE
    : machineKeyFor(machineId);
}

/**
 * A short signature of every connected computer's state, so a component can
 * redraw when one changes without redrawing on every thread event.
 */
export function machineStateSignature(state: AppState): string {
  return connectedMachines(state)
    .map((key) => {
      const connection = connectionOf(state, key);
      return `${key}:${connection?.status ?? "-"}:${connection?.transport ?? "-"}:${
        connection?.latencyMs ?? "-"
      }:${state.machines[key]?.alwaysOn ?? "-"}:${state.machines[key]?.name ?? ""}`;
    })
    .join("|");
}

/** Redraws when any connected computer's state changes. */
export function useMachineStateSignature(): string {
  return useApp(machineStateSignature);
}

/**
 * Whether the computer in front is one that is often offline, not
 * answering, while another computer is up: its usual state, so nothing
 * warns about it.
 */
export function useFrontAsleep(): boolean {
  return useApp((state) =>
    state.focus === null ? false : presenceOf(state, state.focus) === "asleep",
  );
}

/** Whether any connected computer answers. */
export function useAnyMachineOnline(): boolean {
  return useApp((state) =>
    connectedMachines(state).some((key) => connectionOf(state, key)?.status === "online"),
  );
}
