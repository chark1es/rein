import { type IdeTab, isDirty } from "./tabs";
import type { IdeState } from "./useIdeSession";

/**
 * Workspaces whose whole editor state (file contents, listings, diffs) stays
 * in memory, most recently used last. Going back to one of them is instant.
 */
export const IDE_WORKSPACES_FULL = 4;

/**
 * Workspaces remembered at all. Past {@link IDE_WORKSPACES_FULL} only their
 * tabs, choices and unsaved edits are kept; past this the oldest with no
 * unsaved edit is forgotten.
 */
export const IDE_WORKSPACES_MAX = 24;

/**
 * What a workspace keeps once it is no longer one of the most recent: its
 * open tabs (in order, the active one included), the choices the person
 * made, and every unsaved edit. File contents that match the disk, listings,
 * diffs and search results are dropped; files, the tree and the review that
 * was on screen are read again when it is opened.
 */
export function slimIdeState(state: IdeState): IdeState {
  return {
    ...state,
    tabs: {
      ...state.tabs,
      tabs: state.tabs.tabs.map((tab) =>
        // The text an open question shows is the person's as well.
        isDirty(tab) || tab.error || state.conflict?.path === tab.path
          ? tab
          : {
              ...tab,
              content: "",
              savedContent: "",
              etag: null,
              loading: true,
              revealLine: null,
            },
      ),
    },
    listings: {},
    treeLoading: true,
    conflict: state.conflict,
    external: {},
    search: {
      ...state.search,
      running: false,
      results: [],
      stale: false,
      truncated: false,
      searchId: null,
    },
    diff: null,
    diffFiles: null,
    diffCommits: null,
    diffBranches: null,
    agentChanges: null,
    // What the review showed is read again on return: the restore resumes
    // a load that was under way, so a dropped body or list counts as one.
    diffLoading: state.diffLoading || state.diff !== null,
    filesLoading: state.filesLoading || state.diffFiles !== null,
    commitsLoading: state.commitsLoading || state.diffCommits !== null,
    branchesLoading: false,
    agentLoading: false,
  };
}

/** Whether a workspace holds an edit not yet saved, which is never dropped. */
function holdsEdits(state: IdeState): boolean {
  return state.conflict !== null || state.tabs.tabs.some(isDirty);
}

/**
 * The IDE's per-workspace memory: open tabs belong to a project, not to the
 * editor component's lifetime, but only the few most recent keep their file
 * contents.
 */
export class IdeWorkspaceCache {
  private readonly entries = new Map<string, IdeState>();
  /** Workspaces already reduced by {@link slimIdeState}. */
  private readonly slim = new Set<string>();

  constructor(
    private readonly full = IDE_WORKSPACES_FULL,
    private readonly max = IDE_WORKSPACES_MAX,
  ) {}

  get(key: string): IdeState | undefined {
    return this.entries.get(key);
  }

  /** Remembers `state` as the most recently used workspace's. */
  set(key: string, state: IdeState): void {
    const newest = [...this.entries.keys()].at(-1);
    this.slim.delete(key);
    if (newest === key) {
      // The workspace being edited: the order and every other entry stand.
      this.entries.set(key, state);
      return;
    }
    this.entries.delete(key);
    this.entries.set(key, state);
    const keys = [...this.entries.keys()];
    // Everything but the newest `full` keeps only what cannot be read again.
    for (const old of keys.slice(0, Math.max(0, keys.length - this.full))) {
      const entry = this.entries.get(old);
      if (!entry || this.slim.has(old)) continue;
      this.entries.set(old, slimIdeState(entry));
      this.slim.add(old);
    }
    // Past the cap the oldest go, unless they hold an unsaved edit.
    let excess = this.entries.size - this.max;
    for (const old of keys) {
      if (excess <= 0) break;
      const entry = this.entries.get(old);
      if (old === key || !entry || holdsEdits(entry)) continue;
      this.entries.delete(old);
      this.slim.delete(old);
      excess -= 1;
    }
  }

  /** Forgets a workspace, its unsaved edits too: the computer it is on is gone. */
  drop(key: string): void {
    this.entries.delete(key);
    this.slim.delete(key);
  }

  /** The unsaved tabs of every workspace that has any. */
  unsaved(): Array<{ key: string; tabs: IdeTab[] }> {
    return [...this.entries]
      .map(([key, { tabs }]) => ({ key, tabs: tabs.tabs.filter(isDirty) }))
      .filter(({ tabs }) => tabs.length > 0);
  }

  /** Whether any workspace holds an edit not yet saved. */
  holdsEdits(): boolean {
    return [...this.entries.values()].some(holdsEdits);
  }

  /** Workspaces remembered, and how many keep their contents; for tests. */
  sizes(): { total: number; full: number } {
    return { total: this.entries.size, full: this.entries.size - this.slim.size };
  }

  clear(): void {
    this.entries.clear();
    this.slim.clear();
  }
}
