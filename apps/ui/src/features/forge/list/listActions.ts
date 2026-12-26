import type {
  ForgePrActionKind,
  ForgePrLifecycleAction,
  ForgePrState,
  ForgePrSummary,
} from "@/gen";
import type { ForgeApi } from "../store";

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
 * A close whose reply was lost, or that someone else did first, is read back:
 * a closed pull request is what was asked for, not a failure.
 */
export async function actFromRow(
  api: ForgeApi,
  pr: ForgePrSummary,
  accountId: string | null,
  action: RowAction,
): Promise<void> {
  try {
    // The daemon takes only a full commit id, and some lists have none.
    const head =
      pr.head_sha && FULL_SHA.test(pr.head_sha)
        ? pr.head_sha
        : (await api.prLifecycle(pr.repo, pr.number, accountId)).head_sha;
    await api.applyPrLifecycle(pr.repo, pr.number, accountId, head, {
      type: action,
    } as ForgePrLifecycleAction);
  } catch (cause) {
    if (action === "close") {
      const now = await api.getPr(pr.repo, pr.number, accountId).catch(() => null);
      if (now?.summary.state === "closed") return;
    }
    throw cause;
  }
}
