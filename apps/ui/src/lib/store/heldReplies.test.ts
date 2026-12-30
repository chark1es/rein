import { afterEach, describe, expect, it, vi } from "vitest";
import {
  HELD_REPLY_MAX_AGE_MS,
  HELD_REPLY_RESEND_MS,
  type HeldReply,
  heldReplyCopy,
  isHeldReplyAccepted,
  noteHeldReplyAccepted,
  readAllHeldReplies,
  removeHeldReply,
  saveHeldReply,
  setHeldReplyStorageForTests,
} from "./heldReplies";
import { endRefusals, noteRefusal } from "./refusals";

function memoryStorage() {
  const values = new Map<string, string>();
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
    removeItem: (key: string) => void values.delete(key),
    key: (index: number) => [...values.keys()][index] ?? null,
    get length() {
      return values.size;
    },
  };
}

const reply = (id: string, since = 1_000): HeldReply => ({
  clientMessageId: id,
  text: `text ${id}`,
  attachments: [],
  at: "2026-01-01T00:00:00.000Z",
  since,
  daemonMachineId: null,
  maybeSent: false,
  maybeSentUnkeyed: false,
  status: "waiting",
});

describe("held replies (ADR-093)", () => {
  afterEach(() => {
    setHeldReplyStorageForTests(undefined);
    vi.unstubAllGlobals();
  });

  it("keeps every reply of a thread, however many could not be sent", () => {
    setHeldReplyStorageForTests(memoryStorage());
    for (let index = 0; index < 25; index += 1) {
      saveHeldReply("host.a", "th_1", reply(`r${index}`, 1_000 + index));
    }
    saveHeldReply("host.a", "th_2", reply("other"));

    const threads = readAllHeldReplies(2_000);
    const first = threads.find((thread) => thread.threadId === "th_1");
    expect(first?.host).toBe("host.a");
    expect(first?.replies.map((held) => held.clientMessageId)).toEqual(
      Array.from({ length: 25 }, (_, index) => `r${index}`),
    );
    expect(threads.find((thread) => thread.threadId === "th_2")?.replies).toHaveLength(1);
  });

  it("rewrites a reply in place, forgets a removed one and drops stale ones", () => {
    setHeldReplyStorageForTests(memoryStorage());
    saveHeldReply("h", "th", reply("a"));
    saveHeldReply("h", "th", { ...reply("a"), status: "uncertain" });
    saveHeldReply("h", "th", reply("b"));
    saveHeldReply("h", "th", reply("old", 0));
    removeHeldReply("h", "th", "b");

    const replies = readAllHeldReplies(HELD_REPLY_MAX_AGE_MS + 10)[0]?.replies ?? [];
    expect(replies.map((held) => [held.clientMessageId, held.status])).toEqual([
      ["a", "uncertain"],
    ]);
  });

  it("sends none older than a week by itself, and drops none of a computer that refuses this device", () => {
    setHeldReplyStorageForTests(memoryStorage());
    saveHeldReply("host_a", "th", { ...reply("mine", 0), machine: "machine:m_a" });
    saveHeldReply("host_b", "th", { ...reply("other", 0), machine: "machine:m_b" });
    const states = (now: number) =>
      readAllHeldReplies(now).flatMap((thread) =>
        thread.replies.map((held) => [held.clientMessageId, held.status]),
      );
    expect(states(HELD_REPLY_RESEND_MS)).toEqual([
      ["mine", "gaveUp"],
      ["other", "gaveUp"],
    ]);
    noteRefusal("machine:m_a", { name: "a", host: null });
    try {
      expect(states(HELD_REPLY_MAX_AGE_MS + 1)).toEqual([["mine", "gaveUp"]]);
    } finally {
      endRefusals(() => true);
    }
  });

  it("keeps a rewritten reply in its place, so the order stays the order written", () => {
    setHeldReplyStorageForTests(memoryStorage());
    saveHeldReply("h", "th", reply("a", 1_000));
    saveHeldReply("h", "th", reply("b", 1_100));
    saveHeldReply("h", "th", { ...reply("a", 1_000), maybeSent: true });

    const replies = readAllHeldReplies(2_000)[0]?.replies ?? [];
    expect(replies.map((held) => held.clientMessageId)).toEqual(["a", "b"]);
    expect(replies[0]?.maybeSent).toBe(true);
  });

  it("works without storage at all", () => {
    setHeldReplyStorageForTests(null);
    saveHeldReply("h", "th", reply("a"));
    expect(readAllHeldReplies()).toEqual([]);
  });

  /** A thread's replies as a build from before ADR-315 kept them. */
  const LIST = "rein.heldReplies.v1.h.th";
  const ids = () =>
    readAllHeldReplies(2_000).flatMap((thread) =>
      thread.replies.map((held) => held.clientMessageId),
    );

  it("loses no earlier reply when the browser refuses a read before a later one is kept", () => {
    const store = memoryStorage();
    let refused = 0;
    const getItem = store.getItem;
    store.getItem = (key) => {
      if (refused > 0) {
        refused -= 1;
        throw new Error("the disk is busy");
      }
      return getItem(key);
    };
    setHeldReplyStorageForTests(store);
    store.setItem(LIST, JSON.stringify([reply("old", 900)]));
    saveHeldReply("h", "th", reply("a", 1_000));
    refused = 1;
    saveHeldReply("h", "th", reply("b", 1_100));
    refused = 0;
    expect(ids()).toEqual(["old", "a", "b"]);
  });

  it("says that some could not be read, deletes none of them, and reads them later", () => {
    const store = memoryStorage();
    const getItem = store.getItem;
    setHeldReplyStorageForTests(store);
    store.setItem(LIST, JSON.stringify([reply("a", 1_000)]));
    saveHeldReply("h", "th", reply("b", 1_100));
    store.getItem = (key) => {
      if (key === LIST) throw new Error("the disk is busy");
      return getItem(key);
    };
    const unread: (string | null)[] = [];
    const threads = readAllHeldReplies(2_000, (threadId) => unread.push(threadId));
    expect(unread).toEqual(["th"]);
    expect(threads[0]?.replies.map((held) => held.clientMessageId)).toEqual(["b"]);
    store.getItem = getItem;
    expect(ids()).toEqual(["a", "b"]);
  });

  it("never brings back a delivered reply that its old list still has", () => {
    const store = memoryStorage();
    const getItem = store.getItem;
    setHeldReplyStorageForTests(store);
    store.setItem(LIST, JSON.stringify([reply("a"), reply("b", 1_100)]));
    store.getItem = () => {
      throw new Error("the disk is busy");
    };
    removeHeldReply("h", "th", "a");
    store.getItem = getItem;
    expect(ids()).toEqual(["b"]);
    // The mark goes with the entry it was for.
    expect(store.length).toBe(1);
    expect(ids()).toEqual(["b"]);
  });

  it.each([
    ["the browser refuses to read", null],
    ["is damaged", "{"],
    ["a later version wrote", JSON.stringify({ from: "a later version" })],
  ])("brings no reply back from the old list whose own record %s", (_what, damaged) => {
    const store = memoryStorage();
    const getItem = store.getItem;
    setHeldReplyStorageForTests(store);
    store.setItem(LIST, JSON.stringify([reply("a"), reply("b", 1_100)]));
    // It gave up since: only its record says so.
    saveHeldReply("h", "th", { ...reply("a"), status: "gaveUp" });
    const record = `${LIST}.a`;
    if (damaged !== null) store.setItem(record, damaged);
    store.getItem = (key) => {
      if (key === record && damaged === null) throw new Error("the disk is busy");
      return getItem(key);
    };
    expect(ids()).toEqual(["b"]);
    store.getItem = getItem;
    // The list keeps it for when the record can be read.
    expect(JSON.parse(store.getItem(LIST) ?? "")).toHaveLength(2);
    if (damaged !== null) return;
    expect(readAllHeldReplies(2_000)[0]?.replies.map((held) => held.status)).toEqual([
      "gaveUp",
      "waiting",
    ]);
  });

  it("says when it cannot even tell which replies there are, but not where storage is blocked", () => {
    const store = memoryStorage();
    setHeldReplyStorageForTests(store);
    saveHeldReply("h", "th", reply("a"));
    store.key = () => {
      throw new Error("the disk is busy");
    };
    const unread = vi.fn();
    readAllHeldReplies(2_000, unread);
    expect(unread.mock.calls).toEqual([[null]]);

    setHeldReplyStorageForTests(undefined);
    const access = (error: Error) => ({
      get localStorage() {
        throw error;
      },
    });
    vi.stubGlobal("window", access(new Error("the disk is busy")));
    readAllHeldReplies(2_000, unread);
    expect(unread.mock.calls).toEqual([[null], [null]]);
    // A browser that keeps the page from its storage kept nothing there either.
    vi.stubGlobal("window", access(new DOMException("denied", "SecurityError")));
    readAllHeldReplies(2_000, unread);
    expect(unread).toHaveBeenCalledTimes(2);
  });

  it("keeps the order they were written in when their clocks say something else", () => {
    setHeldReplyStorageForTests(memoryStorage());
    // A start gave the first one a new clock, and it was stored with that.
    saveHeldReply("h", "th", { ...reply("a", 1_900), order: 1_000 });
    saveHeldReply("h", "th", { ...reply("b", 1_100), order: 1_100 });
    expect(ids()).toEqual(["a", "b"]);
  });

  it("says in the old list too that a reply left, for an older build on the same storage", () => {
    const store = memoryStorage();
    setHeldReplyStorageForTests(store);
    store.setItem(LIST, JSON.stringify([reply("a"), reply("b", 1_100)]));
    const left = { ...reply("a"), maybeSent: true, maybeSentUnkeyed: true };
    expect(saveHeldReply("h", "th", left)).toBe(true);
    expect(JSON.parse(store.getItem(LIST) ?? "")).toEqual([left, reply("b", 1_100)]);
    // One that is not in it is not added.
    saveHeldReply("h", "th", reply("c", 1_200));
    expect(JSON.parse(store.getItem(LIST) ?? "")).toHaveLength(2);
  });

  it("says no where that list has the reply and cannot be told that it left", () => {
    const store = memoryStorage();
    setHeldReplyStorageForTests(store);
    store.setItem(LIST, JSON.stringify([reply("a")]));
    const setItem = store.setItem;
    let room = 0;
    store.setItem = (key, value) => {
      if (key === LIST && value.length > room) throw new Error("full");
      setItem(key, value);
    };
    const left = { ...reply("a"), sentTo: "run_1", maybeSent: true, maybeSentUnkeyed: true };
    expect(saveHeldReply("h", "th", left)).toBe(false);
    // One that is not in it has nothing to do with it.
    expect(saveHeldReply("h", "th", { ...left, clientMessageId: "b" })).toBe(true);
    // In a full storage it takes what is no longer than before.
    room = store.getItem(LIST)?.length ?? 0;
    expect(saveHeldReply("h", "th", left)).toBe(true);
    expect(JSON.parse(store.getItem(LIST) ?? "")).toMatchObject([
      { clientMessageId: "a", maybeSent: true, maybeSentUnkeyed: true },
    ]);
  });

  it("says no where that list cannot be read, and looks once more before it does", () => {
    const store = memoryStorage();
    setHeldReplyStorageForTests(store);
    store.setItem(LIST, JSON.stringify([reply("a")]));
    const getItem = store.getItem;
    let refused = 2;
    store.getItem = (key) => {
      if (key !== LIST || refused === 0) return getItem(key);
      refused -= 1;
      throw new Error("the disk is busy");
    };
    const left = { ...reply("a"), maybeSent: true, maybeSentUnkeyed: true };
    expect(saveHeldReply("h", "th", left)).toBe(false);
    refused = 1;
    expect(saveHeldReply("h", "th", left)).toBe(true);
    expect(JSON.parse(getItem(LIST) ?? "")).toEqual([left]);
    // One that never left is noted by its own copy alone.
    refused = 2;
    expect(saveHeldReply("h", "th", reply("b"))).toBe(true);
  });

  it("remembers for a week that a daemon has a reply, in place of its words", () => {
    const store = memoryStorage();
    setHeldReplyStorageForTests(store);
    store.setItem(LIST, JSON.stringify([reply("a")]));
    noteHeldReplyAccepted("h", "th", "a");
    expect(isHeldReplyAccepted("h", "th", "a")).toBe(true);
    expect(heldReplyCopy("h", "th", "a")).toBe("over");
    // Neither another window's discard nor a start takes the note away.
    removeHeldReply("h", "th", "a");
    expect(readAllHeldReplies(Date.now())).toEqual([]);
    expect(isHeldReplyAccepted("h", "th", "a")).toBe(true);
    readAllHeldReplies(Date.now() + HELD_REPLY_MAX_AGE_MS + 1_000);
    expect(store.length).toBe(0);
  });

  it("knows that note after a read that failed once, and writes no reply over it", () => {
    const store = memoryStorage();
    const getItem = store.getItem;
    setHeldReplyStorageForTests(store);
    noteHeldReplyAccepted("h", "th", "a");
    const failOnce = () => {
      store.getItem = () => {
        store.getItem = getItem;
        throw new Error("the disk is busy");
      };
    };
    failOnce();
    expect(isHeldReplyAccepted("h", "th", "a")).toBe(true);
    failOnce();
    expect(saveHeldReply("h", "th", { ...reply("a"), maybeSent: true })).toBe(false);
    expect(isHeldReplyAccepted("h", "th", "a")).toBe(true);
  });

  it("keeps that note when it is discarded while the old list cannot be read", () => {
    const store = memoryStorage();
    const getItem = store.getItem;
    setHeldReplyStorageForTests(store);
    store.setItem(LIST, JSON.stringify([reply("a")]));
    noteHeldReplyAccepted("h", "th", "a");
    store.getItem = (key) => {
      if (key === LIST) throw new Error("the disk is busy");
      return getItem(key);
    };
    removeHeldReply("h", "th", "a");
    store.getItem = getItem;
    expect(isHeldReplyAccepted("h", "th", "a")).toBe(true);
    expect(ids()).toEqual([]);
  });

  it("leaves what it does not know in an old list as it was", () => {
    const store = memoryStorage();
    setHeldReplyStorageForTests(store);
    const unknown = { from: "a later version", text: "words" };
    store.setItem(LIST, JSON.stringify([unknown, reply("a"), reply("stale", 0)]));
    removeHeldReply("h", "th", "a");
    expect(JSON.parse(store.getItem(LIST) ?? "")).toEqual([unknown, reply("stale", 0)]);
    readAllHeldReplies(HELD_REPLY_MAX_AGE_MS + 10);
    expect(JSON.parse(store.getItem(LIST) ?? "")).toEqual([unknown]);
  });

  it("says when a reply is only in memory", () => {
    const store = memoryStorage();
    setHeldReplyStorageForTests(store);
    expect(saveHeldReply("h", "th", reply("a"))).toBe(true);
    store.setItem = () => {
      throw new Error("full");
    };
    expect(saveHeldReply("h", "th", reply("b"))).toBe(false);
  });
});
