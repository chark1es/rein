import { useCallback, useEffect, useRef, useState } from "react";

import type {
  DiffAgainst,
  FsBranchList,
  FsChangeKind,
  FsDiff,
  FsDiffCommitList,
  FsDiffFiles,
  FsFileContent,
  FsListing,
  FsSearchMatch,
  FsTurnChanges,
  FsWriteConflict,
  HarnessKind,
  HostId,
  ProtoError,
  ThreadId,
  TurnId,
} from "@/gen";
import { clientProto, ReinRequestError, toProtoError } from "@/lib/client/errors";
import { workspaceChanges } from "@/lib/client/fsChanges";
import { retainWorkspaceWatch } from "@/lib/client/fsWatch";
import { getClient } from "@/lib/store/appStore";
import { conflictFromWrite, keepMineBaseEtag } from "./conflict";
import {
  type DiskBase,
  isUnsettled,
  isWriting,
  learnDisk,
  noteChange,
  takeChange,
  type WriteEnd,
  writeInTurn,
  writesEnded,
} from "./fileWrites";
import { dominantLineEnding, restoreLineEndings } from "./lineEndings";
import { againstForScope, chooseCommit, type DiffSource, firstDiffPath } from "./sources";
import {
  activeTab,
  closeTab,
  type IdeTab,
  isDirty,
  nextDiskRevision,
  openTab,
  reorderTabs,
  type TabState,
  updateTab,
} from "./tabs";
import { IdeWorkspaceCache } from "./workspaceCache";

export type WorkspaceOption = {
  path: string;
  host: HostId;
  threadId: ThreadId | null;
  threadTitle: string | null;
  turnId: TurnId | null;
  harness: HarnessKind | null;
  /** Changes whenever the thread does something; an open diff is read again. */
  activity?: string | null;
};

export type SaveState = "idle" | "saving" | "saved";

export type SearchState = {
  query: string;
  regex: boolean;
  caseSensitive: boolean;
  glob: string | null;
  running: boolean;
  results: FsSearchMatch[];
  truncated: boolean;
  error: ProtoError | null;
  searchId: string | null;
};

export type ConflictState = {
  path: string;
  mine: string;
  theirs: string;
  expectedEtag: string | null;
  /** Null when the file no longer exists on disk. */
  currentEtag: string | null;
  /** The file was deleted or moved while it was open. */
  deleted: boolean;
};

export type ExternalChange = "modified" | "deleted";

export type IdeState = {
  /** The host + workspace this state belongs to; guards cross-project hydration. */
  workspaceKey: string | null;
  /** Tabs brought back from a previous visit; the quiet "Restored N tabs" note. */
  restoredTabs: number;
  tabs: TabState;
  listings: Record<string, FsListing>;
  expanded: Record<string, true>;
  treeLoading: boolean;
  treeError: ProtoError | null;
  saveState: SaveState;
  savedAt: number | null;
  conflict: ConflictState | null;
  external: Record<string, ExternalChange>;
  search: SearchState;
  diff: FsDiff | null;
  diffPath: string | null;
  /**
   * The file a Branch or Commits list read was told to open.
   *
   * Every list read records it here: entering a scope, the tab follow, a base
   * or commit change, and an explicit Refresh. `diffPath` only moves when a
   * reply lands, so while a list is out it can still name the previous file or
   * nothing at all. A review resumed after a workspace round-trip must reopen
   * the tab the load was started for, so the load records its preferred file
   * here and a direct open clears it.
   */
  diffListPath: string | null;
  diffSource: DiffSource;
  /** The branch scope's base; null asks the daemon for the repository default. */
  diffBase: string | null;
  /** The commit scope's commit. */
  diffCommit: string | null;
  diffLoading: boolean;
  diffError: ProtoError | null;
  diffFiles: FsDiffFiles | null;
  filesLoading: boolean;
  filesError: ProtoError | null;
  diffCommits: FsDiffCommitList | null;
  commitsLoading: boolean;
  commitsError: ProtoError | null;
  diffBranches: FsBranchList | null;
  branchesLoading: boolean;
  branchesError: ProtoError | null;
  agentChanges: FsTurnChanges | null;
  agentLoading: boolean;
  agentError: ProtoError | null;
};

const emptySearch: SearchState = {
  query: "",
  regex: false,
  caseSensitive: false,
  glob: null,
  running: false,
  results: [],
  truncated: false,
  error: null,
  searchId: null,
};

function initialState(): IdeState {
  return {
    workspaceKey: null,
    restoredTabs: 0,
    tabs: { tabs: [], activePath: null },
    listings: {},
    expanded: {},
    treeLoading: true,
    treeError: null,
    saveState: "idle",
    savedAt: null,
    conflict: null,
    external: {},
    search: emptySearch,
    diff: null,
    diffPath: null,
    diffListPath: null,
    diffSource: "head",
    diffBase: null,
    diffCommit: null,
    diffLoading: false,
    diffError: null,
    diffFiles: null,
    filesLoading: false,
    filesError: null,
    diffCommits: null,
    commitsLoading: false,
    commitsError: null,
    diffBranches: null,
    branchesLoading: false,
    branchesError: null,
    agentChanges: null,
    agentLoading: false,
    agentError: null,
  };
}

/**
 * A tab's fields after a read from disk. Every read starts a new disk revision,
 * so the editor drops undo history typed against the older file, and records
 * the file's line ending for saves.
 */
function fromDisk(file: FsFileContent): Partial<IdeTab> {
  const content = file.content ?? "";
  return {
    content,
    savedContent: content,
    diskRevision: nextDiskRevision(),
    lineEnding: dominantLineEnding(content),
    etag: file.etag,
    unsettled: false,
    encoding: file.encoding,
    loading: false,
    binary: file.binary,
    truncated: file.truncated,
    hint: file.hint,
    error: null,
  };
}

/**
 * A watcher reread that finds exactly what the tab last read or wrote. The
 * daemon reports the editor's own save as a change too (it renames the written
 * file into place), and that report can come after the write has returned.
 */
function isSaveConfirmation(tab: IdeTab, file: FsFileContent): boolean {
  return (
    !tab.loading &&
    !tab.error &&
    tab.etag !== null &&
    file.etag === tab.etag &&
    (file.content ?? "") === tab.savedContent
  );
}

function omit<T>(record: Record<string, T>, key: string): Record<string, T> {
  if (!(key in record)) return record;
  const next = { ...record };
  delete next[key];
  return next;
}

const CODE_EXTENSIONS = new Set([
  "ts",
  "tsx",
  "js",
  "jsx",
  "rs",
  "py",
  "go",
  "json",
  "md",
  "css",
  "html",
  "yaml",
  "yml",
  "toml",
]);

function isCodePath(path: string): boolean {
  const extension = path.split(".").at(-1)?.toLowerCase();
  return extension !== undefined && CODE_EXTENSIONS.has(extension);
}

/** The mock and screenshots expect this file; real repos usually have a src. */
const PREFERRED_FILES = [
  "src/auth/session.test.ts",
  "src/auth/session.ts",
  "src/app.ts",
  "README.md",
];

/** Open tabs belong to a project, not to the editor component's lifetime. */
const IDE_CACHE = new IdeWorkspaceCache();

/** The IDE's remembered workspaces; for tests. */
export function ideCacheForTests(): IdeWorkspaceCache {
  return IDE_CACHE;
}
const projectKey = (host: string, path: string) => `${host}\u0000${path}`;
const fileKey = (project: string, path: string) => `${project}\u0000${path}`;

