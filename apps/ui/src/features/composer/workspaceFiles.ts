/**
 * The files the `@` picker and the Files filter choose from.
 *
 * The daemon finds files by name (`fs_find_files`, ADR-256). Its answers are
 * gathered here and the caller ranks them again for the text on screen, so an
 * answer that arrives late can add files but never a row for older text.
 *
 * A daemon that cannot is read folder by folder: a bounded, breadth-first walk
 * of `fs_list` from the workspace root. The daemon has already applied
 * `.gitignore` filtering to every listing; the walk additionally skips
 * dependency, build and metadata directories so a picker never turns into a
 * full repository scan. Results are cached per host and workspace for a
 * minute, and concurrent opens share one walk.
 */
import { createContext, useContext, useEffect, useRef, useState } from "react";
import type { FsListing, HostId } from "@/gen";
import { setBounded } from "@/lib/boundedMap";
import { fuzzyScore } from "@/lib/composerMenu";
import { i18n } from "@/lib/i18n";
import { getClient } from "@/lib/store/appStore";
import { dropWithOwner, frontOwner, isRetired, ownedKey } from "@/lib/store/pageOwner";

export type WorkspaceTarget = { host: HostId; workspace: string };

export type WorkspaceFileLister = (input: WorkspaceTarget & { path: string }) => Promise<FsListing>;

type Lister = WorkspaceFileLister;

/** Supply the listings the `@` picker reads; the app uses the daemon. */
export const WorkspaceFilesContext = createContext<WorkspaceFileLister | null>(null);

/** Directories a file picker should never descend into. */
const IGNORED_DIRECTORIES = new Set([
  ".git",
  ".hg",
  ".svn",
  ".next",
  ".nuxt",
  ".output",
  ".turbo",
  ".cache",
  ".venv",
  "venv",
  "__pycache__",
  ".idea",
  ".gradle",
  "build",
  "coverage",
  "dist",
  "node_modules",
  "target",
  "vendor",
]);

export const MAX_INDEXED_FILES = 3_000;
const MAX_DIRECTORIES = 250;
const MAX_DEPTH = 8;
const CONCURRENCY = 6;
const CACHE_TTL_MS = 60_000;

async function listFromDaemon(input: WorkspaceTarget & { path: string }): Promise<FsListing> {
  const response = await getClient().request({
    type: "fs_list",
    host: input.host,
    workspace: input.workspace,
    path: input.path,
  });
  if (response.type !== "fs_listing") {
    throw new Error(i18n.t("composer:menu.errors.unexpected"));
  }
  return response.listing;
}

/** Walk one workspace, pruned and capped. A failed subdirectory leaves the index incomplete. */
export type WorkspaceIndex = {
  files: string[];
  /** True when an entry or directory was actually skipped: the list is a prefix. */
  truncated: boolean;
};

