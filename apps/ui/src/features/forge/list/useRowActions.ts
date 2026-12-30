import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import type { ForgePrState, ForgePrSummary } from "@/gen";
import { joinSentences } from "@/lib/i18n/sentences";
import { pushToast } from "@/lib/store/appStore";
import type { Press } from "../reads";
import { prKey } from "../review/fingerprint";
import { frontApi } from "../route/request";
import type { ForgeApi } from "../store";
import { wasRefused } from "../writeOnce";
import {
  actFromRow,
  closableNeighbour,
  closableRange,
  type RowAction,
  STATE_AFTER,
} from "./listActions";

export type RowMark =
  | { state: "waiting" | "working" }
  /** `unknown`: it may have been made, and only the answer is missing. */
  | { state: "failed"; unknown: boolean; action: RowAction; message: string };

/** The account that acts, and the computer it is on. */
type Actor = {
  accountId: string | null;
  /** What the rows' actions go through, or null once they are not the ones decided over. */
  press: () => Pick<Press, "api"> | null;
};

/** A result belongs to the account that got it. */
const markKey = (pr: ForgePrSummary, accountId: string | null) =>
  `${accountId} ${prKey(pr.repo, pr.number)}`;

/**
 * Actions on the pull request list: one row's, and closing a run of rows.
 *
 * A run is picked by dragging from a row's Close button, or with Shift and
 * the arrow keys on it. Picking never closes anything: the rows are listed
 * in a question first.
 */
export function useRowActions({
  rows,
  accountId,
  openApi = frontApi,
  guard = () => {
    const at = { api: openApi() };
    return () => at;
  },
  onChanged,
  onUnconfirmed,
  onReadFailed,
}: {
  /** The rows as shown, so a run covers what the person sees. */
  rows: ForgePrSummary[];
  /** The account that acts; without one the rows have no actions. */
  accountId: string | null;
  /** Opens the computer that account is on. */
  openApi?: () => ForgeApi;
  /** Captures what the rows were read with; what it gives is asked before each one is sent. */
  guard?: () => () => Pick<Press, "api"> | null;
  onChanged: (pr: ForgePrSummary, state: ForgePrState) => void;
  /** Nobody knows whether these were changed: the list has to be read again. */
  onUnconfirmed: (prs: readonly ForgePrSummary[]) => void;
  /** Why something an action had to read of `pr` did not answer, for the account it is as. */
  onReadFailed: (pr: ForgePrSummary, accountId: string, cause: unknown) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const [run, setRun] = useState<{ from: number; to: number } | null>(null);
  // Kept while the dialog closes, so its list does not blank.
  const [asked, setAsked] = useState<ForgePrSummary[]>([]);
  const [asking, setAsking] = useState(false);
  // What the question was asked for. The page may move to another account or
  // computer before it is answered.
  const askedFor = useRef<Actor>({ accountId, press: () => null });
  const [marks, setMarks] = useState<Record<string, RowMark>>({});
  const [busy, setBusy] = useState(false);
  const working = useRef(false);

  const mark = useCallback((key: string, next: RowMark | null) => {
    setMarks((current) => {
      const { [key]: _before, ...rest } = current;
      return next ? { ...rest, [key]: next } : rest;
    });
  }, []);

  const picking = run !== null;
  useEffect(() => {
    if (!picking) return;
    const cancel = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      setRun(null);
    };
    window.addEventListener("keydown", cancel, true);
    return () => window.removeEventListener("keydown", cancel, true);
  }, [picking]);

  const picked = run ? closableRange(rows, run.from, run.to) : [];

  const ask = useCallback(
    (prs: ForgePrSummary[]) => {
      setRun(null);
      if (prs.length === 0 || working.current) return;
      askedFor.current = { accountId, press: guard() };
      setAsked(prs);
      setAsking(true);
    },
    [accountId, guard],
  );

  const perform = async (
    prs: ForgePrSummary[],
    action: RowAction,
    { accountId: actor, press }: Actor = { accountId, press: guard() },
  ) => {
    if (actor === null || working.current) return;
    working.current = true;
    setBusy(true);
    for (const pr of prs) mark(markKey(pr, actor), { state: "waiting" });
    let failed = 0;
    const unknown: ForgePrSummary[] = [];
    // One at a time: a burst of writes is what forges throttle first.
    for (const pr of prs) {
      const key = markKey(pr, actor);
      mark(key, { state: "working" });
      try {
        await actFromRow(press, pr, actor, action, (cause) => onReadFailed(pr, actor, cause));
        mark(key, null);
        // The rows on screen may be another account's by the time it answered.
        if (press()) onChanged(pr, STATE_AFTER[action]);
      } catch (cause) {
        const isUnknown = !wasRefused(cause);
        if (isUnknown) unknown.push(pr);
        else failed += 1;
        mark(key, {
          state: "failed",
          unknown: isUnknown,
          action,
          message: cause instanceof Error ? cause.message : String(cause),
        });
      }
    }
    working.current = false;
    setBusy(false);
    const first = prs[0];
    if (unknown.length > 0 && press()) onUnconfirmed(unknown);
    if (failed + unknown.length > 0) {
      pushToast({
        title: joinSentences([
          failed > 0 ? t("rows.someFailed", { count: failed }) : null,
          unknown.length > 0 ? t("rows.someUnknown", { count: unknown.length }) : null,
        ]),
        description: t("rows.someFailedBody"),
        variant: "error",
      });
    } else if (first) {
      pushToast({
        title:
          prs.length === 1
            ? t(`lifecycle.done.${action}`, { number: first.number })
            : t("rows.closed", { count: prs.length }),
        variant: "success",
      });
    }
  };

  return {
    enabled: accountId !== null,
    accountId,
    openApi,
    busy,
    asked,
    asking,
    dismiss: () => setAsking(false),
    confirm: () => void perform(asked, "close", askedFor.current),
    ask,
    act: (pr: ForgePrSummary, action: Exclude<RowAction, "close">) => void perform([pr], action),
    isPicked: (pr: ForgePrSummary) => picked.includes(pr),
    /** The run that starts at `pr`, or `pr` alone. */
    pickedFrom: (pr: ForgePrSummary) =>
      run?.from === pr.number && picked.length > 0 ? picked : [pr],
    begin: (pr: ForgePrSummary) => {
      if (!working.current) setRun({ from: pr.number, to: pr.number });
    },
    extendTo: (number: number) =>
      setRun((current) =>
        current && current.to !== number ? { ...current, to: number } : current,
      ),
    extendBy: (pr: ForgePrSummary, step: 1 | -1) =>
      setRun((current) => {
        const from = pr.number;
        const to = current?.from === from ? current.to : from;
        return { from, to: closableNeighbour(rows, to, step) };
      }),
    cancel: () => setRun(null),
    markOf: (pr: ForgePrSummary): RowMark | null => marks[markKey(pr, accountId)] ?? null,
    clearMark: (pr: ForgePrSummary) => mark(markKey(pr, accountId), null),
  };
}

export type RowActions = ReturnType<typeof useRowActions>;
