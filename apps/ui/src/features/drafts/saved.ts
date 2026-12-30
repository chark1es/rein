import {
  isNewThreadTrayKey,
  newThreadTrayKey,
  newThreadTraySlots,
  parseAttachmentStorageKey,
  peekTray,
} from "@/features/attachments/persistence";
import {
  isNewThreadReferencesKey,
  newThreadReferenceSlots,
  peekReferences,
  referencesKey,
} from "@/lib/composerReferences";
import { isOccupied } from "@/lib/draftContents";
import { drafts, subscribeDraftChanges } from "@/lib/drafts";
import { draftTitle, newThreadSlot, slotStashKey, subscribeSlots } from "./changes";

/** A new-thread draft kept on this device, for a list that leads back to it. */
export type SavedDraft = {
  key: string;
  host: string;
  /** The folder it starts in, or `CHAT_DRAFT_SLOT`. */
  workspace: string;
  /** Its first line, else what it is about; empty when neither has a name. */
  title: string;
  updatedAt: number;
};

/**
 * Every new-thread draft of `hosts` with something in it, the latest edited
 * first. A draft may be words, a pull request, files or chips alone, and each is
 * stored apart. Files count for the time only when no words or pull request
 * name the draft, and chips have no time: a draft of chips alone comes last.
 *
 * It only looks. Opening a draft is what loads its files, and binds their
 * uploads to the computer in front, so nothing here may (`readSlot` does).
 */
export function savedNewThreadDrafts(hosts: ReadonlySet<string>): SavedDraft[] {
  const words = new Map(
    drafts.slots.newThreads(hosts).map((entry) => [slotStashKey(entry), entry] as const),
  );
  const slots = [
    ...words.values(),
    ...newThreadTraySlots(hosts),
    ...newThreadReferenceSlots(hosts),
  ];
  const seen = new Set<string>();
  const found: SavedDraft[] = [];
  for (const { host, target } of slots) {
    const slot = newThreadSlot(host, target);
    const key = slotStashKey(slot);
    // A target that is not normalized is no slot a box can open.
    if (slot.target !== target || seen.has(key)) continue;
    seen.add(key);
    const entry = words.get(key);
    const about = { text: entry?.text ?? "", ...(entry?.pull ? { pull: entry.pull } : {}) };
    let updatedAt = entry?.revision?.updatedAt ?? 0;
    // The files and chips are read only when the words do not name the draft.
    let title = draftTitle({ ...about, attachments: [], references: [] });
    if (!title) {
      const tray = peekTray(newThreadTrayKey(host, target));
      const attachments = tray?.files ?? [];
      const references = peekReferences(referencesKey("new-thread", host, target));
      if (!isOccupied({ ...about, attachments, references })) continue;
      title = draftTitle({ ...about, attachments, references });
      updatedAt = Math.max(updatedAt, tray?.updatedAt ?? 0);
    }
    found.push({ key, host, workspace: target, title, updatedAt });
  }
  return found.sort((a, b) => b.updatedAt - a.updatedAt);
}

/** Whether another window's change of `key` is to a new-thread draft's files or chips. */
function isFilesOrChips(key: string): boolean {
  return isNewThreadReferencesKey(key) || isNewThreadTrayKey(parseAttachmentStorageKey(key) ?? "");
}

/**
 * Told when a draft was put or taken here, or when another window changed one
 * or cleared storage. It says only that the list may be another one: what this
 * window holds is left as it is, and no file is loaded.
 */
export function subscribeSavedDrafts(listener: () => void): () => void {
  const slots = subscribeSlots(listener);
  const words = subscribeDraftChanges(listener);
  // Words are told by `subscribeDraftChanges`, but not a clear (a null key).
  const onStorage = ({ key }: StorageEvent) => {
    if (key === null || isFilesOrChips(key)) listener();
  };
  window.addEventListener("storage", onStorage);
  return () => {
    slots();
    words();
    window.removeEventListener("storage", onStorage);
  };
}
