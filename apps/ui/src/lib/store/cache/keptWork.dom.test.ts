// @vitest-environment jsdom

import { renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DRAFT_MAX_AGE_MS } from "@/lib/drafts";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";
import { reachDaemon } from "@/test/workOwner";

let idb: FakeIndexedDb;

/** A window of the app: its own copy of the modules over the storage all of them share. */
async function openPage(maxChars = 10_000) {
  vi.resetModules();
  const work = await import("./keptWork");
  const instance = await import("./instance");
  const modules = { ...work, ...instance };
  const elsewhere = vi.fn((_hostKey: string, _parts: string[], _value: string | null) => false);
  const kept = work.createKeptWork<string>("test", {
    maxChars,
    sizeOf: (value) => value.length,
    parse: (value) => (typeof value === "string" ? value : null),
    onElsewhere: elsewhere,
  });
  /** The computer's hello; settles once this window knows its generations. */
  const reach = async (hostKey: string, target: string | null = null, key?: string) => {
    const owner = reachDaemon(hostKey, target, key, modules);
    await kept.list(owner, []);
    return owner;
  };
  return { ...modules, kept, elsewhere, reach };
}

/** The values stored, whoever's they are. */
const stored = () =>
  [...(idb.rows("rein-kept-work", "work")?.values() ?? [])].map((row) => row.value);

