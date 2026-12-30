// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ForgeRepoRef } from "@/gen";

const repo: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

/** The module as an app that was just opened has it, over the same storage. */
async function openApp() {
  vi.resetModules();
  const { draftPlace, forgetAccountDrafts, SENT_WAIT_MS, useCommentDrafts } = await import(
    "./commentDrafts"
  );
  const box = renderHook(() => useCommentDrafts(draftPlace("acct_1", "pull", repo, 7))).result;
  return { box, forgetAccountDrafts, SENT_WAIT_MS };
}

beforeEach(() => {
  vi.useFakeTimers();
  window.localStorage.clear();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("words on their way to a forge", () => {
  it("come back when the app was closed before the answer", async () => {
    const first = await openApp();
    act(() => first.box.current.write("Please add a test."));
    act(() => void first.box.current.send("Please add a test."));
    expect(first.box.current.read()).toBe("");
    cleanup();

    // Another window opened at once does not take them from the one that waits.
    const second = await openApp();
    expect(second.box.current.read()).toBe("");
    act(() => second.box.current.write("And a changelog."));
    act(() => void vi.advanceTimersByTime(second.SENT_WAIT_MS));
    expect(second.box.current.read()).toBe("Please add a test.\n\nAnd a changelog.");
    cleanup();
    expect((await openApp()).box.current.read()).toBe("Please add a test.\n\nAnd a changelog.");
  });

  it.each([
    [true, "Second"],
    [false, "First\n\nSecond"],
  ])("are gone or back once it is known (posted: %s)", async (posted, left) => {
    const { box, SENT_WAIT_MS } = await openApp();
    let settle: (posted: boolean) => void = () => undefined;
    act(() => {
      settle = box.current.send("First", "PRRT_1");
    });
    act(() => box.current.write("Second", "PRRT_1"));
    act(() => settle(posted));
    expect(box.current.read("PRRT_1")).toBe(left);
    cleanup();
    const later = await openApp();
    act(() => void vi.advanceTimersByTime(SENT_WAIT_MS));
    expect(later.box.current.read("PRRT_1")).toBe(left);
    expect(later.box.current.read()).toBe("");
  });

  it("are not stored late for an account that another window removed", async () => {
    const { box } = await openApp();
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    act(() => box.current.write("Not stored yet"));
    window.dispatchEvent(new Event("pagehide"));
    full.mockRestore();
    const key = "rein.forge.removed-accounts.v1";
    window.localStorage.setItem(key, JSON.stringify(["acct_1"]));
    act(() => void window.dispatchEvent(new StorageEvent("storage", { key })));
    window.dispatchEvent(new Event("pagehide"));
    expect(box.current.read()).toBe("");
    cleanup();
    expect((await openApp()).box.current.read()).toBe("");
  });

  it("are not stored for a removed account before this window has heard of it", async () => {
    const { box } = await openApp();
    act(() => box.current.write("Typed just now"));
    window.localStorage.setItem("rein.forge.removed-accounts.v1", JSON.stringify(["acct_1"]));
    window.dispatchEvent(new Event("pagehide"));
    // Still on this screen, to be copied, and nowhere after it.
    expect(box.current.read()).toBe("Typed just now");
    cleanup();
    expect((await openApp()).box.current.read()).toBe("");
  });

  it("do not come back for an account that was removed meanwhile", async () => {
    const { box, forgetAccountDrafts } = await openApp();
    let settle: (posted: boolean) => void = () => undefined;
    act(() => {
      settle = box.current.send("First");
    });
    act(() => forgetAccountDrafts("acct_1"));
    act(() => settle(false));
    expect(box.current.read()).toBe("");
  });
});
