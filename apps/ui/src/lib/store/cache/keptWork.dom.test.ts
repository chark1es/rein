// @vitest-environment jsdom

import { act, renderHook, waitFor } from "@testing-library/react";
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
  const refusals = await import("../refusals");
  const modules = { ...work, ...instance, ...refusals };
  const elsewhere = vi.fn((_hostKey: string, _parts: string[], _value: string | null) => false);
  const kept = work.createKeptWork<string>("test", {
    maxChars,
    sizeOf: (value) => value.length,
    // "words|what came from the computer"
    split: (value) => {
      const [text = "", origin = ""] = value.split("|");
      return { about: "a.ts", text, more: null, origin };
    },
    join: ({ text, origin }) => (origin ? `${text}|${origin}` : text),
    onElsewhere: elsewhere,
  });
  /** The computer's hello; settles once this window knows its generations. */
  const reach = async (hostKey: string, target?: string, key?: string) => {
    const owner = reachDaemon(hostKey, target, key, modules);
    await kept.list(owner, []);
    return owner;
  };
  return { ...modules, kept, elsewhere, reach };
}

const rows = () => [...(idb.rows("rein-kept-work", "work")?.values() ?? [])];
/** What is noted of a computer that was reached. */
const reached = (target: string) =>
  idb.rows("rein-kept-work", "workIndex")?.get(`reached\n${target}`);
