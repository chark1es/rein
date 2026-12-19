import { useCallback, useEffect, useMemo, useState } from "react";

import {
  againstFor,
  CHANGES_SELECT_EVENT,
  canRevert,
  type FileRevert,
  loadDiffsBounded,
  loadFileDiff,
  loadTurnChanges,
  type RevertPlan,
  revertFiles,
} from "@/features/changes/store";
import type { FsDiff, FsTurnChanges, ThreadSummary, TurnId } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { formatNumber, i18n, useActiveLocale } from "@/lib/i18n";
import {
  frontMachine,
  type MachineRef,
  machineRef,
  pushToast,
  sliceFor,
  useApp,
} from "@/lib/store/appStore";
import { isRealTurn, latestRealTurn } from "@/lib/store/projection";

export type ChangeMode = "agent" | "head";

/**
 * Which files' diffs the view on screen draws: every file (the desktop
 * panel's diff stream), one file (the phone sheet; `null` is the first), or
 * none (another tab, or the IDE, which reads files itself). Diffs nobody
 * draws are never requested.
 */
export type DiffsWanted = "all" | "none" | { path: string | null };

export type PanelChanges = {
  turns: Array<{ id: TurnId; label: string }>;
  turnId: TurnId | null;
  selectTurn: (turnId: TurnId | null) => void;
  mode: ChangeMode;
  setMode: (mode: ChangeMode) => void;
  /** The listed turn's files, only while they are the selected turn's. */
  changes: FsTurnChanges | null;
  diffs: Record<string, FsDiff | null>;
  loading: boolean;
  diffsLoading: boolean;
  error: string | null;
  added: number;
  removed: number;
  /**
   * Whether Revert may act: the list on screen is the selected thread and
   * turn's, and no reload of it is in flight.
   */
  actionable: boolean;
  /**
   * Freezes what a confirmation shows (one file, or every listed file Revert
   * can act on) so the revert runs on exactly that, whatever the panel loads
   * meanwhile. `null` while the panel is not actionable or no file qualifies.
   */
  planRevert: (path?: string) => RevertPlan | null;
  runRevert: (plan: RevertPlan) => Promise<void>;
  reload: () => void;
};

/**
 * The right panel's Changes tab reads the same daemon data the IDE shows:
 * the files for one logged turn, plus a per-file diff against either the
 * agent's snapshot or HEAD. Both scopes are one click apart, as in the design.
 */
export function usePanelChanges(
  thread: ThreadSummary | null,
  wanted: DiffsWanted = "all",
): PanelChanges {
  const threadId = thread?.thread_id ?? null;
  const machine = useApp(frontMachine);
  const log = useApp((state) => (threadId ? state.logs[threadId] : undefined));
  // The labels are worded when the list is built, so a language switch rebuilds it.
  const locale = useActiveLocale();
  // biome-ignore lint/correctness/useExhaustiveDependencies: the locale words the labels.
  const turns = useMemo(
    () =>
      (log?.turns ?? []).filter(isRealTurn).map((turn, index) => ({
        id: turn.id,
        label: i18n.t("thread:changes.turnNumber", { number: formatNumber(index + 1) }),
      })),
    [log?.turns, locale],
  );

  // null follows the latest turn. After a rewind, wait for an explicit pick.
  const [pickedTurn, setPickedTurn] = useState<TurnId | null | undefined>(null);
  const [mode, setMode] = useState<ChangeMode>("agent");
  const [loaded, setLoaded] = useState<{
    changes: FsTurnChanges;
    owner: MachineRef;
    thread: ThreadSummary;
  } | null>(null);
  const [diffs, setDiffs] = useState<Record<string, FsDiff | null>>({});
  const [loading, setLoading] = useState(false);
  const [diffsLoading, setDiffsLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [nonce, setNonce] = useState(0);

  const latestTurn = latestRealTurn(log?.turns)?.id ?? null;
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
    loaded?.thread.workspace_path === thread?.workspace_path &&
    loaded?.thread.host === thread?.host &&
    owner?.machine === machine
      ? changes
      : null;

  // A different thread starts from its latest logged turn again.
  // biome-ignore lint/correctness/useExhaustiveDependencies: reset when the selection changes, not when the setter identity does.
  useEffect(() => {
    setPickedTurn(null);
  }, [threadId, machine]);

  // The stream's change-set card asks for one turn through a window event.
  useEffect(() => {
    const select = (event: Event) => {
      const detail = (event as CustomEvent<{ turnId: TurnId | null }>).detail;
      setPickedTurn(detail?.turnId ?? null);
    };
    window.addEventListener(CHANGES_SELECT_EVENT, select);
    return () => window.removeEventListener(CHANGES_SELECT_EVENT, select);
  }, []);

  // `nonce` is the explicit reload trigger; it is intentionally not read here.
  // biome-ignore lint/correctness/useExhaustiveDependencies: nonce is a reload trigger
  useEffect(() => {
    const source = thread && turnId ? machineRef(machine) : null;
    if (!source || !thread || !turnId) {
      setLoaded(null);
      setDiffs({});
      setLoading(false);
      setError(null);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setError(null);
    loadTurnChanges((request) => source.client.request(request), thread, turnId)
      .then((next) => {
        if (cancelled) return;
        setLoaded({ changes: next, owner: source, thread });
        setLoading(false);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        setLoaded(null);
        setLoading(false);
        setError(toProtoError(cause).message);
      });
    return () => {
      cancelled = true;
    };
  }, [machine, thread, turnId, nonce]);

  // A string, so a fresh `{ path }` object each render does not reload.
  const wantedKey = typeof wanted === "string" ? wanted : `path:${wanted.path ?? ""}`;
  useEffect(() => {
    if (!owner || !thread || !listed || listed.files.length === 0 || wantedKey === "none") {
      setDiffs({});
      setDiffsLoading(false);
      return;
    }
    const paths =
      wantedKey === "all"
        ? listed.files.map((file) => file.path)
        : [
            listed.files.find((file) => `path:${file.path}` === wantedKey)?.path ??
              (listed.files[0]?.path as string),
          ];
    let cancelled = false;
    const against = againstFor(mode, thread, listed.turn_id);
    setDiffs({});
    setDiffsLoading(true);
    void loadDiffsBounded(
      paths,
      (path) => loadFileDiff((request) => owner.client.request(request), thread, path, against),
      (path, diff) => setDiffs((current) => ({ ...current, [path]: diff })),
      () => cancelled,
    ).then(() => {
      if (!cancelled) setDiffsLoading(false);
    });
    return () => {
      cancelled = true;
    };
  }, [owner, thread, listed, mode, wantedKey]);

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

  const actionable = listed !== null && thread !== null && !loading;

  const planRevert = useCallback(
    (path?: string): RevertPlan | null => {
      if (
        !actionable ||
        !listed ||
        !thread ||
        !owner ||
        machineRef(owner.machine)?.client !== owner.client
      )
        return null;
      // Only files Revert can act on: the count the person confirms is the
      // count that will change.
      const files = listed.files.filter(
        (file) => canRevert(file) && (path === undefined || file.path === path),
      );
      if (files.length === 0) return null;
      return {
        owner,
        thread,
        turnId: listed.turn_id,
        files,
        scope: path === undefined ? "all" : "file",
      };
    },
    [actionable, listed, thread, owner],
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
    error,
    added,
    removed,
    actionable,
    planRevert,
    runRevert,
    reload,
  };
}
