import { Tree, TreeGroup, TreeItem, TreeItemIndicator, TreeItemLabel } from "@ui-sdk/react/tree";
import {
  ChevronRightIcon,
  CopyIcon,
  DownloadIcon,
  EyeIcon,
  FileCodeIcon,
  FileIcon,
  FolderIcon,
  FolderOpenIcon,
  MoreHorizontalIcon,
  RefreshCwIcon,
  SearchIcon,
  XIcon,
} from "lucide-react";
import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ShortcutCaps } from "@/components/ui/kbd";
import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from "@/components/ui/menu";
import { LoadingState } from "@/components/ui/skeleton";
import { Tip } from "@/components/ui/tooltip";

import { daemonFindsFiles, FIND_LIMIT, useFoundFiles } from "@/features/composer/workspaceFiles";
import { gitBadge } from "@/features/ide/gitBadge";
import {
  absolutePath,
  copyPath,
  downloadWorkspaceFile,
  isMarkdownPath,
} from "@/features/preview/fileActions";
import { isHtmlPath } from "@/features/preview/htmlPreview";
import type { FileEntry, FsListing, FsTurnChanges, GitFileStatus, HostId, ProtoError } from "@/gen";
import { useKeptScroll } from "@/hooks/use-kept-scroll";
import { useLatest } from "@/hooks/use-latest";
import { toProtoError } from "@/lib/client/errors";
import { workspaceChanges } from "@/lib/client/fsChanges";
import { retainWorkspaceWatch } from "@/lib/client/fsWatch";
import { useWorkspaceUpdates } from "@/lib/client/useWorkspaceUpdates";
import { nextListingId } from "@/lib/client/workspaceUpdates";
import { keepPlaces, rankFilePaths, splitPath } from "@/lib/composerMenu";
import { formatNumber } from "@/lib/i18n";
import { fold } from "@/lib/palette";
import {
  frontMachine,
  getClient,
  onAppEvent,
  onConnectionReady,
  openInIde,
  pushToast,
  useApp,
} from "@/lib/store/appStore";
import { dropWithOwner, isRetired, ownedKey, pageOwner } from "@/lib/store/pageOwner";
import { cn } from "@/lib/utils";

type Row = { entry: FileEntry; depth: number };

function flatten(listings: Record<string, FsListing>, expanded: Record<string, true>): Row[] {
  const rows: Row[] = [];
  const visit = (directory: string, depth: number) => {
    const listing = listings[directory];
    if (!listing) return;
    for (const entry of listing.entries) {
      rows.push({ entry, depth });
      if (entry.kind === "directory" && expanded[entry.path]) visit(entry.path, depth + 1);
    }
  };
  visit("", 0);
  return rows;
}

/** A row for a file found by name, whose folder may never have been listed. */
function fileEntry(path: string): FileEntry {
  return {
    name: splitPath(path).name,
    path,
    kind: "file",
    size_bytes: 0,
    modified_at: null,
    git_status: null,
  };
}

/** Folder reads after files changed start at least this far apart. */
export const TREE_REFRESH_MS = 300;
/** With a filter typed, matches are looked for again at most this often. */
export const FIND_REFRESH_MS = 1_000;
/**
 * How long a folder read again keeps the badges it had while the new ones are
 * on their way. A folder without changes sends none, so they cannot be waited
 * for; it is as long as the daemon used to hold a listing for them. It counts
 * from the first reading that nothing confirmed, however many follow.
 */
export const BADGES_LATE_MS = 3_000;
/** Folders read at once. */
const TREE_READS = 3;
/** Workspaces whose tree is kept; the one used longest ago goes first. */
const TREES_MAX = 6;

/** A workspace's tree as it was last shown: its folders' rows and which are open. */
type KeptTree = {
  listings: Record<string, FsListing>;
  expanded: Record<string, true>;
  rootOpen: boolean;
  /**
   * By folder, when the badges it kept go unless something confirms them. The
   * time belongs to the badges: whoever comes back does not start it again.
   */
  until: Map<string, number>;
};

/**
 * The panel unmounts a tab that is not open, so the tree waits here for the
 * next visit. It is shown at once and read again behind, since nobody watched
 * the folder in between. It goes with the computer it is of (`pageOwner.ts`).
 */
