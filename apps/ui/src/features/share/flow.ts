/**
 * Puts what another Android app shared into a new thread's draft (ADR-270).
 *
 * The person picks the project in the ordinary chooser. Once all of the share
 * is read, the words go under whatever that draft already holds and the files
 * into its tray, together. When another draft took its place by then, the share
 * waits for its files' uploads and goes to the stash. Nothing is ever sent from
 * here: any app can start a share, so what arrives waits in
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
import { threadTrayKey } from "@/features/attachments/persistence";
import { formatBytes } from "@/features/attachments/upload";
import {
  addAttachmentFiles,
  prepareSubmission,
  takeFiles,
  whenAttachmentKept,
} from "@/features/attachments/use-attachments";
import {
  activeCaptureSlot,
  type BoundCapture,
  bindCaptureTarget,
  type CaptureSlot,
  waitForChosenDraft,
} from "@/features/capture/target";
import { isDemoMode } from "@/features/demo/demoMode";
import { addWords, isAsLoaded, keepApart, slotMoves } from "@/features/drafts/slot";
import { startableHosts } from "@/features/newThread/startableHosts";
import { type DraftTarget, LOCAL_THREAD_PREFIX } from "@/lib/drafts";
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
  const draft = slot.draft;
  if (!bound || !draft) return;
  const moves = slotMoves(draft);
  const { read: parts, failed } = await reading;
  tellLeftOut(share.leftOut + failed);
  let words = share.text ?? "";
  if (words.length > TEXT_ATTACHMENT_THRESHOLD) {
    // As a long paste does, first so that a full tray leaves out a file instead.
    const file = new File([words], pastedTextName(), { type: "text/plain" });
    parts.unshift({ file, done: () => bridge.wordsDone(share) });
    words = "";
  } else if (!words) await bridge.wordsDone(share);
  // Words that became a file are acknowledged as that file, and only so.
  const wordsDone = () => void (words && bridge.wordsDone(share).catch(() => undefined));
  if (!words && parts.length === 0) return;
  // Not in another draft's place: apart then, and in memory only, since the
  // shell has the copy that lasts.
  const same = slotMoves(draft) === moves && isAsLoaded(draft);
  const apart = threadTrayKey(draft.host, `${LOCAL_THREAD_PREFIX}share-${share.id}`);
  const tray = same ? bound.trayKey : apart;
  const files = parts.map((part) => part.file);
  const keys = addAttachmentFiles(tray, files, bound.client);
  parts.forEach((part, index) => {
    const key = keys[index];
    // Past the tray's limit, which its own toast says.
    const kept = key === undefined ? Promise.resolve() : whenAttachmentKept(key);
    // A failure leaves the copy with the shell, which offers it at the next start.
    void kept.then(part.done).catch(() => undefined);
  });
  if (!same) {
    void stashShare(draft, { ...bound, trayKey: tray }, words, wordsDone).catch(() => undefined);
    return;
  }
  // Only once the draft is stored: in a full storage it is on the screen
  // alone, and the shell's copy is the one that outlives the app.
  if (words) void addWords(draft, words).then(wordsDone);
  if (activeCaptureSlot()?.trayKey !== tray) {
    pushToast({ variant: "info", title: i18n.t("shell:shared.inDraft") });
  }
}

/** A stash takes uploaded files only. With one that fails, all of it stays with the shell. */
async function stashShare(
  slot: DraftTarget,
  { trayKey, client }: BoundCapture,
  text: string,
  words: () => void,
) {
  const uploaded = await prepareSubmission(trayKey, new AbortController().signal, client);
  if (!uploaded) {
    pushToast({ variant: "error", title: i18n.t("shell:shared.notAdded") });
    return;
  }
  const { unpack, safe } = takeFiles(trayKey, uploaded.keys);
  const receipt = {
    words,
    unpack,
    safe: () => {
      words();
      safe();
    },
  };
  const { attachments } = uploaded;
  const title = i18n.t("shell:shared.inStash");
  keepApart(slot, { text, attachments, references: [], receipt }, title);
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
