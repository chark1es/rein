/**
 * The one way a whole draft moves (ADR-270). A draft is its text, permission
 * mode, pull request, files and chips, and who waits for it. Each part has a
 * store of its own; whatever takes, puts, sets aside, brings back or compares
 * a draft goes through here, so none of them is left behind.
 *
 * Two drafts never mix. Where one is already, the one that arrives is kept
 * apart, and the caller says where. Another tab has the same slots, so what is
 * there is read from storage each time, and an open composer shows the slot by
 * subscription (`subscribeDraftChanges` and the two like it).
 */
import { newThreadTrayKey, threadTrayKey } from "@/features/attachments/persistence";
import {
  isTrayStored,
  readTray,
  restoreAttachments,
  takeFiles,
} from "@/features/attachments/use-attachments";
import {
  areReferencesStored,
  readReferences,
  referenceKey,
  referencesKey,
  writeReferences,
} from "@/lib/composerReferences";
import {
  belowDraft,
  type DraftRevision,
  type DraftTarget,
  drafts,
  normalizeWorkspace,
  sameRevision,
} from "@/lib/drafts";
import {
  type Draft,
  type DraftReceipt,
  isOccupied,
  keepStash,
  popStash,
  pushStash,
  readStashes,
  stashKey,
} from "@/lib/promptStash";

/** Where a draft is: a thread's composer, or a project's next thread. */
export type DraftSlot = DraftTarget;

export function newThreadSlot(host: string, workspace: string): DraftSlot {
  return { scope: "new-thread", host, target: normalizeWorkspace(workspace) };
}

export function slotStashKey(slot: DraftSlot): string {
  return stashKey(slot.scope, slot.host, slot.target);
}

const chipsOf = (slot: DraftSlot) => referencesKey(slot.scope, slot.host, slot.target);
const trayOf = (slot: DraftSlot) =>
  (slot.scope === "thread" ? threadTrayKey : newThreadTrayKey)(slot.host, slot.target);

/** A draft and what it is in its slot, so exactly that can be taken out. */
export type SlotDraft = {
  draft: Draft;
  /** The words' revision, or `undefined` for words that are not the slot's (a recalled prompt). */
  revision: DraftRevision | null | undefined;
  /** The item ids of its files; more than the draft's own while one is not uploaded. */
  keys: readonly string[];
};

/** A draft that is under way, with who waits for it. */
export type TakenDraft = Draft & { receipt: DraftReceipt };

/** The slot's draft as every tab has it: each part is read from storage. */
export function readSlot(slot: DraftSlot): SlotDraft {
  const { revision, ...words } = drafts.slots.read(slot);
  const { keys, attachments } = readTray(trayOf(slot));
  const references = [...readReferences(chipsOf(slot))];
  return { draft: { ...words, attachments, references }, revision, keys };
}

/** Whether `slot` has a draft of its own, beside `next` (see `isOccupied`). */
export function isSlotOccupied(slot: DraftSlot, next?: Draft): boolean {
  const { draft, keys } = readSlot(slot);
  return isOccupied({ ...draft, attachments: keys }, next);
}

/**
 * Takes the whole draft `held` out of its slot. Null, with nothing changed,
 * when the slot has another one by now, in this tab or another: its words,
 * mode and pull request (one revision), its files and its chips are compared.
 */
export function takeDraft(slot: DraftSlot, held: SlotDraft): TakenDraft | null {
  const now = readSlot(slot);
  const parts = ({ keys, draft }: SlotDraft) => JSON.stringify([keys, draft.references]);
  const same = sameRevision(now.revision ?? null, held.revision ?? null);
  return same && parts(now) === parts(held) ? takeSent(slot, held) : null;
}

/**
 * Takes what a start sent out of its slot, part by part; what came since
 * stays. Whoever waits for the words or the files waits on, until the draft's
 * receipt says they are safe or it is put somewhere.
 */
