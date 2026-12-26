import { afterEach, describe, expect, it, vi } from "vitest";

import type { ClientRequest, HomeWidgetsView } from "@/gen";
import { createMockTransport } from "./mock";

type Frame = {
  kind: string;
  id?: number;
  view?: HomeWidgetsView;
  result?: {
    Ok?: { type: string; view?: HomeWidgetsView } & Record<string, unknown>;
    Err?: { code: string };
  };
};

let close: (() => void) | null = null;
afterEach(() => {
  close?.();
  close = null;
});

function daemon(scenario = "default") {
  const frames: Frame[] = [];
  const transport = createMockTransport(scenario);
  close = () => transport.close();
  transport.connect({
    onOpen: () => {},
    onMessage: (data) => frames.push(JSON.parse(data) as Frame),
    onClose: () => {},
    onError: () => {},
  });
  let id = 0;
  const request = (body: ClientRequest) => {
    id += 1;
    const own = id;
    transport.send(JSON.stringify({ id: own, body }));
    return vi.waitFor(() => {
      const reply = frames.find((frame) => frame.kind === "response" && frame.id === own);
      if (!reply?.result) throw new Error("no reply yet");
      return reply.result;
    });
  };
  const hello = () =>
    request({
      type: "hello",
      protocol_version: 1,
      device: { name: "test", kind: "web" },
    } as unknown as ClientRequest);
  return { frames, request, hello };
}

describe("the mock daemon's phone widgets (ADR-260)", () => {
  it("lists them, and pushes the list after a removal that changed it", async () => {
    const { frames, request, hello } = daemon();
    expect((await hello()).Ok?.home_widgets).toBe(true);
    const list = { type: "home_widgets", request: { type: "list" } } as const;
    const before = (await request(list)).Ok?.view;
    expect(before?.widgets.map((widget) => widget.thread_id)).toEqual(["thr_b", "thr_a"]);

    const remove = {
      type: "home_widgets",
      request: { type: "remove", id: "hw_mock_auth" },
    } as const;
    const after = (await request(remove)).Ok?.view;
    expect(after?.widgets.map((widget) => widget.id)).toEqual(["hw_mock_relay"]);
    expect(after?.revision).toBeGreaterThan(before?.revision ?? 0);
    // A widget that is already gone is no error, and nothing new to say.
    expect((await request(remove)).Ok?.view).toEqual(after);
    const pushes = frames.filter((frame) => frame.kind === "home_widgets_changed");
    expect(pushes.map((frame) => frame.view)).toEqual([after]);
  });

  it("keeps none without the threads that made them", async () => {
    const { request, hello } = daemon("empty");
    await hello();
    const answer = await request({ type: "home_widgets", request: { type: "list" } });
    expect(answer.Ok?.view?.widgets).toEqual([]);
  });
});

describe("the mock daemon's app appearance", () => {
  it("takes the app's offer, and no reply to a call it never made", async () => {
    const { request, hello } = daemon();
    expect((await hello()).Ok?.app_appearance).toBe(true);
    const offer = await request({
      type: "app_appearance",
      request: { type: "host", active: true, version: 1 },
    });
    expect(offer.Ok?.type).toBe("ack");
    const reply = await request({
      type: "app_appearance",
      request: { type: "reply", call_id: 1, result: { result: "err", message: "no" } },
    });
    expect(reply.Err?.code).toBe("not_found");
  });
});
