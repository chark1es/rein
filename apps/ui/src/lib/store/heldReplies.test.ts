import { afterEach, describe, expect, it } from "vitest";
import {
  HELD_REPLY_MAX_AGE_MS,
  HELD_REPLY_RESEND_MS,
  type HeldReply,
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
  afterEach(() => setHeldReplyStorageForTests(undefined));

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
    let unread = 0;
    const threads = readAllHeldReplies(2_000, () => {
      unread += 1;
    });
    expect(unread).toBe(1);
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
