/**
 * Which draft a window capture goes to (ADR-154).
 *
 * The composer that owns the screen (the New thread draft while it is open,
 * otherwise the thread's or start screen's composer, like the attach
 * shortcut) registers its tray here. When the shell says a capture started,
 * `bindCaptureTarget` reads the registration and the computer in front at
 * that moment, so a capture is always for the draft and computer that were
 * in front when the shortcut was pressed, never whichever is in front when
 * it finishes.
 */

import { useEffect } from "react";

import type { ReinClient } from "@/lib/client/client";
import {
  type AppState,
  clientFor,
  frontMachine,
  getClient,
  getState,
  sliceFor,
  store,
} from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

/** A composer that can take a capture. */
export type CaptureSlot = {
  trayKey: string;
  /** Files can be added now (online, a computer chosen). */
  enabled: boolean;
  /** Why not, in words, when `enabled` is false. */
  reason: string | null;
  /**
   * The New thread draft only: the selection it shows (the store's
   * `newThreadPreset`), so a capture waiting on the chooser can tell its
   * draft from any other. Absent for a thread's composer.
   */
  selection?: object | null;
  /**
   * The draft shows its selection's own computer and folder (not the
   * placeholder its first render has). Absent means ready.
   */
  ready?: boolean;
};

/** A capture bound to its draft and computer when it started. */
export type BoundCapture = {
  trayKey: string;
  machine: MachineKey;
  client: ReinClient;
};

type Registration = { id: number; slot: CaptureSlot };

let registrations: Registration[] = [];
let nextId = 0;
const listeners = new Set<() => void>();

function notify(): void {
  for (const listener of [...listeners]) listener();
}

/** Registers a slot; the latest one registered owns captures. */
export function registerCaptureSlot(slot: CaptureSlot): () => void {
  nextId += 1;
  const registration = { id: nextId, slot };
  registrations = [...registrations, registration];
  notify();
  return () => {
    registrations = registrations.filter((entry) => entry !== registration);
  };
}

/** The slot that owns captures now, if a composer is on screen. */
export function activeCaptureSlot(): CaptureSlot | null {
  return registrations.at(-1)?.slot ?? null;
}

/**
 * Registers this composer's tray while `active`: the draft a capture goes to.
 * `enabled` and `reason` say whether it can take files now; New thread also
 * names its `selection` and whether it is `ready` (see `CaptureSlot`).
 */
export function useCaptureSlot(
  trayKey: string,
  active: boolean,
  enabled: boolean,
  reason: string | null,
  draft: { selection: object | null; ready: boolean } | null = null,
): void {
  const selection = draft?.selection;
  const ready = draft?.ready;
  useEffect(() => {
    if (!active) return;
    return registerCaptureSlot({
      trayKey,
      enabled,
      reason,
      ...(selection !== undefined ? { selection } : {}),
      ...(ready !== undefined ? { ready } : {}),
    });
  }, [trayKey, active, enabled, reason, selection, ready]);
}

/**
 * What a capture that starts now is bound to: the slot's tray on the
 * computer in front, with that computer's client. Null when no composer is
 * on screen.
 */
export function bindCaptureTarget(slot = activeCaptureSlot()): BoundCapture | null {
  if (!slot) return null;
  return { trayKey: slot.trayKey, machine: frontMachine(), client: getClient() };
}

/** Whether the bound computer is still online, the same client, and in front. */
export function stillBound(bound: BoundCapture): boolean {
  return (
    clientFor(bound.machine) === bound.client &&
    frontMachine() === bound.machine &&
    sliceFor(bound.machine)?.connection.status === "online"
  );
}

/** Why a capture waiting on the chooser attaches nothing. */
export type DraftWaitEnd = "dismissed" | "timeout" | "turned_off";

export type DraftWait = { slot: CaptureSlot } | { ended: DraftWaitEnd };

/** Waits in progress, to end them all when capture is turned off. */
const waits = new Set<(end: DraftWaitEnd) => void>();

/**
 * Opens the project chooser for a capture that found no draft on screen,
 * and waits for the draft the person picks there: that exact selection's
 * slot, once it shows that selection's computer and folder and can take
 * files. Any other slot (the draft's first, disabled render, a thread's
 * composer, another draft) is ignored.
 *
 * The wait ends with nothing when the chooser closes without a pick
 * (Escape), when the picked draft is closed or replaced before it is ready,
 * after `timeoutMs`, or when capture is turned off (`endDraftWaits`).
 * "Add project…" from the chooser keeps waiting: it continues into the
 * new project's draft.
 */
export function waitForChosenDraft(
  open: () => void,
  timeoutMs: number,
  state: () => AppState = getState,
): Promise<DraftWait> {
  return new Promise((resolve) => {
    const before = state().ui.newThreadPreset;
    let chosen: object | null = null;
    let settled = false;
    const finish = (result: DraftWait) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      unsubscribe();
      listeners.delete(checkSlots);
      waits.delete(end);
      resolve(result);
    };
    const end = (why: DraftWaitEnd) => finish({ ended: why });
    const checkSlots = () => {
      if (chosen === null) return;
      for (const registration of [...registrations].reverse()) {
        const { slot } = registration;
        if (slot.selection === chosen && slot.ready === true && slot.enabled) {
          finish({ slot });
          return;
        }
      }
    };
    const checkStore = () => {
      const { ui } = state();
      if (chosen === null) {
        if (ui.newThreadOpen && ui.newThreadPreset && ui.newThreadPreset !== before) {
          chosen = ui.newThreadPreset;
          checkSlots();
          return;
        }
        if (!ui.newThreadChooserOpen && !ui.addProjectOpen) end("dismissed");
        return;
      }
      // The picked draft closed, or another selection replaced it.
      if (!ui.newThreadOpen || ui.newThreadPreset !== chosen) end("dismissed");
    };
    const timer = setTimeout(() => end("timeout"), timeoutMs);
    const unsubscribe = store.subscribe(checkStore);
    listeners.add(checkSlots);
    waits.add(end);
    open();
    checkStore();
  });
}

/** Ends every capture waiting on the chooser, attaching nothing. */
export function endDraftWaits(why: DraftWaitEnd): void {
  for (const end of [...waits]) end(why);
}

/** Clears every registration; for tests. */
export function resetCaptureSlots(): void {
  registrations = [];
  listeners.clear();
  endDraftWaits("dismissed");
}
