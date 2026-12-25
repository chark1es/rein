/**
 * Puts what another Android app shared into a new thread's draft (ADR-270).
 *
 * The person picks the project in the ordinary chooser. The words then go
 * under whatever that draft already holds and the files into its tray. Nothing
 * is ever sent from here: any app can start a share, so what arrives waits in
 * the draft until the person reads it and presses Start.
 *
 * The shell keeps each piece until the draft holds it. An app killed before
 * that offers the rest again, once per start.
 */

import {
  MAX_ATTACHMENT_BYTES,
  MAX_ATTACHMENTS,
  pastedTextName,
  TEXT_ATTACHMENT_THRESHOLD,
} from "@/features/attachments/chunker";
import { formatBytes } from "@/features/attachments/upload";
import { addAttachmentFiles, whenAttachmentKept } from "@/features/attachments/use-attachments";
import { bindCaptureTarget, type CaptureSlot, waitForChosenDraft } from "@/features/capture/target";
import { isDemoMode } from "@/features/demo/demoMode";
import { startableHosts } from "@/features/newThread/startableHosts";
import { formatNumber, i18n } from "@/lib/i18n";
import type { Share, ShareInboxBridge } from "@/lib/platform/shareInbox";
import { getState, openNewThread, store } from "@/lib/store/appStore";
import { dismissToast, pushToast } from "@/lib/toast";

/** The chooser stays open as long as the person likes; a day only bounds the timer. */
const PICK_WAIT_MS = 24 * 60 * 60 * 1000;
/** A cold start usually connects sooner than this, and then says nothing. */
export const CONNECT_QUIET_MS = 5_000;
/** How long a closed chooser can be opened again before the share is dropped. */
export const ASK_AGAIN_MS = 10_000;
const WAITING_TOAST = "share-waiting";

/** Shares this page has taken on; the shell lists them until their last file is stored. */
const taken = new Set<string>();
let running: Promise<void> | null = null;
let again = false;

/** Places every waiting share, one after the other. A call while one runs is not lost. */
export function receiveShares(bridge: ShareInboxBridge): Promise<void> {
  again = true;
  running ??= (async () => {
    try {
      while (again) {
        again = false;
        const { shares, refused } = await bridge.pending();
        tellLeftOut(refused);
        // The demo's drafts go nowhere: what was shared waits for a real computer.
        if (isDemoMode()) {
          if (shares.length > 0) sayWaiting();
          return;
        }
        for (const share of shares) {
          if (taken.has(share.id)) continue;
          taken.add(share.id);
          // One the shell cannot finish stays with it, and holds up no other.
          await place(share, bridge).catch(() => undefined);
        }
      }
    } finally {
      running = null;
    }
  })();
  return running;
}

/** A file for the tray, and what to tell the shell once the tray holds it. */
type Part = { file: File; done: () => Promise<void> };

async function place(share: Share, bridge: ShareInboxBridge): Promise<void> {
  if (!share.text && share.files.length === 0) {
    tellLeftOut(share.leftOut);
    await bridge.wordsDone(share);
    return;
  }
  await untilStartable();
  // Read while the person picks, so the files are there with the draft.
  const reading = readFiles(share, bridge);
  const slot = await pickDraft();
  if (!slot) {
    await reading;
    await bridge.discard(share);
    return;
  }
  // The draft's own computer: another may come to the front meanwhile.
  const bound = bindCaptureTarget(slot);
  const parts: Part[] = [];
  const wordsDone = () => bridge.wordsDone(share);
  if (share.text && (share.text.length > TEXT_ATTACHMENT_THRESHOLD || !slot.addText)) {
    // As a long paste does, first so that a full tray leaves out a file instead.
    const file = new File([share.text], pastedTextName(), { type: "text/plain" });
    parts.push({ file, done: wordsDone });
  } else {
    // Only once the draft is stored: in a full storage it is on the screen
    // alone, and the shell's copy is the one that outlives the app.
    if (share.text)
      void slot
        .addText?.(share.text)
        .then(wordsDone)
        .catch(() => undefined);
    else await wordsDone();
  }
  const { read, failed } = await reading;
  parts.push(...read);
  tellLeftOut(share.leftOut + failed);
  if (!bound || parts.length === 0) return;
  const keys = addAttachmentFiles(
    bound.trayKey,
    parts.map((part) => part.file),
    bound.client,
  );
  parts.forEach((part, index) => {
    const key = keys[index];
    // Past the tray's limit, which its own toast says.
    const kept = key === undefined ? Promise.resolve() : whenAttachmentKept(bound.trayKey, key);
    // A failure leaves the copy with the shell, which offers it at the next start.
    void kept.then(part.done).catch(() => undefined);
  });
}

async function readFiles(
  share: Share,
  bridge: ShareInboxBridge,
): Promise<{ read: Part[]; failed: number }> {
  const read: Part[] = [];
  for (const shared of share.files) {
    const done = () => bridge.fileDone(share, shared);
    try {
      read.push({ file: await bridge.read(share, shared), done });
    } catch {
      // Unreadable now is unreadable later: counted, and not offered again.
      await done().catch(() => undefined);
    }
  }
  return { read, failed: share.files.length - read.length };
}

/** The draft the person picks, or null when they close the chooser and leave it. */
async function pickDraft(): Promise<CaptureSlot | null> {
  for (;;) {
    const waited = await waitForChosenDraft(() => {
      openNewThread();
      pushToast({ variant: "info", title: i18n.t("shell:shared.pickProject") });
    }, PICK_WAIT_MS);
    if ("slot" in waited) return waited.slot;
    if (!(await askAgain())) return null;
    await untilStartable();
  }
}

/** A chooser closed by accident can be opened again for a moment. */
function askAgain(): Promise<boolean> {
  return new Promise((resolve) => {
    const timer = setTimeout(() => resolve(false), ASK_AGAIN_MS);
    pushToast({
      variant: "info",
      title: i18n.t("shell:shared.notAdded"),
      ttlMs: ASK_AGAIN_MS,
      action: {
        label: i18n.t("shell:shared.choose"),
        onClick: () => {
          clearTimeout(timer);
          resolve(true);
        },
      },
    });
  });
}

/** Resolves once a connected computer can start a thread: the chooser lists nothing before. */
function untilStartable(): Promise<void> {
  const ready = () => startableHosts(getState()).length > 0;
  if (ready()) return Promise.resolve();
  return new Promise((resolve) => {
    const timer = setTimeout(sayWaiting, CONNECT_QUIET_MS);
    const unsubscribe = store.subscribe(() => {
      if (!ready()) return;
      unsubscribe();
      clearTimeout(timer);
      dismissToast(WAITING_TOAST);
      resolve();
    });
  });
}

function sayWaiting(): void {
  pushToast({
    id: WAITING_TOAST,
    variant: "info",
    title: i18n.t("shell:shared.waiting"),
    description: i18n.t("shell:shared.waitingBody"),
  });
}

function tellLeftOut(count: number): void {
  if (count <= 0) return;
  pushToast({
    variant: "error",
    title: i18n.t("shell:shared.leftOut", { count }),
    description: i18n.t("shell:shared.leftOutBody", {
      max: formatNumber(MAX_ATTACHMENTS),
      size: formatBytes(MAX_ATTACHMENT_BYTES),
    }),
  });
}

/** Forgets what this page has taken on; for tests. */
export function resetShareFlow(): void {
  taken.clear();
  running = null;
  again = false;
}
