// @vitest-environment jsdom

import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadId } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { isBusy } from "@/lib/platform/otaSafeApply";
import { forgetSavedThreads } from "@/lib/store/cache/instance";
import {
  CLAIM_MS,
  dropWorkFromBefore,
  dropWorkOrigins,
  resetKeptWorkForTests,
} from "@/lib/store/cache/keptWork";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";
import { reachDaemon } from "@/test/workOwner";
import {
  addReviewComment,
  claimReviewComments,
  deleteReviewComment,
  editReviewComment,
  followQuote,
  listReviewComments,
  type ReviewCommentInput,
  type ReviewPlace,
  readReviewDraft,
  resetReviewComments,
  restoreReviewComments,
  sendCommentsToDraft,
  updateReviewComment,
  useKeptReviewComments,
  useReviewDraft,
  useReviewEdit,
} from "./reviewComments";

await ensureNamespaces(["ide"]);

const thread = "th_1" as ThreadId;
const HOST = "journal:a";
const input: ReviewCommentInput = {
  computer: HOST,
  threadId: thread,
  path: "a.ts",
  side: "new",
  startLine: 2,
  endLine: 2,
  lines: [{ number: 2, sign: "+", text: "let x = 1;" }],
  text: "Keep it const.",
  scope: "head",
  source: "head",
  sourceLabel: "HEAD",
};
const place: ReviewPlace = { computer: HOST, threadId: thread, path: "a.ts", scope: "head" };
const words = (computer = HOST) =>
  listReviewComments(thread, computer).map((comment) => comment.text);

let idb: FakeIndexedDb;
const rows = () =>
  [...(idb.rows("rein-kept-work", "work")?.keys() ?? [])].map((key) => String(key));

/** The thread's view opens on a live connection to the daemon. */
const open = (hostKey = HOST, target = "local"): Promise<void> =>
  restoreReviewComments(reachDaemon(hostKey, target), thread);

/** Everything in the page's memory goes; what was kept comes back. */
async function restart(): Promise<void> {
  await settled();
  resetReviewComments();
  expect(words()).toEqual([]);
  await open();
}

function type(text: string): void {
  const { result } = renderHook(() => useReviewDraft(place));
  const { side, startLine, endLine, lines } = input;
  act(() => result.current[1](() => ({ quote: { side, startLine, endLine, lines }, text })));
}

/** Another window on the same thread: its own copy of the modules over the same storage. */
async function otherWindow(): Promise<typeof import("./reviewComments")> {
  vi.resetModules();
  const other = await import("./reviewComments");
  const modules = {
    ...(await import("@/lib/store/cache/keptWork")),
    ...(await import("@/lib/store/cache/instance")),
  };
  await other.restoreReviewComments(reachDaemon(HOST, "local", "local", modules), thread);
  return other;
}

/** Whether the browser would ask now; asking also writes what is not stored yet. */
function leave(): boolean {
  const event = new Event("beforeunload", { cancelable: true });
  window.dispatchEvent(event);
  return event.defaultPrevented;
}

/** Everything written so far has landed or was refused. */
async function settled(): Promise<void> {
  leave();
  await new Promise((resolve) => setTimeout(resolve, 30));
}

