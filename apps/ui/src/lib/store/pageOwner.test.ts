import { afterEach, describe, expect, it, vi } from "vitest";
import { forgetTurnDiffs, recallTurnDiff, rememberTurnDiff } from "@/features/changes/diffCache";
import type { FsDiff } from "@/gen";
import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";
import { tellThreadsForgotten } from "./cache/forgotten";
import { dropWithOwner, isRetired, onOwnerRetired, ownedKey, pageOwner } from "./pageOwner";
import { keptDataTarget, setKeptDataTarget } from "./refusals";

/** What the way in `local` leads to, as the app store says it. */
function reach(target: string, computer: string | null = null): void {
  setKeptDataTarget((key) => (key === "local" ? target : key));
  setKeptHosts({
    ofComputer: (way: string) => (way === "local" ? computer : null),
  } as unknown as KeptHosts);
}

afterEach(() => {
  setKeptDataTarget((key) => key);
  setKeptHosts(null);
  forgetTurnDiffs();
});

const diff = { path: "a.ts", before: "", after: "the first computer's" } as FsDiff;

describe("whose a page's memory is", () => {
  it("is one name for a computer, and another for the next one paired in its place", () => {
    reach("paired:first", "paired:first");
    const first = pageOwner("local");
    expect(pageOwner("local")).toBe(first);
    reach("paired:second", "paired:second");
    expect(pageOwner("local")).not.toBe(first);
    expect(pageOwner("machine:m_1")).not.toBe(pageOwner("local"));
  });

  it("tells two daemons at one address apart by what their hello named", () => {
    reach("local", "journal:one");
    const one = pageOwner("local");
    reach("local", "journal:two");
    expect(pageOwner("local")).not.toBe(one);
  });

  it("drops what is kept when a computer goes, and nothing of another one", () => {
    const kept = new Map<string, string>();
    dropWithOwner(kept);
    reach("paired:first", "paired:first");
    const here = ownedKey(pageOwner("local"), "host_studio", "/work");
    const there = ownedKey(pageOwner("machine:m_1"), "host_studio", "/work");
    kept.set(here, "first").set(there, "other");
    tellThreadsForgotten((target) => target === keptDataTarget("local"));
    expect([...kept.keys()]).toEqual([there]);
    expect(isRetired(here)).toBe(true);
    // The same computer paired again is met anew.
    expect(ownedKey(pageOwner("local"), "host_studio", "/work")).not.toBe(here);
  });

  it("drops the diffs on a sign-out, and refuses one that comes after it", () => {
    reach("paired:first", "paired:first");
    const key = ownedKey(pageOwner("local"), "a.ts");
    rememberTurnDiff(key, diff, false);
    expect(recallTurnDiff(key)).not.toBeNull();
    tellThreadsForgotten(() => true);
    expect(recallTurnDiff(key)).toBeNull();
    rememberTurnDiff(key, diff, false);
    expect(recallTurnDiff(key)).toBeNull();
  });

  it("says nothing when no owner in use went", () => {
    const heard = vi.fn();
    const stop = onOwnerRetired(heard);
    pageOwner("machine:m_2");
    tellThreadsForgotten((target) => target === "machine:never-reached");
    expect(heard).not.toHaveBeenCalled();
    stop();
  });
});
