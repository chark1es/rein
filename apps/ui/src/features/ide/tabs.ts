import type { ProtoError } from "@/gen";
import type { LineEnding } from "./lineEndings";

/**
 * One open editor tab.
 *
 * The tab owns the buffer, not the editor: CodeMirror instances are cheap and
 * the buffer must survive remounts (phone sheet -> full pane) and optimistic
 * saves. `savedContent` is the last text the daemon acknowledged; `etag` is the
 * optimistic-concurrency token that text was read or written with. `unsettled`
 * says that another text was sent since, so the disk may not hold it any more.
 */
export type IdeTab = {
  path: string;
  name: string;
  content: string;
  savedContent: string;
  etag: string | null;
  /** A save is out, or its answer never came (see `fileWrites`). */
  unsettled: boolean;
  encoding: string;
  loading: boolean;
  binary: boolean;
  truncated: boolean;
  hint: string | null;
  error: ProtoError | null;
  /** Line to reveal after a search hit or a diff jump. */
  revealLine: number | null;
  /** Increments when `revealLine` should be re-applied to an unchanged line. */
  revealNonce: number;
  /**
   * Which read from disk the buffer is based on. Every read, reload and "take
   * theirs" gets a new one, even when the text is the same: undo history from
   * before it belongs to an older file and must not come back.
   */
  diskRevision: number;
  /** The file's most common line ending when it was last read from disk. */
  lineEnding: LineEnding;
};

let lastDiskRevision = 0;

/** A disk revision no tab has used before, so no kept editor state matches it. */
export function nextDiskRevision(): number {
  lastDiskRevision += 1;
  return lastDiskRevision;
}

export type TabState = {
  tabs: IdeTab[];
  activePath: string | null;
};

export function tabName(path: string): string {
  const parts = path.split("/");
  return parts.at(-1) || path;
}

export function createTab(path: string): IdeTab {
  return {
    path,
    name: tabName(path),
    content: "",
    savedContent: "",
    etag: null,
    unsettled: false,
    encoding: "utf-8",
    loading: true,
    binary: false,
    truncated: false,
    hint: null,
    error: null,
    revealLine: null,
    revealNonce: 0,
    diskRevision: 0,
    lineEnding: "\n",
  };
}

/**
 * Whether the buffer may not be what the disk holds. Whatever closes a tab,
 * drops a buffer or skips a save asks this: a text undone to the acknowledged
 * one is still unsaved while another one is on its way to the disk.
 */
export function isDirty(tab: IdeTab): boolean {
  return !tab.loading && !tab.error && (tab.unsettled || tab.content !== tab.savedContent);
}

/** Opens a tab or focuses the existing one. Never duplicates a path. */
export function openTab(state: TabState, path: string): TabState {
  const existing = state.tabs.find((tab) => tab.path === path);
  if (existing) return { ...state, activePath: path };
  return { tabs: [...state.tabs, createTab(path)], activePath: path };
}

/** Closes a tab and chooses the neighbour that should take focus. */
export function closeTab(state: TabState, path: string): TabState {
  const index = state.tabs.findIndex((tab) => tab.path === path);
  if (index === -1) return state;
  const tabs = state.tabs.filter((tab) => tab.path !== path);
  if (state.activePath !== path) return { ...state, tabs };
  const next = tabs[Math.min(index, tabs.length - 1)];
  return { tabs, activePath: next?.path ?? null };
}

/** Moves a tab to a new index, keeping the dragged tab active. */
export function reorderTabs(state: TabState, path: string, toIndex: number): TabState {
  const from = state.tabs.findIndex((tab) => tab.path === path);
  if (from === -1) return state;
  const clamped = Math.max(0, Math.min(toIndex, state.tabs.length - 1));
  if (from === clamped) return state;
  const tabs = [...state.tabs];
  const [moved] = tabs.splice(from, 1);
  if (!moved) return state;
  tabs.splice(clamped, 0, moved);
  return { ...state, tabs, activePath: path };
}

export function updateTab(state: TabState, path: string, patch: Partial<IdeTab>): TabState {
  let changed = false;
  const tabs = state.tabs.map((tab) => {
    if (tab.path !== path) return tab;
    const next = { ...tab, ...patch };
    if (sameTab(tab, next)) return tab;
    changed = true;
    return next;
  });
  return changed ? { ...state, tabs } : state;
}

function sameTab(left: IdeTab, right: IdeTab): boolean {
  return (
    left.content === right.content &&
    left.savedContent === right.savedContent &&
    left.etag === right.etag &&
    left.unsettled === right.unsettled &&
    left.loading === right.loading &&
    left.binary === right.binary &&
    left.truncated === right.truncated &&
    left.hint === right.hint &&
    left.error === right.error &&
    left.revealLine === right.revealLine &&
    left.revealNonce === right.revealNonce &&
    left.diskRevision === right.diskRevision &&
    left.lineEnding === right.lineEnding
  );
}

export function activeTab(state: TabState): IdeTab | null {
  return state.tabs.find((tab) => tab.path === state.activePath) ?? null;
}

export function dirtyTabs(state: TabState): IdeTab[] {
  return state.tabs.filter(isDirty);
}
