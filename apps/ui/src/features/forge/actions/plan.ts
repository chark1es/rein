import type {
  ForgeLifecycleMergeMethod,
  ForgePrActionKind,
  ForgePrLifecycle,
  ForgePrLifecycleAction,
  ForgeUpdateMethod,
} from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";

/** Actions the page asks about first: they publish, delete or rewrite. */
const ASKS_FIRST: ReadonlySet<ForgePrActionKind> = new Set([
  "merge",
  "enable_auto_merge",
  "join_merge_queue",
  "delete_branch",
  "revert",
  "approve_workflows",
]);

/**
 * What merges, now or by itself later. The daemon refuses these while it cannot
 * read every review, so they wait for that here, too.
 */
export const NEEDS_REVIEWS: ReadonlySet<ForgePrActionKind> = new Set([
  "merge",
  "enable_auto_merge",
  "join_merge_queue",
]);

/** The merge-side control in the page's header. */
export type PrPrimary =
  /** Pick a method and merge, now or once the checks pass. */
  | { kind: "merge" | "enable_auto_merge"; methods: ForgeLifecycleMergeMethod[] }
  | { kind: "join_merge_queue" }
  | { kind: "disable_auto_merge" }
  | { kind: "mark_ready" }
  /** The account may merge, but not yet; the control says why. */
  | { kind: "blocked"; reason: NonNullable<ForgePrLifecycle["merge_blocked"]> };

/**
 * What the side column's own controls do where the daemon answers them
 * (`PrActionsPanel`). The header leaves these out there: one page never has
 * two buttons for one action.
 */
export const PANEL_ACTIONS: ReadonlySet<ForgePrActionKind> = new Set([
  "merge",
  "mark_ready",
  "close",
  "reopen",
]);

const NONE: ReadonlySet<ForgePrActionKind> = new Set();

export type PrMenuItem = { id: string; action: ForgePrLifecycleAction };

/**
 * Splits the offered actions between the header button and the menu.
 *
 * Everything comes from `lifecycle.actions`: an action the daemon does not
 * offer is never drawn, so no control leads to a refusal already known. Nor is
 * one of `elsewhere`, which the page offers in another place.
 */
export function prActionPlan(
  lifecycle: ForgePrLifecycle,
  elsewhere: ReadonlySet<ForgePrActionKind> = NONE,
): {
  primary: PrPrimary | null;
  /** Groups in menu order, none of them empty. */
  menu: PrMenuItem[][];
} {
  const offered = new Set(lifecycle.actions.filter((kind) => !elsewhere.has(kind)));
  const wanted = primaryFor(lifecycle, offered);
  // Whoever offers the merge also says why it is blocked.
  const primary = wanted?.kind === "blocked" && elsewhere.has("merge") ? null : wanted;
  const inMenu = (kind: ForgePrActionKind) => offered.has(kind) && primary?.kind !== kind;

  const plain = (
    ...kinds: Exclude<ForgePrActionKind, "merge" | "enable_auto_merge" | "update_branch">[]
  ): PrMenuItem[] =>
    kinds
      .filter(inMenu)
      .map((kind) => ({ id: kind, action: { type: kind } as ForgePrLifecycleAction }));

  const auto: PrMenuItem[] = inMenu("enable_auto_merge")
    ? [{ id: "enable_auto_merge", action: autoMerge(defaultMethod(lifecycle)) }]
    : [];
  const update: PrMenuItem[] = inMenu("update_branch")
    ? lifecycle.update_methods.map((method: ForgeUpdateMethod) => ({
        id: `update_branch_${method}`,
        action: { type: "update_branch", method },
      }))
    : [];

  return {
    primary,
    menu: [
      [...auto, ...plain("disable_auto_merge", "join_merge_queue", "leave_merge_queue")],
      [...update, ...plain("approve_workflows")],
      plain("mark_ready", "convert_to_draft"),
      plain("reopen", "revert", "close", "delete_branch"),
    ].filter((group) => group.length > 0),
  };
}

function primaryFor(
  lifecycle: ForgePrLifecycle,
  offered: ReadonlySet<ForgePrActionKind>,
): PrPrimary | null {
  const methods = lifecycle.merge_methods;
  if (offered.has("merge")) return { kind: "merge", methods };
  if (offered.has("join_merge_queue")) return { kind: "join_merge_queue" };
  if (offered.has("disable_auto_merge")) return { kind: "disable_auto_merge" };
  if (offered.has("enable_auto_merge")) return { kind: "enable_auto_merge", methods };
  if (offered.has("mark_ready")) return { kind: "mark_ready" };
  return lifecycle.merge_blocked ? { kind: "blocked", reason: lifecycle.merge_blocked } : null;
}

/** The method a merge starts with: the forge's default, else the first allowed. */
export function defaultMethod(lifecycle: ForgePrLifecycle): ForgeLifecycleMergeMethod | null {
  return lifecycle.default_merge_method ?? lifecycle.merge_methods[0] ?? null;
}

export function autoMerge(method: ForgeLifecycleMergeMethod | null): ForgePrLifecycleAction {
  return { type: "enable_auto_merge", method };
}

/** Whether the page asks before it sends `action`. */
export function asksFirst(action: ForgePrLifecycleAction): boolean {
  return (
    ASKS_FIRST.has(action.type) || (action.type === "update_branch" && action.method === "rebase")
  );
}

/**
 * Whether a failed read only means "no actions here": a forge rein has none
 * for, or a daemon that does not know the request. The page then draws no
 * controls instead of an error.
 */
export function hasNoActions(cause: unknown): boolean {
  return (
    cause instanceof ReinRequestError &&
    ["unsupported", "not_implemented", "invalid_request"].includes(cause.proto.code)
  );
}
