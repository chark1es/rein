import { afterEach, describe, expect, it, vi } from "vitest";
import { forgetTurnDiffs, recallTurnDiff, rememberTurnDiff } from "@/features/changes/diffCache";
import type { FsDiff } from "@/gen";
import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";
import { tellThreadsForgotten } from "./cache/forgotten";
import { createFrontState } from "./frontState";
import {
  dropWithOwner,
  frontPane,
  isRetired,
  ofFront,
  onOwnerRetired,
  ownedKey,
  pageOwner,
  threadKey,
  whileFront,
} from "./pageOwner";
import { keptDataTarget, setKeptDataTarget } from "./refusals";

/** What the way in `local` leads to, as the app store says it. */
function reach(target: string, computer: string | null = null): void {
  setKeptDataTarget((key) => (key === "local" ? target : key));
  setKeptHosts({
    ofComputer: (way: string) => (way === "local" ? computer : null),
    front: () => "local",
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

  it("names a thread with its computer, by whichever id it has", () => {
    reach("paired:first", "paired:first");
    const first = threadKey("t_1", "/a.png");
    expect(threadKey("t_1@@local", "/a.png")).toBe(first);
    expect(threadKey("t_1@@machine:m_1", "/a.png")).not.toBe(first);
    // A restored copy has the same id, and can take over the same way in.
    reach("paired:second", "paired:second");
    expect(threadKey("t_1", "/a.png")).not.toBe(first);
  });

  it("lets something opened by a plain id be seen only at its own computer", () => {
    reach("paired:first", "paired:first");
    const opened = ofFront({ threadId: "t_1" });
    expect(whileFront(opened)).toEqual({ threadId: "t_1" });
    reach("paired:second", "paired:second");
    expect(whileFront(opened)).toBeNull();
  });

  it("gives a late answer to the computer that was asked", () => {
    const heard = vi.fn();
    const setting = createFrontState({ value: null as string | null });
    const stop = setting.subscribe(heard);
    reach("paired:first", "paired:first");
    const asked = setting.here();
    reach("paired:second", "paired:second");
    asked.update({ value: "the first computer's" });
    expect(setting.read().value).toBeNull();
    reach("paired:first", "paired:first");
    expect(setting.read().value).toBe("the first computer's");
    // Forgotten while a request was out: nothing comes back.
    const late = setting.here();
    tellThreadsForgotten(() => true);
    late.update({ value: "again" });
    expect(setting.read().value).toBeNull();
    expect(heard).toHaveBeenCalledTimes(1);
    stop();
  });

  it("mounts a pane anew for another computer, and not as one first says who it is", () => {
    reach("address");
    const pane = frontPane();
    reach("address", "journal:one");
    expect(frontPane()).toBe(pane);
    // The next one to answer there, met without a name first or not.
    reach("address");
    reach("address", "journal:two");
    expect(frontPane()).not.toBe(pane);
  });
});
