import {
  createKeptWork,
  type KeptEntry,
  onWorkForgotten,
  onWorkOwner,
  takesOver,
  type WorkOwner,
} from "@/lib/store/cache/keptWork";
import { mayHoldSecret } from "@/lib/store/cache/secretWork";
import type { LineEnding } from "./lineEndings";
import { createTab, type IdeTab, isDirty, nextDiskRevision } from "./tabs";

/**
 * Unsaved file edits, kept on this device until they are saved or given up
 * (ADR-309), so a reload or a restart brings them back.
 *
 * An edit is kept with the text and the etag it is based on. It comes back as
 * an unsaved tab whose file is then read, like any other tab's: a file that is
 * as it was goes on being edited, and one that changed says so. Its save names
 * the old etag, so the daemon refuses it over a changed file and the person is
 * asked. Bringing an edit back never writes anything.
 */
type KeptEdit = Pick<IdeTab, "content" | "savedContent" | "etag" | "encoding" | "lineEnding"> & {
  /** The branch the folder was on when the edit was begun, when it was known. */
  branch: string | null;
};

/** Characters of kept edits with the text they are based on, over all computers. */
export const MAX_KEPT_EDIT_CHARS = 20_000_000;

/**
 * Stands for the version an edit was based on once that was dropped. No file has
 * this etag, so the daemon refuses the save over any file, or over none, and the
 * person is asked. The base text then is one nobody can type ({@link noBase}).
 */
const UNKNOWN_BASE = "unknown";

/** A base text that nobody can have typed: `text` is unsaved whatever the file holds. */
const noBase = (text: string) => `${text}\0`;

const LINE_ENDINGS: readonly LineEnding[] = ["\n", "\r\n", "\r"];

const edits = createKeptWork<KeptEdit>("ide-edit", {
  maxChars: MAX_KEPT_EDIT_CHARS,
  sizeOf: ({ content, savedContent }) => content.length + savedContent.length,
  // A file for secrets, or a text with one in it, stays in the page, which then
  // asks before it is closed.
  mayKeep: ({ content, savedContent }, parts, hostKey) =>
    !secretFiles.has(fileOf(hostKey, parts)) &&
    !mayHoldSecret([parts.at(-1)], [content]) &&
    !baseIsSecret(savedContent),
  split: ({ content, savedContent, etag, encoding, lineEnding, branch }, parts) => ({
    about: parts.at(-1) ?? "",
    text: content,
    more: { encoding, lineEnding, branch },
    origin: etag === UNKNOWN_BASE ? null : { savedContent, etag },
  }),
  join({ text, more, origin }) {
    const base = origin ?? { savedContent: noBase(text), etag: UNKNOWN_BASE };
    const edit = { content: text, ...(more as object), ...base } as Partial<KeptEdit>;
    return typeof edit.savedContent === "string" &&
      (edit.etag === null || typeof edit.etag === "string") &&
      typeof edit.encoding === "string" &&
      (edit.branch === null || typeof edit.branch === "string") &&
      LINE_ENDINGS.includes(edit.lineEnding as LineEnding)
      ? (edit as KeptEdit)
      : null;
  },
  // Another window saved or closed the same edit. This one still has it open, unsaved.
  onElsewhere(hostKey, [host = "", path = "", file = ""], value, { isRemoved = false }) {
    if (value !== null || !isRemoved) return false;
    for (const [key, { owner, place }] of bound) {
      if (owner.hostKey !== hostKey || place.host !== host || place.path !== path) continue;
      const tab = unsavedTabs(key).find((each) => each.path === file);
      if (tab) keepEdit(key, owner, place, tab);
    }
    return false;
  },
  onDiscard: (hostKey, [host = "", path = "", file = ""]) => {
    for (const [key, { owner, place }] of bound) {
      if (owner.hostKey === hostKey && place.host === host && place.path === path) {
        dropTab(key, file);
      }
    }
  },
});

