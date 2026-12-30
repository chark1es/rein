import type {
  ClientRequest,
  DiffAgainst,
  FsDiff,
  FsTurnChanges,
  FsTurnFile,
  ResponseBody,
  ThreadId,
  ThreadSummary,
  TurnId,
} from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import type { MachineRef } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

/**
 * The Changes tab's data layer.
 *
 * Every call goes through the daemon: the UI never reads or writes the
 * workspace directly. Keeping the requests here, behind one injected request
 * function, lets the store be tested without a socket and keeps optimistic
 * revert behaviour in one place.
 */
export type ChangesRequest = (request: ClientRequest) => Promise<ResponseBody>;

/**
 * What a change set is read and reverted by. The rest of a thread's summary
 * changes with every agent state, and none of it matters here.
 */
export type ChangesThread = Pick<ThreadSummary, "thread_id" | "host" | "workspace_path">;

/**
 * Window event by which the stream's change-set card tells the right panel that
 * a turn waits to be opened. A DOM event keeps the stream and panel independent.
 */
export const CHANGES_SELECT_EVENT = "rein:changes-turn";

/**
 * The turn a card asked for that no panel has taken yet. A closed panel hears no
 * event, and one that opened on the latest turn instead would offer Revert on
 * other files than the person asked to review.
 */
let waitingTurn: { machine: MachineKey; threadId: ThreadId; turnId: TurnId } | null = null;

export function requestChangesTurn(machine: MachineKey, threadId: ThreadId, turnId: TurnId): void {
  waitingTurn = { machine, threadId, turnId };
  window.dispatchEvent(new CustomEvent(CHANGES_SELECT_EVENT));
}

/** The turn waiting for this thread's panel, left waiting. */
export function waitingChangesTurn(machine: MachineKey, threadId: ThreadId | null): TurnId | null {
  return waitingTurn?.machine === machine && waitingTurn.threadId === threadId
    ? waitingTurn.turnId
    : null;
}

/**
 * Takes the turn waiting for this thread's panel, once. One that waited for
 * another thread is dropped: the person has moved on from it.
 */
export function takeChangesTurn(machine: MachineKey, threadId: ThreadId | null): TurnId | null {
  const turnId = waitingChangesTurn(machine, threadId);
  waitingTurn = null;
  return turnId;
}

export type RevertOutcome = "reverted" | "deleted" | "skipped" | "failed";

export type FileRevert = {
  path: string;
  outcome: RevertOutcome;
  message?: string;
};

export function totalLines(files: FsTurnFile[]): { added: number; removed: number } {
  return files.reduce(
    (totals, file) => ({
      added: totals.added + file.added,
      removed: totals.removed + file.removed,
    }),
    { added: 0, removed: 0 },
  );
}

/** The latest logged turn, which is what the panel shows by default. */
export function latestTurn(turns: Array<{ id: TurnId; label: string }>): TurnId | null {
  return turns.at(-1)?.id ?? null;
}

export function againstFor(
  mode: "agent" | "head",
  thread: Pick<ThreadSummary, "thread_id">,
  turnId: TurnId | null,
): DiffAgainst {
  return mode === "head"
    ? { kind: "head" }
    : {
        kind: "agent_turn",
        thread_id: thread.thread_id as ThreadId,
        turn_id: (turnId ?? "") as TurnId,
      };
}

export async function loadTurnChanges(
  request: ChangesRequest,
  thread: ChangesThread,
  turnId: TurnId,
): Promise<FsTurnChanges> {
  const response = await request({
    type: "fs_turn_changes",
    host: thread.host,
    workspace: thread.workspace_path,
    thread_id: thread.thread_id,
    turn_id: turnId,
  });
  if (response.type !== "fs_turn_changes") {
    throw new Error(i18n.t("thread:changes.errors.noChangeSet"));
  }
  return response.changes;
}

export async function loadFileDiff(
  request: ChangesRequest,
  thread: Pick<ThreadSummary, "host" | "workspace_path">,
  path: string,
  against: DiffAgainst,
): Promise<FsDiff | null> {
  const response = await request({
    type: "fs_diff",
    host: thread.host,
    workspace: thread.workspace_path,
    path,
    against,
  });
  return response.type === "fs_diff" ? response.diff : null;
}

/**
 * Whether what `diff` shows is the version of `file` that the list names: the one
 * rule for what Revert may discard, wherever the diff came from.
 *
 * A daemon with `hello.diff_etags` (`etags`) names the bytes it made the diff from,
 * and only that counts. A diff without a name is something to show. An older daemon
 * says nothing, so the diff counts as `asked`: what the list said when it was read.
 * A file over the read limit is never shown, so nobody has seen what would go.
 */
export function showsListed(
  diff: FsDiff,
  file: FsTurnFile,
  { etags, asked }: { etags: boolean; asked: boolean },
): boolean {
  if (diff.too_large) return false;
  if (!etags) return asked;
  if (diff.after_etag !== undefined) return diff.after_etag === file.after_etag;
  return file.after_etag === null && diff.after === null && !diff.binary;
}