export function takeSent(slot: DraftSlot, { draft, revision, keys }: SlotDraft): TakenDraft {
  const words = revision === undefined ? () => undefined : drafts.slots.takeWaits(slot, revision);
  if (revision !== undefined) drafts.slots.clearIfRevision(slot, revision);
  const files = takeFiles(trayOf(slot), keys);
  if (draft.references.length > 0) {
    const gone = new Set(draft.references.map(referenceKey));
    writeReferences(
      chipsOf(slot),
      readReferences(chipsOf(slot)).filter((chip) => !gone.has(referenceKey(chip))),
    );
  }
  const safe = () => {
    words();
    files.safe();
  };
  return { ...draft, receipt: { words, unpack: files.unpack, safe } };
}

/** Makes `draft` the slot's. The caller has seen that no other one is there. */
export function putDraft(slot: DraftSlot, draft: Draft): void {
  const { receipt, attachments, references } = draft;
  const parts = attachments.length + references.length > 0;
  const revision = drafts.slots.write(slot, draft, parts);
  // At once, like the other parts: another tab finds all of it or none.
  drafts.flush();
  writeReferences(chipsOf(slot), references);
  if (receipt) receipt.unpack(trayOf(slot));
  // Files that were in a stored stash come back by reference.
  else restoreAttachments(trayOf(slot), attachments);
  if (!receipt) return;
  if (draft.text && revision) void drafts.slots.kept(slot, revision).then(receipt.words);
  else receipt.words();
}

/** Whether a reload would find all of `draft` in the slot. */
export function isDraftStored(slot: DraftSlot, draft: Draft): boolean {
  return (
    drafts.slots.isStored(slot, draft) &&
    areReferencesStored(chipsOf(slot), draft.references) &&
    isTrayStored(trayOf(slot), draft.attachments)
  );
}

/**
 * Gives a draft that was under way back to its slot. "back" when that was
 * free, "stashed" when another draft is there by now, and "held" when storage
 * does not take it: then it is in the stash for as long as the page is open.
 */
export function returnDraft(slot: DraftSlot, draft: Draft): "back" | "stashed" | "held" {
  if (!isSlotOccupied(slot, draft)) {
    putDraft(slot, draft);
    return "back";
  }
  return keepStash(slotStashKey(slot), { ...draft, at: Date.now() }) ? "stashed" : "held";
}

/**
 * Puts the slot's draft in its stash and leaves the slot empty. False, with
 * nothing changed, when that would not keep it: a full stash or storage, or a
 * file that is not uploaded.
 */
export function setAside(slot: DraftSlot, options?: { below?: boolean }): boolean {
  if (!isSlotOccupied(slot)) return true;
  const held = readSlot(slot);
  if (held.draft.attachments.length < held.keys.length) return false;
  if (!pushStash(slotStashKey(slot), { ...held.draft, at: Date.now() }, options)) return false;
  const taken = takeDraft(slot, held);
  taken?.receipt.safe();
  return taken !== null;
}

/**
 * Brings the newest stashed draft back into the slot. A pull request that was
 * there alone takes its place in the stash, below it; "stays" when the stash
 * does not take that one.
 */
export function bringBack(slot: DraftSlot): Draft | "stays" | null {
  const key = slotStashKey(slot);
  const next = readStashes(key).at(-1);
  if (!next) return null;
  if (isSlotOccupied(slot, next) && !setAside(slot, { below: true })) return "stays";
  return popStash(
    key,
    (stash) => putDraft(slot, stash),
    (stash) => isDraftStored(slot, stash),
  );
}

/**
 * Adds words below the slot's draft, which stays what it is about. Resolves
 * once nothing can lose them (see `drafts.slots.kept`).
 */
export async function addWords(slot: DraftSlot, words: string): Promise<void> {
  const held = drafts.slots.read(slot);
  const revision = drafts.slots.write(slot, { ...held, text: belowDraft(held.text, words) });
  if (revision) await drafts.slots.kept(slot, revision);
}

/** What to call a draft in a notice: its first line, else what it is about. */
export function draftTitle({ text, pull, attachments, references }: Draft): string {
  const line = text.trim().split("\n")[0]?.slice(0, 56);
  return line || pull?.title || attachments[0]?.name || references[0]?.title || "";
}
