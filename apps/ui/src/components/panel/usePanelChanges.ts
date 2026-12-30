import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { recallTurnDiff, rememberTurnDiff, turnDiffKey } from "@/features/changes/diffCache";
import {
  againstFor,
  CHANGES_SELECT_EVENT,
  type ChangesThread,
  canRevert,
  type DiffQueue,
  type FileRevert,
  loadDiffsBounded,
  loadFileDiff,
  loadTurnChanges,
  type RevertPlan,
  revertFiles,
  showsListed,
  takeChangesTurn,
  waitingChangesTurn,
} from "@/features/changes/store";
import type { FsDiff, FsTurnChanges, FsTurnFile, ThreadSummary, TurnId } from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { toProtoError } from "@/lib/client/errors";
import { useWorkspaceUpdates } from "@/lib/client/useWorkspaceUpdates";
import { formatNumber, i18n, useActiveLocale } from "@/lib/i18n";
import {
  frontMachine,
  type MachineRef,
  machineRef,
  onConnectionReady,
  pushToast,
  sliceFor,
  useApp,
} from "@/lib/store/appStore";
import { pageOwner } from "@/lib/store/pageOwner";
import { isRealTurn, latestRealTurn, type StreamTurn } from "@/lib/store/projection";

export type ChangeMode = "agent" | "head";

/**
 * Which files' diffs the view on screen draws: every file, those scrolled near
 * the view so far (the desktop panel's diff stream, which reports them through
 * `showNear`), one file (the phone sheet; `null` is the first), or none
 * (another tab, or the IDE, which reads files itself). Diffs nobody draws are
 * never requested.
 */
export type DiffsWanted = "all" | "near" | "none" | { path: string | null };

export type PanelChanges = {
  turns: Array<{ id: TurnId; label: string }>;
  turnId: TurnId | null;
  selectTurn: (turnId: TurnId | null) => void;
  mode: ChangeMode;
  setMode: (mode: ChangeMode) => void;
  /** The listed turn's files, only while they are the selected turn's. */
  changes: FsTurnChanges | null;
  /**
   * The diffs read so far, `null` for one that could not be. A path that is
   * missing has not been read yet; one that is there stays while it is read again.
   */
  diffs: Record<string, FsDiff | null>;
  /** A list the person waits for: the first, or a reload they asked for. */
  loading: boolean;
  diffsLoading: boolean;
  /** The files that were at or near the view so far, for `wanted: "near"`. */
  near: ReadonlySet<string>;
  /** Says that these files are at or near the view. */
  showNear: (paths: readonly string[]) => void;
  error: string | null;
  added: number;
  removed: number;
  /**
   * Whether Revert may act: the list on screen is the selected thread and
   * turn's, and no reload the person waits for is in flight.
   */
  actionable: boolean;
  /**
   * Files whose diff on screen is of another version than the list, by
   * {@link showsListed}: the new diff is on its way, could not be read, or the file
   * is too large to show. Revert waits for it, since it would discard edits nobody
   * was shown.
   */
  moved: ReadonlySet<string>;
  /**
   * Freezes what a confirmation shows (one file, or every listed file Revert
   * can act on) so the revert runs on exactly that, whatever the panel loads
   * meanwhile. `null` while the panel is not actionable or no file qualifies.
   */
  planRevert: (path?: string) => RevertPlan | null;
  runRevert: (plan: RevertPlan) => Promise<void>;
  reload: () => void;
};

/** Refreshes while an agent works start at least this far apart. */
export const REFRESH_MS = 2_000;

const NO_DIFFS: Record<string, FsDiff | null> = {};
const NO_VERSIONS: Record<string, string> = {};
const NO_PATHS: ReadonlySet<string> = new Set();

/**
 * What the agent has done so far, as one string: it changes when a tool call
 * ends, when the turn ends and when a new one starts, and not for a streamed
 * token or an agent state. Those are the moments files may have changed.
 */
