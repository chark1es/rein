import type {
  ForgeLifecycleMergeMethod,
  ForgePrStack,
  ForgeStackLayer,
  ForgeStackPin,
} from "@/gen";

/** Whether there is anything to navigate or change: a lone pull request has no stack. */
export function isStack(stack: ForgePrStack): boolean {
  return stack.layers.length > 1 || stack.merged_base !== null;
}

/**
 * The layers a merge can take, bottom first.
 *
 * They lead from the bottom to `number`, then go on while a single pull request
 * builds on the last one. Where two do, the merge ends: which of them goes
 * first is not for the page to pick.
 */
export function mergePath(stack: ForgePrStack, number: number): ForgeStackLayer[] {
  const path: ForgeStackLayer[] = [];
  let below = stack.layers.find((layer) => layer.number === number);
  while (below) {
    path.unshift(below);
    const parent: number | null = below.parent;
    below =
      parent === null ? undefined : stack.layers.find((candidate) => candidate.number === parent);
  }
  for (;;) {
    const top = path.at(-1);
    const next = stack.layers.filter((layer) => top && layer.parent === top.number);
    if (next.length !== 1 || !next[0]) return path;
    path.push(next[0]);
  }
}

/** What the person saw of each layer. The daemon acts on nothing else. */
export function pinsOf(layers: ForgeStackLayer[]): ForgeStackPin[] {
  return layers.map(({ number, head_sha, base_branch }) => ({ number, head_sha, base_branch }));
}

/**
 * The methods that can merge `count` layers in one go. With a rebase the second
 * layer would bring the first one's old commits along, so only one layer can.
 */
export function stackMethods(
  allowed: ForgeLifecycleMergeMethod[],
  count: number,
): ForgeLifecycleMergeMethod[] {
  return count > 1 ? allowed.filter((method) => method !== "rebase") : allowed;
}

/** Whether a layer is known to miss commits of the one below it. */
export function needsRestack(stack: ForgePrStack): boolean {
  return stack.layers.some((layer) => layer.behind === true);
}
