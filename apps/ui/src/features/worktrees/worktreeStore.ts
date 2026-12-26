import { useEffect, useRef, useSyncExternalStore } from "react";
import type { ScopedResource } from "@/features/settingsScope/resource";
import type {
  ProtoError,
  SkippedWorktree,
  TrackedWorktree,
  WorktreeOrigin,
  WorktreeSettings,
} from "@/gen";
import { outcomeUnknown, type ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { formatList, i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { getClient } from "@/lib/store/appStore";

/**
 * What the last clear did; the page words it under the Settled group. `bulk`
 * records that it was a Clear all, so a forced retry of its skips keeps the
 * same exclusions.
 */
export type ClearOutcome = { removed: number; skipped: SkippedWorktree[]; bulk: boolean };

/**
 * The machine and the exact paths a destructive confirmation was opened for,
 * and whether it is a Clear all (`bulk`): the daemon then never removes a
 * thread workspace among those paths, as for a clear with no paths. `seen` has
 * the identity of the checkout that was shown at each path.
 */
export type ClearConfirmation = {
  client: ReinClient;
  paths: string[];
  bulk: boolean;
  seen: Record<string, string>;
};

/** A row, or a refusal, that a confirmation is opened for. */
type ShownWorktree = Pick<TrackedWorktree, "path" | "identity">;

export type WorktreeState = {
  rows: TrackedWorktree[];
  /** The client that produced `rows`; a rebuilt client makes them stale. */
  source: ReinClient | null;
  loaded: boolean;
  loading: boolean;
  clearing: boolean;
  error: ProtoError | null;
  outcome: ClearOutcome | null;
  /** The client whose request produced `outcome`; never offer it on another. */
  outcomeSource: ReinClient | null;
  /** Set when a clear request itself failed, as opposed to skipping entries. */
  clearError: string | null;
};

const initialState: WorktreeState = {
  rows: [],
  source: null,
  loaded: false,
  loading: false,
  clearing: false,
  error: null,
  outcome: null,
  outcomeSource: null,
  clearError: null,
};

type Listener = () => void;

/** Worktrees something is using right now. */
export function inUseWorktrees(rows: TrackedWorktree[]): TrackedWorktree[] {
  return rows.filter((row) => row.status === "active");
}

/** Worktrees with nothing running in them: settled, or left behind. */
export function settledWorktrees(rows: TrackedWorktree[]): TrackedWorktree[] {
  return rows.filter((row) => row.status !== "active");
}

/** The origin in words. */
const ORIGIN_KEY = {
  subagent: "settings:worktrees.origin.subagent",
  thread: "settings:worktrees.origin.thread",
  harness: "settings:worktrees.origin.harness",
} as const satisfies Record<WorktreeOrigin, string>;

/**
 * Where it came from, who used it, and anything worth knowing before removal.
 *
 * A missing directory means different things by origin: an owned subagent
 * checkout keeps its `rein/sa-*` branch, while any other origin is left only
 * as a git registration. The daemon reports no branch when it knows the branch
 * is gone and only the registration remains, so a branch is never promised.
 */
export function worktreeSubline(row: TrackedWorktree): string {
  const users = [...new Set(row.accessed_by.map((access) => access.title).filter(Boolean))];
  const parts: string[] = [i18n.t(ORIGIN_KEY[row.origin])];
  if (users.length > 0) parts.push(formatList(users, "conjunction", "narrow"));
  if (row.status === "orphaned") parts.push(i18n.t("settings:worktrees.orphaned"));
  else if (!row.exists)
    parts.push(
      row.origin === "subagent" && row.branch
        ? i18n.t("settings:worktrees.removedBranchKept")
        : i18n.t("settings:worktrees.removedRegistrationLeft"),
    );
  if (row.dirty) parts.push(i18n.t("settings:worktrees.uncommitted"));
  return parts.join(" · ");
}

/**
 * What "Clear all" removes. Thread workspaces belong to whoever made them and
 * their thread may resume there, so the daemon only removes one by path. What a
 * failed start of a thread left is nobody's.
 */
export function clearableWorktrees(rows: TrackedWorktree[]): TrackedWorktree[] {
  return settledWorktrees(rows).filter(
    (row) => row.origin !== "thread" || row.accessed_by.length === 0,
  );
}

/**
 * The daemon could not look for another repository's worktree everywhere in the
 * folder. Its identity says that a person read this, so it is confirmed in its own
 * words.
 */
export const UNSEEN_REASON =
  "rein could not look through all of it; a worktree of another repository inside would be lost with it";

/**
 * The daemon's skip reasons, grouped by whether "Remove anyway" can act on
 * them. Keep this in step with `crates/rein-daemon/src/worktrees/mod.rs`.
 */
export const WORKTREE_SKIP_REASONS = {
  /** Force removes the checkout despite the work it holds. */
  forceable: [
    "has uncommitted changes",
    "could not check for uncommitted changes",
    "detached HEAD has commits on no branch",
    "contains submodules",
    "could not read the registration's HEAD",
    "has files hidden from git status",
    "has a git operation in progress",
    "has staged changes",
    "the registration could no longer be located",
    // What could not be looked at may hold something; the person can still decide.
    "could not check for nested checkouts",
    "could not read every worktree registration",
    "could not read the refs it has of its own",
    UNSEEN_REASON,
  ],
  /**
   * `checkout is no longer on <branch>`: force removes it on the branch it is on
   * now.
   */
  forceablePrefixes: ["checkout is no longer on", "has a ref of its own:", "git timed out"],
  /**
   * What is inside, which goes with it. A daemon that refuses these with force as
   * well does not say yet which checkout a reason is about.
   */
  forceableInside: [
    "contains a bare git repository at",
    "contains another worktree at",
    "contains another git checkout at",
  ],
  /**
   * `branch <name> has unmerged commits` and `branch <name> changed during the
   * clear` — the only branch skips force fixes.
   */
  forceableBranchSuffixes: [" has unmerged commits", " changed during the clear"],
  /** Force changes nothing here: the entry is in use, gone, or not ours. */
  blockedPrefixes: [
    "in use",
    "not tracked",
    "checkout removed, but branch",
    "contains a locked worktree at",
    "contains a worktree of another repository at",
    "contains the repository itself at",
    "is the repository's main worktree",
    "is locked",
    "its repository could not be found",
    "registration left in place",
    // A rename into the trash failed before anything was removed (ADR-208).
    "could not move the checkout aside",
    // The folder did not prove to be the registration's own checkout, or
    // the clear could not be recorded; nothing was removed (ADR-208).
    "could not confirm the folder is this worktree's checkout",
    "could not record the clear",
    "the checkout was recreated during the clear",
    "its folder is there again",
    // Another checkout may be there than the one on screen.
    "may not be the worktree you were shown",
    "not a registered worktree",
    "is a thread workspace",
    "has an enabled scheduled task",
  ],
  /** `branch <name> is a symbolic ref` — the ref is kept, target included. */
  blockedSuffixes: ["is a symbolic ref", "was left in place"],
} as const;

/**
 * Whether a forced clear could remove an entry the daemon skipped. `identity` is
 * the one that came with the reason.
 */
export function forceCanFix(reason: string, identity?: string): boolean {
  if (WORKTREE_SKIP_REASONS.blockedPrefixes.some((prefix) => reason.startsWith(prefix))) {
    return false;
  }
  if (WORKTREE_SKIP_REASONS.blockedSuffixes.some((suffix) => reason.endsWith(suffix))) {
    return false;
  }
  if ((WORKTREE_SKIP_REASONS.forceable as readonly string[]).includes(reason)) return true;
  if (WORKTREE_SKIP_REASONS.forceablePrefixes.some((prefix) => reason.startsWith(prefix))) {
    return true;
  }
  if (WORKTREE_SKIP_REASONS.forceableInside.some((prefix) => reason.startsWith(prefix))) {
    return identity !== undefined;
  }
  return (
    reason.startsWith("branch ") &&
    WORKTREE_SKIP_REASONS.forceableBranchSuffixes.some((suffix) => reason.endsWith(suffix))
  );
}

/**
 * What removing one row does, worded for a checkout that is there or gone.
 *
 * "Unmerged work" applies only to owned branches, which are the only branches
 * rein deletes; an unowned row can only lose uncommitted changes.
 */
export function removeDescription(row: TrackedWorktree): string {
  const sentences: string[] = [];
  if (row.exists) {
    sentences.push(i18n.t("settings:worktrees.remove.checkoutDeleted", { path: row.path }));
    if (row.owned && row.branch) {
      sentences.push(i18n.t("settings:worktrees.remove.ownedBranchToo", { branch: row.branch }));
    }
  } else if (row.owned && row.branch) {
    sentences.push(i18n.t("settings:worktrees.remove.goneBranchDeleted", { branch: row.branch }));
  } else if (row.branch) {
    sentences.push(i18n.t("settings:worktrees.remove.gone"));
  } else {
    sentences.push(i18n.t("settings:worktrees.remove.goneRegistration"));
  }
  sentences.push(
    row.owned
      ? i18n.t("settings:worktrees.remove.skipsUnmerged")
      : i18n.t("settings:worktrees.remove.skipsUncommitted"),
  );
  if (row.origin === "thread") sentences.push(i18n.t("settings:worktrees.remove.threadResume"));
  return joinSentences(sentences);
}

/**
 * What "Remove anyway" discards, for its confirmation. `threadNote` is added
 * when thread workspaces are among the rows, and `unseen` says that rein could not
 * look through all of one ({@link UNSEEN_REASON}).
 */
export function forceRemoveDescription(threadNote: string, unseen = false): string {
  return joinSentences([
    unseen ? i18n.t("settings:worktrees.force.unseen") : "",
    i18n.t("settings:worktrees.force.description"),
    threadNote,
  ]);
}

/**
 * What Clear all does, for its confirmation.
 *
 * The daemon decides which worktrees a thread is working in by path, at the
 * moment it clears, so the copy always says they are kept; `keptThreads` adds
 * the count of thread workspaces already left out of the rows shown.
 */
export function clearAllDescription(keptThreads: number): string {
  return joinSentences([
    i18n.t("settings:worktrees.clearAll.description"),
    keptThreads > 0 ? i18n.t("settings:worktrees.clearAll.kept", { count: keptThreads }) : "",
  ]);
}

/** The loaded page's layout: a notice above the groups, or the empty copy. */
export type WorktreePage =
  | { kind: "loading" }
  | { kind: "groups"; notice: string | null; empty: boolean };

/**
 * A failed read keeps whatever rows are already loaded and shows the error as
 * a notice above them, never in their place. The empty copy only shows after a
 * successful read, so an error is not mistaken for "nothing here".
 */
export function worktreePage(
  loaded: boolean,
  rows: TrackedWorktree[],
  error: ProtoError | null,
): WorktreePage {
  if (!loaded) return { kind: "loading" };
  return {
    kind: "groups",
    notice: error?.message ?? null,
    empty: rows.length === 0 && error === null,
  };
}

/**
 * Whether this effect run should refetch: the connection just came back (its
 * rows may be hours old) or the stored rows came from a replaced client.
 */
export function shouldReloadWorktrees(
  online: boolean,
  wasOnline: boolean,
  current: boolean,
): boolean {
  return online && (!wasOnline || !current);
}

/**
 * Splits a path for middle truncation: the head may be cut with an ellipsis,
 * the tail keeps the last two folders. Indices are UTF-16 offsets (what
 * `slice` uses), so a character outside the BMP is never split; `/` and `\`
 * both count, and a UNC `\\server\share` prefix is never cut into.
 */
export function splitMiddlePath(shown: string): [string, string] {
  const separators: number[] = [];
  for (let index = 0; index < shown.length; index += 1) {
    if (shown[index] === "/" || shown[index] === "\\") separators.push(index);
  }
  // A path's root prefix is never cut: `\\?\UNC\server\share`,
  // `\\server\share`, `\\?\C:` / `\\.\C:`. The earliest cut is the
  // separator that ends it.
  const rootEnd = shown.startsWith("\\\\?\\UNC\\")
    ? separators[5]
    : shown.startsWith("\\\\?\\") || shown.startsWith("\\\\.\\")
      ? separators[3]
      : shown.startsWith("\\\\")
        ? separators[3]
        : 1;
  const floor = rootEnd ?? Number.POSITIVE_INFINITY;
  const cut = separators.length >= 2 ? (separators.at(-2) ?? -1) : -1;
  if (cut < floor) return [shown, ""];
  return [shown.slice(0, cut), shown.slice(cut)];
}

/**
 * A computer's defaults for new worktrees, as Settings edits them (ADR-159):
 * the branch prefix together on every computer in scope, the location (a
 * path on that computer) on its own computer only.
 */
export const worktreeSettingsResource: ScopedResource<WorktreeSettings> = {
  id: "worktree-settings",
  supported: () => true,
  read: async (client) => {
    const response = await client.request({ type: "get_worktree_settings" }, { timeoutMs: 15_000 });
    if (response.type !== "worktree_settings") throw new Error(response.type);
    return response.settings;
  },
  write: async (client, next) => {
    const response = await client.request(
      { type: "set_worktree_settings", settings: next },
      { timeoutMs: 15_000 },
    );
    if (response.type !== "worktree_settings") throw new Error(response.type);
    return response.settings;
  },
};

/**
 * How long a clear waits for its answer. The daemon removes one checkout at
 * a time; one outside rein's folders is deleted in place and only a 30-minute
 * leak guard bounds that (ADR-208), so a clear can outlast this. Its outcome
 * is then reconciled ({@link CLEAR_RECONCILE_ATTEMPTS}) instead of guessed.
 */
export const CLEAR_TIMEOUT_MS = 600_000;

/**
 * How many times a clear whose answer never came asks again before it gives
 * up and lets the person retry.
 */
export const CLEAR_RECONCILE_ATTEMPTS = 12;

/** The pause after a reconcile attempt that got no answer either. */
export const CLEAR_RECONCILE_PAUSE_MS = 5_000;

/**
 * The store for one computer (ADR-159): Settings makes one per connected
 * computer through `storeForComputer`; the module's own exports below are the
 * instance for the computer in front.
 */
export function createWorktreeStore(clientOf: () => ReinClient) {
  let state = initialState;
  const listeners = new Set<Listener>();

  function patch(next: Partial<WorktreeState>): void {
    state = { ...state, ...next };
    for (const listener of listeners) listener();
  }

  function getWorktreeState(): WorktreeState {
    return state;
  }

  // biome-ignore lint/correctness/noComponentHookFactories: made once per computer's store (ADR-159), never per render
  function useWorktrees<T>(selector: (value: WorktreeState) => T): T {
    return useSyncExternalStore(
      (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      () => selector(state),
      () => selector(state),
    );
  }

  /**
   * Captures the machine and the worktrees a confirmation will act on: the paths,
   * and which checkout was shown at each, since another can take its place.
   *
   * Taken when the dialog opens, so a refresh behind it cannot change what
   * Confirm removes, and a machine switch makes Confirm refuse instead.
   */
  function captureClear(shown: ShownWorktree[], bulk = false): ClearConfirmation {
    const seen: Record<string, string> = {};
    for (const { path, identity } of shown) if (identity) seen[path] = identity;
    return { client: clientOf(), paths: shown.map(({ path }) => path), bulk, seen };
  }

  /** The last clear's result, only while it came from the client in use now. */
  function worktreeOutcomeForClient(state: WorktreeState): ClearOutcome | null {
    return state.outcomeSource !== null && state.outcomeSource === clientOf()
      ? state.outcome
      : null;
  }

  /**
   * Whether the loaded rows came from the client this session is talking to now.
   *
   * `restartConnection` throws the old client away (a machine switch, sign-in or
   * pairing), so rows loaded through it describe another host. Clearing through
   * them would remove checkouts on the wrong machine.
   */
  function worktreeClientCurrent(source: ReinClient | null): boolean {
    return source !== null && source === clientOf();
  }

  /** Reloads the rows; resolves whether this machine's rows were refreshed. */
  async function loadWorktrees(): Promise<boolean> {
    const client = clientOf();
    patch({ loading: true, error: null });
    try {
      const response = await client.request({ type: "list_worktrees" }, { timeoutMs: 60_000 });
      // A machine switch rebuilt the client while the request was in flight.
      // These rows are another host's.
      if (clientOf() !== client) {
        patch({ loading: false });
        return false;
      }
      if (response.type !== "worktrees") {
        // Rows loaded from another machine must never be shown as this one's.
        patch({
          loaded: true,
          loading: false,
          source: client,
          ...(state.source === client ? {} : { rows: [] }),
        });
        return false;
      }
      patch({
        rows: response.worktrees,
        loaded: true,
        loading: false,
        error: null,
        source: client,
      });
      return true;
    } catch (error) {
      if (clientOf() !== client) {
        patch({ loading: false });
        return false;
      }
      // A failed first read on a new machine keeps no rows from the old one.
      patch({
        loaded: true,
        loading: false,
        error: toProtoError(error),
        source: client,
        ...(state.source === client ? {} : { rows: [] }),
      });
      return false;
    }
  }

  /**
   * Clears the given explicit paths. Entries the daemon leaves in place come back
   * in `outcome.skipped` so the page can offer a forced retry.
   *
   * `expectedClient` comes from a confirmation captured when its dialog opened:
   * if the machine changed since, the paths describe another host and the clear
   * is refused rather than sent. `bulk` marks a Clear all (or the forced retry
   * of its skips): the daemon applies the Clear all exclusions to the paths, so
   * a row that became a thread workspace behind the dialog is left alone. With
   * `seen`, so is a path that another checkout has by now; the daemon forces
   * nothing without it.
   */
  async function clearWorktrees(
    paths: string[],
    force = false,
    expectedClient?: ReinClient,
    bulk = false,
    seen: Record<string, string> = {},
  ): Promise<void> {
    if (state.clearing) return;
    const client = clientOf();
    if (
      state.source === null ||
      state.source !== client ||
      (expectedClient !== undefined && client !== expectedClient)
    ) {
      patch({ clearError: i18n.t("settings:worktrees.otherConnection.list") });
      return;
    }
    patch({ clearing: true, clearError: null, outcome: null, outcomeSource: null });
    try {
      const response = await client.request(
        {
          type: "clear_worktrees",
          paths,
          force,
          bulk,
          ...(Object.keys(seen).length > 0 ? { seen } : {}),
        },
        { timeoutMs: CLEAR_TIMEOUT_MS },
      );
      if (clientOf() !== client) {
        patch({ clearing: false });
        return;
      }
      if (response.type !== "worktrees_cleared") {
        patch({ clearing: false });
        return;
      }
      patch({
        rows: response.worktrees,
        loaded: true,
        clearing: false,
        error: null,
        outcome: { removed: response.removed.length, skipped: response.skipped, bulk },
        outcomeSource: client,
      });
    } catch (error) {
      if (clientOf() !== client) {
        patch({ clearing: false });
        return;
      }
      // No answer came: the daemon may still be removing checkouts. Keep the
      // clear pending (no retry offered meanwhile) until its outcome is known.
      if (outcomeUnknown(error)) {
        const settled = await reconcileClear(client);
        if (clientOf() !== client) {
          patch({ clearing: false });
          return;
        }
        if (settled) {
          patch({
            rows: settled,
            loaded: true,
            clearing: false,
            error: null,
            clearError: i18n.t("settings:worktrees.clearReconciled"),
          });
          return;
        }
      }
      const proto = toProtoError(error);
      patch({
        clearing: false,
        clearError: proto.hint ? `${proto.message} ${proto.hint}` : proto.message,
      });
    }
  }

  /**
   * Waits until a clear whose answer never came has finished on the daemon,
   * and returns the rows as they are then; `null` when that could not be
   * learned. An empty clear removes nothing and waits behind the daemon's
   * clear lock, so its answer comes only once every earlier clear is done
   * (every daemon version answers one).
   */
  async function reconcileClear(client: ReinClient): Promise<TrackedWorktree[] | null> {
    for (let attempt = 0; attempt < CLEAR_RECONCILE_ATTEMPTS; attempt += 1) {
      if (clientOf() !== client) return null;
      try {
        const response = await client.request(
          { type: "clear_worktrees", paths: [], force: false, bulk: false },
          { timeoutMs: CLEAR_TIMEOUT_MS },
        );
        return response.type === "worktrees_cleared" ? response.worktrees : null;
      } catch (error) {
        if (!outcomeUnknown(error)) return null;
        await new Promise((done) => setTimeout(done, CLEAR_RECONCILE_PAUSE_MS));
      }
    }
    return null;
  }

  function dismissWorktreeOutcome(): void {
    patch({ outcome: null, outcomeSource: null, clearError: null });
  }

  /**
   * Reads the list on mount, again each time the connection returns, and again
   * when the stored rows came from a client that has since been replaced.
   */
  // biome-ignore lint/correctness/noComponentHookFactories: made once per computer's store (ADR-159), never per render
  function useWorktreeList(online: boolean): void {
    const current = useWorktrees((value) => worktreeClientCurrent(value.source));
    // Starts as `false`, so mounting while online is treated as a transition and
    // always reloads; cached rows keep rendering until the fresh list lands.
    const wasOnline = useRef(false);
    useEffect(() => {
      const reconnect = shouldReloadWorktrees(online, wasOnline.current, current);
      wasOnline.current = online;
      if (reconnect) void loadWorktrees();
    }, [online, current]);
  }

  function resetWorktreeStoreForTests(): void {
    state = initialState;
    for (const listener of listeners) listener();
  }

  return {
    getWorktreeState,
    useWorktrees,
    captureClear,
    worktreeOutcomeForClient,
    worktreeClientCurrent,
    loadWorktrees,
    clearWorktrees,
    dismissWorktreeOutcome,
    useWorktreeList,
    resetWorktreeStoreForTests,
  };
}

export type WorktreeStore = ReturnType<typeof createWorktreeStore>;

const frontStore = createWorktreeStore(() => getClient());

export const {
  getWorktreeState,
  useWorktrees,
  captureClear,
  worktreeOutcomeForClient,
  worktreeClientCurrent,
  loadWorktrees,
  clearWorktrees,
  dismissWorktreeOutcome,
  useWorktreeList,
  resetWorktreeStoreForTests,
} = frontStore;
