/**
 * Hears of shares from other Android apps (ADR-270): the ones waiting when the
 * app starts, and each that arrives while it runs. Placing them (`flow.ts`,
 * which pulls in the attachment uploader) loads with the first.
 */

import { noteLinkArrived } from "@/lib/platform/otaSafeApply";
import { SHARE_RECEIVED_EVENT, shareInboxBridge } from "@/lib/platform/shareInbox";

/** Does nothing outside the Android app. */
export function startShareInbox(): void {
  const bridge = shareInboxBridge();
  if (!bridge) return;
  const receive = () =>
    void import("./flow").then((flow) => flow.receiveShares(bridge)).catch(() => undefined);
  // Listening first: a share that lands during the first look is not missed.
  window.addEventListener(SHARE_RECEIVED_EVENT, () => {
    // It came with this return to the app: not the moment to reload for an update.
    noteLinkArrived();
    receive();
  });
  receive();
}
