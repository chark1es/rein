// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DRAFT_MAX_AGE_MS } from "@/lib/drafts";
import type { WorkOwner } from "./keptWork";

const text = (value: unknown) => (typeof value === "string" ? value : null);

/** A page: its own copy of the module over the storage all windows share. */
async function openPage(maxChars = 10_000) {
  vi.resetModules();
  const work = await import("./keptWork");
  const instance = await import("./instance");
  return { ...work, ...instance, kept: work.createKeptWork("test", { maxChars, parse: text }) };
}

type Page = Awaited<ReturnType<typeof openPage>>;

/** Whose work a view of the computer `key` keeps. */
async function ownerOf(page: Page, key: string | null = null): Promise<WorkOwner | null> {
  const { renderHook } = await import("@testing-library/react");
  return renderHook(() => page.useWorkOwner(key)).result.current;
}

/** Connects the page to a daemon, and returns whose work it keeps from then on. */
async function connected(page: Page, hostKey: string, target: string | null = null) {
  page.noteLiveIdentity({ hostKey, target });
  const owner = await ownerOf(page, target?.startsWith("machine:") ? target : null);
  if (!owner) throw new Error("no owner");
  return owner;
}

const stored = () =>
  Object.keys(localStorage)
    .filter((key) => key.startsWith("rein.kept-work.v1."))
    .map((key) => localStorage.getItem(key)?.split("\n").at(-1));

beforeEach(() => localStorage.clear());
afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("work kept on this device", () => {
  it("is there after a restart, for the daemon it belongs to alone", async () => {
    const before = await openPage();
    const owner = await connected(before, "journal:a");
    before.kept.write(owner, ["host", "/w", "a.ts"], "mine");
    expect(before.kept.holds(owner, ["host", "/w", "a.ts"])).toBe(false);
    before.kept.flush();
    expect(before.kept.holds(owner, ["host", "/w", "a.ts"])).toBe(true);

    const after = await openPage();
    const other = await connected(after, "journal:b");
    expect(after.kept.list(other, ["host", "/w"])).toEqual([]);
    const same = await connected(after, "journal:a");
    expect(after.kept.list(same, ["host", "/w"])).toMatchObject([
      { rest: ["a.ts"], value: "mine" },
    ]);
    // A folder whose name only starts the same is another one.
    expect(after.kept.list(same, ["host", "/"])).toEqual([]);
  });

  it("is written when the page closes, without waiting", async () => {
    const page = await openPage();
    const owner = await connected(page, "journal:a");
    page.kept.write(owner, ["a"], "last words");
    window.dispatchEvent(new Event("pagehide"));
    expect(stored()).toEqual(['"last words"']);
  });

  it("is written while the person types on without a pause", async () => {
    const page = await openPage();
    const owner = await connected(page, "journal:a");
    vi.useFakeTimers();
    for (let typed = 0; typed < 30; typed += 1) {
      page.kept.write(owner, ["a"], "x".repeat(typed));
      await vi.advanceTimersByTimeAsync(100);
    }
    expect(stored()).toHaveLength(1);
  });

  it("goes at sign-out, and a write from before it does not come back", async () => {
    const page = await openPage();
    const owner = await connected(page, "journal:a", "machine:m_1");
    page.kept.write(owner, ["a"], "one");
    page.kept.flush();
    page.kept.write(owner, ["b"], "two");
    await page.forgetSavedThreads();
    page.kept.flush();
    page.kept.write(owner, ["c"], "three");
    page.kept.flush();
    expect(stored()).toEqual([]);
    expect(await ownerOf(page, "machine:m_1")).toBeNull();
  });

  it("goes with the computer that is removed, and with no other", async () => {
    const page = await openPage();
    const gone = await connected(page, "journal:a", "machine:m_1");
    page.kept.write(gone, ["a"], "gone");
    const stays = await connected(page, "journal:b", "machine:m_2");
    page.kept.write(stays, ["a"], "stays");
    page.kept.flush();

    await page.forgetSavedTarget("machine:m_1");
    expect(stored()).toEqual(['"stays"']);
    page.kept.write(stays, ["a"], "still kept");
    page.kept.flush();
    expect(stored()).toEqual(['"still kept"']);

    // The account's list no longer has the second one either.
    page.forgetRemovedMachines(["m_3"]);
    expect(stored()).toEqual([]);
  });

  it("names nobody for a computer over SSH, or for another than the one connected", async () => {
    const page = await openPage();
    page.noteLiveIdentity({ hostKey: "journal:a", target: null });
    expect(await ownerOf(page, "ssh:box")).toBeNull();
    expect(await ownerOf(page, "machine:m_1")).toBeNull();
    expect(await ownerOf(page, "local")).not.toBeNull();
    page.noteLiveIdentity({ hostKey: "journal:b", target: "machine:m_1" });
    expect(await ownerOf(page, "machine:m_2")).toBeNull();
    expect(await ownerOf(page, "local")).toBeNull();
  });

  it("never writes over or removes what another window keeps", async () => {
    const one = await openPage();
    const mine = await connected(one, "journal:a");
    const two = await openPage();
    const theirs = await connected(two, "journal:a");
    one.kept.write(mine, ["a.ts"], "first window");
    one.kept.flush();
    two.kept.write(theirs, ["a.ts"], "second window");
    two.kept.flush();
    two.kept.remove(theirs, ["a.ts"]);
    expect(stored()).toEqual(['"first window"']);

    two.kept.write(theirs, ["a.ts"], "second window");
    two.kept.flush();
    expect(two.kept.holds(theirs, ["a.ts"])).toBe(false);
    expect(one.kept.holds(mine, ["a.ts"])).toBe(true);
    // Once shown there, it is that window's to change.
    two.kept.list(theirs, [])[0]?.take();
    two.kept.flush();
    expect(stored()).toEqual(['"second window"']);
  });

  it("says when storage refused it, and stores it once there is room", async () => {
    const page = await openPage();
    const owner = await connected(page, "journal:a");
    vi.useFakeTimers();
    const refuse = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    page.kept.write(owner, ["a"], "typed");
    page.kept.flush();
    expect(page.kept.holds(owner, ["a"])).toBe(false);
    refuse.mockRestore();
    await vi.advanceTimersByTimeAsync(page.KEPT_WORK_RETRY_MS);
    expect(page.kept.holds(owner, ["a"])).toBe(true);
  });

  it("does not drop one piece of work to make room for another", async () => {
    const page = await openPage(300);
    const owner = await connected(page, "journal:a");
    page.kept.write(owner, ["a"], "a".repeat(150));
    page.kept.flush();
    page.kept.write(owner, ["b"], "b".repeat(150));
    page.kept.flush();
    expect(page.kept.holds(owner, ["a"])).toBe(true);
    expect(page.kept.holds(owner, ["b"])).toBe(false);
  });

  it("goes after a month in which nobody touched it", async () => {
    const before = await openPage();
    const owner = await connected(before, "journal:a");
    before.kept.write(owner, ["a"], "old");
    before.kept.flush();
    const now = Date.now();
    const after = await openPage();
    const same = await connected(after, "journal:a");
    vi.spyOn(Date, "now").mockReturnValue(now + DRAFT_MAX_AGE_MS + 60_000);
    expect(after.kept.list(same, [])).toEqual([]);
    expect(stored()).toEqual([]);
  });
});
