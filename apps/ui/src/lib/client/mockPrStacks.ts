import type {
  ForgeLifecycleMergeMethod,
  ForgePrActionKind,
  ForgePrStack,
  ForgePrSummary,
  ForgeRepoRef,
  ForgeStackLayer,
  ForgeStackOutcome,
  ForgeStackPin,
  ForgeStackStep,
  ForgeStackStepStatus,
  ProtoError,
} from "@/gen";
import { demoSha, type MockPrActions } from "./mockPrActions";

/** Why a request changed nothing. */
type StackRefusal = { code: ProtoError["code"]; message: string };

const refused = (code: StackRefusal["code"], message: string): StackRefusal => ({ code, message });
const conflict = (why: string) =>
  refused("conflict", `${why}, so nothing was changed; read the stack again`);
const step = (
  number: number,
  status: ForgeStackStepStatus,
  commit: string | null = null,
  message: string | null = null,
): ForgeStackStep => ({ number, status, commit, message });

/**
 * The demo's dependent pull requests: reading a stack, restacking it and
 * merging its bottom layers by the daemon's rules, on `MockPrActions`' state.
 * Nothing runs git, so a rebase only gives a layer a new commit id.
 */
export class MockPrStacks {
  /** Layers whose base has commits they do not. */
  private readonly behind: Set<number>;
  private rebases = 0;

  constructor(
    private readonly actions: MockPrActions,
    private readonly originals: readonly ForgePrSummary[],
    behind: readonly number[],
  ) {
    this.behind = new Set(behind);
  }

  read(repo: ForgeRepoRef, number: number): ForgePrStack | StackRefusal {
    if (repo.forge !== "github") {
      return refused("unsupported", "rein cannot read a pull request stack on this forge");
    }
    const all = this.pulls();
    const open = all.filter(isOpen);
    const asked = open.find((pull) => pull.number === number);
    if (!asked) {
      return refused("unsupported", `#${number} is not an open pull request, so it has no stack`);
    }
    const below = (pull: ForgePrSummary) =>
      open.find((other) => other.head_branch === pull.base_branch);
    let bottom = asked;
    for (let next = below(bottom); next; next = below(bottom)) bottom = next;

    const layers: ForgeStackLayer[] = [];
    const add = (pull: ForgePrSummary, parent: number | null, depth: number) => {
      layers.push({
        number: pull.number,
        title: pull.title,
        draft: pull.draft,
        head_branch: pull.head_branch,
        head_sha: pull.head_sha ?? "",
        base_branch: pull.base_branch,
        parent,
        depth,
        behind: this.behind.has(pull.number),
      });
      for (const child of open) {
        if (child.base_branch === pull.head_branch) add(child, pull.number, depth + 1);
      }
    };
    add(bottom, null, 0);

    // A bottom layer left on a merged pull request's branch lands where that one did.
    const mergedInto = (branch: string) =>
      all.find((pull) => pull.state === "merged" && pull.head_branch === branch);
    let base = bottom.base_branch;
    let mergedBase: number | null = null;
    for (let merged = mergedInto(base); merged; merged = mergedInto(base)) {
      mergedBase ??= merged.number;
      base = merged.base_branch;
    }
    if (mergedBase !== null && layers[0]) layers[0].behind = true;
    return {
      repo,
      number,
      base_branch: base,
      layers,
      merged_base: mergedBase,
      complete: true,
    };
  }

  /** Rebases every layer that is behind, and every layer above one that moved. */
  restack(
    repo: ForgeRepoRef,
    number: number,
    base: string,
    pins: ForgeStackPin[],
    at: string,
  ): ForgeStackOutcome | StackRefusal {
    const stack = this.read(repo, number);
    if ("code" in stack) return stack;
    const refusal = checkPins(stack, base, pins, true);
    if (refusal) return refusal;
    const moved = new Set<number>();
    const steps = stack.layers.map((layer) => {
      if (!layer.behind && (layer.parent === null || !moved.has(layer.parent))) {
        return step(layer.number, "unchanged", layer.head_sha);
      }
      moved.add(layer.number);
      const onto = layer.parent === null ? base : layer.base_branch;
      return step(layer.number, "done", this.rebase(layer.number, onto, at));
    });
    return { action: "restack", complete: true, steps, warnings: [] };
  }

