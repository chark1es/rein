import { describe, expect, it } from "vitest";

import type { ForgePrStack, ForgeStackLayer } from "@/gen";
import { isStack, mergePath, needsRestack, pinsOf, stackMethods } from "./model";

function layer(number: number, parent: number | null, base: string): ForgeStackLayer {
  return {
    number,
    title: `PR ${number}`,
    draft: false,
    head_branch: `b${number}`,
    head_sha: String(number).repeat(40),
    base_branch: base,
    parent,
    depth: 0,
    behind: null,
  };
}

function stack(layers: ForgeStackLayer[], change: Partial<ForgePrStack> = {}): ForgePrStack {
  return {
    repo: { forge: "github", base_url: "https://github.com", owner: "acme", repo: "widget" },
    number: 1,
    base_branch: "main",
    layers,
    merged_base: null,
    complete: true,
    ...change,
  };
}

const numbers = (layers: ForgeStackLayer[]) => layers.map((item) => item.number);

describe("a pull request stack", () => {
  const line = [layer(1, null, "main"), layer(2, 1, "b1"), layer(3, 2, "b2")];

  it("is not made of one pull request, unless that one has to move", () => {
    const alone = [layer(1, null, "main")];
    expect(isStack(stack(alone))).toBe(false);
    expect(isStack(stack(alone, { merged_base: 9 }))).toBe(true);
    expect(isStack(stack(line))).toBe(true);
  });

  it("merges along one line, whichever layer is open", () => {
    for (const number of [1, 2, 3])
      expect(numbers(mergePath(stack(line), number))).toEqual([1, 2, 3]);
  });

  it("goes through the open layer at a fork and does not pick a side after it", () => {
    const forked = stack([...line, layer(4, 1, "b1")]);
    expect(numbers(mergePath(forked, 4))).toEqual([1, 4]);
    expect(numbers(mergePath(forked, 2))).toEqual([1, 2, 3]);
    expect(numbers(mergePath(forked, 1))).toEqual([1]);
  });

  it("pins the commit and the base of each layer", () => {
    expect(pinsOf(line.slice(1, 2))).toEqual([
      { number: 2, head_sha: "2".repeat(40), base_branch: "b1" },
    ]);
  });

  it("offers a rebase merge for one layer only", () => {
    expect(stackMethods(["squash", "rebase"], 1)).toEqual(["squash", "rebase"]);
    expect(stackMethods(["squash", "rebase"], 2)).toEqual(["squash"]);
  });

  it("asks for a restack only when a layer is known to be behind", () => {
    expect(needsRestack(stack(line))).toBe(false);
    expect(needsRestack(stack([{ ...layer(1, null, "main"), behind: true }]))).toBe(true);
  });
});
