import { afterEach, describe, expect, it } from "vitest";
import {
  HELD_REPLY_MAX_AGE_MS,
  HELD_REPLY_RESEND_MS,
  type HeldReply,
  MAX_HELD_PER_THREAD,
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

  it("keeps each thread's newest replies, up to the outbox limit", () => {
    setHeldReplyStorageForTests(memoryStorage());
    for (let index = 0; index < MAX_HELD_PER_THREAD + 2; index += 1) {
      saveHeldReply("host.a", "th_1", reply(`r${index}`));
    }
    saveHeldReply("host.a", "th_2", reply("other"));

    const threads = readAllHeldReplies(2_000);
    const first = threads.find((thread) => thread.threadId === "th_1");
    expect(first?.host).toBe("host.a");
    expect(first?.replies).toHaveLength(MAX_HELD_PER_THREAD);
    expect(first?.replies[0]?.clientMessageId).toBe("r2");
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
});
