import type {
  ForgePrActionKind,
  ForgePrLifecycleAction,
  ForgePrState,
  ForgePrSummary,
} from "@/gen";
import { i18n } from "@/lib/i18n";
import { type Press, sameCommit } from "../reads";
import { NotSentError } from "../writeOnce";

/**
 * Actions a row offers. Merging is not one: the row does not show the code it
 * would merge.
 */
export const ROW_ACTIONS = [
  "mark_ready",
  "convert_to_draft",
  "reopen",
  "close",
] as const satisfies readonly ForgePrActionKind[];
export type RowAction = (typeof ROW_ACTIONS)[number];

/** What the row shows once the action is done. */
export const STATE_AFTER: Record<RowAction, ForgePrState> = {
  mark_ready: "open",
  convert_to_draft: "draft",
  reopen: "open",
  close: "closed",
};

export const canClose = (pr: ForgePrSummary) => pr.state === "open" || pr.state === "draft";

/** The closable rows from one row to another, in list order. */
export function closableRange(rows: ForgePrSummary[], from: number, to: number): ForgePrSummary[] {
  const start = rows.findIndex((pr) => pr.number === from);
  const end = rows.findIndex((pr) => pr.number === to);
  if (start < 0 || end < 0) return [];
  return rows.slice(Math.min(start, end), Math.max(start, end) + 1).filter(canClose);
}

/** The closable row before or after `number`, or `number` at either end. */
export function closableNeighbour(rows: ForgePrSummary[], number: number, step: 1 | -1): number {
  const closable = rows.filter(canClose);
  const at = closable.findIndex((pr) => pr.number === number);
  return closable[at + step]?.number ?? number;
}

const FULL_SHA = /^[0-9a-f]{40,64}$/i;

/**
 * Performs one row's action through the guarded lifecycle request.
 *
 * `press` is asked before each request that matters. A row without a full
 * commit id has it looked up first, and by the time that answered the rows may
 * be another account's, or the pull request another commit's than the row says.
 *
 * A close whose reply was lost, or that someone else did first, is read back:
 * a closed pull request is what was asked for, not a failure. `readFailed` is told
 * why such a read, or the one of the commit, did not answer.
 */
export async function actFromRow(
  press: () => Pick<Press, "api"> | null,
  pr: ForgePrSummary,
  accountId: string | null,
  action: RowAction,
  readFailed: (cause: unknown) => void,
): Promise<void> {
  const refuse = (why: "notReadYet" | "rows.moved") =>
    new NotSentError(i18n.t(`pullRequests:${why}`));
  let go = press();
  if (!go) throw refuse("notReadYet");
  try {
    let head = pr.head_sha;
    // The daemon takes only a full commit id, and some lists have none.
    if (!head || !FULL_SHA.test(head)) {
      const now = await go.api
        .prLifecycle(pr.repo, pr.number, accountId)
        .catch((cause: unknown) => {
          readFailed(cause);
          // Only looked up: whatever went wrong, nothing was asked for yet.
          throw new NotSentError(cause instanceof Error ? cause.message : String(cause), { cause });
        });
      go = press();
      if (!go) throw refuse("notReadYet");
      if ((head && !sameCommit(head, now.head_sha)) || !now.actions.includes(action)) {
        throw refuse("rows.moved");
      }
      head = now.head_sha;
    }
    await go.api.applyPrLifecycle(pr.repo, pr.number, accountId, head, {
      type: action,
    } as ForgePrLifecycleAction);
  } catch (cause) {
    if (action === "close" && go) {
      const now = await go.api.getPr(pr.repo, pr.number, accountId).catch((lost: unknown) => {
        readFailed(lost);
        return null;
      });
      if (now?.summary.state === "closed") return;
    }
    throw cause;
  }
}