beforeEach(() => {
  localStorage.clear();
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("work kept on this device", () => {
  it("is there after a restart, for the daemon it belongs to alone", async () => {
    const before = await openPage();
    const owner = await before.reach("journal:a");
    before.kept.write(owner, ["host", "/w", "a.ts"], "mine");
    expect(before.kept.holds(owner, ["host", "/w", "a.ts"])).toBe(false);
    await before.kept.flush();
    expect(before.kept.holds(owner, ["host", "/w", "a.ts"])).toBe(true);

    const after = await openPage();
    const other = await after.reach("journal:b");
    expect(await after.kept.list(other, ["host", "/w"])).toEqual([]);
    const same = await after.reach("journal:a");
    expect(await after.kept.list(same, ["host", "/w"])).toMatchObject([
      { rest: ["a.ts"], value: "mine" },
    ]);
    // A folder whose name only starts the same is another one.
    expect(await after.kept.list(same, ["host", "/"])).toEqual([]);
  });

  it("is written when the page is put away, and while the person types without a pause", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a");
    page.kept.write(owner, ["a"], "last words");
    window.dispatchEvent(new Event("pagehide"));
    await vi.waitFor(() => expect(stored()).toEqual(["last words"]));

    vi.useFakeTimers();
    for (let typed = 0; typed < 30; typed += 1) {
      page.kept.write(owner, ["a"], "x".repeat(typed));
      await vi.advanceTimersByTimeAsync(100);
    }
    expect(stored()).not.toEqual(["last words"]);
  });

  it("goes at sign-out, and a write another window had waiting does not bring it back", async () => {
    const one = await openPage();
    const two = await openPage();
    const mine = await one.reach("journal:a", "machine:m_1");
    const theirs = await two.reach("journal:a", "machine:m_1");
    one.kept.write(mine, ["a"], "one");
    await one.kept.flush();
    two.kept.write(theirs, ["b"], "two");
    // Even where the other window hears nothing of it, the write itself finds out.
    await one.forgetSavedThreads();
    localStorage.clear();
    await two.kept.flush();
    one.kept.write(mine, ["c"], "three");
    await one.kept.flush();
    expect(stored()).toEqual([]);
    expect(two.kept.holds(theirs, ["b"])).toBe(false);
  });

  it("goes with a computer removed in another window, and is not written again there", async () => {
    const one = await openPage();
    const two = await openPage();
    await one.reach("journal:a", "machine:m_1");
    const gone = await two.reach("journal:a", "machine:m_1");
    const stays = await two.reach("journal:b", "machine:m_2");
    two.kept.write(gone, ["a"], "stored");
    await two.kept.flush();
    two.kept.write(gone, ["b"], "waiting");
    two.kept.write(stays, ["a"], "stays");
    await one.forgetSavedTarget("machine:m_1");
    await two.kept.flush();
    expect(stored()).toEqual(["stays"]);
    expect(two.kept.holds(gone, ["b"])).toBe(false);
    // Nothing says it is kept, so the person is asked.
    await vi.waitFor(() => expect(two.kept.holds(gone, ["a"])).toBe(false));

    // The account's list no longer has the second one either.
    await one.forgetWorkOfRemoved(new Set(["m_3"]));
    two.kept.write(stays, ["b"], "late");
    await two.kept.flush();
    expect(stored()).toEqual([]);
  });

  it("goes with a daemon known only by address that revoked this device", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a");
    page.kept.write(owner, ["a"], "one");
    await page.kept.flush();
    page.kept.write(owner, ["a"], "two");
    await page.forgetSavedHost("journal:a");
    await page.kept.flush();
    expect(stored()).toEqual([]);
  });

  it("is kept again for a computer added back, once a hello named it", async () => {
    const page = await openPage();
    await page.reach("journal:a", "machine:m_1");
    await page.forgetSavedTarget("machine:m_1");
    const again = await page.reach("journal:a", "machine:m_1");
    page.kept.write(again, ["a"], "new");
    await page.kept.flush();
    expect(stored()).toEqual(["new"]);
  });

  it("knows each computer's own daemon, and none for one over SSH", async () => {
    const page = await openPage();
    await page.reach("journal:a");
    await page.reach("journal:b", "machine:m_1");
    await page.reach("journal:c", null, "ssh:box");
    const ownerOf = (key: string | null) =>
      renderHook(() => page.useWorkOwner(key)).result.current?.hostKey ?? null;
    expect(ownerOf(null)).toBe("journal:a");
    expect(ownerOf("machine:m_1")).toBe("journal:b");
    expect(ownerOf("machine:m_2")).toBeNull();
    expect(ownerOf("ssh:box")).toBeNull();
  });

  it("never writes over or removes what another window keeps", async () => {
    const one = await openPage();
    const two = await openPage();
    const mine = await one.reach("journal:a");
    const theirs = await two.reach("journal:a");
    one.kept.write(mine, ["a.ts"], "first window");
    await one.kept.flush();
    two.kept.write(theirs, ["a.ts"], "second window");
    await two.kept.flush();
    expect(two.kept.holds(theirs, ["a.ts"])).toBe(false);
    expect(one.kept.holds(mine, ["a.ts"])).toBe(true);
    two.kept.remove(theirs, ["a.ts"]);
    await two.kept.flush();
    expect(stored()).toEqual(["first window"]);

    // Once shown there, it is that window's to change.
    expect((await two.kept.list(theirs, []))[0]?.take()).toBe(true);
    two.kept.write(theirs, ["a.ts"], "second window");
    await two.kept.flush();
    expect(stored()).toEqual(["second window"]);
    await vi.waitFor(() => expect(one.kept.holds(mine, ["a.ts"])).toBe(false));
    expect(one.elsewhere).toHaveBeenLastCalledWith("journal:a", ["a.ts"], "second window");
  });

  it("does not bring back what was removed while it was read", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a");
    page.kept.write(owner, ["a"], "one");
    await page.kept.flush();
    const reading = page.kept.list(owner, []);
    page.kept.remove(owner, ["a"]);
    expect((await reading)[0]?.take()).toBe(false);
  });

  it("says when storage refused it, and stores it once there is room", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a");
    idb.failWrites("rein-kept-work", "work");
    page.kept.write(owner, ["a"], "typed");
    vi.useFakeTimers();
    const refused = page.kept.flush();
    await vi.advanceTimersByTimeAsync(10);
    await refused;
    expect(page.kept.holds(owner, ["a"])).toBe(false);
    idb.allowWrites("rein-kept-work", "work");
    await vi.advanceTimersByTimeAsync(page.KEPT_WORK_RETRY_MS + 10);
    expect(page.kept.holds(owner, ["a"])).toBe(true);
  });

  it("does not drop one piece of work to make room for another", async () => {
    const page = await openPage(200);
    const owner = await page.reach("journal:a");
    page.kept.write(owner, ["a"], "a".repeat(150));
    await page.kept.flush();
    page.kept.write(owner, ["b"], "b".repeat(150));
    await page.kept.flush();
    expect(page.kept.holds(owner, ["a"])).toBe(true);
    expect(page.kept.holds(owner, ["b"])).toBe(false);
  });

  it("goes after a month without a change, also while the app stays open", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
    const page = await openPage();
    const owner = await page.reach("journal:a");
    page.kept.write(owner, ["a"], "old");
    await page.kept.flush();
    vi.setSystemTime(Date.now() + DRAFT_MAX_AGE_MS - page.KEPT_WORK_EXPIRY_MS);
    page.kept.write(owner, ["b"], "newer");
    await page.kept.flush();
    vi.advanceTimersByTime(2 * page.KEPT_WORK_EXPIRY_MS);
    await vi.waitFor(() => expect(stored()).toEqual(["newer"]));
    await vi.waitFor(() => expect(page.kept.holds(owner, ["a"])).toBe(false));
  });
});