/** How long after a change on disk the open diff is read again. */
export const DIFF_REFRESH_MS = 300;

/** How long a thread is quiet before its activity counts as settled. */
const ACTIVITY_SETTLE_MS = 600;

/**
 * The mounted IDEs, each with the project it shows. A reply belongs to the
 * project it was asked for, not to the instance that asked: leaving the IDE and
 * coming back mounts another one, which then takes the answer.
 */
const VIEWS = new Set<{
  key: () => string | null;
  apply: (next: (current: IdeState) => IdeState) => void;
}>();

/** What came of putting a file back to what a diff shows as its earlier side. */
export type RevertEnd = "reverted" | "changed" | "unsaved";

/**
 * Loads and mutates the IDE's daemon state.
 *
 * Every request goes through the shared protocol client, so mock mode and a
 * real daemon run the same code. The hook owns buffers, watchers, optimistic
 * saves and the two diff scopes; components only render.
 */
export function useIdeSession(
  workspace: WorkspaceOption | null,
  /** The diff pane is on screen; only then does its diff follow the disk. */
  diffShown = true,
) {
  const [state, applyState] = useState<IdeState>(initialState);
  const stateRef = useRef(state);
  stateRef.current = state;

  const searchIdRef = useRef<string | null>(null);
  /** Bumped by every new or stopped search: a start answered for an older
   * one is cancelled on arrival (ADR-209). */
  const searchGenerationRef = useRef(0);
  const autoOpenedRef = useRef<string | null>(null);
  const loadedKeyRef = useRef<string | null>(null);
  /** The newest diff request; replies for an older counter are dropped. */
  const diffRequestRef = useRef(0);
  /**
   * The newest base-branch list request. The list does not depend on the open
   * file, so it has its own counter: a slower file list or diff reply must not
   * throw it away, and only a newer branch read (or another workspace) may.
   */
  const branchesRequestRef = useRef(0);
  /**
   * The file the pending Branch or Commits list load will open after a
   * workspace round-trip, and the request generation it belongs to.
   *
   * Restoring a workspace resumes the list load the person left, and that load
   * already opens the tab's file. The pane's tab-follow effect runs on the same
   * render and would ask for the same list again; this names the file the
   * resumed load has taken, so the follow leaves it alone. A newer request
   * moves the generation, which retires the note.
   */
  const resumedListRef = useRef<{ token: number; path: string | null; source: DiffSource } | null>(
    null,
  );
  const workspaceRef = useRef(workspace);
  workspaceRef.current = workspace;

  /** Every accepted edit also refreshes the project's remembered tabs. */
  const setState = useCallback((next: IdeState | ((current: IdeState) => IdeState)) => {
    applyState((current) => {
      const value = typeof next === "function" ? next(current) : next;
      const key = loadedKeyRef.current;
      if (key) IDE_CACHE.set(key, value);
      return value;
    });
  }, []);

  // Before the effect that loads a workspace, so nothing falls between.
  useEffect(() => {
    const view = { key: () => loadedKeyRef.current, apply: setState };
    VIEWS.add(view);
    return () => {
      VIEWS.delete(view);
    };
  }, [setState]);

  /**
   * Applies a reply to the workspace it was asked for. The person may have
   * moved to another one since, where the same path is another file, or have
   * left the IDE; the remembered state takes the reply then.
   */
  const setStateFor = useCallback((key: string, next: (current: IdeState) => IdeState) => {
    let shown = false;
    for (const view of VIEWS) {
      if (view.key() !== key) continue;
      view.apply(next);
      shown = true;
    }
    if (shown) return;
    const kept = IDE_CACHE.get(key);
    if (kept) IDE_CACHE.set(key, next(kept));
  }, []);

  const patch = useCallback(
    (next: Partial<IdeState>) => {
      setState((current) => ({ ...current, ...next }));
    },
    [setState],
  );

  const request = workspace ? { host: workspace.host, workspace: workspace.path } : null;

  // -------------------------------------------------------------------
  // Tree
  // -------------------------------------------------------------------

  const loadListing = useCallback(
    async (path: string) => {
      const target = workspaceRef.current;
      if (!target) return;
      const key = projectKey(target.host, target.path);
      try {
        const response = await getClient().request({
          type: "fs_list",
          host: target.host,
          workspace: target.path,
          path,
        });
        if (response.type !== "fs_listing") return;
        setStateFor(key, (current) => ({
          ...current,
          listings: { ...current.listings, [path]: response.listing },
          treeLoading: false,
          treeError: null,
        }));
      } catch (error) {
        setStateFor(key, (current) => ({
          ...current,
          treeLoading: false,
          treeError: toProtoError(error),
        }));
      }
    },
    [setStateFor],
  );

  // -------------------------------------------------------------------
  // Files and tabs
  // -------------------------------------------------------------------

  /**
   * Reads a file into its tab. `fromWatcher` marks a reread after a change
   * event: when the file still holds what the tab last acknowledged (same etag
   * and text), the event was the editor's own save arriving late, so the buffer,
   * its undo history and its line ending stay as they are.
   *
   * Text typed while the read was out is never replaced: the tab says that the
   * file changed on disk instead. Only a read asked for over unsaved edits
   * (Reload) overwrites them.
   */
  const readInto = useCallback(
    async (
      path: string,
      line: number | null = null,
      activate = true,
      fromWatcher = false,
      target = workspaceRef.current,
    ) => {
      if (!target) return;
      const key = projectKey(target.host, target.path);
      const file = fileKey(key, path);
      const asked = stateRef.current.tabs.tabs.find((entry) => entry.path === path);
      const overwrite = !fromWatcher && asked !== undefined && isDirty(asked);
      const reveal = line === null ? {} : { revealLine: line, revealNonce: Date.now() };
      if (activate) {
        setState((current) => ({
          ...current,
          tabs: openTab(current.tabs, path),
        }));
      }
      try {
        let read: FsFileContent;
        do {
          // What a save is about to replace is not what the file holds.
          if (isWriting(file)) await writesEnded(file);
          const response = await getClient().request({
            type: "fs_read",
            host: target.host,
            workspace: target.path,
            path,
            bytes_base64: false,
          });
          if (response.type !== "fs_file") return;
          read = response.file;
          // Read again once the save that began meanwhile ended.
          if (fromWatcher && noteChange(file)) return;
        } while (isWriting(file));
        const text = read.content ?? "";
        const ours = learnDisk(file, text);
        setStateFor(key, (current) => {
          const tab = current.tabs.tabs.find((entry) => entry.path === path);
          const settled = tab && {
            ...tab,
            unsettled: false,
            ...(ours ? { savedContent: text, etag: read.etag } : {}),
          };
          const keeps = settled !== undefined && isDirty(settled) && !overwrite;
          if (settled && isSaveConfirmation(settled, read) && (fromWatcher || keeps)) {
            const { savedContent, etag, unsettled } = settled;
            return {
              ...current,
              external: omit(current.external, path),
              tabs: updateTab(current.tabs, path, { savedContent, etag, unsettled, ...reveal }),
            };
          }
          if (keeps) {
            return {
              ...current,
              external: { ...current.external, [path]: "modified" },
              tabs: updateTab(current.tabs, path, { unsettled: false, ...reveal }),
            };
          }
          return {
            ...current,
            external: omit(current.external, path),
            tabs: updateTab(current.tabs, path, { ...fromDisk(read), ...reveal }),
          };
        });
      } catch (cause) {
        const error = toProtoError(cause);
        const gone = error.code === "not_found";
        if (gone) learnDisk(file, null);
        setStateFor(key, (current) => {
          const known = gone
            ? { ...current, tabs: updateTab(current.tabs, path, { unsettled: false }) }
            : current;
          const tab = known.tabs.tabs.find((entry) => entry.path === path);
          if (tab && isDirty(tab) && !overwrite) {
            const change = gone ? "deleted" : "modified";
            return { ...known, external: { ...known.external, [path]: change } };
          }
          return {
            ...known,
            tabs: updateTab(known.tabs, path, { loading: false, error }),
          };
        });
      }
    },
    [setState, setStateFor],
  );

  const openFile = useCallback(
    (path: string, line: number | null = null) => {
      // A tab with unsaved edits keeps them: reading the file again would
      // replace the buffer. Only the cursor moves to the line asked for.
      const existing = stateRef.current.tabs.tabs.find((entry) => entry.path === path);
      if (existing && isDirty(existing)) {
        setState((current) => ({
          ...current,
          tabs: updateTab(
            openTab(current.tabs, path),
            path,
            line === null ? {} : { revealLine: line, revealNonce: Date.now() },
          ),
        }));
        return;
      }
      void readInto(path, line);
    },
    [readInto, setState],
  );

  const activateTab = useCallback(
    (path: string) => {
      setState((current) => ({ ...current, tabs: { ...current.tabs, activePath: path } }));
    },
    [setState],
  );

  /**
   * Takes the editor's text for a tab. The editor only knows `\n`; the text
   * goes back onto the line ending the file had when it was read, so opening a
   * CRLF file is not an edit and saving one keeps CRLF.
   */
  const setTabContent = useCallback(
    (path: string, content: string) => {
      setState((current) => {
        const tab = current.tabs.tabs.find((entry) => entry.path === path);
        const restored = tab
          ? restoreLineEndings(content, tab.savedContent, tab.lineEnding)
          : content;
        return {
          ...current,
          saveState: "idle",
          tabs: updateTab(current.tabs, path, { content: restored }),
        };
      });
    },
    [setState],
  );

  /**
   * Writes `content` to a file, after the writes to it that are still out, and
   * keeps its tab's record of the disk. A tab whose text is still `replaces`
   * takes the new text; whatever else is in it stays, unsaved.
   *
   * A conflict is the caller's to act on. A write that failed throws.
   */
  const writeFile = useCallback(
    async (
      target: WorkspaceOption,
      path: string,
      start: DiskBase,
      content: string,
      replaces: string | null = null,
    ): Promise<WriteEnd> => {
      const key = projectKey(target.host, target.path);
      const file = fileKey(key, path);
      const writing = writeInTurn(file, start, content, async (etag) => {
        const response = await getClient().request({
          type: "fs_write",
          host: target.host,
          workspace: target.path,
          path,
          content,
          base_etag: etag,
        });
        if (response.type !== "fs_written") {
          throw new ReinRequestError(clientProto("internal", "unreadable"));
        }
        return response.result;
      });
      setStateFor(key, (current) => ({
        ...current,
        saveState: "saving",
        tabs: updateTab(current.tabs, path, { unsettled: true }),
      }));
      let end: WriteEnd | null = null;
      try {
        end = await writing;
        return end;
      } finally {
        const landed = end?.landed ?? null;
        const unsettled = isUnsettled(file);
        setStateFor(key, (current) => {
          const tab = current.tabs.tabs.find((entry) => entry.path === path);
          const taken: Partial<IdeTab> =
            landed && replaces !== null && tab?.content === replaces
              ? {
                  content,
                  // The history before it was typed against another file.
                  diskRevision: nextDiskRevision(),
                  lineEnding: dominantLineEnding(content),
                }
              : {};
          return {
            ...current,
            ...(landed
              ? {
                  saveState: "saved" as const,
                  savedAt: Date.now(),
                  external: omit(current.external, path),
                }
              : { saveState: "idle" as const }),
            tabs: updateTab(current.tabs, path, { ...taken, ...landed, unsettled }),
          };
        });
        // Somebody else may have written after the last write.
        if (takeChange(file)) void readInto(path, null, false, true, target);
      }
    },
    [readInto, setStateFor],
  );

  /** Asks the person about a write the daemon refused. */
  const askAbout = useCallback(
    (target: WorkspaceOption, path: string, content: string, refused: FsWriteConflict) => {
      setStateFor(projectKey(target.host, target.path), (current) => {
        // What was typed since is the person's side as well.
        const now = current.tabs.tabs.find((entry) => entry.path === path);
        return { ...current, conflict: conflictFromWrite(path, now?.content ?? content, refused) };
      });
    },
    [setStateFor],
  );

  /**
   * Writes a tab's text to disk. True only once the daemon confirmed that the
   * file holds the text the tab had when this was asked; false when it does not
   * (a conflict, which the person now decides on, or a tab that cannot be
   * saved). A write that failed throws.
   *
   * The tab stays unsaved until then ({@link isDirty}), and so does one that
   * was undone to the text from before: that text is written again.
   */
  const saveTab = useCallback(
    async (path: string): Promise<boolean> => {
      const target = workspaceRef.current;
      const tab = stateRef.current.tabs.tabs.find((entry) => entry.path === path);
      if (!target || !tab || tab.loading || tab.binary || tab.truncated || tab.error) return false;
      if (!isDirty(tab)) return true;
      const { landed, conflict } = await writeFile(target, path, tab, tab.content);
      if (conflict) askAbout(target, path, tab.content, conflict);
      return landed !== null;
    },
    [askAbout, writeFile],
  );

  /**
   * Saves a tab and closes it, in the workspace it was asked in. It stays open
   * when the save was refused or the text changed since; false then says that
   * the text is not on disk.
   */
  const saveAndCloseTab = useCallback(
    async (path: string): Promise<boolean> => {
      const target = workspaceRef.current;
      if (!target) return false;
      const key = projectKey(target.host, target.path);
      if (!(await saveTab(path))) return false;
      setStateFor(key, (current) => {
        const tab = current.tabs.tabs.find((entry) => entry.path === path);
        return !tab || isDirty(tab) ? current : { ...current, tabs: closeTab(current.tabs, path) };
      });
      return true;
    },
    [saveTab, setStateFor],
  );

  /**
   * Puts a file back to what `diff` shows as its earlier side, whether or not
   * it is open. Only the change on screen is undone: a file that is not what
   * the diff shows any more ("changed") and a tab with unsaved edits
   * ("unsaved") are left as they are.
   */
  const revertTo = useCallback(
    async (diff: FsDiff): Promise<RevertEnd> => {
      const { path, before } = diff;
      const target = workspaceRef.current;
      if (!target || before === null) return "changed";
      const tab = stateRef.current.tabs.tabs.find((entry) => entry.path === path);
      if (tab && isDirty(tab)) return "unsaved";
      let disk: DiskBase | null = null;
      try {
        const response = await getClient().request({
          type: "fs_read",
          host: target.host,
          workspace: target.path,
          path,
          bytes_base64: false,
        });
        if (response.type !== "fs_file" || response.file.content === null) return "changed";
        disk = { savedContent: response.file.content, etag: response.file.etag };
      } catch (error) {
        if (toProtoError(error).code !== "not_found") throw error;
      }
      if ((disk?.savedContent ?? null) !== diff.after) return "changed";
      const start = disk ?? { savedContent: "", etag: null };
      const { landed } = await writeFile(target, path, start, before, tab?.content ?? null);
      return landed ? "reverted" : "changed";
    },
    [writeFile],
  );

  const resolveConflictKeepMine = useCallback(async () => {
    const target = workspaceRef.current;
    const conflict = stateRef.current.conflict;
    if (!target || !conflict) return;
    const { path, mine } = conflict;
    const theirs = { savedContent: conflict.theirs, etag: keepMineBaseEtag(conflict) };
    const answered = () =>
      setStateFor(projectKey(target.host, target.path), (current) => ({
        ...current,
        conflict: null,
      }));
    try {
      const end = await writeFile(target, path, theirs, mine);
      if (end.landed) answered();
      // The file changed again: the person decides on what is there now.
      if (end.conflict) askAbout(target, path, mine, end.conflict);
    } catch (error) {
      answered();
      throw error;
    }
  }, [askAbout, setStateFor, writeFile]);

  const resolveConflictTakeTheirs = useCallback(() => {
    const conflict = stateRef.current.conflict;
    if (!conflict) return;
    if (conflict.deleted) {
      // Nothing on disk to take: keep the tab open and flag it as deleted.
      setState((current) => ({
        ...current,
        conflict: null,
        saveState: "idle",
        external: { ...current.external, [conflict.path]: "deleted" },
      }));
      return;
    }
    setState((current) => ({
      ...current,
      conflict: null,
      saveState: "idle",
      external: omit(current.external, conflict.path),
      tabs: updateTab(current.tabs, conflict.path, {
        content: conflict.theirs,
        savedContent: conflict.theirs,
        // Their file replaces the buffer even when its text matches: the
        // history before it was typed against the older file.
        diskRevision: nextDiskRevision(),
        lineEnding: dominantLineEnding(conflict.theirs),
        etag: conflict.currentEtag ?? null,
      }),
    }));
  }, [setState]);

  const requestClose = useCallback(
    (path: string) => {
      const tab = stateRef.current.tabs.tabs.find((entry) => entry.path === path);
      if (!tab) return { dirty: false as const };
      if (!isDirty(tab)) {
        setState((current) => ({ ...current, tabs: closeTab(current.tabs, path) }));
        return { dirty: false as const };
      }
      return { dirty: true as const, tab };
    },
    [setState],
  );

  const confirmClose = useCallback(
    (path: string) => {
      setState((current) => ({ ...current, tabs: closeTab(current.tabs, path) }));
    },
    [setState],
  );

  const moveTab = useCallback(
    (path: string, index: number) => {
      setState((current) => ({ ...current, tabs: reorderTabs(current.tabs, path, index) }));
    },
    [setState],
  );

  const toggleDirectory = useCallback(
    (path: string) => {
      setState((current) => {
        const open = current.expanded[path] === true;
        const expanded = { ...current.expanded };
        if (open) delete expanded[path];
        else expanded[path] = true;
        return { ...current, expanded };
      });
      if (!stateRef.current.listings[path]) void loadListing(path);
    },
    [loadListing, setState],
  );

  // -------------------------------------------------------------------
  // Diff and agent changes
  // -------------------------------------------------------------------

  /**
   * Starts a diff request and returns its token.
   *
   * Every diff loader bumps the counter before it awaits anything. A reply
   * whose counter has moved on is dropped, so a slow Branch list or an older
   * `fs_diff` can never replace a source or file the person picked afterwards.
   */
  const beginDiffRequest = useCallback(() => {
    diffRequestRef.current += 1;
    // The dropped reply's spinner must not outlive it. Clearing `diffLoading`
    // matters as much as the lists: a Branch or Commits load supersedes the
    // file diff that was still out, and the pane must show that load's own
    // state instead of an abandoned "Loading diff…". Every current request
    // sets its own flag again in the same tick, before its first await.
    //
    // The branch list has its own generation: a file diff opening does not
    // supersede it, so its spinner stays until that read answers (or fails).
    setState((current) =>
      current.diffLoading || current.filesLoading || current.commitsLoading
        ? {
            ...current,
            // A body that was still on its way must not stand in for the newer
            // choice: the abandoned request will never answer, so its half-
            // open diff (or the previous file's) is cleared with its spinner.
            ...(current.diffLoading ? { diff: null } : {}),
            diffLoading: false,
            filesLoading: false,
            commitsLoading: false,
          }
        : current,
    );
    return diffRequestRef.current;
  }, [setState]);

  const diffRequestCurrent = useCallback((token: number) => diffRequestRef.current === token, []);

  const openDiff = useCallback(
    async (
      path: string,
      source: DiffSource = stateRef.current.diffSource,
      overrides: { base?: string | null; commit?: string | null } = {},
    ) => {
      const token = beginDiffRequest();
      const target = workspaceRef.current;
      if (!target) return;
      const current = stateRef.current;
      const base = overrides.base !== undefined ? overrides.base : current.diffBase;
      const commit = overrides.commit !== undefined ? overrides.commit : current.diffCommit;
      const against: DiffAgainst | null = againstForScope({
        source,
        threadId: target.threadId,
        turnId: target.turnId,
        base,
        commit,
      });
      if (!against) {
        const missingTurn = source === "agent";
        setState((state) => ({
          ...state,
          diffSource: source,
          diffPath: path,
          diffListPath: null,
          diff: null,
          diffLoading: false,
          diffError: clientProto("invalid_request", missingTurn ? "noAgentTurn" : "noCommit"),
        }));
        return;
      }
      setState((state) => ({
        ...state,
        diffSource: source,
        diffPath: path,
        diffListPath: null,
        diffLoading: true,
        diffError: null,
      }));
      try {
        const response = await getClient().request({
          type: "fs_diff",
          host: target.host,
          workspace: target.path,
          path,
          against,
        });
        if (!diffRequestCurrent(token)) return;
        if (response.type !== "fs_diff") return;
        setState((state) => ({
          ...state,
          diff: response.diff,
          diffLoading: false,
          diffError: null,
        }));
      } catch (error) {
        if (!diffRequestCurrent(token)) return;
        setState((state) => ({
          ...state,
          diff: null,
          diffLoading: false,
          diffError: toProtoError(error),
        }));
      }
    },
    [beginDiffRequest, diffRequestCurrent, setState],
  );

  /** Reads `diff` again, unless another one is on screen by now. */
  const rereadDiff = useCallback(
    async (diff: FsDiff) => {
      const { diff: shown, diffPath, diffSource } = stateRef.current;
      if (shown === diff && diffPath === diff.path) await openDiff(diff.path, diffSource);
    },
    [openDiff],
  );

  const fetchDiffFiles = useCallback(
    async (against: DiffAgainst): Promise<FsDiffFiles | null> => {
      const target = workspaceRef.current;
      if (!target) return null;
      // The caller bumped the counter; this reply is only applied while it is
      // still the newest request.
      const token = diffRequestRef.current;
      setState((current) => ({ ...current, filesLoading: true, filesError: null }));
      try {
        const response = await getClient().request({
          type: "fs_diff_files",
          host: target.host,
          workspace: target.path,
          against,
        });
        if (!diffRequestCurrent(token)) return null;
        if (response.type !== "fs_diff_files") return null;
        const files = response.files;
        setState((current) => ({
          ...current,
          diffFiles: files,
          filesLoading: false,
          filesError: null,
          // One comparison has one name. The daemon resolves the default base
          // (and the default base) to this branch; the pane remembers the
          // resolved name so the picker, the next requests and the comment key
          // all name the same comparison however the base was chosen.
          ...(against.kind === "base" && files.base ? { diffBase: files.base } : {}),
        }));
        return files;
      } catch (error) {
        if (!diffRequestCurrent(token)) return null;
        setState((current) => ({
          ...current,
          diffFiles: null,
          filesLoading: false,
          filesError: toProtoError(error),
        }));
        return null;
      }
    },
    [diffRequestCurrent, setState],
  );

  const fetchDiffCommits = useCallback(
    async (base: string | null): Promise<FsDiffCommitList | null> => {
      const target = workspaceRef.current;
      if (!target) return null;
      const token = diffRequestRef.current;
      setState((current) => ({ ...current, commitsLoading: true, commitsError: null }));
      try {
        const response = await getClient().request({
          type: "fs_diff_commits",
          host: target.host,
          workspace: target.path,
          base,
        });
        if (!diffRequestCurrent(token)) return null;
        if (response.type !== "fs_diff_commits") return null;
        const commits = response.commits;
        setState((current) => ({
          ...current,
          diffCommits: commits,
          commitsLoading: false,
          commitsError: null,
        }));
        return commits;
      } catch (error) {
        if (!diffRequestCurrent(token)) return null;
        setState((current) => ({
          ...current,
          diffCommits: null,
          commitsLoading: false,
          commitsError: toProtoError(error),
        }));
        return null;
      }
    },
    [diffRequestCurrent, setState],
  );

  /**
   * Loads the branches the base picker offers.
   *
   * This reply is not tied to the open file or diff: a slower branch list is
   * still the answer to the picker's question after the file list and the diff
   * have opened. Only a newer branch read, or a different workspace, may
   * replace it.
   */
  const fetchBranches = useCallback(async (): Promise<FsBranchList | null> => {
    const target = workspaceRef.current;
    if (!target) return null;
    branchesRequestRef.current += 1;
    const token = branchesRequestRef.current;
    setState((current) => ({ ...current, branchesLoading: true, branchesError: null }));
    try {
      const response = await getClient().request({
        type: "fs_branches",
        host: target.host,
        workspace: target.path,
      });
      if (branchesRequestRef.current !== token) {
        // A newer read (or another workspace) owns the picker now. This reply
        // must not paint over it, and must not clear the newer spinner either.
        return null;
      }
      if (response.type !== "fs_branches") {
        setState((current) => ({ ...current, branchesLoading: false, branchesError: null }));
        return null;
      }
      const branches = response.branches;
      setState((current) => ({
        ...current,
        diffBranches: branches,
        branchesLoading: false,
        branchesError: null,
      }));
      return branches;
    } catch (error) {
      if (branchesRequestRef.current !== token) {
        // The newer read owns the spinner and the error.
        return null;
      }
      setState((current) => ({
        ...current,
        diffBranches: null,
        branchesLoading: false,
        branchesError: toProtoError(error),
      }));
      return null;
    }
  }, [setState]);

  const showDiffForFiles = useCallback(
    async (
      files: FsDiffFiles | null,
      source: DiffSource,
      preferred: string | null,
      overrides: { base?: string | null; commit?: string | null } = {},
    ) => {
      const path = firstDiffPath(files, preferred);
      if (!path) {
        setState((current) => ({
          ...current,
          diffSource: source,
          diffPath: null,
          diffListPath: null,
          diff: null,
          diffLoading: false,
          diffError: null,
        }));
        return;
      }
      await openDiff(path, source, overrides);
    },
    [openDiff, setState],
  );

  /** Loads the branch review: the branch list for its picker, then the files. */
  const loadBranch = useCallback(
    async (
      preferred: string | null,
      overrides: { base?: string | null; branches?: boolean } = {},
    ) => {
      const token = beginDiffRequest();
      // The load will open this file once its list lands. Remember it now: a
      // workspace round-trip before the reply resumes exactly this file, while
      // `diffPath` may still name the previous one.
      setState((state) => ({ ...state, diffListPath: preferred }));
      // A caller that restores another workspace's state passes its base: the
      // restored state has not rendered yet, so `stateRef` still holds the
      // previous workspace's choice.
      const base = overrides.base !== undefined ? overrides.base : stateRef.current.diffBase;
      // Refetch on entry: the agent may have fetched, committed or renamed a
      // branch since this pane last read the list. A tab follow keeps the list
      // it already has (or is reading) and passes `branches: false`.
      if (overrides.branches !== false) void fetchBranches();
      const files = await fetchDiffFiles({ kind: "base", base });
      if (!diffRequestCurrent(token)) return;
      // The list resolves the base (the default included); ask for that name so
      // the diff, the picker and the comment key all describe one comparison.
      await showDiffForFiles(files, "branch", preferred, { base: files?.base ?? base });
    },
    [
      beginDiffRequest,
      diffRequestCurrent,
      fetchBranches,
      fetchDiffFiles,
      setState,
      showDiffForFiles,
    ],
  );

  /** Loads the commits review: a fresh commit list, then one commit's files. */
  const loadCommit = useCallback(
    async (
      preferred: string | null,
      overrides: { base?: string | null; commit?: string | null } = {},
    ) => {
      const token = beginDiffRequest();
      const current = stateRef.current;
      // The load will open this file once its list lands; see `loadBranch`.
      setState((state) => ({ ...state, diffListPath: preferred }));
      // See `loadBranch`: restored values win over a `stateRef` that has not
      // caught up with the restore yet.
      const base = overrides.base !== undefined ? overrides.base : current.diffBase;
      const commit = overrides.commit !== undefined ? overrides.commit : current.diffCommit;
      const list = await fetchDiffCommits(base);
      if (!diffRequestCurrent(token)) return;
      const sha = chooseCommit(list, commit);
      if (!sha) {
        setState((state) => ({
          ...state,
          diffSource: "commit",
          diffCommit: null,
          diffPath: null,
          diffListPath: null,
          diff: null,
          diffLoading: false,
          diffError: state.commitsError,
        }));
        return;
      }
      setState((state) => ({ ...state, diffSource: "commit", diffCommit: sha }));
      const files = await fetchDiffFiles({ kind: "commit", sha });
      if (!diffRequestCurrent(token)) return;
      await showDiffForFiles(files, "commit", preferred, { commit: sha });
    },
    [
      beginDiffRequest,
      diffRequestCurrent,
      fetchDiffCommits,
      fetchDiffFiles,
      showDiffForFiles,
      setState,
    ],
  );

  // The workspace effect re-runs an interrupted diff load through these
  // without taking them as dependencies (that would re-run the whole restore).
  const resumeDiffRef = useRef({ openDiff, loadBranch, loadCommit });
  resumeDiffRef.current = { openDiff, loadBranch, loadCommit };

  /**
   * Moves the open scope to another file without dropping the scope's list.
   *
   * A tab switch in Branch or Commits must keep the base or commit the person
   * is reviewing: opening the tab as a plain diff would drop the in-flight
   * list, and a commit scope with no sha would answer with an error instead of
   * the list's own empty state. When the scope's list is not on screen yet, ask
   * for it again with the tab as its preferred file.
   */
  const followDiffTab = useCallback(
    async (path: string) => {
      const current = stateRef.current;
      const listing = current.filesLoading || current.commitsLoading;
      // A review resumed after a workspace round-trip is already loading this
      // tab's file: asking for the list again would read it twice. Only the
      // resumed request itself is skipped, so a later follow to another tab
      // still takes over.
      const resumed = resumedListRef.current;
      if (
        listing &&
        resumed?.token === diffRequestRef.current &&
        resumed.path === path &&
        resumed.source === current.diffSource
      ) {
        return;
      }
      // With no list read out, `diffPath` is the newest request's file (a
      // direct open names it at once), so a tab that matches it is already
      // shown or loading. While a list is out, `diffPath` still names the file
      // from before that load, and the load will open its own preferred file:
      // a tab switch must take over, even back to the file still on screen.
      if (!listing && current.diffPath === path) return;
      // The list on screen answers for the scope only when it was read for the
      // current choice and nothing newer is still loading: `setDiffBase`,
      // `selectDiffSource` and a refresh keep the previous scope's list up
      // while the new one loads.
      const against = current.diffFiles?.against;
      // A follow keeps the base picker's list; it only re-reads one that has
      // never arrived and is not on its way.
      const branches = !current.diffBranches && !current.branchesLoading;
      if (current.diffSource === "branch") {
        // The person's choice wins; the list's resolved base fills in only
        // when no base has been named yet.
        const base = current.diffBase ?? current.diffFiles?.base ?? null;
        const listed =
          against?.kind === "base" &&
          (against.base === base || current.diffFiles?.base === base) &&
          !listing;
        if (listed) await openDiff(path, "branch", { base });
        else await loadBranch(path, { base, branches });
        return;
      }
      if (current.diffSource === "commit") {
        const base = current.diffBase;
        const commit = current.diffCommit;
        // Only `loadCommit` names a commit and then reads its files, so with
        // no list out, a commit and a commit-scope file list on screen belong
        // together; while the commit list is out, both are from before it.
        const listed = commit !== null && against?.kind === "commit" && !listing;
        if (listed) {
          await openDiff(path, "commit", { base, commit });
        } else {
          await loadCommit(path, { base, commit });
        }
        return;
      }
      await openDiff(path, current.diffSource);
    },
    [loadBranch, loadCommit, openDiff],
  );

  /** Switches the pane's scope and loads whatever that scope needs. */
  const selectDiffSource = useCallback(
    async (source: DiffSource) => {
      // The picker shows the choice the moment it is made; a list or diff that
      // arrives later without being the newest request is dropped.
      beginDiffRequest();
      setState((state) => ({
        ...state,
        diffSource: source,
        diff: null,
        diffError: null,
      }));
      const current = stateRef.current;
      // Entering the pane shows the file the person is on. The remembered
      // `diffPath` belongs to the Branch/Commits file list, and a stale one
      // must never answer for another tab.
      const preferred = activeTab(current.tabs)?.path ?? current.diffPath;
      if (source === "head" || source === "agent") {
        if (preferred) {
          await openDiff(preferred, source);
        } else {
          setState((state) => ({
            ...state,
            diffSource: source,
            diffPath: null,
            diffListPath: null,
            diff: null,
            diffLoading: false,
            diffError: null,
          }));
        }
        return;
      }
      if (source === "branch") {
        await loadBranch(preferred);
        return;
      }
      await loadCommit(preferred);
    },
    [beginDiffRequest, loadBranch, loadCommit, openDiff, setState],
  );

  /** Changes the branch the review compares against. */
  const setDiffBase = useCallback(
    async (base: string | null) => {
      // A list that is still out will open the tab it was started for, so that
      // tab is this read's file too; `diffPath` may still name the one before.
      const preferred = stateRef.current.diffListPath ?? stateRef.current.diffPath;
      const token = beginDiffRequest();
      setState((current) => ({
        ...current,
        diffBase: base,
        diffCommit: null,
        diffCommits: null,
        // Record the file this load will open, so a workspace round-trip
        // reopens it and the tab follow leaves the resumed list alone.
        diffListPath: preferred,
        // The body on screen was compared against the old base; keep it off
        // the screen while the new comparison's list loads.
        diff: null,
        diffError: null,
      }));
      const files = await fetchDiffFiles({ kind: "base", base });
      if (!diffRequestCurrent(token)) return;
      await showDiffForFiles(files, "branch", preferred, { base: files?.base ?? base });
    },
    [beginDiffRequest, diffRequestCurrent, fetchDiffFiles, showDiffForFiles, setState],
  );

  /** Opens one commit's files. */
  const setDiffCommit = useCallback(
    async (sha: string) => {
      // See `setDiffBase`: a pending list's tab is this read's file too.
      const preferred = stateRef.current.diffListPath ?? stateRef.current.diffPath;
      const token = beginDiffRequest();
      setState((current) => ({
        ...current,
        diffCommit: sha,
        diffListPath: preferred,
        diff: null,
        diffError: null,
      }));
      const files = await fetchDiffFiles({ kind: "commit", sha });
      if (!diffRequestCurrent(token)) return;
      await showDiffForFiles(files, "commit", preferred, { commit: sha });
    },
    [beginDiffRequest, diffRequestCurrent, fetchDiffFiles, showDiffForFiles, setState],
  );

  /** Re-reads the branch or commit lists on an explicit refresh. */
  const refreshDiffLists = useCallback(async () => {
    beginDiffRequest();
    const current = stateRef.current;
    // A list still out will open the tab it was started for, so Refresh reads
    // that tab again; `diffPath` may still name the file from before it.
    const preferred = current.diffListPath ?? current.diffPath;
    if (current.diffSource === "branch") {
      await loadBranch(preferred);
    } else if (current.diffSource === "commit") {
      await loadCommit(preferred);
    }
  }, [beginDiffRequest, loadBranch, loadCommit]);

  /**
   * Reads the diff on screen again in place, after its file changed on disk:
   * no skeleton, the old lines stay until the reply. It takes no request
   * token of its own, so anything the person picks meanwhile wins and a reply
   * for the choice before it is dropped. A read that fails keeps what is shown.
   */
  const refreshDiff = useCallback(async () => {
    const target = workspaceRef.current;
    const { diff, diffPath, diffFiles, diffSource } = stateRef.current;
    if (!target || !diff || !diffPath) return;
    const token = diffRequestRef.current;
    const where = { host: target.host, workspace: target.path };
    const listed = diffSource === "branch" ? diffFiles?.against : undefined;
    const [body, list] = await Promise.all([
      getClient()
        .request({ type: "fs_diff", ...where, path: diffPath, against: diff.against })
        .catch(() => null),
      listed
        ? getClient()
            .request({ type: "fs_diff_files", ...where, against: listed })
            .catch(() => null)
        : null,
    ]);
    if (!diffRequestCurrent(token)) return;
    setState((current) => ({
      ...current,
      ...(body?.type === "fs_diff" ? { diff: body.diff } : {}),
      ...(list?.type === "fs_diff_files" ? { diffFiles: list.files } : {}),
    }));
  }, [diffRequestCurrent, setState]);

  const diffShownRef = useRef(diffShown);
  diffShownRef.current = diffShown;
  const diffRefreshRef = useRef<{ timer: number | null; running: boolean }>({
    timer: null,
    running: false,
  });
  /**
   * Refreshes the open diff {@link DIFF_REFRESH_MS} from now, once for all the
   * changes until then, and one read at a time. A commit never changes, so its
   * diff is left alone; a closed pane reads its diff again when it opens.
   */
  const scheduleDiffRefresh = useCallback(() => {
    const refresh = diffRefreshRef.current;
    const wanted = () =>
      diffShownRef.current &&
      stateRef.current.diffPath !== null &&
      stateRef.current.diffSource !== "commit";
    if (refresh.timer !== null || !wanted()) return;
    refresh.timer = window.setTimeout(() => {
      refresh.timer = null;
      if (!wanted()) return;
      const { diffLoading, filesLoading } = stateRef.current;
      // A read already out may have started before the change: go after it.
      if (refresh.running || diffLoading || filesLoading) {
        scheduleDiffRefresh();
        return;
      }
      refresh.running = true;
      void refreshDiff().finally(() => {
        refresh.running = false;
      });
    }, DIFF_REFRESH_MS);
  }, [refreshDiff]);
  // Another workspace's changes, or none after the pane closed, are not this
  // diff's.
  // biome-ignore lint/correctness/useExhaustiveDependencies: the workspace is the trigger.
  useEffect(
    () => () => {
      const refresh = diffRefreshRef.current;
      if (refresh.timer !== null) window.clearTimeout(refresh.timer);
      refresh.timer = null;
    },
    [workspace?.host, workspace?.path],
  );

  // -------------------------------------------------------------------
  // Search
  // -------------------------------------------------------------------

  /** Stops the running search on the daemon, if any, and any search whose
   * start is still in flight (ADR-209). */
  const cancelSearch = useCallback(() => {
    searchGenerationRef.current += 1;
    const running = searchIdRef.current;
    if (!running) return;
    searchIdRef.current = null;
    void getClient()
      .request({ type: "fs_search_cancel", search_id: running })
      .catch(() => undefined);
  }, []);

  /** Stops the search because nobody looks at it any more (its panel closed);
   * the results found so far stay. */
  const stopSearch = useCallback(() => {
    cancelSearch();
    setState((current) =>
      current.search.running
        ? { ...current, search: { ...current.search, running: false } }
        : current,
    );
  }, [cancelSearch, setState]);

  const runSearch = useCallback(
    async (input: {
      query: string;
      regex: boolean;
      caseSensitive: boolean;
      glob: string | null;
    }) => {
      const target = workspaceRef.current;
      if (!target) return;
      // A new search replaces the running one: stop its walk (ADR-209).
      cancelSearch();
      const generation = searchGenerationRef.current;
      if (input.query.trim().length === 0) {
        setState((current) => ({
          ...current,
          // The cancelled search's own `done` is dropped now, so clear its
          // spinner here.
          search: { ...current.search, ...input, results: [], running: false, searchId: null },
        }));
        return;
      }
      searchIdRef.current = null;
      setState((current) => ({
        ...current,
        search: {
          ...current.search,
          ...input,
          running: true,
          results: [],
          truncated: false,
          error: null,
          searchId: null,
        },
      }));
      try {
        const response = await getClient().request({
          type: "fs_search",
          host: target.host,
          workspace: target.path,
          query: input.query,
          regex: input.regex,
          case_sensitive: input.caseSensitive,
          glob: input.glob,
          max_results: 500,
        });
        if (response.type !== "fs_search_started") return;
        if (generation !== searchGenerationRef.current) {
          // Replaced or stopped while its start was in flight: stop its walk
          // now that its id is known.
          void getClient()
            .request({ type: "fs_search_cancel", search_id: response.search_id })
            .catch(() => undefined);
          return;
        }
        searchIdRef.current = response.search_id;
        setState((current) => ({
          ...current,
          search: { ...current.search, searchId: response.search_id },
        }));
      } catch (error) {
        if (generation !== searchGenerationRef.current) return;
        searchIdRef.current = null;
        setState((current) => ({
          ...current,
          search: { ...current.search, running: false, error: toProtoError(error) },
        }));
      }
    },
    [setState, cancelSearch],
  );

  const setSearchQuery = useCallback(
    (query: string) => {
      setState((current) => ({ ...current, search: { ...current.search, query } }));
    },
    [setState],
  );

  const setSearchOption = useCallback(
    (patchValue: Partial<Pick<SearchState, "regex" | "caseSensitive" | "glob">>) => {
      setState((current) => ({
        ...current,
        search: { ...current.search, ...patchValue },
      }));
    },
    [setState],
  );

  // -------------------------------------------------------------------
  // Workspace lifecycle
  // -------------------------------------------------------------------

  const workspacePath = workspace?.path ?? null;
  const workspaceHost = workspace?.host ?? null;
  const workspaceKey =
    workspacePath && workspaceHost ? projectKey(workspaceHost, workspacePath) : null;
  useEffect(() => {
    if (!workspacePath || !workspaceHost || !workspaceKey) return;
    autoOpenedRef.current = null;
    loadedKeyRef.current = workspaceKey;
    // A reply addressed to the previous workspace must never paint this one:
    // bump both generations so every request still in flight is dropped.
    diffRequestRef.current += 1;
    branchesRequestRef.current += 1;
    resumedListRef.current = null;
    // Nothing is in flight for the state being restored, so a cached spinner
    // is the leftover of a read that has already been dropped.
    const idle: Partial<IdeState> = {
      diffLoading: false,
      diffError: null,
      filesLoading: false,
      filesError: null,
      commitsLoading: false,
      commitsError: null,
      branchesLoading: false,
      branchesError: null,
      diffListPath: null,
    };
    const cached = IDE_CACHE.get(workspaceKey);
    if (cached) {
      // A diff, file list or commit list that was still loading when the
      // workspace changed was dropped above. What the cache holds for it
      // belongs to the previous request (`openDiff` keeps the last body until
      // its reply lands), so never show it under the newer choice: clear it and
      // ask again for exactly what was being loaded.
      const interrupted = cached.diffLoading || cached.filesLoading || cached.commitsLoading;
      const stale: Partial<IdeState> = interrupted
        ? {
            diff: null,
            ...(cached.filesLoading ? { diffFiles: null } : {}),
            ...(cached.commitsLoading ? { diffCommits: null } : {}),
          }
        : {};
      // A project keeps its tabs. Do not auto-open over them; just refresh the
      // root listing so new or deleted files still show up.
      applyState({
        ...cached,
        ...idle,
        ...stale,
        // A search still running when the workspace was left was cancelled
        // then, and its `done` will never land here.
        search: { ...cached.search, running: false, searchId: null },
        workspaceKey,
        restoredTabs: cached.tabs.tabs.length,
        treeLoading: cached.listings[""] === undefined,
        treeError: null,
      });
      if (cached.listings[""] === undefined) void loadListing("");
      // A workspace left long enough ago kept only its tabs: their files are
      // read again, in place, without changing which one is in front.
      for (const tab of cached.tabs.tabs) {
        if (tab.loading && !tab.error) void readInto(tab.path, null, false);
      }
      if (interrupted) {
        const resume = resumeDiffRef.current;
        // A list that was still out resumes the file it was started for. Its
        // reply never landed, so `diffPath` may still name the file from
        // before that read (or nothing); the load's own preferred file is what
        // it was about to open.
        const listPath = cached.diffListPath ?? cached.diffPath;
        // The restore has not rendered yet, so hand the cached choices over
        // explicitly instead of letting the loaders read `stateRef`.
        if (cached.diffSource === "branch") {
          void resume.loadBranch(listPath, { base: cached.diffBase });
          // The resumed load opens this file; the pane's follow effect must not
          // read the same list again for the tab it is going to show.
          resumedListRef.current = {
            token: diffRequestRef.current,
            path: listPath,
            source: "branch",
          };
        } else if (cached.diffSource === "commit") {
          void resume.loadCommit(listPath, {
            base: cached.diffBase,
            commit: cached.diffCommit,
          });
          resumedListRef.current = {
            token: diffRequestRef.current,
            path: listPath,
            source: "commit",
          };
        } else if (cached.diffPath) {
          void resume.openDiff(cached.diffPath, cached.diffSource, {
            base: cached.diffBase,
            commit: cached.diffCommit,
          });
        }
      }
    } else {
      applyState({ ...initialState(), ...idle, workspaceKey });
      void loadListing("");
    }
    const release = retainWorkspaceWatch(workspaceHost, workspacePath);
    return release;
  }, [workspaceKey, workspacePath, workspaceHost, loadListing, readInto]);

  useEffect(() => {
    if (!workspace?.threadId || !workspace.turnId) {
      setState((current) => ({
        ...current,
        agentChanges: null,
        agentLoading: false,
        agentError: null,
      }));
      return;
    }
    let cancelled = false;
    setState((current) => ({ ...current, agentLoading: true, agentError: null }));
    getClient()
      .request({
        type: "fs_turn_changes",
        host: workspace.host,
        workspace: workspace.path,
        thread_id: workspace.threadId,
        turn_id: workspace.turnId,
      })
      .then((response) => {
        if (cancelled || response.type !== "fs_turn_changes") return;
        setState((current) => ({
          ...current,
          agentChanges: response.changes,
          agentLoading: false,
        }));
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        setState((current) => ({
          ...current,
          agentChanges: null,
          agentLoading: false,
          agentError: toProtoError(error),
        }));
      });
    return () => {
      cancelled = true;
    };
  }, [workspace?.path, workspace?.host, workspace?.threadId, workspace?.turnId, setState]);

  // Auto-open the first plausible code file the first time a project is
  // opened. A project with remembered tabs is left exactly as it was.
  // Candidate reads are probes: a miss does not leave an error tab behind.
  useEffect(() => {
    if (!workspace || !workspaceKey) return;
    const root = state.listings[""];
    if (!root || state.workspaceKey !== workspaceKey) return;
    if (state.restoredTabs > 0) return;
    if (autoOpenedRef.current === workspaceKey) return;
    autoOpenedRef.current = workspaceKey;
    // A file asked for by name (a file reference, ADR-128) is already open.
    if (state.tabs.tabs.length > 0) return;
    const topLevel = new Set(root.entries.map((entry) => entry.name));
    const candidates = [
      ...PREFERRED_FILES.filter((path) => topLevel.has(path.split("/")[0] ?? "")),
      ...root.entries
        .filter((entry) => entry.kind === "file" && isCodePath(entry.path))
        .map((entry) => entry.path),
      ...root.entries.filter((entry) => entry.kind === "file").map((entry) => entry.path),
    ];
    const target = workspace;
    void (async () => {
      for (const path of new Set(candidates)) {
        try {
          const response = await getClient().request({
            type: "fs_read",
            host: target.host,
            workspace: target.path,
            path,
            bytes_base64: false,
          });
          if (response.type !== "fs_file") continue;
          if (response.file.content === null && !response.file.binary && !response.file.truncated) {
            continue;
          }
          // Another workspace is open by now; this one opens a file on return.
          if (loadedKeyRef.current !== workspaceKey) return;
          const loaded = fromDisk(response.file);
          setState((current) => ({
            ...current,
            tabs: updateTab(openTab(current.tabs, path), path, loaded),
          }));
          return;
        } catch {
          // Try the next candidate.
        }
      }
    })();
  }, [
    workspace,
    workspaceKey,
    state.listings,
    state.workspaceKey,
    state.restoredTabs,
    state.tabs.tabs.length,
    setState,
  ]);

  // Events: streamed search batches and external file changes.
  const watchedPath = workspace?.path ?? null;
  useEffect(() => {
    if (!watchedPath) return;
    const off = getClient().onEvent((envelope) => {
      const event = envelope.event;
      if (event.type === "fs_search_batch") {
        if (!searchIdRef.current || event.search_id !== searchIdRef.current) return;
        setState((current) => ({
          ...current,
          search: {
            ...current.search,
            results: [...current.search.results, ...event.results],
            running: !event.done,
            truncated: current.search.truncated || event.truncated,
          },
        }));
        return;
      }
      const seen = workspaceChanges(event, watchedPath);
      if (!seen) return;
      const onChange = (path: string, change: FsChangeKind | null) => {
        const tab = stateRef.current.tabs.tabs.find((entry) => entry.path === path);
        if (!tab) return;
        // Looked at once the save that is out ended: the change may be the
        // save itself, or somebody else's after it.
        if (noteChange(fileKey(loadedKeyRef.current ?? "", path))) return;
        if (isDirty(tab) && !tab.unsettled) {
          // A rescan does not know whether this file changed; its save still
          // checks the etag, so nothing is overwritten unseen.
          if (change === null) return;
          setState((current) => ({
            ...current,
            external: {
              ...current.external,
              [path]: change === "deleted" ? "deleted" : "modified",
            },
          }));
          return;
        }
        // In place: an agent's edit never changes which tab is in front.
        void readInto(path, null, false, true);
      };
      for (const { path, change } of seen.changes) onChange(path, change);
      // Changes were lost in a burst: re-read every open file not already
      // re-read above (ADR-209).
      if (seen.rescan) {
        const named = new Set(seen.changes.map((change) => change.path));
        for (const tab of stateRef.current.tabs.tabs) {
          if (!named.has(tab.path)) onChange(tab.path, null);
        }
      }
      const shown = stateRef.current;
      const compared = [shown.diffPath, shown.diff?.old_path];
      if (seen.rescan || seen.changes.some(({ path }) => compared.includes(path))) {
        scheduleDiffRefresh();
      }
    });
    return off;
  }, [watchedPath, readInto, scheduleDiffRefresh, setState]);

  // The watcher leaves `.git` out, so a commit, which empties an Uncommitted
  // diff, shows only as thread activity.
  const activity = workspace?.activity ?? null;
  useEffect(() => {
    if (activity === null || stateRef.current.diffSource !== "head") return;
    const timer = window.setTimeout(scheduleDiffRefresh, ACTIVITY_SETTLE_MS);
    return () => window.clearTimeout(timer);
  }, [activity, scheduleDiffRefresh]);

  // Leaving the workspace, or closing the IDE, stops its search.
  useEffect(() => {
    if (!watchedPath) return;
    return cancelSearch;
  }, [watchedPath, cancelSearch]);

  return {
    state,
    /** The current workspace's state is in place: a file opened now stays open. */
    ready: workspaceKey !== null && state.workspaceKey === workspaceKey,
    request,
    active: activeTab(state.tabs),
    loadListing,
    openFile,
    activateTab,
    setTabContent,
    saveTab,
    saveAndCloseTab,
    revertTo,
    resolveConflictKeepMine,
    resolveConflictTakeTheirs,
    requestClose,
    confirmClose,
    moveTab,
    toggleDirectory,
    openDiff,
    rereadDiff,
    followDiffTab,
    selectDiffSource,
    setDiffBase,
    setDiffCommit,
    refreshDiffLists,
    fetchBranches,
    runSearch,
    stopSearch,
    setSearchQuery,
    setSearchOption,
    patch,
    reload: readInto,
  };
}

export type IdeSession = ReturnType<typeof useIdeSession>;

export { gitBadge } from "./gitBadge";

export function isDirtyTab(tab: IdeTab | null): boolean {
  return tab ? isDirty(tab) : false;
}