/** Files by {@link fileOf}, each on its computer, that hold a secret by a name they had, which a later diff may not say. */
const secretFiles = new Set<string>();
const fileOf = (hostKey: string, parts: readonly string[]) => [hostKey, ...parts].join("\u0000");

/** The last base text looked at: it stays the same while its file is typed in. */
let lastBase = { text: "", isSecret: false };
function baseIsSecret(text: string): boolean {
  if (lastBase.text !== text) lastBase = { text, isSecret: mayHoldSecret([], [text]) };
  return lastBase.isSecret;
}

/** A workspace as its edits are stored: its host on the computer, and its path. */
type Place = { host: string; path: string };

/** The branch each workspace's folder is on, and the one each unsaved edit was begun on. */
const branches = new Map<string, string>();
const begunOn = new Map<string, string>();
const editOf = (key: string, path: string) => `${key}\u0000${path}`;

/** Notes the branch a workspace's folder is on; null while that is not known. */
export function noteBranch(key: string, branch: string | null): void {
  if (branch === null) branches.delete(key);
  else branches.set(key, branch);
}

/** The branch an unsaved edit was begun on, when that is not `now`, the one the folder is on. */
export function otherBranchOf(
  key: string | null,
  path: string,
  now: string | null | undefined,
): string | null {
  const begun = key === null ? undefined : begunOn.get(editOf(key, path));
  return begun !== undefined && now && begun !== now ? begun : null;
}

/** Whose the edits of each workspace on screen or remembered are. */
const bound = new Map<string, { owner: WorkOwner; place: Place }>();

const partsOf = ({ host, path }: Place, file: string) => [host, path, file];

/**
 * Keeps the edits of the workspace `key` for `owner` from now on, and returns
 * the ones kept before. A workspace already bound to another daemon stays that
 * one's: its text is not this computer's.
 */
export function bindEdits(
  key: string,
  owner: WorkOwner,
  place: Place,
): Promise<KeptEntry<KeptEdit>[]> {
  const before = bound.get(key);
  if (before && before.owner.hostKey !== owner.hostKey) return Promise.resolve([]);
  bound.set(key, { owner, place });
  return edits.list(owner, [place.host, place.path]);
}

/**
 * Tabs just as they were kept. They are stored already, with the day they were
 * last changed: opening the IDE is no change, and must not start their month anew.
 */
const asKept = new WeakSet<IdeTab>();

/** The tab a kept edit comes back as. What its file holds now is not known yet. */
export function tabFromKept(key: string, path: string, kept: KeptEdit): IdeTab {
  const { branch, ...edit } = kept;
  if (branch !== null) begunOn.set(editOf(key, path), branch);
  // Undone while a save of other words was out, whose answer nobody heard: both texts
  // are one, and the file can hold the other. A read that finds this one settles it.
  const isUndone = edit.content === edit.savedContent;
  const tab: IdeTab = {
    ...createTab(path),
    ...edit,
    ...(isUndone ? { savedContent: noBase(edit.content) } : {}),
    unsettled: true,
    loading: false,
    diskRevision: nextDiskRevision(),
  };
  asKept.add(tab);
  return tab;
}

function isSameEdit(a: IdeTab, b: IdeTab): boolean {
  return (
    isDirty(a) &&
    a.content === b.content &&
    a.savedContent === b.savedContent &&
    a.etag === b.etag &&
    a.lineEnding === b.lineEnding
  );
}

function keepEdit(key: string, owner: WorkOwner, place: Place, tab: IdeTab): void {
  const { content, savedContent, etag, encoding, lineEnding } = tab;
  const branch = begunOn.get(editOf(key, tab.path)) ?? null;
  const edit = { content, savedContent, etag, encoding, lineEnding, branch };
  edits.write(owner, partsOf(place, tab.path), edit);
}

