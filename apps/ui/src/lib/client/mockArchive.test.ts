import { afterEach, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import { createMockTransport } from "./mock";

type Frame = {
  kind: string;
  id?: number;
  result?: { Ok?: { type: string; threads?: ThreadSummary[] } };
  event?: { type: string } & ThreadSummary;
};

let close: (() => void) | null = null;
afterEach(() => {
  close?.();
  close = null;
});

/** The mock daemon with its threads listed; `send` answers the thread's new summary. */
async function daemon() {
  const frames: Frame[] = [];
  const transport = createMockTransport("default");
  close = () => transport.close();
  transport.connect({
    onOpen: () => {},
    onMessage: (data) => frames.push(JSON.parse(data) as Frame),
    onClose: () => {},
    onError: () => {},
  });
  let id = 0;
  const request = async (body: Record<string, unknown>) => {
    id += 1;
    const own = id;
    transport.send(JSON.stringify({ id: own, body }));
    return vi.waitFor(() => {
      const reply = frames.find((frame) => frame.kind === "response" && frame.id === own);
      if (!reply) throw new Error("no reply yet");
      return reply.result?.Ok;
    });
  };
  await request({ type: "hello", protocol_version: 1, device: { name: "test", kind: "web" } });
  const filter = { tabs: [], include_snoozed: true };
  const threads = (await request({ type: "list_threads", filter }))?.threads ?? [];
  const send = async (type: string, threadId: string): Promise<ThreadSummary> => {
    const before = frames.length;
    await request({ type, thread_id: threadId });
    return vi.waitFor(() => {
      const update = frames
        .slice(before)
        .find((f) => f.event?.type === "thread_upserted" && f.event.thread_id === threadId);
      if (!update?.event) throw new Error("no update yet");
      return update.event;
    });
  };
  const pick = (match: (thread: ThreadSummary) => boolean) => {
    const found = threads.find((thread) => thread.parent_thread_id == null && match(thread));
    if (!found) throw new Error("the mock has no such thread");
    return found;
  };
  return { send, pick };
}

describe("the mock daemon's archive (ADR-250)", () => {
  it("settles a thread it archives, and restores it to Active", async () => {
    const { send, pick } = await daemon();
    const { thread_id: id } = pick((thread) => thread.settled_override !== "settled");
    const archived = await send("archive_thread", id);
    expect(archived.archived_at).toBeTruthy();
    expect(archived).toMatchObject({
      settled_override: "settled",
      section: "settled",
      tab: "settled",
      pinned: false,
    });
    const restored = await send("unarchive_thread", id);
    expect(restored.archived_at).toBeUndefined();
    expect(restored.settled_at).toBeUndefined();
    expect(restored).toMatchObject({ settled_override: "active", section: "active" });
  });

  it("restores a thread that was settled to Settled, with its old time", async () => {
    const { send, pick } = await daemon();
    const before = pick((thread) => thread.settled_override === "settled");
    const archived = await send("archive_thread", before.thread_id);
    expect(archived.settled_at).toBe(before.settled_at);
    const restored = await send("unarchive_thread", before.thread_id);
    expect(restored.archived_at).toBeUndefined();
    expect(restored).toMatchObject({
      settled_override: "settled",
      section: "settled",
      settled_at: before.settled_at,
    });
  });

  it.each(["unsettle_thread", "pin_thread"])("ends the archive on %s", async (type) => {
    const { send, pick } = await daemon();
    const { thread_id: id } = pick((thread) => thread.settled_override === "settled");
    await send("archive_thread", id);
    const placed = await send(type, id);
    expect(placed.archived_at).toBeUndefined();
    expect(placed.settled_override).toBe("active");
  });
});