/** The words stored, whoever's they are. */
const stored = () => rows().map((row) => row.text);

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

  it.each([
    ["the pointer leaves for the browser's buttons", () => new MouseEvent("mouseleave")],
    ["a shortcut begins", () => new KeyboardEvent("keydown", { key: "Control", ctrlKey: true })],
    ["the window loses the focus", () => new Event("blur")],
  ])("is written at once when %s", async (_when, event) => {
    const page = await openPage();
    const owner = await page.reach("journal:a");
    page.kept.write(owner, ["a"], "typed");
    const at = event();
    (at.type === "blur" ? window : document.documentElement).dispatchEvent(at);
    // Well before the write would have come by itself.
    await waitFor(() => expect(page.kept.holds(owner, ["a"])).toBe(true), { timeout: 200 });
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
  });

  it("stays when a window from before a sign-out elsewhere removes that computer", async () => {
    const old = await openPage();
    const before = await old.reach("journal:a", "machine:m_1");
    old.kept.write(before, ["a"], "of the last session");
    await old.kept.flush();
    const now = await openPage();
    await now.forgetSavedThreads();
    const owner = await now.reach("journal:a", "machine:m_1");
    now.kept.write(owner, ["a"], "of this session");
    await now.kept.flush();
    await old.forgetSavedTarget("machine:m_1");
    expect(stored()).toEqual(["of this session"]);
    expect(now.kept.holds(owner, ["a"])).toBe(true);
    // What that window holds itself goes.
    expect(old.kept.holds(before, ["a"])).toBe(false);
  });

  it("is not offered by a window from before a sign-out elsewhere, nor deleted there", async () => {
    const old = await openPage();
    const before = await old.reach("journal:a", "machine:m_1");
    old.kept.write(before, ["a"], "of the last session");
    await old.kept.flush();
    const { result } = renderHook(() => old.useUnsentWork("machine:m_1"));
    await waitFor(() =>
      expect(result.current.unsent).toMatchObject([{ text: "of the last session" }]),
    );
    const now = await openPage();
    await now.forgetSavedThreads();
    const owner = await now.reach("journal:a", "machine:m_1");
    now.kept.write(owner, ["a"], "of this session");
    await now.kept.flush();
    // What it showed goes as it hears of a change, and the new words do not come.
    await waitFor(() => expect(result.current.unsent).toEqual([]));
    const [row] = [...(idb.rows("rein-kept-work", "workIndex")?.values() ?? [])].filter(
      ({ kind }) => kind === "test",
    );
    const { key: id, revision } = row as { key: string; revision: string };
    const shown = { id, kind: "test", about: "a.ts", text: "of this session", revision };
    act(() => result.current.discard(shown));
    expect(await old.kept.list(before, [])).toEqual([]);
    expect(stored()).toEqual(["of this session"]);
  });

  it("keeps what a sweep that waited since before a sign-out elsewhere would have taken", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a", "machine:m_1");
    page.kept.write(owner, ["a"], "words|theirs");
    await page.kept.flush();
    const pass = page.reachSaved("machine:m_1", "journal:a");
    if (!pass) throw new Error("nothing may be saved");
    const saved = {
      hostKey: "journal:a",
      journalId: "a",
      machineId: "m_1",
      cursor: 1,
      threads: [],
      threadSeqs: {},
      hosts: [],
      localHostId: null,
    };
    await page.savedThreads()?.saveHost("machine:m_1", saved, pass);
    const about = { name: "orion", host: null };
    page.noteRefusal("machine:m_1", about, Date.now() - page.REFUSED_KEEP_MS);
    // It is asked for in time, and its turn comes when what is stored is the next session's.
    const sweep = page.forgetLongRefused();
    localStorage.setItem("rein.saved.forgotten", "elsewhere");
    await sweep;
    expect(rows()).toMatchObject([{ text: "words", origin: "theirs" }]);
    expect(idb.rows("rein-thread-cache", "hosts")?.size).toBe(1);
  });

  it("takes the threads and images with it, which another window does not save again", async () => {
    const list = {
      hostKey: "journal:a",
      journalId: "a",
      machineId: "m_1",
      cursor: 1,
      threads: [],
      threadSeqs: {},
      hosts: [],
      localHostId: null,
    };
    const picture = { bytes: new Uint8Array(3), mime: "image/png" };
    const one = await openPage();
    const two = await openPage();
    one.reachSaved("machine:m_1", "journal:a");
    const pass = two.reachSaved("machine:m_1", "journal:a");
    if (!pass) throw new Error("nothing may be saved");
    const image = { hostKey: "journal:a", id: "img", thumbnail: false };
    // Its look for images left behind is over.
    await one.loadSavedImage(image);
    const downloading = two.savedImagePass("journal:a");
    await downloading?.();
    await two.savedThreads()?.saveHost("machine:m_1", list, pass);
    await two.saveImage(image, picture);
    expect(await one.loadSavedImage(image)).not.toBeNull();

    await one.forgetSavedTarget("machine:m_1");
    expect(await two.savedThreads()?.saveHost("machine:m_1", list, pass)).toBe(false);
    await two.saveImage(image, picture, downloading);
    await two.saveImage(image, picture);
    expect(await one.savedThreads()?.loadHost("journal:a")).toBeNull();
    expect(await one.loadSavedImage(image)).toBeNull();
  });

  it("stays when its computer is added again while the images of the removed one still go", async () => {
    const one = await openPage();
    await one.reachSaved("machine:m_1", "journal:a")?.();
    const old = await one.reach("journal:a", "machine:m_1");
    one.kept.write(old, ["a"], "from before");
    await one.kept.flush();
    const threads = one.savedThreads();
    if (!threads) throw new Error("no saved threads");
    // Another window, in which the person adds it again and types.
    const two = await openPage();
    let owner: Awaited<ReturnType<typeof two.reach>> | null = null;
    threads.onForgotten = async () => {
      owner = await two.reach("journal:a", "machine:m_1");
      two.kept.write(owner, ["b"], "typed since");
      await two.kept.flush();
      await new Promise((resolve) => setTimeout(resolve, 5));
    };
    await one.forgetSavedTarget("machine:m_1");
    expect(stored()).toEqual(["typed since"]);
    // And it can go on there.
    if (!owner) throw new Error("never added again");
    two.kept.write(owner, ["b"], "typed since, and more");
    await two.kept.flush();
    expect(stored()).toEqual(["typed since, and more"]);
  });

  it("is handed on without taking what another window wrote for the same entry", async () => {
    const one = await openPage();
    const two = await openPage();
    const mine = await one.reach("journal:a");
    const theirs = await two.reach("journal:a");
    one.kept.write(mine, ["a"], "first window");
    await one.kept.flush();
    // Its own words cannot be stored beside those; it may still send them.
    two.kept.write(theirs, ["a"], "second window");
    expect(await two.kept.claim(theirs, [["a"]])).toEqual(["mine"]);
    two.kept.remove(theirs, ["a"]);
    await two.kept.flush();
    expect(stored()).toEqual(["first window"]);
    // With nothing of its own, what it shows is only older.
    expect(await two.kept.claim(theirs, [["a"]])).toEqual(["changed"]);
    expect(await one.kept.claim(mine, [["a"]])).toEqual(["mine"]);
    expect(await two.kept.claim(theirs, [["a"]])).toEqual(["taken"]);
  });

  it("is one entry where two windows stored the same words, and is claimed by one", async () => {
    const one = await openPage();
    const two = await openPage();
    const mine = await one.reach("journal:a");
    const theirs = await two.reach("journal:a");
    one.kept.write(mine, ["a"], "moved with its lines");
    two.kept.write(theirs, ["a"], "moved with its lines");
    await one.kept.flush();
    await two.kept.flush();
    expect(two.kept.holds(theirs, ["a"])).toBe(true);
    expect(await two.kept.claim(theirs, [["a"]])).toEqual(["mine"]);
    expect(await one.kept.claim(mine, [["a"]])).toEqual(["taken"]);
  });

  it("shows what changed to a window that was not told, once it asks", async () => {
    vi.stubGlobal("BroadcastChannel", undefined);
    const one = await openPage();
    const mine = await one.reach("journal:a");
    one.kept.write(mine, ["a"], "older");
    await one.kept.flush();
    const two = await openPage();
    const theirs = await two.reach("journal:a");
    for (const { take } of await two.kept.list(theirs, [])) take();
    two.elsewhere.mockReturnValue(true);
    one.kept.write(mine, ["a"], "newer");
    await one.kept.flush();
    expect(await two.kept.claim(theirs, [["a"]])).toEqual(["changed"]);
    await vi.waitFor(() =>
      expect(two.elsewhere).toHaveBeenCalledWith("journal:a", ["a"], "newer", {
        isRemoved: false,
      }),
    );
    expect(await two.kept.claim(theirs, [["a"]])).toEqual(["mine"]);
  });

  it("is over for every window once it came to its end, whatever they still have of it", async () => {
    const one = await openPage();
    const mine = await one.reach("journal:a");
    one.kept.write(mine, ["a"], "words");
    await one.kept.flush();
    const two = await openPage();
    const theirs = await two.reach("journal:a");
    for (const { take } of await two.kept.list(theirs, [])) take();
    expect(await one.kept.claim(mine, [["a"]])).toEqual(["mine"]);
    one.kept.end(mine, ["a"], "words");
    await one.kept.flush();
    expect(stored()).toEqual([]);
    // No row is not the same as no claim.
    expect(await two.kept.claim(theirs, [["a"]])).toEqual(["gone"]);
    const over = expect.any(String);
    expect(two.elsewhere).toHaveBeenCalledWith("journal:a", ["a"], null, { over });
    two.kept.write(theirs, ["a"], "typed on");
    await two.kept.flush();
    expect(stored()).toEqual([]);
    const three = await openPage();
    expect(await three.kept.list(await three.reach("journal:a"), [])).toEqual([]);
  });

  it("is handed on by one window also after its row ran out in both", async () => {
    const one = await openPage();
    const mine = await one.reach("journal:a");
    one.kept.write(mine, ["a"], "words");
    await one.kept.flush();
    const two = await openPage();
    const theirs = await two.reach("journal:a");
    for (const { take } of await two.kept.list(theirs, [])) take();
    await one.dropWorkFromBefore("journal:a", Date.now() + 1);
    expect(stored()).toEqual([]);
    expect(await one.kept.claim(mine, [["a"]])).toEqual(["mine"]);
    expect(await two.kept.claim(theirs, [["a"]])).toEqual(["taken"]);
  });

  it("stays claimed for as long as its window is there, and not much longer", async () => {
    const one = await openPage();
    const mine = await one.reach("journal:a");
    one.kept.write(mine, ["a"], "words");
    await one.kept.flush();
    const two = await openPage();
    const theirs = await two.reach("journal:a");
    for (const { take } of await two.kept.list(theirs, [])) take();
    vi.useFakeTimers();
    const claim = async (page: typeof one, owner: typeof mine) => {
      const asked = page.kept.claim(owner, [["a"]]);
      await vi.advanceTimersByTimeAsync(100);
      return asked;
    };
    expect(await claim(one, mine)).toEqual(["mine"]);
    // The draft it goes to cannot be stored for a while.
    await vi.advanceTimersByTimeAsync(4 * one.CLAIM_MS);
    expect(await claim(two, theirs)).toEqual(["taken"]);
    const closed = one.resetKeptWorkForTests();
    await vi.advanceTimersByTimeAsync(one.CLAIM_MS);
    await closed;
    expect(await claim(two, theirs)).toEqual(["mine"]);
  });

  it("is not waited for for ever when storage says nothing", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a");
    page.kept.write(owner, ["a"], "words");
    await page.kept.flush();
    idb.versionChange("rein-kept-work");
    vi.spyOn(idb.factory, "open").mockReturnValue({} as IDBOpenDBRequest);
    vi.useFakeTimers();
    const asked = page.kept.claim(owner, [["a"]]);
    await vi.advanceTimersByTimeAsync(page.CLAIM_WAIT_MS);
    expect(await asked).toEqual(["unsure"]);
  });

  it("is not handed on where the claim is refused, unless no other window can know it", async () => {
    const one = await openPage();
    const two = await openPage();
    const mine = await one.reach("journal:a");
    await two.reach("journal:a");
    one.kept.write(mine, ["a"], "stored once");
    await one.kept.flush();
    // The computer was removed in the other window: this one's pass is over.
    await two.forgetSavedHost("journal:a");
    expect(await one.kept.claim(mine, [["a"], ["never kept"]])).toEqual(["unsure", "mine"]);
  });

  it("is not handed on when the answer to the claim was lost, and is on the next try", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a");
    page.kept.write(owner, ["a"], "words");
    await page.kept.flush();
    idb.loseNextAnswer("rein-kept-work");
    expect(await page.kept.claim(owner, [["a"]])).toEqual(["unsure"]);
    expect(await page.kept.claim(owner, [["a"]])).toEqual(["mine"]);
  });

  it("goes with a daemon known only by its journal, once the person removed it", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a");
    page.kept.write(owner, ["a"], "one");
    await page.kept.flush();
    page.kept.write(owner, ["a"], "two");
    await page.forgetSavedHost("journal:a");
    await page.kept.flush();
    expect(stored()).toEqual([]);
  });

  it("is hidden while a computer refuses this device, and stays as it is", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a", "machine:m_1");
    page.kept.write(owner, ["a"], "words|theirs");
    page.noteRefusal("machine:m_1", { name: "orion", host: null });
    // Typed just before: stored, though nothing of it is shown.
    await page.kept.flush();
    const { result } = renderHook(() => page.useWorkOwner("machine:m_1"));
    expect(result.current).toBeNull();
    await page.forgetLongRefused();
    expect(rows()).toMatchObject([{ text: "words", origin: "theirs" }]);
    act(() => page.noteAccepted("machine:m_1"));
    expect(result.current).toBe(owner);
  });

  it("keeps the words and drops what came from a computer that refused for a week", async () => {
    const page = await openPage();
    const old = await page.reach("journal:a", "machine:m_1");
    const other = await page.reach("journal:b", "machine:m_2");
    page.kept.write(old, ["a"], "words|theirs");
    page.kept.write(other, ["a"], "others|theirs");
    await page.kept.flush();
    const heard = vi.fn();
    page.onWorkForgotten((how, which) => heard(how, which(old), which(other)));
    page.noteRefusal(
      "machine:m_1",
      { name: "orion", host: null },
      Date.now() - page.REFUSED_KEEP_MS,
    );
    await page.forgetLongRefused();
    expect(rows()).toMatchObject([
      { text: "words", origin: null },
      { text: "others", origin: "theirs" },
    ]);
    expect(heard).toHaveBeenCalledWith("stripped", true, false);

    // Offered to the person, who may throw it away.
    const { result } = renderHook(() => page.useUnsentWork("machine:m_1"));
    await waitFor(() =>
      expect(result.current.unsent).toMatchObject([{ about: "a.ts", text: "words" }]),
    );
    const [offered] = result.current.unsent;
    if (!offered) throw new Error("nothing is offered");
    act(() => result.current.discard(offered));
    await waitFor(() => expect(result.current.unsent).toEqual([]));
    expect(stored()).toEqual(["others"]);
  });

  it("comes without what was dropped when its write was still waiting in another window", async () => {
    const one = await openPage();
    const two = await openPage();
    await one.reach("journal:a", "machine:m_1");
    const owner = await two.reach("journal:a", "machine:m_1");
    two.kept.write(owner, ["a"], "words|theirs");
    // The computer leaves the account; this window has not heard of it.
    one.forgetRemovedMachines(["m_2"]);
    await one.kept.list(owner, []);
    await two.kept.flush();
    expect(rows()).toMatchObject([{ text: "words", origin: null }]);

    // Back, and a hello later, it is kept whole again.
    const again = await openPage();
    const back = await again.reach("journal:a", "machine:m_1");
    again.kept.write(back, ["b"], "new|theirs");
    await again.kept.flush();
    expect(rows()).toMatchObject([{ origin: null }, { text: "new", origin: "theirs" }]);
  });

  it("comes without it also where the window that dropped it never heard of the computer", async () => {
    const one = await openPage();
    const two = await openPage();
    const owner = await two.reach("journal:a", "machine:m_1");
    // The first edit there: no row names the computer, only that window does.
    two.kept.write(owner, ["a"], "words|theirs");
    one.forgetRemovedMachines(["m_2"]);
    await vi.waitFor(() => expect(reached("machine:m_1")).toMatchObject({ dropped: true }));
    await two.kept.flush();
    expect(rows()).toMatchObject([{ text: "words", origin: null }]);
  });

  it("comes without it also when another window stores it just as the computer is dropped", async () => {
    const one = await openPage();
    const two = await openPage();
    await one.reach("journal:a", "machine:m_1");
    const owner = await two.reach("journal:a", "machine:m_1");
    // Wherever the write lands between the steps of the other window.
    for (let late = 0; late < 5; late += 1) {
      await two.reach("journal:a", "machine:m_1");
      two.kept.write(owner, ["a"], `words ${late}|theirs`);
      const dropping = one.dropWorkOrigins(() => true);
      for (let turn = 0; turn < late; turn += 1) await new Promise((go) => setTimeout(go, 0));
      await Promise.all([two.kept.flush(), dropping]);
      expect(rows()).toMatchObject([{ text: `words ${late}`, origin: null }]);
    }
  });

  it.each([
    ["a mark on it", true],
    ["nothing noted of it yet", false],
  ])("comes without it when only an old hello is stored again, with %s", async (_what, noted) => {
    const one = await openPage();
    const two = await openPage();
    if (noted) await one.reach("journal:a", "machine:m_1");
    idb.failWrites("rein-kept-work", "workIndex");
    const owner = reachDaemon("journal:a", "machine:m_1", "machine:m_1", two);
    await expect(owner.pass()).rejects.toThrow();
    idb.allowWrites("rein-kept-work", "workIndex");
    // The computer leaves the account, and no new connection follows.
    one.noteRefusal("machine:m_1", { name: "orion", host: null });
    one.forgetRemovedMachines(["m_2"]);
    await one.dropWorkOrigins(() => false);
    two.kept.write(owner, ["a"], "words|theirs");
    await two.kept.flush();
    expect(rows()).toMatchObject([{ text: "words", origin: null }]);
  });

  it("is kept whole again once the computer accepts this very page after a week", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a", "machine:m_1");
    const about = { name: "orion", host: null };
    page.noteRefusal("machine:m_1", about, Date.now() - page.REFUSED_KEEP_MS);
    await page.forgetLongRefused();
    page.noteAccepted("machine:m_1");
    // The page never went: its owner is the same one.
    expect(await page.reach("journal:a", "machine:m_1")).toBe(owner);
    page.kept.write(owner, ["a"], "words|theirs");
    await page.kept.flush();
    expect(rows()).toMatchObject([{ text: "words", origin: "theirs" }]);
  });

  it("remembers a computer that never comes back for a month, and nothing of it is kept after", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a", "machine:m_1");
    await page.dropWorkOrigins(() => true);
    expect(reached("machine:m_1")).toMatchObject({ dropped: true });
    const later = Date.now() + DRAFT_MAX_AGE_MS + 1_000;
    vi.spyOn(Date, "now").mockReturnValue(later);
    (await openPage()).startKeptWork();
    await vi.waitFor(() => expect(reached("machine:m_1")).toBeUndefined());
    page.kept.write(owner, ["a"], "words|theirs");
    await page.kept.flush();
    expect(rows()).toMatchObject([{ text: "words", origin: null }]);
  });

  it("keeps the words for a computer whose pairing another one replaced", async () => {
    const page = await openPage();
    const { noteKeptComputer } = await import("../keptComputers");
    const studio = { way: "local", name: "studio", hosts: ["host_studio"] };
    noteKeptComputer(["paired:key_a"], studio);
    const owner = await page.reach("journal:a", "paired:key_a");
    page.kept.write(owner, ["a"], "words|theirs");
    await page.kept.flush();
    await page.leaveReplacedPairing("paired:key_a");
    // The transport says it again as it dials and shakes hands.
    await page.leaveReplacedPairing("paired:key_a");
    expect(rows()).toMatchObject([{ text: "words", origin: null }]);
    expect(page.refusalOf("paired:key_a")).toMatchObject({ name: "studio", replaced: true });
    const { result } = renderHook(() => page.useUnsentWork("paired:key_a"));
    await waitFor(() => expect(result.current.unsent).toMatchObject([{ text: "words" }]));
  });

  it("is purged whichever window wrote it", async () => {
    const one = await openPage();
    const two = await openPage();
    const mine = await one.reach("journal:a");
    const theirs = await two.reach("journal:a");
    one.kept.write(mine, ["a"], "holds a secret");
    await one.kept.flush();
    two.kept.purge(theirs, ["a"]);
    await two.kept.flush();
    expect(stored()).toEqual([]);
  });

  it("stays out once purged, also where another window's write was still waiting", async () => {
    const one = await openPage();
    const two = await openPage();
    const mine = await one.reach("journal:a");
    const theirs = await two.reach("journal:a");
    two.kept.write(theirs, ["secret.txt"], "holds a secret");
    two.kept.write(theirs, ["b"], "holds none");
    one.kept.purge(mine, ["secret.txt"]);
    // Typed on, before the purge is stored.
    one.kept.write(mine, ["secret.txt"], "holds a secret, too");
    await one.kept.flush();
    await two.kept.flush();
    expect(stored()).toEqual(["holds none"]);
    // It stays with that page, which asks before it is left.
    expect(two.kept.holds(theirs, ["secret.txt"])).toBe(false);
    // What is noted does not say which file it is.
    const index = [...(idb.rows("rein-kept-work", "workIndex")?.values() ?? [])];
    expect(JSON.stringify(index)).not.toContain("secret.txt");
  });

  it("is not touched by an old account's list that arrives after another tab signed in anew", async () => {
    const old = await openPage();
    const asked = old.askedAccount();
    await asked?.work();
    const other = await openPage();
    await other.forgetSavedThreads();
    const owner = await other.reach("journal:b", "machine:m_b");
    other.kept.write(owner, ["a"], "words|theirs");
    await other.kept.flush();

    old.forgetRemovedMachines(["m_a"], asked);
    // Nor when the news of the sign-out has not reached this tab yet.
    localStorage.clear();
    old.forgetRemovedMachines(["m_a"], asked);
    expect(await old.dropWorkOrigins(() => true, asked?.work)).toEqual([]);
    expect(rows()).toMatchObject([{ text: "words", origin: "theirs" }]);
    expect(old.askedAccount()).not.toBeNull();
  });

  it("is offered again when another window put other words there meanwhile", async () => {
    const one = await openPage();
    const two = await openPage();
    const mine = await one.reach("journal:a", "machine:m_1");
    one.kept.write(mine, ["a"], "read");
    await one.kept.flush();
    const { result } = renderHook(() => two.useUnsentWork("machine:m_1"));
    await waitFor(() => expect(result.current.unsent).toMatchObject([{ text: "read" }]));
    const [offered] = result.current.unsent;
    if (!offered) throw new Error("nothing is offered");
    one.kept.write(mine, ["a"], "typed since");
    await one.kept.flush();
    act(() => result.current.discard(offered));
    await waitFor(() => expect(result.current.unsent).toMatchObject([{ text: "typed since" }]));
    expect(stored()).toEqual(["typed since"]);
  });

  it("lets no window send a reply again that a daemon has, whichever one discards it", async () => {
    const [one, two, three] = [await openPage(), await openPage(), await openPage()];
    await one.endReply("c_has", "accepted");
    await two.endReply("c_has", "discarded");
    await three.reviveReply("c_has");
    expect(await three.mayReplyGo("c_has", true)).toBe("over");
    // One that was only discarded can be asked for again.
    await one.endReply("c_not", "discarded");
    await three.reviveReply("c_not");
    expect(await three.mayReplyGo("c_not", true)).toBe("mine");
  });

  it("keeps a reply's claim for as long as the reply", async () => {
    const page = await openPage();
    expect(await page.mayReplyGo("c_1", true)).toBe("mine");
    const reply = {
      clientMessageId: "c_1",
      text: "hello",
      attachments: [],
      at: "",
      since: 0,
      daemonMachineId: null,
      maybeSent: false,
      maybeSentUnkeyed: false,
      status: "waiting",
    };
    const key = "rein.heldReplies.v1.host.t_1.c_1";
    localStorage.setItem(key, JSON.stringify(reply));
    vi.spyOn(Date, "now").mockReturnValue(Date.now() + DRAFT_MAX_AGE_MS + 1_000);
    const later = await openPage();
    later.startKeptWork();
    // The first answer only comes after the look for what is too old was asked for.
    await later.mayReplyGo("c_1", false);
    expect(await later.mayReplyGo("c_1", false)).toBe("taken");
    localStorage.removeItem(key);
    const last = await openPage();
    last.startKeptWork();
    await last.mayReplyGo("c_1", false);
    expect(await last.mayReplyGo("c_1", false)).toBe("mine");
  });

  it("keeps the words for a computer that left the account by somebody else's hand", async () => {
    const page = await openPage();
    const owner = await page.reach("journal:a", "machine:m_1");
    page.kept.write(owner, ["a"], "words|theirs");
    await page.kept.flush();
    page.forgetRemovedMachines(["m_2"]);
    await waitFor(() => expect(rows()).toMatchObject([{ text: "words", origin: null }]));
    // Nothing but the words knows the computer, and it is named for them.
    await waitFor(() => expect(page.refusalOf("machine:m_1")).toMatchObject({ left: true }));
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
    await page.reach("journal:c", "ssh:box", "ssh:box");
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
    expect(one.elsewhere).toHaveBeenLastCalledWith(
      "journal:a",
      ["a.ts"],
      "second window",
      expect.anything(),
    );
  });

  describe("a removal wins over every write asked for before it", () => {
    const setUp = async () => {
      const page = await openPage();
      const owner = await page.reach("journal:a");
      const gone = async () => {
        await page.kept.flush();
        expect(stored()).toEqual([]);
        const next = await openPage();
        expect(await next.kept.list(await next.reach("journal:a"), [])).toEqual([]);
      };
      return { page, owner, gone };
    };

    it("one that is under way", async () => {
      const { page, owner, gone } = await setUp();
      page.kept.write(owner, ["a"], "one");
      const writing = page.kept.flush();
      page.kept.remove(owner, ["a"]);
      await writing;
      await gone();
    });

    it("one the page was put away with", async () => {
      const { page, owner, gone } = await setUp();
      page.kept.write(owner, ["a"], "one");
      window.dispatchEvent(new Event("pagehide"));
      page.kept.write(owner, ["a"], "two");
      window.dispatchEvent(new Event("pagehide"));
      page.kept.remove(owner, ["a"]);
      window.dispatchEvent(new Event("pagehide"));
      await gone();
    });

    it("one that landed without the page hearing of it", async () => {
      const { page, owner, gone } = await setUp();
      idb.loseNextAnswer("rein-kept-work");
      page.kept.write(owner, ["a"], "one");
      await page.kept.flush();
      expect(stored()).toEqual(["one"]);
      page.kept.remove(owner, ["a"]);
      await gone();
    });

    it("and is none when the work is put back at once", async () => {
      const { page, owner } = await setUp();
      page.kept.write(owner, ["a"], "one");
      await page.kept.flush();
      page.kept.remove(owner, ["a"]);
      page.kept.write(owner, ["a"], "one");
      // Its row is there all along: a crash in between would lose it.
      for (let step = 0; step < 20; step += 1) {
        expect(stored()).toEqual(["one"]);
        await new Promise((resolve) => setTimeout(resolve, 1));
      }
    });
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

    // And at a start at which no computer answers.
    vi.setSystemTime(Date.now() + DRAFT_MAX_AGE_MS);
    (await openPage()).savedThreads();
    await vi.waitFor(() => expect(stored()).toEqual([]));
  });
});
