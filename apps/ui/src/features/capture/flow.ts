/**
 * What happens to a window capture in the view (ADR-154).
 *
 * `started` binds the capture to the draft on screen and the computer in
 * front (`target.ts`). `ready` takes the picture and any app text from the
 * shell and adds them to that draft's tray, uploading to that computer, but
 * only if it is still connected and in front; otherwise nothing is added and
 * a toast says why. A capture that started with no draft on screen opens the
 * project chooser and goes to the draft the person opens from it.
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
  nextCaptureSlot,
  stillBound,
} from "./target";

/** How long a capture waits for the person to open a draft for it. */
export const NEW_DRAFT_WAIT_MS = 2 * 60 * 1000;

/** What a capture was bound to when it started. */
export type Started = { slot: CaptureSlot | null; bound: BoundCapture | null };

/** Captures that started and have not finished, by id. */
const started = new Map<number, Started>();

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

/** A note on the app text, when it was asked for and not included. */
function textNote(result: CaptureResult): string | undefined {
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

/** Where a capture with no draft on screen goes: the draft opened next. */
async function draftForCapture(): Promise<Started | null> {
  const waiting = nextCaptureSlot(NEW_DRAFT_WAIT_MS);
  openNewThread();
  pushToast({ variant: "info", title: i18n.t("shell:capture.pickProject") });
  const slot = await waiting;
  return slot ? { slot, bound: bindCaptureTarget(slot) } : null;
}

/** Takes the finished capture `id` from the shell and adds it to its draft. */
export async function onCaptureReady(id: number, bridge: WindowCaptureBridge): Promise<void> {
  // A `started` this view missed (it was still loading) binds now.
  let entry = started.get(id) ?? {
    slot: activeCaptureSlot(),
    bound: bindCaptureTarget(),
  };
  started.delete(id);
  const result = await bridge.take(id);
  if (!result) return;
  const image = await bridge.image(id);
  if (!entry.slot || !entry.bound) {
    const opened = await draftForCapture();
    if (!opened) {
      notAttached(i18n.t("shell:capture.noDraft"));
      return;
    }
    entry = opened;
  }
  const { slot, bound } = entry;
  if (!slot || !bound) return;
  if (!slot.enabled) {
    notAttached(slot.reason ?? i18n.t("shell:capture.noDraft"));
    return;
  }
  if (!stillBound(bound)) {
    notAttached(i18n.t("shell:capture.computerChanged"));
    return;
  }
  const files = captureFiles(result, image);
  const wanted = files.text ? [files.image, files.text] : [files.image];
  const added = addAttachmentFiles(bound.trayKey, wanted, bound.client);
  if (added.length < wanted.length) {
    notAttached(i18n.t("shell:capture.trayFull"));
    if (added.length === 0) return;
  }
  const note = textNote(result);
  pushToast({
    variant: "success",
    title: result.app_name
      ? i18n.t("shell:capture.attachedFrom", { app: result.app_name })
      : i18n.t("shell:capture.attached"),
    ...(note ? { description: note } : {}),
  });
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
    case "failed":
      started.delete(event.id);
      reportFailure(event.error);
      return;
  }
}

/** Forgets every capture in flight; for tests. */
export function resetCaptureFlow(): void {
  started.clear();
}