const keptTrees = new Map<string, KeptTree>();
dropWithOwner(keptTrees);

function keepTree(key: string, tree: KeptTree): void {
  if (isRetired(key)) return;
  keptTrees.delete(key);
  keptTrees.set(key, tree);
  const oldest = keptTrees.keys().next().value;
  if (keptTrees.size > TREES_MAX && oldest !== undefined) keptTrees.delete(oldest);
}

/** Forgets every kept tree; tests share this module. */
export function forgetKeptTrees(): void {
  keptTrees.clear();
}

function sameListing(a: FsListing | undefined, b: FsListing): boolean {
  return (
    a !== undefined &&
    a.truncated === b.truncated &&
    a.entries.length === b.entries.length &&
    a.entries.every((entry, index) => {
      const other = b.entries[index];
      // Size and time are not drawn, so a file that only grew is the same row.
      return (
        other !== undefined &&
        entry.path === other.path &&
        entry.kind === other.kind &&
        entry.git_status === other.git_status
      );
    })
  );
}

type Badges = [path: string, status: GitFileStatus][];

/** The listing with exactly these badges; the same one when it has them. */
function withBadges(listing: FsListing, badges: Badges): FsListing {
  const status = new Map(badges);
  const entries = listing.entries.map((entry) => {
    const next = status.get(entry.path) ?? null;
    return entry.git_status === next ? entry : { ...entry, git_status: next };
  });
  return entries.every((entry, index) => entry === listing.entries[index])
    ? listing
    : { ...listing, entries };
}

const badgesOf = (listing: FsListing | undefined): Badges =>
  (listing?.entries ?? []).flatMap((entry) =>
    entry.git_status ? [[entry.path, entry.git_status] as Badges[number]] : [],
  );

/** One folder's latest listing whose badges come after it. */
type Awaited = {
  id: string;
  /** Badges that were faster than their listing. */
  early: Badges | null;
  landed: boolean;
};

function parentOf(path: string): string {
  return splitPath(path).directory.replace(/\/$/, "");
}

/**
 * The read folder whose rows a change at `path` can alter, or null for none:
 * its parent, or for something inside a folder that is new here, the nearest
 * one above. Inside a listed folder nobody opened, there is nothing to alter.
 * A folder being read (`asked`) counts as read: its answer may be older.
 */
function folderChanged(
  path: string,
  listings: Record<string, FsListing>,
  asked: ReadonlySet<string>,
): string | null {
  let child = path;
  let folder = parentOf(path);
  while (folder !== "" && !listings[folder] && !asked.has(folder)) {
    child = folder;
    folder = parentOf(folder);
  }
  if (asked.has(folder)) return folder;
  const listing = listings[folder];
  if (!listing) return null;
  const known = child !== path && listing.entries.some((entry) => entry.path === child);
  return known ? null : folder;
}

const CODE_EXTENSIONS = ["ts", "tsx", "js", "jsx", "rs", "py", "go", "css", "html", "json", "toml"];
const ROOT = ".";

function FileGlyph({ entry }: { entry: FileEntry }) {
  if (entry.kind === "directory") return <FolderGlyph />;
  const extension = entry.name.split(".").at(-1)?.toLowerCase();
  const Icon = extension && CODE_EXTENSIONS.includes(extension) ? FileCodeIcon : FileIcon;
  return <Icon className="size-3.5 shrink-0 text-fg-3" strokeWidth={1.5} aria-hidden />;
}

function FolderGlyph() {
  return (
    <>
      <FolderIcon
        className="size-3.5 shrink-0 text-fg-3 group-data-expanded/row:hidden"
        strokeWidth={1.5}
        aria-hidden
      />
      <FolderOpenIcon
        className="hidden size-3.5 shrink-0 text-fg-3 group-data-expanded/row:block"
        strokeWidth={1.5}
        aria-hidden
      />
    </>
  );
}

const rowClass = cn(
  "group/row relative mx-1.5 flex h-6.5 cursor-default items-center gap-1.5 rounded-md pr-2.5 text-sm text-muted-foreground select-none",
  "ps-[calc(var(--spacing)*2.5+var(--d,0)*var(--spacing)*3.5)]",
  "transition-colors duration-micro ease-enter hover:bg-hover",
  "data-selected:bg-sel data-selected:text-foreground",
  "group-focus-visible/item:outline-2 group-focus-visible/item:-outline-offset-2 group-focus-visible/item:outline-ring",
);

