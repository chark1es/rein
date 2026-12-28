import { describe, expect, it } from "vitest";
import { createTab } from "./tabs";
import type { IdeState } from "./useIdeSession";
import { IdeWorkspaceCache } from "./workspaceCache";

function stateWith(content: string, saved = content): IdeState {
  const tab = { ...createTab("a.ts"), content, savedContent: saved, loading: false };
  return {
    tabs: { tabs: [tab], activePath: "a.ts" },
    listings: { "": { workspace: "/w", path: "", entries: [], truncated: false } },
    conflict: null,
    search: { running: false, results: [], truncated: false, searchId: null },
  } as unknown as IdeState;
}

describe("IdeWorkspaceCache", () => {
  it("keeps contents for the newest few and only tabs for the rest", () => {
    const cache = new IdeWorkspaceCache(2, 10);
    for (let index = 0; index < 6; index += 1) cache.set(`w${index}`, stateWith("x".repeat(1_000)));
    expect(cache.sizes()).toEqual({ total: 6, full: 2 });
    expect(cache.get("w0")?.tabs.tabs[0]?.content).toBe("");
    expect(cache.get("w0")?.tabs.tabs[0]?.loading).toBe(true);
    expect(cache.get("w5")?.tabs.tabs[0]?.content).toBe("x".repeat(1_000));
  });

  it("forgets the oldest past its cap, but never one with an unsaved edit", () => {
    const cache = new IdeWorkspaceCache(1, 3);
    cache.set("edited", stateWith("mine", "disk"));
    for (let index = 0; index < 10; index += 1) cache.set(`w${index}`, stateWith("x"));
    expect(cache.sizes().total).toBe(3);
    expect(cache.get("edited")?.tabs.tabs[0]?.content).toBe("mine");
    expect(cache.get("w0")).toBeUndefined();
  });

  it("says whether any workspace holds an unsaved edit", () => {
    const cache = new IdeWorkspaceCache(1, 3);
    cache.set("a", stateWith("mine", "disk"));
    cache.set("b", stateWith("x"));
    expect(cache.holdsEdits()).toBe(true);
    cache.set("a", stateWith("mine"));
    expect(cache.holdsEdits()).toBe(false);
  });

  it("does no eviction work while the same workspace keeps changing", () => {
    const cache = new IdeWorkspaceCache(1, 3);
    cache.set("old", stateWith("x"));
    cache.set("now", stateWith("y"));
    const slimmed = cache.get("old");
    for (let index = 0; index < 50; index += 1) cache.set("now", stateWith(`y${index}`));
    expect(cache.get("old")).toBe(slimmed);
  });
});
