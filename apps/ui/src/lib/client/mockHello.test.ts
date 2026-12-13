import { describe, expect, it, vi } from "vitest";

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
  // R3: Settings → Harnesses listed atlas twice on the mock account, as the
  // machine in front (its host) and again as the account's atlas, because
  // the mock daemon named no machine in its hello.
  it("names the mock account's atlas as its machine", async () => {
    const answer = await hello();
    expect(answer.local_host).toBe("atlas");
    expect(answer.daemon_machine_id).toBe("mock-machine-atlas");
  });
});
