import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import type { ForgePrState, ForgePrSummary } from "@/gen";
import { pushToast } from "@/lib/store/appStore";
import { prKey } from "../review/fingerprint";
import { frontApi } from "../route/request";
import type { ForgeApi } from "../store";
import {
  actFromRow,
  closableNeighbour,
  closableRange,
  type RowAction,
  STATE_AFTER,
} from "./listActions";

export type RowMark =
  | { state: "waiting" | "working" }
  | { state: "failed"; action: RowAction; message: string };

/** The account that acts, and the computer it is on. */
type Actor = {
  accountId: string | null;
  openApi: () => ForgeApi;
  /** Whether the rows are still the ones the person decided over. */
  still: () => boolean;
};

const always = () => () => true;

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
  guard = always,
  onChanged,
}: {
  /** The rows as shown, so a run covers what the person sees. */
  rows: ForgePrSummary[];
  /** The account that acts; without one the rows have no actions. */
  accountId: string | null;
  /** Opens the computer that account is on. */
  openApi?: () => ForgeApi;
  /** Holds on to what the rows were read with; asked again before each one is sent. */
  guard?: () => () => boolean;
  onChanged: (pr: ForgePrSummary, state: ForgePrState) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const [run, setRun] = useState<{ from: number; to: number } | null>(null);
  // Kept while the dialog closes, so its list does not blank.
  const [asked, setAsked] = useState<ForgePrSummary[]>([]);
  const [asking, setAsking] = useState(false);
  // What the question was asked for. The page may move to another account or
  // computer before it is answered.
  const askedFor = useRef<Actor>({ accountId, openApi, still: () => false });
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
      askedFor.current = { accountId, openApi, still: guard() };
      setAsked(prs);
      setAsking(true);
    },
    [accountId, openApi, guard],
  );

  const perform = async (
    prs: ForgePrSummary[],
    action: RowAction,
    { accountId: actor, openApi: open, still }: Actor = { accountId, openApi, still: guard() },
  ) => {
    if (actor === null || working.current) return;
    working.current = true;
    setBusy(true);
    // Another computer can come to the front while this runs. The rest must
    // still go where the person confirmed them.
    const api = open();
    for (const pr of prs) mark(markKey(pr, actor), { state: "waiting" });
    let failed = 0;
    // One at a time: a burst of writes is what forges throttle first.
    for (const pr of prs) {
      const key = markKey(pr, actor);
      mark(key, { state: "working" });
      try {
        if (!still()) throw new Error(t("notReadYet"));
        await actFromRow(api, pr, actor, action);
        mark(key, null);
        onChanged(pr, STATE_AFTER[action]);
      } catch (cause) {
        failed += 1;
        mark(key, {
          state: "failed",
          action,
          message: cause instanceof Error ? cause.message : String(cause),
        });
      }
    }
    working.current = false;
    setBusy(false);
    const first = prs[0];
    if (failed > 0) {
      pushToast({
        title: t("rows.someFailed", { count: failed }),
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
