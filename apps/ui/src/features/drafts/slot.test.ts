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
const take = () => {
  const taken = slot.takeDraft(here, slot.readSlot(here));
  if (!taken) throw new Error("the slot changed");
  return taken;
};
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

describe.each(CONTENTS)("two tabs, and a draft with %s", (_what, draft) => {
  /** The tab that is not `slot`: a store of its own over the same storage. */
  let other: Slot;
  beforeEach(async () => {
    // This one has looked at the slot before, and remembers that it was empty.
    expect(now()).toEqual(nothing);
    const mine = [slot, stash] as const;
    await restart();
    other = slot;
    [slot, stash] = mine;
  });

  it("finds what the other one put there, before any event", () => {
    other.putDraft(here, draft);
    expect(slot.isSlotOccupied(here)).toBe(true);
    expect(now()).toEqual(draft);
    expect(slot.isDraftStored(here, draft)).toBe(true);
  });

  it("takes nothing once the other one has put another draft there", async () => {
    slot.putDraft(here, draft);
    const held = slot.readSlot(here);
    other.takeDraft(here, other.readSlot(here))?.receipt.safe();
    expect(slot.takeDraft(here, held)).toBeNull();
    expect(now()).toEqual(nothing);
    other.putDraft(here, OTHER);
    expect(slot.takeDraft(here, held)).toBeNull();
    expect(now()).toEqual(OTHER);
    await restart();
    expect(now()).toEqual(OTHER);
  });

  it("stashes what is there, not what it remembers", async () => {
    slot.putDraft(here, draft);
    slot.readSlot(here);
    other.setAside(here);
    other.putDraft(here, OTHER);
    expect(slot.setAside(here)).toBe(true);
    expect(stashes()).toEqual([draft, OTHER]);
    await restart();
    expect(now()).toEqual(nothing);
    expect(stashes()).toEqual([draft, OTHER]);
  });

  it("keeps a refused start apart from the other one's draft", () => {
    slot.putDraft(here, draft);
    const sent = take();
    other.putDraft(here, OTHER);
    expect(slot.returnDraft(here, sent)).toBe("stashed");
    expect(now()).toEqual(OTHER);
    expect(stashes()).toEqual([draft]);
  });

  it("brings a stashed draft back beside the other one's pull request", () => {
    slot.putDraft(here, draft);
    slot.setAside(here);
    const alone = { ...nothing, pull: pr(8) };
    other.putDraft(here, alone);
    slot.bringBack(here);
    expect(now()).toEqual(draft);
    expect(stashes()).toEqual([alone]);
  });

  it("does not write an edit that waits into the other one's draft", async () => {
    const { drafts } = await import("@/lib/drafts");
    // `other` loaded last, so this store is its: the roles are the other way round.
    drafts.writeNewThreadDraft("h", here.target, "typed a moment ago", { pull: pr(9) });
    await new Promise((resolve) => setTimeout(resolve, 5));
    slot.putDraft(here, draft);
    drafts.flush();
    expect(now()).toEqual(draft);
    expect(other.readSlot(here).draft).toEqual(draft);
  });
});

it("reads a draft as the release before this one stored it, in all its parts", async () => {
  const target = encodeURIComponent(here.target);
  const put = (key: string, value: unknown) =>
    window.localStorage.setItem(key, JSON.stringify(value));
  put(`rein.draft.v2.new-thread.h.${target}`, {
    text: "words",
    pickedMode: "plan",
    updatedAt: Date.now(),
    nonce: "before",
  });
  put(`rein.composer-refs.v1.new-thread.h.${target}`, [chip("thr_a")]);
  const { id, name, mime, size } = file("a");
  const tray = encodeURIComponent(`new-thread:h\u001f${here.target}`);
  put(`rein.attachments.v1.${tray}`, {
    updatedAt: Date.now(),
    // The second as the first builds with trays stored it, without an id.
    items: [
      { key: "att-1", name, mime, size, blob: { id, name, mime, size } },
      { ...file("b"), blob: file("b") },
    ],
  });
  const before: Draft = {
    text: "words",
    pickedMode: "plan",
    attachments: [file("a"), file("b")],
    references: [chip("thr_a")],
  };
  expect(now()).toEqual(before);
  expect(now()).toEqual(before);
  expect(slot.setAside(here)).toBe(true);
  await restart();
  expect(now()).toEqual(nothing);
  slot.bringBack(here);
  expect(now()).toEqual(before);
});

it("changes places with a pull request also when the stash is full (ADR-270)", () => {
  const key = slot.slotStashKey(here);
  for (let at = 0; at < stash.MAX_STASHES; at += 1) {
    stash.pushStash(key, { ...nothing, text: `kept ${at}`, at });
  }
  const alone = { ...nothing, pull: pr(8) };
  slot.putDraft(here, alone);
  expect(slot.bringBack(here)).toMatchObject({ text: `kept ${stash.MAX_STASHES - 1}` });
  expect(stashes()).toHaveLength(stash.MAX_STASHES);
  expect(stashes().at(-1)).toEqual(alone);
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
