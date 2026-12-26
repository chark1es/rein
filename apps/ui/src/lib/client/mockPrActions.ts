import type {
  ForgePrActionKind,
  ForgePrActionOutcome,
  ForgePrLifecycle,
  ForgePrLifecycleAction,
  ForgePrState,
  ForgePrSummary,
} from "@/gen";

type Changed = {
  state: ForgePrState;
  autoMerge: boolean;
  branchDeleted: boolean;
  updatedAt: string;
  /** Where a restack or a stack merge moved it. */
  moved?: Partial<Pick<ForgePrSummary, "head_sha" | "base_branch">>;
};

/** A made-up commit id: 40 hex digits, the same for the same `seed`. */
export function demoSha(seed: number): string {
  return (Math.imul(seed, 0x9e3779b1) >>> 0).toString(16).padStart(8, "0").repeat(5);
}

/**
 * The demo's pull request lifecycle: what each action changes, and what can
 * be done next. The rules are a small part of GitHub's, enough for every
 * control on the page to lead somewhere.
 */
export class MockPrActions {
  private changed = new Map<number, Changed>();

  /** The pull request with what was done to it here. */
  apply(summary: ForgePrSummary): ForgePrSummary {
    const changed = this.changed.get(summary.number);
    if (!changed) return summary;
    const { state, updatedAt } = changed;
    return {
      ...summary,
      ...changed.moved,
      state,
      draft: state === "draft",
      updated_at: updatedAt,
      ...(state === "merged" ? { merged_at: updatedAt } : {}),
      ...(state === "closed" ? { closed_at: updatedAt } : {}),
    };
  }

  /** Gives the pull request another base branch or head commit. */
  move(original: ForgePrSummary, to: NonNullable<Changed["moved"]>, updatedAt: string): void {
    const before = this.changed.get(original.number);
    this.changed.set(original.number, {
      state: before?.state ?? original.state,
      autoMerge: before?.autoMerge ?? false,
      branchDeleted: before?.branchDeleted ?? false,
      updatedAt,
      moved: { ...before?.moved, ...to },
    });
  }

  lifecycle(original: ForgePrSummary): ForgePrLifecycle {
    const summary = this.apply(original);
    const changed = this.changed.get(summary.number);
    const open = summary.state === "open";
    const auto = changed?.autoMerge ?? false;
    const ready = summary.checks === "passing";
    const actions: ForgePrActionKind[] = [];
    if (open && ready) actions.push("merge");
    if (open && !ready) actions.push(auto ? "disable_auto_merge" : "enable_auto_merge");
    if (open) actions.push("convert_to_draft", "update_branch", "close");
    if (summary.state === "draft") actions.push("mark_ready", "close");
    if (summary.state === "closed") actions.push("reopen");
    if ((summary.state === "closed" || summary.state === "merged") && !changed?.branchDeleted) {
      actions.push("delete_branch");
    }
    return {
      repo: summary.repo,
      number: summary.number,
      head_sha: summary.head_sha ?? "",
      actions,
      merge_methods: ["squash", "merge", "rebase"],
      default_merge_method: "squash",
      merge_blocked: summary.state === "draft" ? "draft" : open && !ready ? "checks" : null,
      update_methods: open ? ["merge", "rebase"] : [],
      auto_merge: auto ? { method: "squash" } : null,
      merge_queue: null,
      held_workflows: [],
    };
  }

  /** Performs an offered action; `null` when it is not offered. */
  act(
    original: ForgePrSummary,
    action: ForgePrLifecycleAction,
    updatedAt: string,
  ): ForgePrActionOutcome | null {
    if (!this.lifecycle(original).actions.includes(action.type)) return null;
    const before = this.changed.get(original.number);
    const next: Changed = {
      state: before?.state ?? original.state,
      autoMerge: before?.autoMerge ?? false,
      branchDeleted: before?.branchDeleted ?? false,
      updatedAt,
      ...(before?.moved ? { moved: before.moved } : {}),
    };
    switch (action.type) {
      case "merge":
        next.state = "merged";
        break;
      case "close":
        next.state = "closed";
        next.autoMerge = false;
        break;
      case "reopen":
      case "mark_ready":
        next.state = "open";
        break;
      case "convert_to_draft":
        next.state = "draft";
        next.autoMerge = false;
        break;
      case "enable_auto_merge":
        next.autoMerge = true;
        break;
      case "disable_auto_merge":
        next.autoMerge = false;
        break;
      case "delete_branch":
        next.branchDeleted = true;
        break;
    }
    this.changed.set(original.number, next);
    return {
      action: action.type,
      commit: action.type === "merge" ? demoSha(original.number) : null,
      opened: null,
      in_progress: false,
    };
  }
}