beforeEach(async () => {
  // What the last case left waiting never reaches this one's database.
  resetReviewComments();
  await resetKeptWorkForTests();
  localStorage.clear();
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("review comments kept on this device", () => {
  it("come back after a restart, with the edit and the new comment being typed", async () => {
    await open();
    const first = addReviewComment(input);
    addReviewComment({ ...input, path: "b.ts", text: "And here.", scope: "base:main" });
    updateReviewComment(first.id, "Keep it const, please.");
    editReviewComment(first.id, "Keep it const, or");
    type("Half a thought");
    await restart();

    expect(words()).toEqual(["Keep it const, please.", "And here."]);
    expect(listReviewComments(thread, HOST)[0]).toMatchObject({
      lines: input.lines,
      scope: "head",
    });
    expect(renderHook(() => useReviewEdit(first.id)).result.current).toBe("Keep it const, or");
    expect(readReviewDraft(place)?.text).toBe("Half a thought");
    expect(leave()).toBe(false);
  });

  it("belong to one computer's thread, not to another's with the same id", async () => {
    await open();
    addReviewComment(input);
    await settled();
    await open("journal:b", "machine:m_1");
    expect(words("journal:b")).toEqual([]);
    addReviewComment({ ...input, computer: "journal:b", text: "On the other one." });
    await settled();
    resetReviewComments();
    await open("journal:b", "machine:m_1");
    expect(words("journal:b")).toEqual(["On the other one."]);
    expect(words()).toEqual([]);
    await open();
    expect(words()).toEqual(["Keep it const."]);
  });

  it("are never stored with a secret in them, and the page asks instead", async () => {
    await open();
    const key = `-----BEGIN ${"OPENSSH"} PRIVATE KEY-----`;
    const cases: ReviewCommentInput[] = [
      { ...input, path: ".env.local" },
      { ...input, secret: true },
      { ...input, text: `Drop this: ${key}` },
      { ...input, lines: [{ number: 2, sign: "+", text: key }] },
    ];
    for (const secret of cases) {
      const { id } = addReviewComment(secret);
      editReviewComment(id, "Even its edit.");
      await settled();
      expect(rows(), secret.path).toEqual([]);
      expect(leave()).toBe(true);
      deleteReviewComment(id);
    }
    type(`Drop ${key}`);
    await settled();
    expect(rows()).toEqual([]);
    expect(leave()).toBe(true);
    type("Drop the key");
    await settled();
    expect(rows()).toHaveLength(1);
    // One that got a secret later goes again.
    type(`Drop the key ${key}`);
    await settled();
    expect(rows()).toEqual([]);
  });

  it("stay gone once deleted", async () => {
    await open();
    const { id } = addReviewComment(input);
    await restart();
    editReviewComment(id, "changed");
    deleteReviewComment(id);
    await restart();
    expect(words()).toEqual([]);
    expect(rows()).toEqual([]);
  });

  it("are kept when they were written before the connection answered", async () => {
    const owner = reachDaemon(HOST);
    addReviewComment({ ...input, computer: "local" });
    expect(leave()).toBe(true);
    const { result } = renderHook(() => useKeptReviewComments("local", owner, thread));
    expect(result.current).toBe(HOST);
    expect(words()).toEqual(["Keep it const."]);
    await settled();
    expect(leave()).toBe(false);
    await restart();
    expect(words()).toEqual(["Keep it const."]);
  });

  it("stay on screen when storage refuses them, and the page asks before it is left", async () => {
    await open();
    idb.failWrites("rein-kept-work", "work");
    addReviewComment(input);
    await settled();
    expect(leave()).toBe(true);
    expect(words()).toEqual(["Keep it const."]);
    idb.allowWrites("rein-kept-work", "work");
    await settled();
    expect(leave()).toBe(false);
    await restart();
    expect(words()).toEqual(["Keep it const."]);
  });

  it("go once the draft that has them is stored, and take no newer one along", async () => {
    await open();
    addReviewComment(input);
    let stored: () => void = () => undefined;
    const send = () =>
      sendCommentsToDraft({
        host: "host_1",
        threadId: thread,
        comments: listReviewComments(thread, HOST),
        read: () => "",
        write: () => ({ updatedAt: 1, nonce: "a" }),
        stored: () => new Promise<void>((resolve) => (stored = resolve)),
        remove: deleteReviewComment,
      });
    send();
    expect(words()).toEqual([]);
    // The page went before the draft reached the disk: nothing is lost.
    await restart();
    expect(words()).toEqual(["Keep it const."]);

    send();
    addReviewComment({ ...input, text: "Written since." });
    stored();
    await restart();
    expect(words()).toEqual(["Written since."]);
  });

  it("still count as unsaved when neither they nor the draft could be stored", async () => {
    await open();
    idb.failWrites("rein-kept-work", "work");
    const { id } = addReviewComment(input);
    let stored: () => void = () => undefined;
    deleteReviewComment(id, new Promise<void>((resolve) => (stored = resolve)));
    expect(words()).toEqual([]);
    await settled();
    expect(leave()).toBe(true);
    stored();
    await settled();
    expect(leave()).toBe(false);
  });

  it("come back without the lines they quote once those were dropped", async () => {
    await open(HOST, "machine:m_1");
    addReviewComment(input);
    await settled();
    await dropWorkOrigins((target) => target === "machine:m_1");
    // Out of this page too: the words are safe on disk.
    expect(words()).toEqual([]);
    await open(HOST, "machine:m_1");
    expect(words()).toEqual(["Keep it const."]);
    const [comment] = listReviewComments(thread, HOST);
    expect(comment?.lines).toEqual([{ number: 2, sign: "+", text: "" }]);
    // So it is put under no line that it may not be about.
    expect(comment && followQuote(comment, ["a", "let x = 1;"])).toBeNull();
  });

  it("are sent from one window only", async () => {
    await open();
    addReviewComment(input);
    addReviewComment({ ...input, text: "Second." });
    await settled();

    // Another window on the same thread, which shows both.
    const other = await otherWindow();
    const there = () => other.listReviewComments(thread, HOST);
    expect(there()).toHaveLength(2);

    // Pressed in both at once: only one of them gets each.
    const [first] = listReviewComments(thread, HOST);
    if (!first) throw new Error("no comment");
    const mine = claimReviewComments([first]);
    // A second press while the first is asked sends nothing twice.
    expect(claimReviewComments([first])).toEqual({
      mine: [],
      unsure: [],
      elsewhere: 0,
      changed: 0,
    });
    const [here, theirs] = await Promise.all([mine, other.claimReviewComments(there())]);
    expect([...here.mine, ...theirs.mine].map((comment) => comment.text).sort()).toEqual([
      "Keep it const.",
      "Second.",
    ]);
    await vi.waitFor(() => expect([...words(), ...there()]).toHaveLength(2));
  });

  it("stay in both windows while storage refuses the claim, and go from one after that", async () => {
    await open();
    addReviewComment(input);
    await settled();
    const other = await otherWindow();
    const there = () => other.listReviewComments(thread, HOST);
    const claims = async () => {
      const both = await Promise.all([
        claimReviewComments(listReviewComments(thread, HOST)),
        other.claimReviewComments(there()),
      ]);
      const count = (of: "mine" | "unsure") => both.flatMap((claimed) => claimed[of]).length;
      return { mine: count("mine"), unsure: count("unsure") };
    };

    idb.failWrites("rein-kept-work", "workIndex");
    expect(await claims()).toEqual({ mine: 0, unsure: 2 });
    expect([words(), there().length]).toEqual([["Keep it const."], 1]);
    idb.allowWrites("rein-kept-work", "workIndex");
    expect(await claims()).toEqual({ mine: 1, unsure: 0 });
  });

  it("with the same edit open in two windows are sent once, and are gone from both", async () => {
    await open();
    const { id } = addReviewComment(input);
    editReviewComment(id, "Keep it const, please.");
    await settled();
    const other = await otherWindow();
    const [there] = other.listReviewComments(thread, HOST);
    if (!there) throw new Error("no comment");
    const claimed = await claimReviewComments(listReviewComments(thread, HOST));
    expect(claimed.mine).toHaveLength(1);
    deleteReviewComment(id, Promise.resolve());
    await vi.waitFor(() => expect(other.listReviewComments(thread, HOST)).toEqual([]));
    // Pressed there before it heard of it: nothing goes a second time.
    expect(await other.claimReviewComments([there])).toMatchObject({ mine: [], elsewhere: 1 });
    // Nor does a letter typed there bring it back.
    other.editReviewComment(id, "Keep it const, please!");
    await settled();
    expect(rows()).toEqual([]);
  });

  it("go on as comments of their own where another window has other words", async () => {
    await open();
    const { id } = addReviewComment(input);
    await settled();
    // That window hears nothing of this one, as when the browser put it to sleep.
    vi.stubGlobal("BroadcastChannel", undefined);
    const other = await otherWindow();
    await claimReviewComments(listReviewComments(thread, HOST));
    other.editReviewComment(id, "Not this, but");
    deleteReviewComment(id, Promise.resolve());
    await vi.waitFor(() => expect(rows()).toEqual([]));

    // Pressed there: its own words go, once, and not the ones that went already.
    const claimed = await other.claimReviewComments(other.listReviewComments(thread, HOST));
    expect(claimed).toMatchObject({
      mine: [{ shownAs: id, text: "Not this, but" }],
      elsewhere: 0,
    });
    const own = claimed.mine[0]?.id ?? "";
    expect(own).not.toBe(id);
    // The box they were typed in stays open with them.
    expect(renderHook(() => other.useReviewEdit(own)).result.current).toBe("Not this, but");
  });

  it("do not go on as the older wording that the words sent were made from", async () => {
    await open();
    const { id } = addReviewComment(input);
    await settled();
    // That window hears nothing of this one.
    vi.stubGlobal("BroadcastChannel", undefined);
    const other = await otherWindow();
    other.updateReviewComment(id, "Older wording");
    const texts = () =>
      [...(idb.rows("rein-kept-work", "work")?.values() ?? [])].map((row) => row.text);
    await vi.waitFor(() => expect(texts()).toEqual(["Older wording"]), { timeout: 2_000 });
    resetReviewComments();
    await open();
    expect(words()).toEqual(["Older wording"]);
    editReviewComment(id, "Newer wording");
    await claimReviewComments(listReviewComments(thread, HOST));
    deleteReviewComment(id, Promise.resolve());
    await vi.waitFor(() => expect(rows()).toEqual([]));
    const pressed = await other.claimReviewComments(other.listReviewComments(thread, HOST));
    expect(pressed).toMatchObject({ mine: [], elsewhere: 1 });
    expect(other.listReviewComments(thread, HOST)).toEqual([]);
  });

  it("half typed in one window are not added a second time from another", async () => {
    await open();
    type("Half a thought");
    await settled();
    const other = await otherWindow();
    expect(other.readReviewDraft(place)?.text).toBe("Half a thought");
    addReviewComment({ ...input, text: "The whole thought" });
    const { result } = renderHook(() => useReviewDraft(place));
    act(() => result.current[1](() => null));
    await vi.waitFor(() => expect(other.readReviewDraft(place)).toBeNull());
  });

  it("are over also where their edit was opened in another window, and not typed in", async () => {
    await open();
    const { id } = addReviewComment(input);
    await settled();
    const other = await otherWindow();
    other.editReviewComment(id, input.text);
    // It looks at what is not stored, as before a reload, and again after a while.
    await settled();
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(rows()).toHaveLength(1);
    const claimed = await claimReviewComments(listReviewComments(thread, HOST));
    expect(claimed.mine).toHaveLength(1);
    deleteReviewComment(id, Promise.resolve());
    await vi.waitFor(() => expect(other.listReviewComments(thread, HOST)).toEqual([]));
    expect(rows()).toEqual([]);
  });

  it("change under an edit that was only opened, and not under one that was typed in", async () => {
    await open();
    const [first, second] = [addReviewComment(input), addReviewComment(input)];
    await settled();
    const other = await otherWindow();
    other.editReviewComment(first.id, input.text);
    other.editReviewComment(second.id, "Typed there");
    updateReviewComment(first.id, "New words");
    const edit = (id: string) => renderHook(() => other.useReviewEdit(id)).result.current;
    await vi.waitFor(() => expect(edit(first.id)).toBe("New words"), { timeout: 2_000 });
    expect(edit(second.id)).toBe("Typed there");
  });

  it("given up after more was typed do not stay in a window that had read them", async () => {
    await open();
    type("Half a sentence");
    await settled();
    const other = await otherWindow();
    expect(other.readReviewDraft(place)?.text).toBe("Half a sentence");
    type("Half a sentence, and more");
    const stored = () =>
      [...(idb.rows("rein-kept-work", "work")?.values() ?? [])].map((row) => row.text);
    await vi.waitFor(() => expect(stored()).toEqual(["Half a sentence, and more"]), {
      timeout: 2_000,
    });
    // The other window has heard of that.
    await new Promise((resolve) => setTimeout(resolve, 50));
    const { result } = renderHook(() => useReviewDraft(place));
    act(() => result.current[1](() => null));
    await vi.waitFor(() => expect(other.readReviewDraft(place)).toBeNull());
  });

  it("show their saved words where another window had read the edit half done", async () => {
    await open();
    const { id } = addReviewComment(input);
    editReviewComment(id, "Half of the new words");
    await settled();
    const other = await otherWindow();
    const edit = () => renderHook(() => other.useReviewEdit(id)).result.current;
    expect(edit()).toBe("Half of the new words");
    updateReviewComment(id, "All of the new words");
    editReviewComment(id, null);
    await vi.waitFor(() => expect(edit()).toBeUndefined(), { timeout: 2_000 });
    const texts = () => other.listReviewComments(thread, HOST).map(({ text }) => text);
    await vi.waitFor(() => expect(texts()).toEqual(["All of the new words"]), { timeout: 2_000 });
  });

  describe("read by another window while their edit was half done, which then hears nothing", () => {
    const half = "Half of the new words";
    /** The other window has the half-done edit, and is not told of anything after it. */
    async function deafWindow() {
      await open();
      const { id } = addReviewComment(input);
      editReviewComment(id, half);
      await settled();
      vi.stubGlobal("BroadcastChannel", undefined);
      const other = await otherWindow();
      const edit = () => renderHook(() => other.useReviewEdit(id)).result.current;
      expect(edit()).toBe(half);
      return { id, other, edit };
    }
    const stored = () =>
      [...(idb.rows("rein-kept-work", "work")?.values() ?? [])].map((row) => row.text);
    const moveTo7 = (other: Awaited<ReturnType<typeof otherWindow>>) =>
      other.moveReviewComments(
        other
          .listReviewComments(thread, HOST)
          .map((comment) => ({ ...comment, startLine: 7, endLine: 7 })),
      );
    const shown = (other: Awaited<ReturnType<typeof otherWindow>>) =>
      other.listReviewComments(thread, HOST).map((comment) => comment.text);
    /** Presses Send to agent in that window: what is told, and what would go. */
    async function press(other: Awaited<ReturnType<typeof otherWindow>>) {
      const claimed = await other.claimReviewComments(other.listReviewComments(thread, HOST));
      const text = other.sendCommentsToDraft({
        host: "host",
        threadId: thread,
        comments: claimed.mine,
        read: () => "",
        write: () => undefined,
        remove: () => undefined,
      });
      return { changed: claimed.changed, text };
    }

    it.each([
      ["saved", "All of the new words"],
      ["given up", input.text],
    ])("go as they are once it was %s", async (_how, text) => {
      const { id, other, edit } = await deafWindow();
      if (text !== input.text) updateReviewComment(id, text);
      editReviewComment(id, null);
      await vi.waitFor(() => expect(stored()).toEqual([text]), { timeout: 2_000 });
      // The file changes there as well, and the comment goes along with its lines.
      moveTo7(other);
      expect(await press(other)).toEqual({ changed: 1, text: "" });
      await vi.waitFor(() => expect(edit()).toBeUndefined());
      await vi.waitFor(() => expect(shown(other)).toEqual([text]));
      // The view finds the lines again for what was read.
      moveTo7(other);
      const again = await press(other);
      expect(again.text).toContain("line 7");
      expect(again.text).toContain(`Comment: ${text}`);
      expect(again.text).not.toContain(half);
    });

    it("are sent as they were saved there since, though storage has other ones", async () => {
      const { id, other } = await deafWindow();
      updateReviewComment(id, "All of the new words");
      editReviewComment(id, null);
      await vi.waitFor(() => expect(stored()).toEqual(["All of the new words"]), {
        timeout: 2_000,
      });
      other.updateReviewComment(id, "Saved there");
      other.editReviewComment(id, null);
      moveTo7(other);
      const { changed, text } = await press(other);
      expect(changed).toBe(0);
      // One comment, with what each window saved.
      expect(text).toContain("Comment: All of the new words\n\nSaved there");
    });

    it.each([
      ["given up", null],
      ["typed on", "Half of the new words, and more"],
    ])(
      "go at the first press as they were saved there, with the edit %s here",
      async (_how, typed) => {
        const { id, other } = await deafWindow();
        editReviewComment(id, typed);
        const left = typed === null ? [input.text] : [input.text, typed];
        await vi.waitFor(() => expect(stored().sort()).toEqual(left.sort()), { timeout: 2_000 });
        other.updateReviewComment(id, "Saved there");
        other.editReviewComment(id, null);
        const { changed, text } = await press(other);
        expect(changed).toBe(0);
        expect(text).toContain("Comment: Saved there");
      },
    );

    /** Saves the comment where it was begun, unheard by the other window. */
    async function finish(id: string) {
      updateReviewComment(id, "All of the new words");
      editReviewComment(id, null);
      await vi.waitFor(() => expect(stored()).toEqual(["All of the new words"]), {
        timeout: 2_000,
      });
    }

    it("are sent as they were saved there, also after another edit was stored and given up", async () => {
      const { id, other } = await deafWindow();
      await finish(id);
      other.updateReviewComment(id, "Saved there");
      other.editReviewComment(id, null);
      // Storing the next edit stores nothing of what was saved.
      other.editReviewComment(id, "Saved there, and then some");
      await vi.waitFor(() => expect(stored()).toContain("Saved there, and then some"), {
        timeout: 2_000,
      });
      other.editReviewComment(id, null);
      expect(shown(other)).toEqual(["All of the new words\n\nSaved there"]);
      const { changed, text } = await press(other);
      expect(changed).toBe(0);
      expect(text).toContain("Comment: All of the new words\n\nSaved there");
      expect(text).not.toContain("and then some");
    });

    it("are read again where a new place waited when words were typed there, and given up", async () => {
      const { id, other } = await deafWindow();
      await finish(id);
      moveTo7(other);
      other.editReviewComment(id, "Not these after all");
      other.editReviewComment(id, null);
      expect(await press(other)).toEqual({ changed: 1, text: "" });
      await vi.waitFor(() => expect(shown(other)).toEqual(["All of the new words"]));
    });

    it("stay there as they were saved while this window hands the comment on, and after it", async () => {
      const { id, other } = await deafWindow();
      expect((await claimReviewComments(listReviewComments(thread, HOST))).mine).toHaveLength(1);
      other.updateReviewComment(id, "Saved there");
      other.editReviewComment(id, null);
      expect((await press(other)).text).toBe("");
      expect(shown(other)).toEqual(["Saved there"]);
      deleteReviewComment(id, Promise.resolve());
      await vi.waitFor(() => expect(stored()).toEqual([]));
      expect((await press(other)).text).toContain("Comment: Saved there");
    });

    it("are read again also where words were typed there, and given up", async () => {
      const { id, other } = await deafWindow();
      updateReviewComment(id, "All of the new words");
      editReviewComment(id, null);
      await vi.waitFor(() => expect(stored()).toEqual(["All of the new words"]), {
        timeout: 2_000,
      });
      other.editReviewComment(id, "Not these after all");
      other.editReviewComment(id, null);
      moveTo7(other);
      expect(await press(other)).toEqual({ changed: 1, text: "" });
      await vi.waitFor(() => expect(shown(other)).toEqual(["All of the new words"]));
    });

    it("keep what was typed there since", async () => {
      const { id, other, edit } = await deafWindow();
      updateReviewComment(id, "All of the new words");
      editReviewComment(id, null);
      await vi.waitFor(() => expect(stored()).toEqual(["All of the new words"]), {
        timeout: 2_000,
      });
      other.editReviewComment(id, "Typed there");
      expect(await press(other)).toEqual({ changed: 1, text: "" });
      await vi.waitFor(() => expect(shown(other)).toEqual(["All of the new words"]));
      expect((await press(other)).text).toContain("Comment: Typed there");
      expect(edit()).toBe("Typed there");
    });
  });

  it("saved in two windows at once are one comment in both, with the words of each", async () => {
    await open();
    const { id } = addReviewComment(input);
    await settled();
    vi.stubGlobal("BroadcastChannel", undefined);
    const other = await otherWindow();
    updateReviewComment(id, "Make it const");
    await vi.waitFor(() => expect(rows()).toHaveLength(1));
    const stored = () =>
      [...(idb.rows("rein-kept-work", "work")?.values() ?? [])].map((row) => row.text);
    await vi.waitFor(() => expect(stored()).toEqual(["Make it const"]), { timeout: 2_000 });
    other.updateReviewComment(id, "Rename it");
    const joined = "Make it const\n\nRename it";
    await vi.waitFor(() => expect(stored()).toEqual([joined]), { timeout: 3_000 });
    expect(other.listReviewComments(thread, HOST).map(({ text }) => text)).toEqual([joined]);
    // This window hears of it when it asks, and then has the same one comment.
    expect(await claimReviewComments(listReviewComments(thread, HOST))).toMatchObject({
      mine: [],
      changed: 1,
    });
    await vi.waitFor(() => expect(words()).toEqual([joined]));
  });

  it("saved in one window do not go when their edit was open in another, and is saved too", async () => {
    await open();
    const { id } = addReviewComment(input);
    await settled();
    const other = await otherWindow();
    other.editReviewComment(id, "Rename it");
    updateReviewComment(id, "Make it const");
    const shown = () => other.listReviewComments(thread, HOST).map(({ text }) => text);
    await vi.waitFor(() => expect(shown()).toEqual(["Make it const"]), { timeout: 2_000 });
    other.updateReviewComment(id, "Rename it");
    other.editReviewComment(id, null);
    expect(shown()).toEqual(["Make it const\n\nRename it"]);
  });

  it("keep both texts where one has the other in it, and one where nothing was typed", async () => {
    await open();
    const { id } = addReviewComment(input);
    await settled();
    const other = await otherWindow();
    const shown = () => other.listReviewComments(thread, HOST).map(({ text }) => text);
    other.editReviewComment(id, "merge it");
    updateReviewComment(id, "never merge it");
    await vi.waitFor(() => expect(shown()).toEqual(["never merge it"]), { timeout: 2_000 });
    // Saved as it was when it was opened, it leaves the other window's words alone.
    other.updateReviewComment(id, input.text);
    expect(shown()).toEqual(["never merge it"]);
    other.updateReviewComment(id, "merge it");
    expect(shown()).toEqual(["never merge it\n\nmerge it"]);
  });

  it("show how their edit goes on where another window had read it, untouched", async () => {
    await open();
    const { id } = addReviewComment(input);
    editReviewComment(id, "Half of it");
    await settled();
    const other = await otherWindow();
    const edit = () => renderHook(() => other.useReviewEdit(id)).result.current;
    expect(edit()).toBe("Half of it");
    editReviewComment(id, "Half of it, and more");
    await vi.waitFor(() => expect(edit()).toBe("Half of it, and more"), { timeout: 2_000 });
  });

  it("being written go from the window they were begun in when another gives them up", async () => {
    await open();
    type("Begun here, and stored");
    await settled();
    await vi.waitFor(() => expect(rows()).toHaveLength(1), { timeout: 2_000 });
    const other = await otherWindow();
    const { result } = renderHook(() => other.useReviewDraft(place));
    act(() => result.current[1](() => null));
    await vi.waitFor(() => expect(readReviewDraft(place)).toBeNull());
    await settled();
    expect(rows()).toEqual([]);
  });

  it("stay with the edit that another window stored since, when the comment is sent", async () => {
    await open();
    const { id } = addReviewComment(input);
    await settled();
    const other = await otherWindow();
    other.editReviewComment(id, "Words of the other window");
    await vi.waitFor(() => expect(rows()).toHaveLength(2), { timeout: 2_000 });
    // This one shows the comment as it was, and sends that.
    await claimReviewComments(listReviewComments(thread, HOST));
    deleteReviewComment(id, Promise.resolve());
    // The claim is given back rather than the comment ended.
    const marks = () =>
      [...(idb.rows("rein-kept-work", "workIndex")?.keys() ?? [])].filter((key) =>
        String(key).startsWith("kept out"),
      );
    await vi.waitFor(() => expect(marks()).toEqual([]));
    expect(rows()).toHaveLength(2);
    expect(renderHook(() => other.useReviewEdit(id)).result.current).toBe(
      "Words of the other window",
    );
  });

  it("are stored again after a sign-out without a view of their thread", async () => {
    await open();
    addReviewComment(input);
    await settled();
    expect(rows()).toHaveLength(1);
    await forgetSavedThreads();
    await settled();
    expect(rows()).toHaveLength(0);
    // The connection's next hello.
    reachDaemon(HOST, "local");
    await settled();
    expect(rows()).toHaveLength(1);
  });

  it("come back with their edit when the app ended before the draft had them", async () => {
    await open();
    const { id } = addReviewComment(input);
    editReviewComment(id, "Keep it const, or");
    await settled();
    vi.useFakeTimers();
    try {
      const during = async <T>(work: Promise<T>): Promise<T> => {
        await vi.advanceTimersByTimeAsync(200);
        return work;
      };
      const asked = claimReviewComments(listReviewComments(thread, HOST));
      if (!(asked instanceof Promise)) throw new Error("nothing to claim");
      expect((await during(asked)).mine).toHaveLength(1);
      // The draft is refused, and the app starts again at once.
      deleteReviewComment(id, new Promise(() => undefined));
      resetReviewComments();
      await during(resetKeptWorkForTests());
      await during(open());
      // It may still be on its way: neither the comment nor its edit shows or goes.
      expect(words()).toEqual([]);
      expect(rows()).toHaveLength(2);
      await vi.advanceTimersByTimeAsync(CLAIM_MS + 200);
      expect(words()).toEqual(["Keep it const."]);
      expect(renderHook(() => useReviewEdit(id)).result.current).toBe("Keep it const, or");
    } finally {
      vi.useRealTimers();
    }
  });

  it("hold back a reload by itself while they are only in the page", async () => {
    await open();
    const { id } = addReviewComment(input);
    await settled();
    expect(isBusy()).toBe(false);
    const secret = addReviewComment({ ...input, path: ".env.local" });
    // Its box is long gone from the page.
    expect(isBusy()).toBe(true);
    deleteReviewComment(secret.id);
    await settled();
    expect(isBusy()).toBe(false);
    deleteReviewComment(id);
  });

  it("may go without a claim where nothing was ever stored", async () => {
    vi.stubGlobal("indexedDB", undefined);
    await open();
    addReviewComment(input);
    const claimed = await claimReviewComments(listReviewComments(thread, HOST));
    expect(claimed.mine.map((comment) => comment.text)).toEqual(["Keep it const."]);
    expect(claimed.unsure).toEqual([]);
  });

  it("have their month anew with every change of their edit", async () => {
    const day = 24 * 60 * 60 * 1000;
    const start = Date.now();
    const clock = vi.spyOn(Date, "now").mockReturnValue(start);
    await open();
    const { id } = addReviewComment(input);
    await settled();
    clock.mockReturnValue(start + 29 * day);
    editReviewComment(id, "Keep it const, or");
    await settled();
    // The comment itself was not touched for longer than a month by now.
    clock.mockReturnValue(start + 31 * day);
    await restart();
    expect(words()).toEqual(["Keep it const."]);
    expect(renderHook(() => useReviewEdit(id)).result.current).toBe("Keep it const, or");
    // And both go once nobody changed either for a month.
    clock.mockReturnValue(start + 60 * day);
    resetReviewComments();
    await open();
    expect(words()).toEqual([]);
  });

  it("are stored again with their edit when they ran out while it was open", async () => {
    await open();
    const { id } = addReviewComment(input);
    editReviewComment(id, "Keep it");
    await settled();
    await dropWorkFromBefore(HOST, Date.now() + 1);
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(rows()).toEqual([]);
    editReviewComment(id, "Keep it const, or");
    // The app is ended here: nothing asks the page before it goes.
    resetReviewComments();
    await new Promise((resolve) => setTimeout(resolve, 30));
    await open();
    expect(words()).toEqual(["Keep it const."]);
    expect(renderHook(() => useReviewEdit(id)).result.current).toBe("Keep it const, or");
  });

  it("go at sign-out, and are not written back from the page", async () => {
    await open(HOST, "machine:m_1");
    addReviewComment(input);
    await settled();
    expect(rows()).toHaveLength(1);
    await forgetSavedThreads();
    expect(words()).toEqual([]);
    type("After");
    await settled();
    expect(rows()).toEqual([]);
  });
});
