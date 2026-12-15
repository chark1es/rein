/**
 * What happens to a window capture in the view (ADR-154).
 *
 * `started` binds the capture to the draft on screen and the computer in
 * front (`target.ts`). `ready` takes the picture and any app text from the
 * shell and adds them to that draft's tray, uploading to that computer, but
 * only if it is still online, the same connection and in front; otherwise
 * nothing is added and a toast says why. A capture that started with no
 * draft on screen opens the project chooser and goes to the draft the
 * person picks there, and nowhere else.
 *
 * Capture fails closed: a `ready` this view never saw start, a draft still
 * opening, a chooser closed without a pick, and capture turned off
 * (`revoked`) all attach nothing and say why.
 */

import { addAttachmentFiles } from "@/features/attachments/use-attachments";
import { i18n } from "@/lib/i18n";
import type {
  CaptureError,
  CaptureEvent,
  CaptureResult,
  WindowCaptureBridge,
} from "@/lib/platform/windowCapture";
import { navigate, openNewThread, pushToast } from "@/lib/store/appStore";

import { captureFiles } from "./files";
import {
  activeCaptureSlot,
  type BoundCapture,
  bindCaptureTarget,
  type CaptureSlot,
  type DraftWaitEnd,
  endDraftWaits,
  stillBound,
  waitForChosenDraft,
} from "./target";

/** How long a capture waits for the person to pick a project for it. */
export const NEW_DRAFT_WAIT_MS = 2 * 60 * 1000;

/** What a capture was bound to when it started. */
export type Started = { slot: CaptureSlot | null; bound: BoundCapture | null };

/** Captures that started and have not finished, by id. */
const started = new Map<number, Started>();
/** Moves each time capture is turned off: a capture from before it attaches nothing. */
let captureEpoch = 0;
/** Moves each time app text is turned off: text taken before it is dropped. */
let textEpoch = 0;

function openCaptureSettings(): void {
  navigate({ kind: "placeholder", surface: "settings", path: "/settings/capture" });
}

function reportFailure(error: CaptureError): void {
  // Closing the desktop's own picker is an answer, not a failure.
  if (error === "cancelled") return;
  pushToast({
    variant: error === "own_window" || error === "no_window" ? "info" : "error",
    title: i18n.t(`shell:capture.errors.${error}`),
    ...(error === "screen_permission" || error === "unsupported"
      ? {
          action: {
            label: i18n.t("shell:capture.openSettings"),
            onClick: openCaptureSettings,
          },
        }
      : {}),
  });
}

function notAttached(description: string): void {
  pushToast({
    variant: "error",
    title: i18n.t("shell:capture.notAttached"),
    description,
  });
}

function waitEnded(end: DraftWaitEnd): string {
  switch (end) {
    case "dismissed":
      return i18n.t("shell:capture.dismissed");
    case "timeout":
      return i18n.t("shell:capture.noDraft");
    case "turned_off":
      return i18n.t("shell:capture.turnedOff");
  }
}

/** A note on the app text, when it was asked for and not included. */
function textNote(result: CaptureResult, textDropped: boolean): string | undefined {
  if (textDropped) return i18n.t("shell:capture.textTurnedOff");
  switch (result.app_text.state) {
    case "not_permitted":
      return i18n.t("shell:capture.textNotPermitted");
    case "unavailable":
      return i18n.t("shell:capture.textUnavailable");
    default:
      return undefined;
  }
}

/** Binds the capture `id` to what was on screen when it started. */
export function onCaptureStarted(id: number, binding: Started | null = null): void {
  if (binding) {
    started.set(id, binding);
    return;
  }
  const slot = activeCaptureSlot();
  started.set(id, { slot, bound: bindCaptureTarget(slot) });
}

/** Takes the finished capture `id` from the shell and adds it to its draft. */
export async function onCaptureReady(id: number, bridge: WindowCaptureBridge): Promise<void> {
  const entry = started.get(id);
  started.delete(id);
  // A capture this view never saw start (it was still loading) has no draft
  // or computer it can be sure of.
  if (!entry) {
    notAttached(i18n.t("shell:capture.missedStart"));
    return;
  }
  const allowed = captureEpoch;
  const epoch = textEpoch;
  const turnedOff = () => {
    if (allowed === captureEpoch) return false;
    notAttached(i18n.t("shell:capture.turnedOff"));
    return true;
  };
  const result = await bridge.take(id);
  if (!result) return;
  const image = await bridge.image(id).catch(() => null);
  if (!image || turnedOff()) return;
  let target = entry;
  if (!target.slot || !target.bound) {
    const waited = await waitForChosenDraft(() => {
      openNewThread();
      pushToast({ variant: "info", title: i18n.t("shell:capture.pickProject") });
    }, NEW_DRAFT_WAIT_MS);
    if ("ended" in waited) {
      notAttached(waitEnded(waited.ended));
      return;
    }
    target = { slot: waited.slot, bound: bindCaptureTarget(waited.slot) };
  }
  const { slot, bound } = target;
  if (!slot || !bound) return;
  if (!slot.enabled) {
    notAttached(slot.reason ?? i18n.t("shell:capture.draftNotReady"));
    return;
  }
  if (!stillBound(bound)) {
    notAttached(i18n.t("shell:capture.computerChanged"));
    return;
  }
  if (turnedOff()) return;
  // App text turned off since the capture was taken goes no further.
  const textDropped = epoch !== textEpoch && result.app_text.state === "included";
  const kept: CaptureResult = textDropped ? { ...result, app_text: { state: "off" } } : result;
  const files = captureFiles(kept, image);
  const wanted = files.text ? [files.image, files.text] : [files.image];
  const added = addAttachmentFiles(bound.trayKey, wanted, bound.client);
  if (added.length < wanted.length) {
    notAttached(i18n.t("shell:capture.trayFull"));
    if (added.length === 0) return;
  }
  const note = textNote(result, textDropped);
  pushToast({
    variant: "success",
    title: result.app_name
      ? i18n.t("shell:capture.attachedFrom", { app: result.app_name })
      : i18n.t("shell:capture.attached"),
    ...(note ? { description: note } : {}),
  });
}

/**
 * The person took consent back. Turning capture off ends every capture the
 * view holds, attaching nothing; turning app text off drops text not yet
 * attached.
 */
export function onCaptureRevoked(capture: boolean, text: boolean): void {
  if (text || capture) textEpoch += 1;
  if (!capture) return;
  captureEpoch += 1;
  // Captures waiting on the chooser say so themselves as their wait ends;
  // one the shell was still taking is dropped there and said here.
  const running = started.size;
  started.clear();
  endDraftWaits("turned_off");
  if (running > 0) notAttached(i18n.t("shell:capture.turnedOff"));
}

/** Handles one shell event. */
export async function handleCaptureEvent(
  event: CaptureEvent,
  bridge: WindowCaptureBridge,
  binding: Started | null = null,
): Promise<void> {
  switch (event.phase) {
    case "started":
      onCaptureStarted(event.id, binding);
      return;
    case "ready":
      await onCaptureReady(event.id, bridge);
      return;
    case "failed": {
      const known = started.delete(event.id);
      // Turning capture off already said so (`revoked`).
      if (event.error === "turned_off" && !known) return;
      reportFailure(event.error);
      return;
    }
    case "revoked":
      onCaptureRevoked(event.capture, event.text);
      return;
  }
}

/** Forgets every capture in flight; for tests. */
export function resetCaptureFlow(): void {
  started.clear();
  captureEpoch = 0;
  textEpoch = 0;
}
