import type {
  ForgeMergeMethod,
  ForgePrAction,
  ForgePrActionKind,
  ForgePrLifecycle,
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

/** The merge-side control in the page's header. */
export type PrPrimary =
  /** Pick a method and merge, now or once the checks pass. */
  | { kind: "merge" | "enable_auto_merge"; methods: ForgeMergeMethod[] }
  | { kind: "join_merge_queue" }
  | { kind: "disable_auto_merge" }
  | { kind: "mark_ready" }
  /** The account may merge, but not yet; the control says why. */
  | { kind: "blocked"; reason: NonNullable<ForgePrLifecycle["merge_blocked"]> };

export type PrMenuItem = { id: string; action: ForgePrAction };

/**
 * Splits the offered actions between the header button and the menu.
 *
 * Everything comes from `lifecycle.actions`: an action the daemon does not
 * offer is never drawn, so no control leads to a refusal already known.
 */
export function prActionPlan(lifecycle: ForgePrLifecycle): {
  primary: PrPrimary | null;
  /** Groups in menu order, none of them empty. */
  menu: PrMenuItem[][];
} {
  const offered = new Set(lifecycle.actions);
  const primary = primaryFor(lifecycle, offered);
  const inMenu = (kind: ForgePrActionKind) => offered.has(kind) && primary?.kind !== kind;

  const plain = (
    ...kinds: Exclude<ForgePrActionKind, "merge" | "enable_auto_merge" | "update_branch">[]
  ): PrMenuItem[] =>
    kinds.filter(inMenu).map((kind) => ({ id: kind, action: { type: kind } as ForgePrAction }));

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
export function defaultMethod(lifecycle: ForgePrLifecycle): ForgeMergeMethod | null {
  return lifecycle.default_merge_method ?? lifecycle.merge_methods[0] ?? null;
}

export function autoMerge(method: ForgeMergeMethod | null): ForgePrAction {
  return { type: "enable_auto_merge", method };
}

/** Whether the page asks before it sends `action`. */
export function asksFirst(action: ForgePrAction): boolean {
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
