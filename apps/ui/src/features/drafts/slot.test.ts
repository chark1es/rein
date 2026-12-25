// @vitest-environment jsdom
/**
 * Every path a draft takes, by what is in it, with a storage that is full and
 * a page that is killed (ADR-270). The view's own table is in
 * `NewThreadView.test.tsx`.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Attachment } from "@/gen";
import type { Draft } from "@/lib/promptStash";

const client = {
  request: vi.fn(),
  onBinary: () => () => undefined,
  onStatus: () => () => undefined,
};
vi.mock("@/lib/store/appStore", () => ({ getClient: () => client }));

const pr = (number: number) => ({
  repo: { forge: "github" as const, base_url: "https://github.com", owner: "acme", repo: "widget" },
  number,
  headSha: `head${number}`,
  title: `Pull ${number}`,
});
const file = (id: string): Attachment => ({
  id: id.repeat(64).slice(0, 64),
  name: `${id}.png`,
  mime: "image/png",
  size: 4,
  local_path: "",
});
const chip = (id: string) => ({ kind: "thread" as const, threadId: id, host: "h", title: id });
const nothing = { text: "", attachments: [], references: [] };

const CONTENTS: [string, Draft][] = [
  ["text", { ...nothing, text: "words" }],
  ["pull request", { ...nothing, pull: pr(7) }],
  ["file", { ...nothing, attachments: [file("a")], pickedMode: "plan" }],
  ["chip", { ...nothing, references: [chip("thr_a")] }],
  [
    "everything",
    {
      text: "words",
      pickedMode: "plan",
      pull: pr(7),
      attachments: [file("a"), file("b")],
      references: [chip("thr_a")],
    },
  ],
];
const OTHER: Draft = {
  text: "other words",
  pull: pr(8),
  attachments: [file("c")],
  references: [chip("thr_c")],
};

type Slot = typeof import("./slot");
type Stash = typeof import("@/lib/promptStash");
let slot: Slot;
let stash: Stash;
const storage = { full: false };
let quota: { mockRestore: () => void };
let count = 0;
/** A slot of its own per test. */
let here: ReturnType<Slot["newThreadSlot"]>;

/** The page as an app that was killed starts it again. */
async function restart(): Promise<void> {
  vi.resetModules();
  slot = await import("./slot");
  stash = await import("@/lib/promptStash");
}

/** What is there now, as a draft. */
const now = () => slot.readSlot(here).draft;
const stashes = () =>
  stash
    .readStashes(slot.slotStashKey(here))
    .map(({ at: _at, receipt: _receipt, ...draft }) => draft);
const take = () => slot.takeDraft(here, slot.readSlot(here));
const settle = () => new Promise((resolve) => setTimeout(resolve));

beforeEach(async () => {
  window.localStorage.clear();
  storage.full = false;
  const setItem = Storage.prototype.setItem;
  quota = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    key: string,
    value: string,
  ) {
    if (storage.full) throw new DOMException("full", "QuotaExceededError");
    setItem.call(this, key, value);
  });
  await restart();
  count += 1;
  here = slot.newThreadSlot("h", `/p${count}`);
});
afterEach(() => quota.mockRestore());