function workDone(turns: readonly StreamTurn[] | undefined): string {
  const turn = latestRealTurn(turns);
  if (!turn) return "";
  let ended = 0;
  for (const item of turn.items) {
    if (item.kind === "tool" && item.toolCall.status !== "running") ended += 1;
  }
  return `${turn.id}|${turn.status}|${ended}`;
}

function isRunning(work: string): boolean {
  return work.split("|")[1] === "running";
}

/** The version of a file the list names. */
function versionOf(file: FsTurnFile): string {
  return JSON.stringify([file.before_etag, file.after_etag, file.baseline]);
}

/** The same diff read again, which then draws nothing. */
function sameDiff(a: FsDiff | null | undefined, b: FsDiff | null): boolean {
  return (
    !!a &&
    !!b &&
    a.before === b.before &&
    a.after === b.after &&
    a.label === b.label &&
    a.note === b.note &&
    a.binary === b.binary &&
    a.too_large === b.too_large &&
    a.old_path === b.old_path &&
    a.baseline === b.baseline &&
    a.after_etag === b.after_etag
  );
}

function sameChanges(a: FsTurnChanges, b: FsTurnChanges): boolean {
  return (
    a.thread_id === b.thread_id &&
    a.turn_id === b.turn_id &&
    a.complete === b.complete &&
    a.note === b.note &&
    a.files.length === b.files.length &&
    a.files.every((file, index) => {
      const other = b.files[index];
      return (
        other !== undefined &&
        file.path === other.path &&
        file.added === other.added &&
        file.removed === other.removed &&
        file.before_etag === other.before_etag &&
        file.after_etag === other.after_etag &&
        file.baseline === other.baseline
      );
    })
  );
}

type LoadedChanges = { changes: FsTurnChanges; owner: MachineRef; thread: ChangesThread };

/** `next`, or `current` itself when it says the same, so nothing is drawn again. */
function landed(current: LoadedChanges | null, next: LoadedChanges): LoadedChanges {
  if (!current || !sameChanges(current.changes, next.changes)) return next;
  const { owner, thread } = current;
  return owner.machine === next.owner.machine &&
    owner.client === next.owner.client &&
    thread === next.thread
    ? current
    : { ...next, changes: current.changes };
}

/**
 * The right panel's Changes tab reads the same daemon data the IDE shows:
 * the files for one logged turn, plus a per-file diff against either the
 * agent's snapshot or HEAD. Both scopes are one click apart, as in the design.
 *
 * It reads again on purpose (ADR-294): when a tool call or the turn ended, a
 * connection came back, or its tab is opened, and only while `live`. What is on
 * screen stays until the answer lands, and only files that moved are read.
 */