  /** Merges the layers `pins` names, bottom first, up to one that refuses. */
  merge(
    repo: ForgeRepoRef,
    base: string,
    pins: ForgeStackPin[],
    method: ForgeLifecycleMergeMethod,
    at: string,
  ): ForgeStackOutcome | StackRefusal {
    const first = pins[0];
    if (!first) return refused("invalid_request", "name the pull requests to merge");
    if (method === "rebase" && pins.length > 1) {
      return refused(
        "invalid_request",
        "several layers cannot merge with a rebase in one go; choose merge or squash",
      );
    }
    const stack = this.read(repo, first.number);
    if ("code" in stack) return stack;
    const refusal = checkPins(stack, base, pins, false);
    if (refusal) return refusal;
    if (stack.merged_base !== null) {
      return refused(
        "conflict",
        `#${first.number} still merges into the branch of #${stack.merged_base}, which is merged; restack first`,
      );
    }
    const draft = stack.layers.find(
      (layer) => layer.draft && pins.some((pin) => pin.number === layer.number),
    );
    if (draft) {
      return refused("conflict", `#${draft.number} is a draft, so nothing was merged`);
    }

    const steps: ForgeStackStep[] = [];
    const merged = new Set<number>();
    for (const pin of pins) {
      if (merged.size < steps.length) {
        steps.push(step(pin.number, "not_started"));
        continue;
      }
      this.retarget(pin.number, base, at);
      const outcome = this.actions.act(this.original(pin.number), { type: "merge", method }, at);
      if (outcome) {
        merged.add(pin.number);
        steps.push(step(pin.number, "done", outcome.commit));
        continue;
      }
      const why = `#${pin.number} does not meet the rules of ${base} yet`;
      if (steps.length === 0) return refused("conflict", `${why}, so nothing was merged`);
      steps.push(step(pin.number, "failed", null, why));
    }
    for (const layer of stack.layers) {
      if (layer.parent !== null && merged.has(layer.parent) && !merged.has(layer.number)) {
        this.retarget(layer.number, base, at);
      }
    }
    this.moved(base);
    return { action: "merge", complete: merged.size === pins.length, steps, warnings: [] };
  }

  /** Follows an action on one pull request that moved a branch others build on. */
  acted(number: number, action: ForgePrActionKind, at: string): void {
    const pull = this.pulls().find((item) => item.number === number);
    if (!pull) return;
    if (action === "merge") this.moved(pull.base_branch);
    if (action === "update_branch" && this.behind.has(number)) {
      this.rebase(number, pull.base_branch, at);
      this.moved(pull.head_branch);
    }
  }

  private pulls(): ForgePrSummary[] {
    return this.originals
      .map((original) => this.actions.apply(original))
      .sort((left, right) => left.number - right.number);
  }

  /** The fixture of a pull request that `read` or `checkPins` already found. */
  private original(number: number): ForgePrSummary {
    return this.originals.find((pull) => pull.number === number) as ForgePrSummary;
  }

  private retarget(number: number, base: string, at: string): void {
    const original = this.original(number);
    if (this.actions.apply(original).base_branch !== base) {
      this.actions.move(original, { base_branch: base }, at);
    }
  }

  private rebase(number: number, base: string, at: string): string {
    this.rebases += 1;
    const head = demoSha(1_000 + this.rebases);
    this.actions.move(this.original(number), { base_branch: base, head_sha: head }, at);
    this.behind.delete(number);
    return head;
  }

  /** `branch` has new commits, so what merges into it is behind. */
  private moved(branch: string): void {
    for (const pull of this.pulls()) {
      if (isOpen(pull) && pull.base_branch === branch) this.behind.add(pull.number);
    }
  }
}

function isOpen(pull: ForgePrSummary): boolean {
  return pull.state === "open" || pull.state === "draft";
}

/** The daemon's check that a change is still the one the person confirmed. */
function checkPins(
  stack: ForgePrStack,
  base: string,
  pins: ForgeStackPin[],
  whole: boolean,
): StackRefusal | null {
  if (pins.length === 0) return refused("invalid_request", "name the pull requests to change");
  if (stack.base_branch !== base) {
    return conflict(`the stack now lands on ${stack.base_branch}, not ${base}`);
  }
  const named = new Set<number>();
  let below: number | null = null;
  for (const pin of pins) {
    if (named.has(pin.number)) {
      return refused("invalid_request", `#${pin.number} is named twice`);
    }
    named.add(pin.number);
    const layer = stack.layers.find((item) => item.number === pin.number);
    if (!layer) return conflict(`#${pin.number} is not in the stack any more`);
    if (layer.head_sha !== pin.head_sha) return conflict(`#${pin.number} has new commits`);
    if (layer.base_branch !== pin.base_branch) {
      return conflict(`#${pin.number} now merges into ${layer.base_branch}`);
    }
    if (!whole && layer.parent !== below) {
      return conflict(
        `#${pin.number} does not sit directly on ${below === null ? base : `#${below}`}`,
      );
    }
    below = pin.number;
  }
  const missed = whole ? stack.layers.find((layer) => !named.has(layer.number)) : undefined;
  return missed ? conflict(`#${missed.number} was added to the stack`) : null;
}
