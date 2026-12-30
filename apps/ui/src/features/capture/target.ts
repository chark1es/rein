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

import { type ChooserOutcome, onChooserOutcome } from "@/features/newThread/chooserOutcome";
import type { ReinClient } from "@/lib/client/client";
import { type DraftTarget, normalizeWorkspace } from "@/lib/drafts";
import { hostEnabled } from "@/lib/host-switch";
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
  /**
   * The host (on the computer in front) the tray uploads to: the thread's
   * host, or the draft's. Empty when the draft has none yet.
   */
  host: string;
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
  /** The New thread draft only: where it is, for a share's words (ADR-270). */
  draft?: DraftTarget;
};

/** A capture bound to its draft and computer when it started. */
export type BoundCapture = {
  trayKey: string;
  /** The host the upload goes to, on `machine`. */
  host: string;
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
  host: string,
  active: boolean,
  enabled: boolean,
  reason: string | null,
  draft: {
    selection: object | null;
    ready: boolean;
    /** The host its slot is kept under (`newThreadHost`). */
    slotHost: string;
    workspace: string;
  } | null = null,
): void {
  const selection = draft?.selection;
  const ready = draft?.ready;
  const workspace = draft?.workspace;
  const slotHost = draft?.slotHost ?? "";
  useEffect(() => {
    if (!active) return;
    return registerCaptureSlot({
      trayKey,
      host,
      enabled,
      reason,
      ...(selection !== undefined ? { selection } : {}),
      ...(ready !== undefined ? { ready } : {}),
      ...(workspace !== undefined
        ? {
            draft: {
              scope: "new-thread",
              host: slotHost,
              target: normalizeWorkspace(workspace),
            },
          }
        : {}),
    });
  }, [trayKey, host, active, enabled, reason, selection, ready, slotHost, workspace]);
}

/**
 * What a capture that starts now is bound to: the slot's tray on the
 * computer in front, with that computer's client. Null when no composer is
 * on screen.
 */
export function bindCaptureTarget(slot = activeCaptureSlot()): BoundCapture | null {
  if (!slot) return null;
  return {
    trayKey: slot.trayKey,
    host: slot.host,
    machine: frontMachine(),
    client: getClient(),
  };
}

/**
 * Whether the upload may start now: the bound computer is still online,
 * the same client and in front, and the bound host on it is online and
 * turned on. A host can go away while its computer stays connected.
 */
export function stillBound(bound: BoundCapture): boolean {
  const slice = sliceFor(bound.machine);
  const host = bound.host ? slice?.hosts?.[bound.host] : undefined;
  return (
    clientFor(bound.machine) === bound.client &&
    frontMachine() === bound.machine &&
    slice?.connection.status === "online" &&
    host?.online === true &&
    hostEnabled(host)
  );
}

/** Why a capture waiting on the chooser attaches nothing. */
export type DraftWaitEnd = "dismissed" | "timeout" | "turned_off";

export type DraftWait = { slot: CaptureSlot } | { ended: DraftWaitEnd };

/** Waits in progress, to end them all when capture is turned off. */
const waits = new Set<(end: DraftWaitEnd) => void>();

/**
 * Opens the project chooser for a capture that found no draft on screen, or
 * for what another app shared into the phone (ADR-270), and waits for the
 * draft the person picks there: that exact selection's slot, once it shows
 * that selection's computer and folder and can take files. Any other slot
 * (the draft's first, disabled render, a thread's
 * composer, another draft) is ignored.
 *
 * The pick is what the chooser says it picked (`chooserOutcome`), never
 * inferred from the store: "Add project…" keeps waiting and continues into
 * the draft that one Add project opening continues into, if it opens one. A
 * later, separate Add project (the sidebar's) never reaches this wait: its
 * opening ends it. The wait ends with nothing
 * when the chooser or Add project closes without a draft, when the picked
 * draft is closed or replaced before it is ready, after `timeoutMs`, or
 * when capture is turned off (`endDraftWaits`).
 */
export function waitForChosenDraft(
  open: () => void,
  timeoutMs: number,
  state: () => AppState = getState,
): Promise<DraftWait> {
  return new Promise((resolve) => {
    let chosen: object | null = null;
    let adding = false;
    /** The Add project opening this wait continues through, once it opened. */
    let opening: number | null = null;
    let settled = false;
    const finish = (result: DraftWait) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      unsubscribe();
      stopOutcomes();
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
    const choose = (selection: object | null) => {
      if (selection === null) {
        end("dismissed");
        return;
      }
      chosen = selection;
      checkDraft();
      checkSlots();
    };
    const onOutcome = (outcome: ChooserOutcome) => {
      if (chosen !== null) return;
      switch (outcome.kind) {
        case "picked":
          if (!adding) choose(outcome.selection);
          return;
        case "adding":
          adding = true;
          return;
        case "addOpened":
          if (!adding) return;
          // The first opening after "Add project…" is this wait's; any other
          // opening means that one closed without saying so: nothing attaches.
          if (opening === null) opening = outcome.opening;
          else if (outcome.opening !== opening) end("dismissed");
          return;
        case "added":
          if (!adding) return;
          // Only the opening this wait went through may continue it.
          if (opening !== null && outcome.opening === opening) choose(outcome.selection);
          else end("dismissed");
          return;
        case "dismissed":
          if (!adding) end("dismissed");
          return;
      }
    };
    // Once picked: the draft closed, or another selection replaced it.
    const checkDraft = () => {
      if (chosen === null) return;
      const { ui } = state();
      if (!ui.newThreadOpen || ui.newThreadPreset !== chosen) end("dismissed");
    };
    const timer = setTimeout(() => end("timeout"), timeoutMs);
    const unsubscribe = store.subscribe(checkDraft);
    const stopOutcomes = onChooserOutcome(onOutcome);
    listeners.add(checkSlots);
    waits.add(end);
    open();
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