export function usePanelChanges(
  thread: ThreadSummary | null,
  wanted: DiffsWanted = "all",
  /** Something on screen shows the list, or a count from it that must stay fresh. */
  live = wanted !== "none",
): PanelChanges {
  const threadId = thread?.thread_id ?? null;
  const host = thread?.host;
  const workspace = thread?.workspace_path;
  // The summary itself is a new object for every agent state; this is not.
  const place = useMemo(
    () =>
      threadId === null
        ? null
        : ({ thread_id: threadId, host, workspace_path: workspace } as ChangesThread),
    [threadId, host, workspace],
  );
  const machine = useApp(frontMachine);
  const keeper = useApp((state) => pageOwner(frontMachine(state)));
  // Strings, so a streamed token, which makes a new log, draws nothing here.
  const turnIds = useApp((state) =>
    threadId
      ? (state.logs[threadId]?.turns ?? [])
          .filter(isRealTurn)
          .map((turn) => turn.id)
          .join("\n")
      : "",
  );
  const work = useApp((state) => (threadId ? workDone(state.logs[threadId]?.turns) : ""));
  const reported = useApp((state) =>
    threadId ? (latestRealTurn(state.logs[threadId]?.turns)?.changes ?? null) : null,
  );
  // The labels are worded when the list is built, so a language switch rebuilds it.
  const locale = useActiveLocale();
  // biome-ignore lint/correctness/useExhaustiveDependencies: the locale words the labels.
  const turns = useMemo(
    () =>
      (turnIds === "" ? [] : turnIds.split("\n")).map((id, index) => ({
        id: id as TurnId,
        label: i18n.t("thread:changes.turnNumber", { number: formatNumber(index + 1) }),
      })),
    [turnIds, locale],
  );

  // null follows the latest turn. After a rewind, wait for an explicit pick.
  // A card in the stream may have asked for one while the panel was closed.
  const [pickedTurn, setPickedTurn] = useState<TurnId | null | undefined>(() =>
    waitingChangesTurn(machine, threadId),
  );
  const [mode, setMode] = useState<ChangeMode>("agent");
  const [loaded, setLoaded] = useState<LoadedChanges | null>(null);
  /** Counts the lists that landed, the same ones again included. */
  const [round, setRound] = useState(0);
  const [reading, setReading] = useState<"load" | "refresh" | null>(null);
  const [diffsLoading, setDiffsLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);
  /** Bumped when files may have changed with no agent work to show for it. */
  const [recheck, setRecheck] = useState(0);

  const latestTurn = turns.at(-1)?.id ?? null;
  const selected = pickedTurn === null ? latestTurn : pickedTurn;
  const turnId = turns.find((turn) => turn.id === selected)?.id ?? null;
  useEffect(() => {
    if (pickedTurn != null && turnId === null) setPickedTurn(undefined);
  }, [pickedTurn, turnId]);
  const changes = loaded?.changes;
  const owner = loaded?.owner;

  // Only a list that is the selected thread and turn's is shown and acted
  // on. Between picking another turn (or a new turn starting) and its list
  // arriving, the old list would revert the wrong turn's files.
  const listed =
    changes &&
    changes.thread_id === threadId &&
    changes.turn_id === turnId &&
    loaded?.thread.workspace_path === workspace &&
    loaded?.thread.host === host &&
    owner?.machine === machine
      ? changes
      : null;

  // A different thread starts from its latest logged turn again, unless the
  // stream's change-set card asked for one of its turns, before or from now on.
  const pickedFor = useRef<string | null>(null);
  useEffect(() => {
    const owner = JSON.stringify([machine, threadId]);
    const select = () => {
      const asked = takeChangesTurn(machine, threadId);
      if (asked) setPickedTurn(asked);
      return asked !== null;
    };
    // The same thread again is this effect run twice, not a change.
    if (!select() && pickedFor.current !== owner) setPickedTurn(null);
    pickedFor.current = owner;
    window.addEventListener(CHANGES_SELECT_EVENT, select);
    return () => window.removeEventListener(CHANGES_SELECT_EVENT, select);
  }, [threadId, machine]);

  /** Numbers the reads: only the newest one's answer counts. */
  const run = useRef(0);
  /** What was known when the newest list was asked for. */
  const asked = useRef({ at: 0, work: "", recheck: 0 });
  /** The next read is because a file moved after its list; it may go on moving. */
  const chasing = useRef(false);
  const now = useLatest({ work, recheck });

  const read = useCallback(
    (kind: "load" | "refresh") => {
      run.current += 1;
      const id = run.current;
      const source = place && turnId ? machineRef(machine) : null;
      if (!source || !place || !turnId) {
        setLoaded(null);
        setReading(null);
        setError(null);
        return;
      }
      asked.current = { at: Date.now(), ...now.current };
      chasing.current = false;
      setReading(kind);
      if (kind === "load") setError(null);
      loadTurnChanges((request) => source.client.request(request), place, turnId)
        .then((next) => {
          if (run.current !== id) return;
          setLoaded((current) => landed(current, { changes: next, owner: source, thread: place }));
          setRound((value) => value + 1);
          setReading(null);
          setError(null);
        })
        .catch((cause: unknown) => {
          if (run.current !== id) return;
          setReading(null);
          // Nobody asked for a refresh, so one that fails leaves the list as
          // it is. The next change or connection asks again.
          if (kind === "refresh") return;
          setLoaded(null);
          setError(toProtoError(cause).message);
        });
    },
    [machine, place, turnId],
  );

  // `nonce` is the explicit reload trigger; it is intentionally not read here.
  // biome-ignore lint/correctness/useExhaustiveDependencies: nonce is a reload trigger
  useEffect(() => {
    read("load");
    return () => {
      run.current += 1;
    };
  }, [read, nonce]);

  // Files can change with no turn running: while the connection was away, and
  // while nothing here was looking (an edit in the IDE, another thread).
  useEffect(() => onConnectionReady(() => setRecheck((value) => value + 1)), []);
  const wantedKey = typeof wanted === "string" ? wanted : `path:${wanted.path ?? ""}`;
  const showing = !live ? 0 : wantedKey === "none" ? 1 : 2;
  const showed = useRef(showing);
  useEffect(() => {
    if (showing > showed.current) setRecheck((value) => value + 1);
    showed.current = showing;
  }, [showing]);

  // A commit moves every diff against HEAD, and no file.
  useWorkspaceUpdates(
    null,
    workspace ?? "",
    live && wantedKey !== "none" && mode === "head",
    (update) => {
      if (update.kind === "git_status_changed") setRecheck((value) => value + 1);
    },
    // The connection that is back has asked for all of it already.
    () => undefined,
  );

  // What is on screen stays while the next answer is on its way: a list, and
  // what went wrong instead of one.
  const hasAnswer = listed !== null || error !== null;
  const hasList = listed !== null;
  useEffect(() => {
    // One read at a time, diffs included: a refresh never cuts off the last
    // one's, or the files at the end of a long list would never arrive.
    if (reading || diffsLoading || !place || !turnId) return;
    const before = asked.current;
    const returned = before.recheck !== recheck;
    if (before.work === work && !returned) return;
    // Hidden, one list is enough for the tab's count.
    if (!live && (hasList || !returned)) return;
    const paced = isRunning(work) || chasing.current;
    const wait = paced ? Math.max(0, before.at + REFRESH_MS - Date.now()) : 0;
    const timer = setTimeout(() => read(hasAnswer ? "refresh" : "load"), wait);
    return () => clearTimeout(timer);
  }, [reading, diffsLoading, place, turnId, work, recheck, live, hasList, hasAnswer, read]);

  // A turn that ends reports its files itself, which keeps a hidden tab's
  // count right without a request. The tab still reads them when it opens.
  useEffect(() => {
    if (live || !place || !reported || reported.turn_id !== turnId) return;
    if (asked.current.work === work) return;
    const source = machineRef(machine);
    if (!source) return;
    // A list still on its way was asked for before this and says less.
    run.current += 1;
    setReading(null);
    setError(null);
    setLoaded((current) => landed(current, { changes: reported, owner: source, thread: place }));
  }, [live, place, reported, turnId, work, machine]);

  // Files stay wanted once they were near: scrolling back shows them at once.
  const nearScope = JSON.stringify([keeper, threadId, turnId]);
  const [nearSeen, setNearSeen] = useState({ scope: "", paths: NO_PATHS });
  const near = nearSeen.scope === nearScope ? nearSeen.paths : NO_PATHS;
  const showNear = useCallback(
    (paths: readonly string[]) =>
      setNearSeen((current) => {
        const seen = current.scope === nearScope ? current.paths : NO_PATHS;
        if (paths.every((path) => seen.has(path))) return current;
        // The newest first: that is where the reader is by now.
        return { scope: nearScope, paths: new Set([...paths, ...seen]) };
      }),
    [nearScope],
  );

  // The diffs on screen belong to one comparison: its thread, turn and mode.
  const scope = JSON.stringify([keeper, machine, threadId, host, workspace, turnId, mode]);
  /** `versions`: what each of these diffs was read for, by {@link versionOf}. */
  const [kept, setKept] = useState({ scope: "", diffs: NO_DIFFS, versions: NO_VERSIONS });
  const diffs = kept.scope === scope ? kept.diffs : NO_DIFFS;
  const etags = owner?.client.diffEtagsSupported === true;
  // Where no diff is drawn (the IDE), the list is what the person sees.
  const moved = useMemo(() => {
    const files = wantedKey === "none" || kept.scope !== scope ? [] : (listed?.files ?? []);
    const paths = files
      .filter((file) => {
        const diff = kept.diffs[file.path];
        const asked = kept.versions[file.path] === versionOf(file);
        // Null could not be read; none yet is on its way, or is not near the view.
        if (diff === undefined) return false;
        return diff === null || !showsListed(diff, file, { etags, asked });
      })
      .map((file) => file.path);
    return paths.length === 0 ? NO_PATHS : new Set(paths);
  }, [wantedKey, kept, scope, listed, etags]);
  /**
   * Per path, the version of the file its diff was read for. The diff of an older
   * daemon does not say which bytes it read: while an agent works, a file can
   * change after its list and be changed back before the next. So one read then is
   * `passing`, good until the turn has ended, and read once more after that. One
   * that is `proven` names the version the list does.
   */
  const have = useRef({
    scope: "",
    read: new Map<string, { version: string; passing: boolean; proven: boolean }>(),
    /** The list a file's diff was not read for; the next one retries. */
    failed: new Map<string, number>(),
    /** The versions that a list was read again for, each once. */
    chased: new Set<string>(),
  });
  /** Where the diffs of every comparison stand in line, for each connection. */
  const line = useRef(new WeakMap<object, DiffQueue>());
  /** Reads on their way, by comparison and version: a longer list joins them. */
  const reads = useRef(new Map<string, { work: string; diff: Promise<FsDiff | null> }>());
  useEffect(() => {
    if (!owner || !place || !listed || listed.files.length === 0 || wantedKey === "none") {
      setDiffsLoading(false);
      return;
    }
    if (have.current.scope !== scope) {
      have.current = {
        scope,
        read: new Map(),
        failed: new Map(),
        chased: new Set(),
      };
    }
    const { read: done, failed, chased } = have.current;
    const files = new Map(listed.files.map((file) => [file.path, file]));
    for (const path of done.keys()) if (!files.has(path)) done.delete(path);
    // An etag names a file's bytes, but says nothing about HEAD's: a commit
    // moves every diff against it, so those are read again with each list.
    const version = (file: FsTurnFile) =>
      mode === "head" ? `${versionOf(file)}\n${round}` : versionOf(file);
    const drawn =
      wantedKey === "all"
        ? listed.files
        : wantedKey === "near"
          ? [...near].flatMap((path) => files.get(path) ?? [])
          : [listed.files.find((file) => `path:${file.path}` === wantedKey) ?? listed.files[0]];
    const working = isRunning(now.current.work);
    const isRead = (file: FsTurnFile) => {
      const last = done.get(file.path);
      if (last?.version !== version(file)) return false;
      return etags ? last.proven : working || !last.passing;
    };
    const stale = drawn.flatMap((file) =>
      file && !isRead(file) && failed.get(file.path) !== round ? [file.path] : [],
    );
    const keyOf = (file: FsTurnFile) =>
      mode === "agent" ? turnDiffKey(keeper, place, listed.turn_id, file) : null;
    // A diff shown before stands in until the daemon's answer lands. It is of no
    // version: what an older daemon made it from, nobody knows any more.
    const lately = stale.flatMap((path) => {
      const file = files.get(path);
      const key = file && keyOf(file);
      const diff = key ? recallTurnDiff(key)?.diff : null;
      return file && diff ? [{ path, diff }] : [];
    });
    // Files that left the list go; every other diff stays until its new one lands.
    setKept((current) => {
      const { diffs: shown, versions } =
        current.scope === scope ? current : { diffs: NO_DIFFS, versions: NO_VERSIONS };
      const paths = Object.keys(shown);
      const still = paths.filter((path) => files.has(path));
      const fill = lately.filter(({ path }) => !shown[path]);
      if (current.scope === scope && still.length === paths.length && fill.length === 0) {
        return current;
      }
      return {
        scope,
        diffs: Object.fromEntries([
          ...still.map((path) => [path, shown[path] ?? null]),
          ...fill.map(({ path, diff }) => [path, diff]),
        ]),
        versions: Object.fromEntries([
          ...still.map((path) => [path, versions[path] ?? ""]),
          ...fill.map(({ path }) => [path, ""]),
        ]),
      };
    });
    if (stale.length === 0) {
      setDiffsLoading(false);
      return;
    }
    let cancelled = false;
    const against = againstFor(mode, place, listed.turn_id);
    setDiffsLoading(true);
    /** What the agent had done when each read here began. */
    const began = new Map<string, string>();
    let left = stale.length;
    const onDiff = (path: string, diff: FsDiff | null) => {
      const file = files.get(path);
      if (diff && file) {
        const since = began.get(path) ?? "";
        const seen = JSON.stringify([path, file.after_etag, diff.after_etag]);
        // Of a file too large to show no daemon names the version. The next list asks
        // once more, as it can have grown only for a moment; then that is the answer.
        const proven = diff.too_large
          ? chased.has(seen)
          : etags && showsListed(diff, file, { etags, asked: true });
        const passing = etags ? !proven : isRunning(since) || since !== now.current.work;
        const key = keyOf(file);
        if (key) rememberTurnDiff(key, diff, passing || diff.too_large);
        if (proven || !(etags || diff.too_large))
          done.set(path, { version: version(file), passing, proven });
        else {
          // It moved after its list, which is behind now: both are read again. What
          // was read before is not on screen any more, so it counts no longer.
          done.delete(path);
          failed.set(path, round);
          if (!chased.has(seen)) {
            chased.add(seen);
            if (!diff.too_large) {
              chasing.current = true;
              setRecheck((value) => value + 1);
            }
          }
        }
      } else failed.set(path, round);
      const readFor = file ? versionOf(file) : "";
      setKept((current) => {
        if (current.scope !== scope) return current;
        // A failed read never takes away a diff that is on screen, which then
        // stays the one of the version it was read for.
        if (!diff && path in current.diffs) return current;
        const isSame = sameDiff(current.diffs[path], diff);
        if (isSame && current.versions[path] === readFor) return current;
        return {
          scope,
          diffs: isSame ? current.diffs : { ...current.diffs, [path]: diff },
          versions: { ...current.versions, [path]: readFor },
        };
      });
      left -= 1;
      if (left === 0) setDiffsLoading(false);
    };
    const keyFor = (path: string) => {
      const file = files.get(path);
      return `${scope}\n${path}\n${file ? version(file) : ""}`;
    };
    // One on its way has its place already. One that began before the agent's last
    // step may be older than it, and is asked for again.
    const waiting = stale.filter((path) => {
      const under = reads.current.get(keyFor(path));
      if (under?.work !== now.current.work) return true;
      began.set(path, under.work);
      const land = (diff: FsDiff | null) => {
        if (!cancelled) onDiff(path, diff);
      };
      under.diff.then(land, () => land(null));
      return false;
    });
    const queue = line.current.get(owner.client) ?? { open: 0, next: () => undefined };
    line.current.set(owner.client, queue);
    loadDiffsBounded(
      waiting,
      (path) => {
        const key = keyFor(path);
        const { work: since } = now.current;
        began.set(path, since);
        const reading = {
          work: since,
          diff: loadFileDiff((request) => owner.client.request(request), place, path, against),
        };
        reads.current.set(key, reading);
        const over = () => {
          if (reads.current.get(key) === reading) reads.current.delete(key);
        };
        reading.diff.then(over, over);
        return reading.diff;
      },
      onDiff,
      () => cancelled,
      queue,
    );
    return () => {
      cancelled = true;
    };
  }, [owner, keeper, place, listed, mode, wantedKey, near, round, scope, etags]);

  const reload = useCallback(() => setNonce((value) => value + 1), []);

  const report = useCallback(
    (results: FileRevert[], total: number, source: MachineRef) => {
      const done = results.filter(
        (result) => result.outcome === "reverted" || result.outcome === "deleted",
      ).length;
      const failed = results.filter(
        (result) => result.outcome === "failed" || result.outcome === "skipped",
      );
      pushToast({
        title:
          done === total
            ? i18n.t("thread:changes.reverted", { count: done })
            : i18n.t("thread:changes.revertedSome", { done, total }),
        ...(failed.length > 0
          ? {
              description: failed
                .slice(0, 2)
                .map(
                  (result) =>
                    `${result.path}: ${result.message ?? i18n.t("thread:changes.failed")}`,
                )
                .join(" · "),
            }
          : {}),
        variant: done > 0 ? "success" : "error",
      });
      if (frontMachine() === source.machine && machineRef(source.machine)?.client === source.client)
        reload();
    },
    [reload],
  );

  // A refresh nobody asked for does not switch Revert off: the plan is what the
  // list says, and the daemon refuses a file whose bytes moved since. Only a file
  // whose diff is behind the list waits for the new diff (`moved`).
  const loading = reading === "load";
  const actionable = listed !== null && !loading;
  const listedFor = loaded?.thread;

  const planRevert = useCallback(
    (path?: string): RevertPlan | null => {
      if (
        !actionable ||
        !listed ||
        !listedFor ||
        !owner ||
        machineRef(owner.machine)?.client !== owner.client
      )
        return null;
      // Only files Revert can act on: the count the person confirms is the
      // count that will change.
      const able = listed.files.filter(
        (file) => canRevert(file) && (path === undefined || file.path === path),
      );
      const files = able.filter((file) => !moved.has(file.path));
      if (files.length === 0) return null;
      return {
        owner,
        thread: listedFor,
        turnId: listed.turn_id,
        files,
        moved: able.length - files.length,
        // Where no diff is drawn (the IDE), what was opened in its editor or diff counts.
        unseen: files.filter(({ path }) =>
          wantedKey === "none" ? !near.has(path) : diffs[path] === undefined,
        ).length,
        scope: path === undefined ? "all" : "file",
      };
    },
    [actionable, listed, listedFor, owner, moved, wantedKey, diffs, near],
  );

  // The diff cache belongs to the live panel. Fetch the plan's own turn
  // diff on its original client, including after a focus change.
  const runRevert = useCallback(
    async (plan: RevertPlan) => {
      const { machine, client } = plan.owner;
      const results = await revertFiles(
        async (request) => {
          const slice = sliceFor(frontMachine() === machine ? null : machine);
          const turns = slice?.logs[plan.thread.thread_id]?.turns;
          if (
            machineRef(machine)?.client !== client ||
            !turns?.some((turn) => isRealTurn(turn) && turn.id === plan.turnId)
          ) {
            throw new Error(i18n.t("thread:changes.errors.stalePlan"));
          }
          return client.request(request);
        },
        plan.thread,
        plan.turnId,
        plan.files,
        {},
      );
      report(results, plan.files.length, plan.owner);
    },
    [report],
  );

  const added = listed?.files.reduce((sum, file) => sum + file.added, 0) ?? 0;
  const removed = listed?.files.reduce((sum, file) => sum + file.removed, 0) ?? 0;

  return {
    turns,
    turnId,
    selectTurn: setPickedTurn,
    mode,
    setMode,
    changes: listed,
    diffs,
    loading,
    diffsLoading,
    near,
    showNear,
    error,
    added,
    removed,
    actionable,
    moved,
    planRevert,
    runRevert,
    reload,
  };
}