/** How many diffs are asked for at once on one connection, however fast somebody scrolls. */
export const DIFF_CONCURRENCY = 4;

/**
 * How long a request keeps its place without an answer. Four that hang would else hold
 * back every comparison on that computer until they time out. Its answer still counts.
 */
export const DIFF_PLACE_MS = 3_000;

/** The line for one connection: how many requests are open, and what sends the next. */
export type DiffQueue = { open: number; next: () => void };

/**
 * Loads diffs for `paths` in list order, handing each to `onDiff` as it lands. All
 * calls with one `queue` share its {@link DIFF_CONCURRENCY} places, and the last call
 * has the line: what an earlier one still waited to send is not sent. A 300-file turn
 * used to send 300 requests at once down the one connection, ahead of everything else
 * the app asked for. A failed diff reads as `null`; `cancelled` stops further requests.
 */
export function loadDiffsBounded(
  paths: readonly string[],
  load: (path: string) => Promise<FsDiff | null>,
  onDiff: (path: string, diff: FsDiff | null) => void,
  cancelled: () => boolean,
  queue: DiffQueue,
): void {
  let at = 0;
  queue.next = () => {
    while (at < paths.length && queue.open < DIFF_CONCURRENCY && !cancelled()) {
      const path = paths[at++] as string;
      queue.open += 1;
      let hasPlace = true;
      const leave = () => {
        if (hasPlace) queue.open -= 1;
        hasPlace = false;
      };
      const timer = setTimeout(() => {
        leave();
        queue.next();
      }, DIFF_PLACE_MS);
      const land = (diff: FsDiff | null) => {
        clearTimeout(timer);
        leave();
        if (!cancelled()) onDiff(path, diff);
        queue.next();
      };
      load(path).then(land, () => land(null));
    }
  };
  queue.next();
}

/** The comparison a revert always uses: the state just before the turn. */
export function turnAgainst(thread: ChangesThread, turnId: TurnId): DiffAgainst {
  return againstFor("agent", thread, turnId);
}

/**
 * Whether the turn created the file, so reverting it deletes it.
 *
 * Only the snapshot's recorded absence (`baseline: "absent"`) is proof. A
 * null `before_etag` also covers a file that existed but was too large to
 * keep, and an older daemon sends no `baseline` at all: neither is ever
 * deleted.
 */
export function revertDeletes(file: FsTurnFile): boolean {
  return file.baseline === "absent" && file.after_etag !== null;
}

/**
 * Why Revert cannot act on a listed file, or `null` when it can.
 *
 * A file qualifies when the daemon has bytes it will write back
 * (`baseline: "present"`: the checkpoint's copy, or a first look at a file the
 * turn had not yet touched) or proof the turn created it
 * (`baseline: "absent"`, only from a File rewind checkpoint). The panel
 * disables the rest instead of offering a Revert that would skip them.
 */
export type RevertBlock = "update" | "noCopy" | "gone";

export function revertBlock(file: FsTurnFile): RevertBlock | null {
  if (file.baseline == null) return "update";
  if (file.baseline === "absent") return file.after_etag === null ? "gone" : null;
  if (file.baseline === "present" && file.before_etag !== null) return null;
  return "noCopy";
}

export function canRevert(file: FsTurnFile): boolean {
  return revertBlock(file) === null;
}

/** Whether the list can show the file as new (for the badge, not for a revert). */
export function shownAsNew(file: FsTurnFile): boolean {
  return file.baseline != null ? file.baseline === "absent" : file.before_etag === null;
}

function failed(path: string, error: unknown): FileRevert {
  const proto = toProtoError(error);
  return {
    path,
    outcome: "failed",
    message: [proto.message, proto.hint].filter(Boolean).join(" "),
  };
}

/**
 * Deletes a file the turn created, but only while it still holds the bytes
 * the panel listed. The daemon checks `base_etag` (hashing the whole file,
 * whatever its size) and refuses a symlinked path. The client refuses to send
 * the delete at all to a daemon that does not report `guarded_delete`, since
 * an older one would ignore the etag and trash whatever is there.
 */
async function deleteCreated(
  request: ChangesRequest,
  thread: ChangesThread,
  file: FsTurnFile,
  turnId: TurnId,
): Promise<FileRevert> {
  const shown = file.after_etag;
  if (shown === null) {
    return {
      path: file.path,
      outcome: "skipped",
      message: i18n.t("thread:changes.errors.alreadyGone"),
    };
  }
  let response: ResponseBody;
  try {
    response = await request({
      type: "fs_delete",
      host: thread.host,
      workspace: thread.workspace_path,
      path: file.path,
      base_etag: shown,
      revert: turnAgainst(thread, turnId),
    });
  } catch (error) {
    if (toProtoError(error).code !== "not_found") throw error;
    return {
      path: file.path,
      outcome: "skipped",
      message: i18n.t("thread:changes.errors.alreadyGone"),
    };
  }
  return response.type === "fs_deleted"
    ? { path: file.path, outcome: "deleted" }
    : { path: file.path, outcome: "failed", message: i18n.t("thread:changes.errors.notDeleted") };
}