export async function walkWorkspace(
  target: WorkspaceTarget,
  lister: Lister = listFromDaemon,
): Promise<WorkspaceIndex> {
  const files: string[] = [];
  const queue: Array<{ path: string; depth: number }> = [{ path: "", depth: 0 }];
  // Every listing the walk attempts spends the directory budget, whether it
  // answers or fails: a workspace full of unreadable folders must not turn
  // into an unbounded number of requests.
  let attempted = 0;
  let truncated = false;

  while (queue.length > 0 && attempted < MAX_DIRECTORIES && files.length < MAX_INDEXED_FILES) {
    // Never start more listings than the budget still allows.
    const remaining = MAX_DIRECTORIES - attempted;
    const batch = queue.splice(0, Math.min(CONCURRENCY, remaining));
    attempted += batch.length;
    const listings = await Promise.allSettled(
      batch.map((directory) => lister({ ...target, path: directory.path })),
    );

    for (let index = 0; index < listings.length; index += 1) {
      const result = listings[index];
      const directory = batch[index];
      if (result?.status !== "fulfilled") {
        // A directory that could not be read is not an empty directory: the
        // index is incomplete, and with no root there is no index at all, so
        // the picker can show its error instead of claiming the workspace is
        // empty.
        if (directory?.path === "") {
          throw result?.reason instanceof Error
            ? result.reason
            : new Error(i18n.t("composer:menu.errors.unreadable"));
        }
        truncated = true;
        continue;
      }
      const depth = directory?.depth ?? 0;
      if (result.value.truncated) truncated = true;
      for (const entry of result.value.entries) {
        if (entry.kind === "directory") {
          // Check the ignore list first: a `node_modules` that happens to sit
          // at the depth cap was never going to be read, so it is not an
          // omitted part of the index and must not mark the walk truncated.
          if (IGNORED_DIRECTORIES.has(entry.name)) continue;
          if (depth + 1 > MAX_DEPTH) {
            truncated = true;
            continue;
          }
          queue.push({ path: entry.path, depth: depth + 1 });
          continue;
        }
        // Symlinks are left out: following them can leave the workspace or
        // loop, and the daemon reports them without resolving the target.
        if (entry.kind !== "file") continue;
        if (files.length >= MAX_INDEXED_FILES) {
          // A file the index cannot hold is exactly what the note is for.
          // Finishing the batch without it (and without touching the rest)
          // keeps a workspace of exactly the cap complete.
          truncated = true;
          continue;
        }
        files.push(entry.path);
      }
    }
  }

  // Directories still queued were never read, so the index is a prefix. A walk
  // that ends with an empty queue and exactly the cap in hand dropped nothing.
  if (queue.length > 0) truncated = true;

  return { files, truncated };
}

type CacheEntry = {
  index: WorkspaceIndex;
  at: number;
  pending: Promise<WorkspaceIndex> | null;
};

const cache = new Map<string, CacheEntry>();
dropWithOwner(cache);

/** Workspaces whose file index is kept; the least recently indexed goes first. */
export const WORKSPACE_INDEXES_MAX = 8;

/** By computer too: two can have the same host name, and the same folder on it. */
function cacheKey(target: WorkspaceTarget): string {
  return ownedKey(frontOwner(), target.host, target.workspace);
}

/** Files already indexed for this workspace, for a flash-free first render. */
export function readWorkspaceFilesCache(target: WorkspaceTarget): WorkspaceIndex | null {
  const hit = cache.get(cacheKey(target));
  if (!hit) return null;
  if (hit.pending) return hit.index.files.length ? hit.index : null;
  return hit.index;
}

/** Index one workspace, reusing a fresh cache or an in-flight walk. */
export async function loadWorkspaceFiles(
  target: WorkspaceTarget,
  lister: Lister = listFromDaemon,
): Promise<WorkspaceIndex> {
  const key = cacheKey(target);
  const hit = cache.get(key);
  if (hit?.pending) return hit.pending;
  if (hit && Date.now() - hit.at < CACHE_TTL_MS) return hit.index;

  const pending = walkWorkspace(target, lister);
  setBounded(
    cache,
    key,
    { index: hit?.index ?? { files: [], truncated: false }, at: hit?.at ?? 0, pending },
    WORKSPACE_INDEXES_MAX,
  );
  try {
    const index = await pending;
    // Another computer came to the front meanwhile: the walk may have gone on there.
    if (cacheKey(target) !== key) cache.delete(key);
    else setBounded(cache, key, { index, at: Date.now(), pending: null }, WORKSPACE_INDEXES_MAX);
    return index;
  } catch (error) {
    cache.delete(key);
    throw error;
  }
}

/** Workspaces indexed; for tests. */
export function workspaceIndexCount(): number {
  return cache.size;
}

/** Clears every indexed workspace; tests use this to start clean. */
export function clearWorkspaceFilesCache(): void {
  cache.clear();
  lastFound.clear();
}

export type WorkspaceFilesState = {
  files: string[];
  /** The index hit a cap, so a sparse result may just be outside it. */
  truncated: boolean;
  loading: boolean;
  error: string | null;
};

const EMPTY: WorkspaceFilesState = { files: [], truncated: false, loading: false, error: null };

/** How long typing rests before the daemon is asked. */
const FIND_DEBOUNCE_MS = 60;

/** How long to wait before asking again of a daemon that is still scanning. */
export function scanPause(answers: number): number {
  return Math.min(150 * 2 ** Math.max(0, answers - 1), 3_000);
}

