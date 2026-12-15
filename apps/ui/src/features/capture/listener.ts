/**
 * Listens for the desktop shell's window captures (ADR-154).
 *
 * Small on purpose: it sits in the startup bundle. A `started` event binds
 * the capture to the draft and computer on screen at once, before the flow's
 * chunk (which pulls in the attachment uploader) has loaded; the rest of
 * the work happens in `flow.ts`, loaded on the first capture.
 */

import { useEffect } from "react";

import { type CaptureEvent, windowCaptureBridge } from "@/lib/platform/windowCapture";

import { reserveCaptureChord } from "./shortcut";
import { activeCaptureSlot, bindCaptureTarget } from "./target";

type Flow = typeof import("./flow");

/** Listens while the app shell is mounted; nothing on the web or the phone. */
export function useWindowCapture(): void {
  useEffect(() => {
    let stop: (() => void) | null = null;
    let cancelled = false;
    let flow: Promise<Flow> | null = null;
    const loadFlow = () => {
      flow ??= import("./flow");
      return flow;
    };
    let stopStatus: (() => void) | null = null;
    void windowCaptureBridge().then(async (bridge) => {
      if (!bridge || cancelled) return;
      // The capture chord is reserved in the keybinding registry while on.
      const reserve = () =>
        void bridge
          .status()
          .then((status) => {
            if (!cancelled) reserveCaptureChord(status);
          })
          .catch(() => undefined);
      reserve();
      const unlistenStatus = await bridge.onStatus(reserve);
      if (cancelled) unlistenStatus();
      else stopStatus = unlistenStatus;
      const unlisten = await bridge.listen((event: CaptureEvent) => {
        // Bound here, synchronously, not once the flow's chunk has loaded.
        const slot = event.phase === "started" ? activeCaptureSlot() : null;
        const binding = event.phase === "started" ? { slot, bound: bindCaptureTarget(slot) } : null;
        void loadFlow()
          .then((module) => module.handleCaptureEvent(event, bridge, binding))
          .catch(() => undefined);
      });
      if (cancelled) unlisten();
      else stop = unlisten;
    });
    return () => {
      cancelled = true;
      stop?.();
      stopStatus?.();
    };
  }, []);
}