/** A row's quiet icon button, shown fully on hover or focus. */
const rowButton =
  "hit-area absolute top-0.5 grid size-5.5 place-items-center rounded-sm text-fg-3 opacity-55 transition-opacity duration-micro ease-enter outline-none group-hover/row:opacity-100 hover:bg-fill hover:text-foreground focus-visible:opacity-100 focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-ring data-popup-open:opacity-100";

function RowChevron() {
  return (
    <TreeItemIndicator className="grid size-3.5 shrink-0 place-items-center">
      <ChevronRightIcon
        className="size-3.5 text-fg-3 transition-transform duration-micro ease-enter group-data-expanded/row:rotate-90 motion-reduce:transition-none rtl:-scale-x-100"
        strokeWidth={1.5}
        aria-hidden
      />
    </TreeItemIndicator>
  );
}

/**
 * One row of the workspace tree, with its children when it is an open folder.
 *
 * A file row opens the IDE when pressed. An HTML file also carries an
 * "Open preview" action, so the panel's Preview tab is one click away without
 * changing what a press on the name does.
 */
export function WorkspaceFileRow({
  entry,
  depth,
  onOpenPreview,
  host,
  workspace,
  showFolder = false,
  children,
}: {
  entry: FileEntry;
  depth: number;
  onOpenPreview: (path: string) => void;
  /** Where the file lives, for Copy path and Download; without them the row has no menu. */
  host?: HostId;
  workspace?: string;
  /** Names the file's folder beside it, for a row outside the tree. */
  showFolder?: boolean;
  children?: ReactNode;
}) {
  const { t } = useTranslation("ide");
  const badge = gitBadge(entry.git_status);
  const directory = entry.kind === "directory";
  const preview = !directory && (isHtmlPath(entry.path) || isMarkdownPath(entry.path));
  const actions = !directory && host !== undefined && workspace !== undefined;
  const folder = showFolder ? splitPath(entry.path).directory.replace(/\/$/, "") : "";
  return (
    <TreeItem
      value={entry.path}
      branch={directory}
      label={entry.name}
      aria-label={entry.name}
      className="group/item outline-none"
    >
      <TreeItemLabel
        title={entry.path}
        className={cn(rowClass, (preview || actions) && "pr-8", preview && actions && "pr-14")}
        style={{ ["--d" as string]: depth }}
      >
        {directory ? <RowChevron /> : <span className="size-3.5 shrink-0" />}
        <FileGlyph entry={entry} />
        <span className="min-w-0 flex-1 truncate font-mono text-xs">
          {entry.name}
          {folder ? <span className="ms-2 text-fg-3">{folder}</span> : null}
        </span>
        {/* Its place is kept: the letter can come after the row. */}
        <span
          className={cn("w-[1ch] shrink-0 text-center font-mono text-xs font-medium", badge?.tone)}
        >
          {badge?.letter}
        </span>
        {actions ? (
          <Menu>
            <MenuTrigger
              className={cn(rowButton, "end-1")}
              aria-label={t("workspace.fileActions", { name: entry.name })}
              onClick={(event) => event.stopPropagation()}
              onKeyDown={(event) => event.stopPropagation()}
            >
              <MoreHorizontalIcon className="size-3.5" strokeWidth={1.5} aria-hidden />
            </MenuTrigger>
            <MenuContent align="end" className="min-w-52">
              {preview ? (
                <MenuItem icon={<EyeIcon />} onSelect={() => onOpenPreview(entry.path)}>
                  {t("workspace.openPreview")}
                </MenuItem>
              ) : null}
              <MenuItem
                icon={<CopyIcon />}
                onSelect={() => void copyPath(absolutePath(workspace, entry.path))}
              >
                {t("workspace.copyPath")}
              </MenuItem>
              <MenuItem icon={<CopyIcon />} onSelect={() => void copyPath(entry.path)}>
                {t("workspace.copyRelativePath")}
              </MenuItem>
              <MenuSeparator />
              <MenuItem
                icon={<DownloadIcon />}
                onSelect={() => void downloadWorkspaceFile(host, workspace, entry.path)}
              >
                {t("workspace.download")}
              </MenuItem>
            </MenuContent>
          </Menu>
        ) : null}
        {preview ? (
          <Tip label={t("workspace.openPreview")}>
            <button
              type="button"
              className={cn(rowButton, actions ? "end-7" : "end-1")}
              aria-label={t("workspace.openPreviewOf", { name: entry.name })}
              onClick={(event) => {
                event.stopPropagation();
                onOpenPreview(entry.path);
              }}
              onKeyDown={(event) => event.stopPropagation()}
            >
              <EyeIcon className="size-3.5" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        ) : null}
      </TreeItemLabel>
      {children}
    </TreeItem>
  );
}