/** An edit is begun on the branch of that moment, and until it is saved or given up. */
function noteBegun(key: string, before: readonly IdeTab[], now: readonly IdeTab[]): void {
  const branch = branches.get(key);
  const unsaved = new Set(now.filter(isDirty).map((tab) => tab.path));
  for (const path of unsaved) {
    const edit = editOf(key, path);
    if (branch !== undefined && !begunOn.has(edit)) begunOn.set(edit, branch);
  }
  for (const { path } of before) if (!unsaved.has(path)) begunOn.delete(editOf(key, path));
}

/**
 * Follows a change of a workspace's open tabs: an unsaved one is kept, and one
 * that was saved, reverted or closed is not kept any more.
 */
export function keepEdits(key: string, before: readonly IdeTab[], now: readonly IdeTab[]): void {
  if (before === now) return;
  noteBegun(key, before, now);
  const binding = bound.get(key);
  if (!binding) return;
  const { owner, place } = binding;
  const left = new Map(before.map((tab) => [tab.path, tab]));
  for (const tab of now) {
    const was = left.get(tab.path);
    left.delete(tab.path);
    if (was === tab) continue;
    if (!isDirty(tab)) {
      if (was && isDirty(was)) edits.remove(owner, partsOf(place, tab.path));
      continue;
    }
    const isStored =
      was && !asKept.has(tab) ? isSameEdit(was, tab) : edits.holds(owner, partsOf(place, tab.path));
    if (!isStored) keepEdit(key, owner, place, tab);
  }
  for (const [path, tab] of left) {
    if (isDirty(tab)) edits.remove(owner, partsOf(place, path));
  }
}

/**
 * Whether a reload now would find every one of these unsaved tabs again. One
 * that would not is written at once: what was just typed is there a moment
 * later, when the person has read the browser's question.
 */
export function editsAreKept(key: string, tabs: readonly IdeTab[]): boolean {
  const binding = bound.get(key);
  if (!binding) return false;
  const { owner, place } = binding;
  const isKept = (tab: IdeTab) => edits.holds(owner, partsOf(place, tab.path));
  // Another window may have removed one it saved or closed.
  const missing = tabs.filter((tab) => !isKept(tab));
  for (const tab of missing) keepEdit(key, owner, place, tab);
  void edits.flush();
  return missing.length === 0;
}

/**
 * Notes the name a file had before it was renamed: a key is one under any name.
 * An edit of it that is stored already is removed, and no window stores another.
 */
export function noteOldName(key: string, path: string, oldPath: string | null | undefined): void {
  const binding = bound.get(key);
  if (!binding || !oldPath || !mayHoldSecret([oldPath], [])) return;
  const parts = partsOf(binding.place, path);
  const file = fileOf(binding.owner.hostKey, parts);
  if (secretFiles.has(file)) return;
  secretFiles.add(file);
  // What was stored before the name was known goes now, not with the next letter.
  edits.purge(binding.owner, parts);
}

let dropTab: (key: string, path: string) => void = () => undefined;
let unsavedTabs: (key: string) => readonly IdeTab[] = () => [];

/**
 * Lets the IDE follow what happens to kept edits elsewhere: `drop` for a
 * workspace whose computer this device left, or whose files must not stay in
 * memory while the edits are safe on disk, and `discard` for one edit the person
 * threw away.
 */
export function followKeptEdits(
  unsaved: (key: string) => readonly IdeTab[],
  drop: (key: string) => void,
  discard: (key: string, path: string) => void,
): void {
  dropTab = discard;
  unsavedTabs = unsaved;
  onWorkForgotten((how, which) => {
    for (const [key, { owner }] of [...bound]) {
      if (!which(owner) || (how === "stripped" && !editsAreKept(key, unsaved(key)))) continue;
      bound.delete(key);
      drop(key);
    }
  });
  // A sign-out deleted what was stored of this device's own computer as well. What the
  // page still has of it is stored again, whichever folder the IDE shows.
  onWorkOwner((owner) => {
    for (const [key, { owner: before, place }] of [...bound]) {
      if (!takesOver(owner, before)) continue;
      bound.set(key, { owner, place });
      for (const tab of unsaved(key)) keepEdit(key, owner, place, tab);
    }
  });
}