/** Matches asked for at once. */
export const FIND_LIMIT = 100;

/** Files gathered for one workspace; the ones found longest ago go first. */
const MAX_FOUND = 2_000;

/** What was found last, for a flash-free first render. */
const lastFound = new Map<string, string[]>();
dropWithOwner(lastFound);

type Found = {
  /** The workspace this was found in. */
  key: string;
  files: string[];
  /** The text the newest answer was for; null before the first one. */
  answered: string | null;
  /** A text whose every match is in `files`, so a longer one needs no asking. */
  complete: string | null;
  truncated: boolean;
  error: string | null;
  /** The `revision` of the workspace the newest answer was asked at. */
  revision: number;
  /** Answers in a row that said the daemon is still scanning (ADR-314). */
  scans: number;
};

function foundIn(key: string): Found {
  return {
    key,
    files: lastFound.get(key) ?? [],
    answered: null,
    complete: null,
    truncated: false,
    error: null,
    revision: 0,
    scans: 0,
  };
}

/**
 * The newest answer first, then what was found before. A file that matches the
 * text and is missing from a whole answer is gone from the workspace.
 */
function gather(
  known: readonly string[],
  needle: string,
  answer: { paths: string[]; truncated: boolean },
): string[] {
  const listed = new Set(answer.paths);
  const rest = known.filter(
    (path) => !listed.has(path) && (answer.truncated || fuzzyScore(needle, path) === null),
  );
  return [...answer.paths, ...rest].slice(0, MAX_FOUND);
}

/** Whether the daemon in front finds files by name (ADR-256). */
export function daemonFindsFiles(): boolean {
  return getClient().fsFindFiles === true;
}

/**
 * Files whose path may match `query`, asked of the daemon as the person types.
 * The list also holds matches of earlier texts: rank it for the one on screen.
 * `truncated` says that more files match than were sent.
 *
 * A new `revision` says that files were made or deleted: the same text is asked
 * for again, and what is on screen stays until the answer comes. So is one the
 * daemon answered from a scan that still ran, with growing pauses.
 */
export function useFoundFiles(
  target: WorkspaceTarget,
  enabled: boolean,
  query: string,
  revision = 0,
): WorkspaceFilesState {
  const { host, workspace } = target;
  const key = cacheKey(target);
  const needle = query.trim().toLowerCase();
  const [state, setState] = useState<Found>(() => foundIn(key));
  const found = state.key === key ? state : foundIn(key);
  const latest = useRef({ key, needle });
  latest.current = { key, needle };

  const local = found.complete !== null && needle.startsWith(found.complete);
  const settled = local || found.answered === needle;
  const scanning = settled && !local && found.scans > 0;
  const current = settled && !scanning && found.revision === revision;
  const pause = scanning && found.revision === revision ? scanPause(found.scans) : null;
  const first = found.answered === null;
  // Asked again after each such answer, also once the pause stops growing.
  const { scans } = found;
  /** Questions are numbered: an answer overtaken by a later one says nothing new. */
  const asks = useRef({ sent: 0, answered: 0 });

  // biome-ignore lint/correctness/useExhaustiveDependencies: `scans` asks again after each answer of a scan
  useEffect(() => {
    if (!enabled) {
      // The files may change while nobody looks: ask again next time.
      setState((current) =>
        current.answered === null
          ? current
          : { ...current, answered: null, complete: null, scans: 0 },
      );
      return;
    }
    if (current) return;
    // An answer for text typed over since still brings files, so only the wait
    // before asking is cancelled; what it says of the text itself is dropped.
    const answer = (ask: number, change: (current: Found, newest: boolean) => Found) => {
      if (latest.current.key !== key) return;
      const newest = latest.current.needle === needle && ask > asks.current.answered;
      if (newest) asks.current.answered = ask;
      setState((current) => {
        const before = current.key === key ? current : foundIn(key);
        // An older workspace's answer never undoes a newer one's.
        return before.revision > revision ? before : change(before, newest);
      });
    };
    const ask = async () => {
      asks.current.sent += 1;
      const mine = asks.current.sent;
      try {
        const client = getClient();
        const response = await client.request({
          type: "fs_find_files",
          host,
          workspace,
          query: needle,
          limit: FIND_LIMIT,
          ...(client.searchDetails ? { progressive: true } : {}),
        });
        if (response.type !== "fs_files") {
          throw new Error(i18n.t("composer:menu.errors.unexpected"));
        }
        // Part of the list: a file that is not in it may still turn up.
        const more = response.truncated || response.scanning === true;
        answer(mine, (current, newest) => {
          const files = gather(current.files, needle, { paths: response.paths, truncated: more });
          if (!isRetired(key)) setBounded(lastFound, key, files, WORKSPACE_INDEXES_MAX);
          if (!newest) return { ...current, files };
          return {
            key,
            files,
            answered: needle,
            complete: more ? null : needle,
            truncated: response.truncated,
            error: null,
            revision,
            scans: !response.scanning ? 0 : current.answered === needle ? current.scans + 1 : 1,
          };
        });
      } catch (cause) {
        const error =
          cause instanceof Error ? cause.message : i18n.t("composer:menu.errors.unreadable");
        answer(mine, (current, newest) =>
          newest
            ? {
                ...current,
                answered: needle,
                complete: null,
                truncated: false,
                error,
                revision,
                scans: 0,
              }
            : current,
        );
      }
    };
    const timer = setTimeout(() => void ask(), pause ?? (first ? 0 : FIND_DEBOUNCE_MS));
    return () => clearTimeout(timer);
  }, [enabled, host, workspace, key, needle, current, first, revision, pause, scans]);

  return {
    files: found.files,
    truncated: settled && !local && found.truncated,
    loading: enabled && (!settled || scanning),
    error: settled && !local ? found.error : null,
  };
}

