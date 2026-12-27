import { describe, expect, it, vi } from "vitest";

import { DEMO_LOG_BYTES, DEMO_LOG_ID } from "@/features/attachments/demo";
import { decodeFrame } from "@/features/attachments/frames";
import { createMockTransport } from "./mock";

/** The plain mock daemon's hello. */
async function hello(): Promise<Record<string, unknown>> {
  let reply: Record<string, unknown> | undefined;
  const transport = createMockTransport("default");
  transport.connect({
    onOpen: () => {},
    onMessage: (data) => {
      const frame = JSON.parse(data) as { kind: string; id?: number; result?: { Ok?: unknown } };
      if (frame.kind === "response" && frame.id === 1) {
        reply = frame.result?.Ok as Record<string, unknown>;
      }
    },
    onClose: () => {},
    onError: () => {},
  });
  transport.send(
    JSON.stringify({
      id: 1,
      body: { type: "hello", protocol_version: 1, device: { name: "test", kind: "web" } },
    }),
  );
  await vi.waitFor(() => expect(reply).toBeDefined());
  transport.close();
  return reply as Record<string, unknown>;
}

describe("the plain mock daemon", () => {
  it("sends no bytes for a probe and only the requested range on a resumed download", async () => {
    const transport = createMockTransport("default");
    const replies = new Map<number, unknown>();
    const chunks: ReturnType<typeof decodeFrame>[] = [];
    transport.connect({
      onOpen: () => {},
      onClose: () => {},
      onError: () => {},
      onMessage: (data) => {
        const frame = JSON.parse(data) as {
          kind: string;
          id: number;
          result?: { Ok?: { download?: unknown } };
        };
        if (frame.kind === "response") replies.set(frame.id, frame.result?.Ok?.download);
      },
      onBinary: (data) => chunks.push(decodeFrame(data)),
    });
    try {
      for (const [id, length] of [
        [1, 0],
        [2, 3],
      ] as const) {
        transport.send(
          JSON.stringify({
            id,
            body: {
              type: "get_blob",
              id: DEMO_LOG_ID,
              range: { offset: 2, length },
              thumbnail: false,
            },
          }),
        );
      }
      await vi.waitFor(() => {
        expect(replies.get(1)).toMatchObject({ offset: 2, size: 0 });
        expect(replies.get(2)).toMatchObject({ offset: 2, size: 3 });
        expect(chunks).toHaveLength(1);
      });
      expect(chunks[0]?.seq).toBe(0);
      expect(chunks[0]?.payload).toEqual(DEMO_LOG_BYTES.slice(2, 5));
      expect(replies.get(2)).toMatchObject({ stream_id: chunks[0]?.streamId });
    } finally {
      transport.close();
    }
  });

  // R3: Settings → Harnesses listed atlas twice on the mock account, as the
  // machine in front (its host) and again as the account's atlas, because
  // the mock daemon named no machine in its hello.
  it("names the mock account's atlas as its machine", async () => {
    const answer = await hello();
    expect(answer.local_host).toBe("atlas");
    expect(answer.daemon_machine_id).toBe("mock-machine-atlas");
  });
});