describe.each(CONTENTS)("a draft with %s", (what, draft) => {
  it("makes its slot occupied, and one with nothing does not", () => {
    expect(slot.isSlotOccupied(here)).toBe(false);
    slot.putDraft(here, draft);
    expect(now()).toEqual(draft);
    expect(slot.isSlotOccupied(here)).toBe(true);
    // The pull request alone is no draft beside one about it.
    expect(slot.isSlotOccupied(here, { ...OTHER, pull: pr(7) })).toBe(what !== "pull request");
    const newer = { ...pr(7), headSha: "newer" };
    expect(slot.isSlotOccupied(here, { ...OTHER, pull: newer })).toBe(true);
  });

  it("is found by a restart, once storage has it", async () => {
    storage.full = true;
    slot.putDraft(here, draft);
    expect(now()).toEqual(draft);
    expect(slot.isDraftStored(here, draft)).toBe(false);
    storage.full = false;
    expect(slot.isDraftStored(here, draft)).toBe(true);
    expect(slot.isDraftStored(here, OTHER)).toBe(false);
    await restart();
    expect(now()).toEqual(draft);
  });

  it("goes back to its slot after each of two refused starts", async () => {
    slot.putDraft(here, draft);
    for (let start = 0; start < 2; start += 1) {
      const sent = take();
      expect(slot.isSlotOccupied(here)).toBe(false);
      expect(slot.returnDraft(here, sent)).toBe("back");
      expect(now()).toEqual(draft);
    }
    expect(stashes()).toEqual([]);
    expect(slot.isDraftStored(here, draft)).toBe(true);
    await restart();
    expect(now()).toEqual(draft);
  });

  it("is kept apart from another one that is there by then", async () => {
    slot.putDraft(here, draft);
    const sent = take();
    slot.putDraft(here, OTHER);
    expect(slot.returnDraft(here, sent)).toBe("stashed");
    expect(now()).toEqual(OTHER);
    expect(stashes()).toEqual([draft]);
    expect(slot.isDraftStored(here, OTHER)).toBe(true);
    await restart();
    expect(now()).toEqual(OTHER);
    expect(stashes()).toEqual([draft]);
  });

  it("is kept apart in a full storage too, and stored as soon as that takes it", async () => {
    slot.putDraft(here, draft);
    const sent = take();
    slot.putDraft(here, OTHER);
    expect(slot.isDraftStored(here, OTHER)).toBe(true);
    const safe = vi.spyOn(sent.receipt, "safe");
    storage.full = true;
    expect(slot.returnDraft(here, sent)).toBe("held");
    expect(now()).toEqual(OTHER);
    expect(stashes()).toEqual([draft]);
    expect(safe).not.toHaveBeenCalled();
    window.dispatchEvent(new Event("pagehide"));
    expect(safe).not.toHaveBeenCalled();
    storage.full = false;
    window.dispatchEvent(new Event("pagehide"));
    expect(safe).toHaveBeenCalledOnce();
    expect(stashes()).toEqual([draft]);
    await restart();
    expect(now()).toEqual(OTHER);
    expect(stashes()).toEqual([draft]);
  });

  it("comes back whole from the list a full storage did not take", async () => {
    slot.putDraft(here, draft);
    const sent = take();
    slot.putDraft(here, { ...nothing, text: "newer" });
    storage.full = true;
    slot.returnDraft(here, sent);
    take().receipt.safe();
    expect(slot.bringBack(here)).toMatchObject({ text: draft.text });
    expect(now()).toEqual(draft);
    expect(stashes()).toEqual([]);
  });

  it("is never refused by a list that is full for a person", async () => {
    const key = slot.slotStashKey(here);
    for (let at = 0; at < stash.MAX_STASHES; at += 1) {
      stash.pushStash(key, { ...nothing, text: `kept ${at}`, at });
    }
    slot.putDraft(here, draft);
    expect(slot.setAside(here)).toBe(false);
    expect(now()).toEqual(draft);
    const sent = take();
    slot.putDraft(here, OTHER);
    expect(slot.returnDraft(here, sent)).toBe("stashed");
    await restart();
    expect(stashes()).toHaveLength(stash.MAX_STASHES + 1);
    expect(stashes().at(-1)).toEqual(draft);
    expect(stashes()[0]?.text).toBe("kept 0");
  });

  it("is stashed and brought back as it was, over a restart", async () => {
    slot.putDraft(here, draft);
    expect(slot.setAside(here)).toBe(true);
    expect(slot.isSlotOccupied(here)).toBe(false);
    await restart();
    expect(slot.isSlotOccupied(here)).toBe(false);
    expect(stashes()).toEqual([draft]);
    slot.bringBack(here);
    expect(now()).toEqual(draft);
    expect(stashes()).toEqual([]);
    await restart();
    expect(now()).toEqual(draft);
  });

  it("stays where it is when storage does not take the stash", async () => {
    slot.putDraft(here, draft);
    expect(slot.isDraftStored(here, draft)).toBe(true);
    storage.full = true;
    expect(slot.setAside(here)).toBe(false);
    expect(now()).toEqual(draft);
    await restart();
    expect(now()).toEqual(draft);
    expect(stashes()).toEqual([]);
  });

  it("stays in the stash until storage has the draft it became", async () => {
    slot.putDraft(here, draft);
    slot.setAside(here);
    storage.full = true;
    slot.bringBack(here);
    expect(now()).toEqual(draft);
    await restart();
    expect(slot.isSlotOccupied(here)).toBe(false);
    expect(stashes()).toEqual([draft]);
  });

  it("changes places with a pull request that was there alone", async () => {
    slot.putDraft(here, draft);
    slot.setAside(here);
    const alone = { ...nothing, pull: pr(8) };
    slot.putDraft(here, alone);
    slot.bringBack(here);
    expect(now()).toEqual(draft);
    expect(stashes()).toEqual([alone]);
  });

  it("takes words below its own, and stays what it is about", async () => {
    slot.putDraft(here, draft);
    await slot.addWords(here, "https://x.dev");
    const text = draft.text ? `${draft.text}\n\nhttps://x.dev` : "https://x.dev";
    expect(now()).toEqual({ ...draft, text });
    window.dispatchEvent(new Event("pagehide"));
    await restart();
    expect(now()).toEqual({ ...draft, text });
  });
});

describe("who waits for a draft's words", () => {
  /** Puts a share's words in the slot of a full storage. */
  const shared = () => {
    storage.full = true;
    const done = vi.fn();
    void slot.addWords(here, "a note").then(done);
    return done;
  };

  it("waits through a stash that is only in memory, and the draft it becomes", async () => {
    const done = shared();
    const sent = take();
    slot.putDraft(here, { ...nothing, text: "newer" });
    slot.returnDraft(here, sent);
    take().receipt.safe();
    slot.bringBack(here);
    expect(now().text).toBe("a note");
    await settle();
    expect(done).not.toHaveBeenCalled();
    storage.full = false;
    window.dispatchEvent(new Event("pagehide"));
    slot.isDraftStored(here, now());
    await settle();
    expect(done).toHaveBeenCalledOnce();
  });

  it("is told by the second start that the daemon takes", async () => {
    const done = shared();
    slot.returnDraft(here, take());
    const again = take();
    await settle();
    expect(done).not.toHaveBeenCalled();
    again.receipt.safe();
    await settle();
    expect(done).toHaveBeenCalledOnce();
  });
});

describe("a storage that cannot even be read", () => {
  it("keeps the draft on the page and stashes nothing", () => {
    const blocked = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new DOMException("blocked", "SecurityError");
    });
    storage.full = true;
    try {
      const draft = { ...OTHER, attachments: [] };
      slot.putDraft(here, draft);
      expect(now()).toEqual(draft);
      expect(slot.isDraftStored(here, draft)).toBe(false);
      expect(slot.setAside(here)).toBe(false);
      expect(now()).toEqual(draft);
    } finally {
      blocked.mockRestore();
    }
  });
});