/**
 * The files the open picker ranks for `query`. They load only while the menu
 * asks for them and stay on screen while newer ones are on their way.
 */
export function useWorkspaceFiles(
  target: WorkspaceTarget,
  enabled: boolean,
  query = "",
): WorkspaceFilesState {
  const injected = useContext(WorkspaceFilesContext);
  const finds = !injected && daemonFindsFiles();
  const walked = useWalkedFiles(target, enabled && !finds, injected);
  const found = useFoundFiles(target, enabled && finds, query);
  // More matches than the menu lists is what typing on is for; the note is
  // about files the index never looked at.
  return finds ? { ...found, truncated: false } : walked;
}

/** The folder-by-folder index, for a daemon that does not find files itself. */
function useWalkedFiles(
  target: WorkspaceTarget,
  enabled: boolean,
  injected: WorkspaceFileLister | null,
): WorkspaceFilesState {
  const { host, workspace } = target;
  const targetKey = cacheKey(target);
  // The state remembers which workspace produced it. A render for a different
  // target shows an empty list before the effect can run, instead of one frame
  // of another workspace's files.
  const [state, setState] = useState<{ key: string; value: WorkspaceFilesState }>({
    key: targetKey,
    value: EMPTY,
  });

  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;
    const active = { host, workspace };
    const cached = readWorkspaceFilesCache(active);
    setState({
      key: targetKey,
      value: {
        files: cached?.files ?? [],
        truncated: cached?.truncated ?? false,
        loading: true,
        error: null,
      },
    });
    loadWorkspaceFiles(active, injected ?? listFromDaemon)
      .then((index) => {
        if (cancelled) return;
        setState({
          key: targetKey,
          value: {
            files: index.files,
            truncated: index.truncated,
            loading: false,
            error: null,
          },
        });
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        setState({
          key: targetKey,
          value: {
            files: [],
            truncated: false,
            loading: false,
            error:
              error instanceof Error ? error.message : i18n.t("composer:menu.errors.unreadable"),
          },
        });
      });
    return () => {
      cancelled = true;
    };
  }, [host, workspace, targetKey, enabled, injected]);

  // A render for another target has no index yet. While the picker is open it
  // must read as loading, not as an empty workspace, until the effect's walk
  // lands: otherwise the first frame says "No files in …" for a folder that
  // simply has not been read.
  if (state.key !== targetKey) return { ...EMPTY, loading: enabled };
  return state.value;
}