type WorkspaceFilesProps = {
  host: HostId;
  workspace: string;
  workspaceName: string;
  agentChanges: FsTurnChanges | null;
  onOpenAgentChanges: () => void;
  /** Opens one HTML file in the panel's Preview tab. */
  onOpenPreview: (path: string) => void;
  /** The file the editor has open, highlighted in the tree. */
  activePath?: string | null;
  /** The IDE footer names the thread and agent instead of a bare count. */
  agentChangesLabel?: string | null;
};

/** The last request to focus the filter that was answered, by any mount. */
let filterFocused = 0;

/**
 * The panel's Files tab (and the single file tree in Layout v2). It fetches
 * directories lazily, follows files that are made and deleted while it is on
 * screen, and opens files in the IDE's project tabs.
 */
export function WorkspaceFiles(props: WorkspaceFilesProps) {
  const owner = useApp((state) => pageOwner(frontMachine(state)));
  const treeKey = ownedKey(owner, props.host, props.workspace);
  // Another workspace or computer is another tree, never the last one's rows for
  // a frame.
  return <WorkspaceTree key={treeKey} treeKey={treeKey} {...props} />;
}

function WorkspaceTree({
  treeKey,
  host,
  workspace,
  workspaceName,
  agentChanges,
  onOpenAgentChanges,
  activePath = null,
  agentChangesLabel = null,
  onOpenPreview,
}: WorkspaceFilesProps & { treeKey: string }) {
  const { t } = useTranslation(["ide", "common"]);
  const focusNonce = useApp((state) => state.ui.focusFilesNonce);
  const body = useRef<HTMLDivElement>(null);
  useKeptScroll(body, `${treeKey}\nfiles`);
  const [kept] = useState(() => {
    const tree = keptTrees.get(treeKey);
    if (!tree) return undefined;
    // Badges whose time ran out while nobody looked are not even shown.
    const listings = { ...tree.listings };
    const until = new Map<string, number>();
    for (const [path, at] of tree.until) {
      const listing = listings[path];
      if (at > Date.now()) until.set(path, at);
      else if (listing) listings[path] = withBadges(listing, []);
    }
    return { ...tree, listings, until };
  });
  const [until] = useState(() => kept?.until ?? new Map<string, number>());
  const [listings, setListings] = useState<Record<string, FsListing>>(kept?.listings ?? {});
  const [expanded, setExpanded] = useState<Record<string, true>>(kept?.expanded ?? {});
  const [rootOpen, setRootOpen] = useState(kept?.rootOpen ?? true);
  const [loading, setLoading] = useState(kept?.listings[""] === undefined);
  const [error, setError] = useState<ProtoError | null>(null);
  const [query, setQuery] = useState("");
  const filtering = useRef(false);
  filtering.current = query.trim() !== "";
  /** Counts the times files were made or deleted under a filter. */
  const [revision, setRevision] = useState(0);
  const [input, setInput] = useState<HTMLInputElement | null>(null);

  useEffect(() => {
    // A tree that mounts later (another tab or workspace) was not asked for.
    if (!input || focusNonce === filterFocused) return;
    filterFocused = focusNonce;
    if (focusNonce > 0) input.focus();
  }, [focusNonce, input]);

  useEffect(() => {
    // A tree that never loaded is no tree to come back to.
    if (listings[""]) keepTree(treeKey, { listings, expanded, rootOpen, until });
  }, [treeKey, listings, expanded, rootOpen, until]);

  /** Bumped by a reconnect and by leaving the workspace: older answers are dropped. */
  const generation = useRef(0);
  /** The folders this generation is asking for. */
  const pending = useRef(new Set<string>());
  const expandedRef = useRef(expanded);
  expandedRef.current = expanded;
  const listingsRef = useRef(listings);
  listingsRef.current = listings;
  /** By folder, for a daemon that sends the git badges after the listing. */
  const awaited = useRef(new Map<string, Awaited>());
  /**
   * The timers for `until`. Neither another reading nor a reconnect starts one
   * again: a clean folder that is read every few seconds would keep its badges
   * for good.
   */
  const fading = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  const confirmed = useCallback(
    (path: string) => {
      clearTimeout(fading.current.get(path));
      fading.current.delete(path);
      until.delete(path);
    },
    [until],
  );
  const put = useCallback((path: string, listing: FsListing) => {
    // At once: a change that arrives before the next render must find it.
    listingsRef.current = { ...listingsRef.current, [path]: listing };
    setListings((current) =>
      sameListing(current[path], listing) ? current : { ...current, [path]: listing },
    );
  }, []);
  /** Badges a listing on screen has from now on, unless its folder is gone. */
  const badge = useCallback(
    (path: string, badges: Badges) => {
      const listing = listingsRef.current[path];
      if (listing) put(path, withBadges(listing, badges));
    },
    [put],
  );
  /** Takes a folder's badges away when their time is up. */
  const fade = useCallback(
    (path: string) => {
      if (fading.current.has(path)) return;
      const at = until.get(path) ?? Date.now() + BADGES_LATE_MS;
      until.set(path, at);
      fading.current.set(
        path,
        setTimeout(
          () => {
            confirmed(path);
            badge(path, []);
          },
          Math.max(0, at - Date.now()),
        ),
      );
    },
    [until, confirmed, badge],
  );
  useWorkspaceUpdates(
    null,
    workspace,
    true,
    (update) => {
      if (update.kind !== "folder_badges") return;
      const wait = awaited.current.get(update.path);
      // Of an earlier listing, or from before a reconnect.
      if (!wait || wait.id !== update.listing_id) return;
      if (!wait.landed) {
        wait.early = update.badges;
        return;
      }
      awaited.current.delete(update.path);
      confirmed(update.path);
      badge(update.path, update.badges);
    },
    // Every folder is read again on a reconnect, below.
    () => undefined,
  );
  /**
   * `quiet`: the tree stays on screen when the folder cannot be read. Answers why it
   * could not, while anybody still waits for it.
   */
  const load = useCallback(
    async (path: string, quiet = false): Promise<ProtoError | null> => {
      const started = generation.current;
      const asked = pending.current;
      asked.add(path);
      const client = getClient();
      const earlier = awaited.current.get(path);
      const wait: Awaited | null = client.workspaceUpdatesSupported
        ? { id: nextListingId(), early: null, landed: false }
        : null;
      if (wait) awaited.current.set(path, wait);
      else awaited.current.delete(path);
      try {
        const response = await client.request({
          type: "fs_list",
          host,
          workspace,
          path,
          ...(wait ? { listing_id: wait.id } : {}),
        });
        if (started !== generation.current || response.type !== "fs_listing") return null;
        if (!wait) {
          confirmed(path);
          put(path, response.listing);
        }
        // A newer listing of this folder is on its way, or already here.
        else if (awaited.current.get(path) !== wait) return null;
        else if (wait.early) {
          awaited.current.delete(path);
          confirmed(path);
          put(path, withBadges(response.listing, wait.early));
        } else {
          // Read again, it keeps the badges it had until the new ones are in,
          // so nothing blinks. A folder without changes sends none.
          const before = badgesOf(listingsRef.current[path]);
          wait.landed = true;
          put(path, withBadges(response.listing, before));
          if (before.length > 0) fade(path);
        }
        setError(null);
        return null;
      } catch (cause) {
        if (started !== generation.current) return null;
        if (wait && awaited.current.get(path) === wait) {
          // The rows of the listing before stay, so its badges are awaited again.
          if (earlier) awaited.current.set(path, earlier);
          else awaited.current.delete(path);
        }
        const failure = toProtoError(cause);
        if (!quiet) {
          setError(failure);
        } else if (path !== "" && failure.code === "not_found") {
          // Removed during the gap. Any other failure keeps what is shown.
          const without = <T,>(record: Record<string, T>): Record<string, T> =>
            Object.fromEntries(Object.entries(record).filter(([key]) => key !== path));
          setListings((current) => without(current));
          setExpanded((current) => without(current));
        }
        return failure;
      } finally {
        asked.delete(path);
        if (started === generation.current && !quiet) setLoading(false);
      }
    },
    [host, workspace, put, fade, confirmed],
  );

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | null = null;
    /** Folders to read in the next round. */
    let changed = new Set<string>();
    let reading = false;
    let finding: ReturnType<typeof setTimeout> | null = null;
    // The matches come from the whole workspace, so any file made or deleted
    // counts, in a folder nobody opened too.
    const findAgain = (wait: number) => {
      if (!filtering.current || finding) return;
      finding = setTimeout(() => {
        finding = null;
        setRevision((value) => value + 1);
      }, wait);
    };

    // Folders keep their rows until the new ones arrive. A few at a time, and
    // one round after another, so a build writing thousands of files costs a
    // steady trickle.
    const readChanged = async () => {
      timer = null;
      reading = true;
      const current = generation.current;
      // One still being read waits a round, so its older answer never lands last.
      const folders = [...changed].filter((folder) => !pending.current.has(folder));
      for (const folder of folders) changed.delete(folder);
      const refresh = async () => {
        while (current === generation.current && folders.length > 0) {
          const folder = folders.shift();
          // Only a workspace with nothing to show yet says that it failed.
          if (folder !== undefined) {
            await load(folder, folder !== "" || listingsRef.current[""] !== undefined);
          }
        }
      };
      await Promise.all(Array.from({ length: TREE_READS }, refresh));
      if (current !== generation.current) return;
      reading = false;
      if (changed.size > 0) timer = setTimeout(readChanged, TREE_REFRESH_MS);
    };
    // Closed folders are forgotten, so opening one later fetches fresh rows.
    const forget = (gone: (path: string) => boolean) => {
      const closed = (path: string) =>
        path !== "" && expandedRef.current[path] !== true && gone(path);
      if (!Object.keys(listingsRef.current).some(closed)) return;
      setListings((previous) =>
        Object.fromEntries(Object.entries(previous).filter(([path]) => !closed(path))),
      );
    };
    /** Everything on screen may be old: reads it again now. */
    const readAll = () => {
      if (timer) clearTimeout(timer);
      // Answers on their way may be older than what happened.
      generation.current += 1;
      pending.current = new Set();
      awaited.current.clear();
      changed = new Set(["", ...Object.keys(expandedRef.current)]);
      forget(() => true);
      findAgain(0);
      void readChanged();
    };

    for (const path of until.keys()) fade(path);
    readAll();
    const off = onAppEvent((envelope) => {
      const seen = workspaceChanges(envelope.event, workspace);
      if (!seen) return;
      if (seen.rescan) {
        for (const path of ["", ...Object.keys(expandedRef.current)]) changed.add(path);
        forget(() => true);
      }
      if (seen.rescan || seen.changes.some(({ change }) => change !== "modified")) {
        findAgain(FIND_REFRESH_MS);
      }
      const closed = new Set<string>();
      for (const { path } of seen.changes) {
        const folder = folderChanged(path, listingsRef.current, pending.current);
        if (folder === null) continue;
        if (folder === "" || expandedRef.current[folder] || pending.current.has(folder)) {
          changed.add(folder);
        } else closed.add(folder);
      }
      if (closed.size > 0) forget((path) => closed.has(path));
      if (changed.size > 0 && !timer && !reading) timer = setTimeout(readChanged, TREE_REFRESH_MS);
    });
    // Changes made while the connection was away are never sent.
    const release = retainWorkspaceWatch(host, workspace, readAll);
    const stop = onConnectionReady(readAll);
    return () => {
      generation.current += 1;
      pending.current = new Set();
      awaited.current.clear();
      // Their time goes on, and is kept with the tree.
      for (const timer of fading.current.values()) clearTimeout(timer);
      fading.current.clear();
      if (timer) clearTimeout(timer);
      if (finding) clearTimeout(finding);
      off();
      release();
      stop();
    };
  }, [host, workspace, load, fade, until]);

  // The tree asks for a folder's children only the first time it opens. One
  // whose rows were forgotten, or whose answer a reconnect dropped, is asked
  // for here.
  useEffect(() => {
    for (const path of Object.keys(expanded)) {
      if (!listings[path] && !pending.current.has(path)) void load(path, true);
    }
  }, [expanded, listings, load]);

  const known = useMemo(() => {
    const map = new Map<string, FileEntry>();
    for (const listing of Object.values(listings)) {
      for (const entry of listing.entries) map.set(entry.path, entry);
    }
    return map;
  }, [listings]);
  const expandedValues = useMemo(
    () => [...(rootOpen ? [ROOT] : []), ...Object.keys(expanded)],
    [rootOpen, expanded],
  );

  const needle = fold(query.trim());
  // The daemon looks through the whole workspace; an older one leaves only the
  // folders that are open here.
  const finds = daemonFindsFiles();
  const found = useFoundFiles({ host, workspace }, finds && needle !== "", query, revision);
  /** The matches on screen as the person began to choose while more came in. */
  const [held, setHeld] = useState<{ needle: string; paths: string[] } | null>(null);
  const holding = held?.needle === needle ? held.paths : null;
  const matches = useMemo(() => {
    if (!needle) return null;
    if (finds) {
      const ranked = rankFilePaths(found.files, needle, FIND_LIMIT, fold);
      // A file that is gone leaves once the whole list is in.
      const listed = new Set(found.files);
      const stay = holding?.filter((path) => found.loading || listed.has(path));
      const paths = stay ? keepPlaces(stay, ranked, FIND_LIMIT) : ranked;
      return paths.map((path) => ({
        entry: known.get(path) ?? fileEntry(path),
        depth: 0,
      }));
    }
    return flatten(listings, expanded).filter((row) => fold(row.entry.path).includes(needle));
  }, [listings, expanded, needle, finds, found.files, known, holding, found.loading]);
  // The row under the pointer or the focus stays where it is (ADR-325).
  const choosing = useLatest(() => {
    const last = matches?.at(-1)?.entry.path;
    if (!finds || !found.loading || !matches || last === undefined) return;
    // What came in since is held as well once it is chosen from: it stands after the rest.
    if (holding?.includes(last)) return;
    setHeld({ needle, paths: matches.map((row) => row.entry.path) });
  });
  useEffect(() => {
    const element = body.current;
    if (!element) return;
    const hold = () => choosing.current();
    element.addEventListener("pointermove", hold, { passive: true });
    element.addEventListener("pointerdown", hold, { passive: true });
    element.addEventListener("focusin", hold);
    return () => {
      element.removeEventListener("pointermove", hold);
      element.removeEventListener("pointerdown", hold);
      element.removeEventListener("focusin", hold);
    };
  }, []);
  const searching = finds && needle !== "" && matches?.length === 0;
  const empty = matches ? matches.length === 0 : (listings[""]?.entries.length ?? 0) === 0;

  const level = (directory: string, depth: number): ReactNode =>
    listings[directory]?.entries.map((entry) => (
      <WorkspaceFileRow
        key={entry.path}
        entry={entry}
        depth={depth}
        onOpenPreview={onOpenPreview}
        host={host}
        workspace={workspace}
      >
        {entry.kind === "directory" && expanded[entry.path] && listings[entry.path] ? (
          <TreeGroup>{level(entry.path, depth + 1)}</TreeGroup>
        ) : null}
      </WorkspaceFileRow>
    ));

  return (
    <>
      <div className="q-rp-bar">
        <label className="q-filter">
          <SearchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <input
            ref={setInput}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape" && query) {
                event.preventDefault();
                event.stopPropagation();
                setQuery("");
              }
            }}
            placeholder={t("workspace.filter", { name: workspaceName })}
            aria-label={t("workspace.filterLabel")}
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
          />
          {query ? (
            <button
              type="button"
              className="inline-flex size-4 items-center justify-center rounded-sm text-muted-foreground hover:text-foreground"
              aria-label={t("workspace.clearFilter")}
              onClick={() => setQuery("")}
            >
              <XIcon className="q-icon s12" strokeWidth={1.75} aria-hidden />
            </button>
          ) : (
            <ShortcutCaps command="panel.files" />
          )}
        </label>
      </div>
      <div ref={body} className="q-rp-body q-scroll" style={{ padding: "6px 0 8px" }}>
        {loading || (searching && found.loading) ? (
          <LoadingState label={t("workspace.loading")} bodyClassName="q-tree">
            {[64, 48, 72, 56, 80].map((width, index) => (
              <div key={width} style={{ paddingLeft: index > 2 ? 16 : 0, marginBottom: 8 }}>
                <div className="q-skel" style={{ height: 10, width: `${width}%` }} />
              </div>
            ))}
          </LoadingState>
        ) : error ? (
          <div className="q-sub-empty">
            <p style={{ margin: 0, fontWeight: 500, color: "var(--fg)" }}>
              {t("workspace.failed")}
            </p>
            <p style={{ margin: "4px 0 10px" }}>{error.message}</p>
            <button
              type="button"
              className="q-btn secondary"
              style={{ height: 26 }}
              onClick={() => void load("")}
            >
              <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("common:retry")}
            </button>
          </div>
        ) : searching && found.error ? (
          <div className="q-sub-empty">{found.error}</div>
        ) : empty ? (
          <div className="q-sub-empty">
            {query ? t("workspace.noMatch", { query }) : t("workspace.empty")}
          </div>
        ) : (
          <Tree
            aria-label={t("workspace.tree")}
            value={activePath}
            onValueChange={() => undefined}
            expanded={expandedValues}
            onExpandedChange={(next) => {
              setRootOpen(next.includes(ROOT));
              setExpanded(
                Object.fromEntries(
                  next.filter((value) => value !== ROOT).map((value) => [value, true as const]),
                ),
              );
            }}
            loadChildren={async (value) => {
              if (value === ROOT || listingsRef.current[value]) return;
              const failure = await load(value, true);
              if (!failure) return;
              pushToast({
                title: t("workspace.folderFailed", { path: value }),
                description: failure.message,
                variant: "error",
              });
              // It stays closed, and the next press asks again.
              throw failure;
            }}
            onAction={(value) => {
              if (matches && finds ? value !== ROOT : known.get(value)?.kind === "file") {
                openInIde(value);
              }
            }}
          >
            <TreeItem
              value={ROOT}
              branch
              aria-label={workspaceName}
              label={workspaceName}
              className="group/item outline-none"
            >
              <TreeItemLabel
                title={workspaceName}
                className={rowClass}
                style={{ ["--d" as string]: 0 }}
              >
                <RowChevron />
                <FolderGlyph />
                <span className="min-w-0 flex-1 truncate font-mono text-xs">{workspaceName}</span>
              </TreeItemLabel>
              <TreeGroup>
                {matches
                  ? matches.map((row) => (
                      <WorkspaceFileRow
                        key={row.entry.path}
                        entry={row.entry}
                        depth={row.depth + 1}
                        onOpenPreview={onOpenPreview}
                        host={host}
                        workspace={workspace}
                        showFolder={finds}
                      />
                    ))
                  : level("", 1)}
              </TreeGroup>
            </TreeItem>
          </Tree>
        )}
        {matches && matches.length > 0 && found.truncated ? (
          <p className="m-0 px-4 py-2 text-xs text-fg-3">
            {t("workspace.firstMatches", { count: matches.length })}
          </p>
        ) : null}
      </div>
      {agentChanges && agentChanges.files.length > 0 ? (
        <button type="button" className="q-agentchg" onClick={onOpenAgentChanges}>
          <span className="grow">
            <span className="t">{t("workspace.agentChanges")}</span>
            <span className="s">
              {agentChangesLabel ?? t("workspace.inThisTurn", { count: agentChanges.files.length })}
            </span>
          </span>
          <span className="q-num q-pm">
            <span className="q-add">
              +{formatNumber(agentChanges.files.reduce((sum, file) => sum + file.added, 0))}
            </span>{" "}
            <span className="q-del">
              −{formatNumber(agentChanges.files.reduce((sum, file) => sum + file.removed, 0))}
            </span>
          </span>
          <ChevronRightIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
        </button>
      ) : null}
    </>
  );
}