/**
 * Reverts one file to the state it had just before `turnId`.
 *
 * The target is always the turn's own snapshot, whatever comparison the
 * panel is showing: with "vs HEAD", HEAD's bytes would also discard earlier
 * turns' and the person's uncommitted work, and a file an earlier turn
 * created would read as new and be deleted. Whether the revert deletes is
 * the turn's own checkpoint fact (`baseline === "absent"`), never a diff's. Every write
 * and delete carries the etag the panel listed, so a file changed since is
 * left alone and reported. So is one over the read limit, of which no lines were
 * shown: the turn's diff is read for a delete as well, only to know its size.
 *
 * `shown` is a diff the panel already holds; it is reused only when it is
 * this turn's diff, and otherwise the turn's diff is fetched.
 */
export async function revertFile(
  request: ChangesRequest,
  thread: ChangesThread,
  turnId: TurnId,
  file: FsTurnFile,
  shown: FsDiff | null,
): Promise<FileRevert> {
  try {
    const isCreated = file.baseline === "absent" && file.before_etag === null;
    if (!isCreated && (file.baseline !== "present" || file.before_etag === null)) {
      // No pre-turn bytes and no proof the turn created the file: too large
      // to keep, a lost blob, or an older daemon that cannot say.
      return {
        path: file.path,
        outcome: "skipped",
        message: i18n.t(
          file.baseline == null
            ? "thread:changes.errors.unknownBase"
            : "thread:changes.errors.noSnapshot",
        ),
      };
    }
    const against = turnAgainst(thread, turnId);
    const resolved =
      shown && shown.path === file.path && sameAgainst(shown.against, against)
        ? shown
        : await loadFileDiff(request, thread, file.path, against);
    if (!resolved || resolved.path !== file.path || !sameAgainst(resolved.against, against)) {
      return {
        path: file.path,
        outcome: "skipped",
        message: i18n.t("thread:changes.errors.noDiff"),
      };
    }
    // Also where no diff was on screen: from the IDE, or one of all.
    if (resolved.too_large) {
      return {
        path: file.path,
        outcome: "skipped",
        message: i18n.t("thread:changes.errors.tooLarge"),
      };
    }
    if (isCreated) return await deleteCreated(request, thread, file, turnId);
    if (resolved.binary) {
      return {
        path: file.path,
        outcome: "skipped",
        message: i18n.t("thread:changes.errors.binary"),
      };
    }
    if (resolved.before === null || resolved.baseline === "unavailable") {
      // The file existed before the turn but its bytes were not kept (or are
      // too large to send): there is nothing safe to put back.
      return {
        path: file.path,
        outcome: "skipped",
        message: i18n.t("thread:changes.errors.noSnapshot"),
      };
    }
    const response = await request({
      type: "fs_write",
      host: thread.host,
      workspace: thread.workspace_path,
      path: file.path,
      content: resolved.before,
      revert: against,
      // `null` when the turn deleted the file: write only while it is still gone.
      base_etag: file.after_etag,
    });
    if (response.type !== "fs_written") {
      return {
        path: file.path,
        outcome: "failed",
        message: i18n.t("thread:changes.errors.notWritten"),
      };
    }
    return response.result.conflict
      ? {
          path: file.path,
          outcome: "failed",
          message: i18n.t("thread:changes.errors.conflict"),
        }
      : { path: file.path, outcome: "reverted" };
  } catch (error) {
    return failed(file.path, error);
  }
}

function sameAgainst(a: DiffAgainst, b: DiffAgainst): boolean {
  return (
    a.kind === "agent_turn" &&
    b.kind === "agent_turn" &&
    a.thread_id === b.thread_id &&
    a.turn_id === b.turn_id
  );
}

/**
 * What one confirmation reverts, frozen when the dialog opens: the thread
 * (so its host and workspace), the turn, and each file with the etags the
 * person reviewed. Those are the ones the diff on screen was read for: a file
 * whose diff is still of an earlier version is not in it. A reload or turn switch
 * while the dialog is open changes the panel, never the plan, and the daemon
 * refuses any file whose bytes no longer match.
 */
export type RevertPlan = {
  owner: MachineRef;
  thread: ChangesThread;
  turnId: TurnId;
  files: FsTurnFile[];
  /** Files left out because the diff on screen is of an earlier version. */
  moved: number;
  /** Of `files`, those whose changes the panel has not shown yet: the question says so. */
  unseen: number;
  scope: "all" | "file";
};

/** Reverts every file, continuing after failures, and reports each outcome. */
export async function revertFiles(
  request: ChangesRequest,
  thread: ChangesThread,
  turnId: TurnId,
  files: FsTurnFile[],
  shown: Record<string, FsDiff | null>,
): Promise<FileRevert[]> {
  const results: FileRevert[] = [];
  for (const file of files) {
    results.push(await revertFile(request, thread, turnId, file, shown[file.path] ?? null));
  }
  return results;
}
