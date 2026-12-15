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
import { clientFor, frontMachine, getClient } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

/** A composer that can take a capture. */
export type CaptureSlot = {
  trayKey: string;
  /** Files can be added now (online, a computer chosen). */
  enabled: boolean;
  /** Why not, in words, when `enabled` is false. */
  reason: string | null;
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
 * `enabled` and `reason` say whether it can take files now.
 */
export function useCaptureSlot(
  trayKey: string,
  active: boolean,
  enabled: boolean,
  reason: string | null,
): void {
  useEffect(() => {
    if (!active) return;
    return registerCaptureSlot({ trayKey, enabled, reason });
  }, [trayKey, active, enabled, reason]);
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

/** Whether the bound computer is still connected, the same client, and in front. */
export function stillBound(bound: BoundCapture): boolean {
  return clientFor(bound.machine) === bound.client && frontMachine() === bound.machine;
}

/**
 * Resolves with the first slot registered after this call, or null after
 * `timeoutMs`: the draft the person opens for a capture that found none.
 */
export function nextCaptureSlot(timeoutMs: number): Promise<CaptureSlot | null> {
  const since = nextId;
  return new Promise((resolve) => {
    const check = () => {
      const latest = registrations.at(-1);
      if (!latest || latest.id <= since) return;
      done(latest.slot);
    };
    const timer = setTimeout(() => done(null), timeoutMs);
    function done(slot: CaptureSlot | null) {
      clearTimeout(timer);
      listeners.delete(check);
      resolve(slot);
    }
    listeners.add(check);
  });
}

/** Clears every registration; for tests. */
export function resetCaptureSlots(): void {
  registrations = [];
  listeners.clear();
}
