// @vitest-environment jsdom

/** Following the computer's own browser and one of its tabs (ADR-280). */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ServerBrowserRequest, ServerBrowserStreamEnd, ServerBrowserView } from "@/gen";
import { BinaryKind, decodeBinaryFrame, encodeBinaryFrame } from "@/lib/client/binary";

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => null,
  onClientChange: () => () => undefined,
}));

import { followServerBrowser, type TabStream, watchServerTab } from "./serverBrowser";

function view(revision: number): ServerBrowserView {
  return {
    revision,
    state: "ready",
    recorder: false,
    profiles: [],
    tabs: [],
    control: true,
    editable: true,
  };
}

/** One computer's connection, whose answers the test gives. */
function connection() {
  const listeners = {
    ready: new Set<() => void>(),
    end: new Set<() => void>(),
    changed: new Set<() => void>(),
    ended: new Set<(ended: { streamId: number; reason: ServerBrowserStreamEnd }) => void>(),
    binary: new Set<(data: ArrayBuffer) => void>(),
  };
  const on =
    <T>(set: Set<T>) =>
    (listener: T) => {
      set.add(listener);
      return () => set.delete(listener);
    };
  const asked: { request: ServerBrowserRequest; answer: (body: unknown) => void }[] = [];
  const sent: Uint8Array[] = [];
  const client = {
    serverBrowser: true,
    request: (body: { request: ServerBrowserRequest }) =>
      new Promise((resolve) => asked.push({ request: body.request, answer: resolve })),
    onReady: on(listeners.ready),
    onSessionEnd: on(listeners.end),
    onServerBrowserChanged: on(listeners.changed),
    onServerBrowserStreamEnded: on(listeners.ended),
    onBinary: on(listeners.binary),
    sendBinary: (bytes: Uint8Array) => sent.push(bytes),
  };
  const fire = (set: Set<() => void>) => {
    for (const listener of [...set]) listener();
  };
  return {
    client: client as unknown as Parameters<typeof watchServerTab>[0],
    raw: client,
    asked,
    sent,
    ready: () => fire(listeners.ready),
    end: () => fire(listeners.end),
    changed: () => fire(listeners.changed),
    ended: (streamId: number, reason: ServerBrowserStreamEnd) => {
      for (const listener of [...listeners.ended]) listener({ streamId, reason });
    },
    still: (streamId: number, seq: number) => {
      const frame = encodeBinaryFrame({
        kind: BinaryKind.BrowserFrame,
        streamId,
        seq,
        payload: new Uint8Array([seq]),
      });
      for (const listener of [...listeners.binary]) listener(frame.buffer as ArrayBuffer);
    },
  };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

let made = 0;
const revoked: string[] = [];
beforeEach(() => {
  made = 0;
  revoked.length = 0;
  URL.createObjectURL = () => `blob:${++made}`;
  URL.revokeObjectURL = (url: string) => void revoked.push(url);
});
afterEach(() => vi.restoreAllMocks());

describe("what the browser has", () => {
  it("is read once more, not twice, however often it changes during a read", async () => {
    const box = connection();
    const heard: (number | undefined)[] = [];
    const following = followServerBrowser(box.client, (next) => heard.push(next?.revision));
    box.changed();
    box.changed();
    expect(box.asked).toHaveLength(1);
    box.asked[0]?.answer({ type: "server_browser", view: view(1) });
    await settle();
    expect(box.asked).toHaveLength(2);
    box.asked[1]?.answer({ type: "server_browser", view: view(3) });
    await settle();
    expect(box.asked).toHaveLength(2);
    expect(heard).toEqual([1, 3]);
    following.stop();
    box.changed();
    expect(box.asked).toHaveLength(2);
  });

  it("is never asked of a computer that has no such thing", () => {
    const box = connection();
    box.raw.serverBrowser = false;
    followServerBrowser(box.client, () => undefined);
    box.ready();
    expect(box.asked).toEqual([]);
  });
});

describe("a watched tab", () => {
  it("shows a still that beat its answer, and gives credit only for what was drawn", async () => {
    const box = connection();
    const seen: TabStream[] = [];
    const watching = watchServerTab(box.client, "t1", (next) => seen.push(next));
    expect(box.asked[0]?.request).toEqual({ type: "watch", tab: "t1" });
    box.still(5, 1);
    expect(seen).toEqual([]);
    box.asked[0]?.answer({ type: "server_browser_watch", stream_id: 5 });
    await settle();
    expect(seen.at(-1)).toMatchObject({ status: "live", seq: 1 });
    expect(box.sent).toEqual([]);
    box.still(9, 7);
    expect(seen.at(-1)?.seq).toBe(1);
    box.still(5, 2);
    watching.drew(2);
    expect(decodeBinaryFrame(box.sent[0] as Uint8Array)).toMatchObject({
      kind: BinaryKind.BrowserFrame,
      streamId: 5,
      seq: 2,
    });
    expect(revoked).toEqual(["blob:1"]);
    watching.stop();
    expect(box.asked.at(-1)?.request).toEqual({ type: "unwatch", stream_id: 5 });
    expect(revoked).toEqual(["blob:1", "blob:2"]);
  });

  it("is watched again after a reconnect, but not once it ended", async () => {
    const box = connection();
    const seen: TabStream[] = [];
    watchServerTab(box.client, "t1", (next) => seen.push(next));
    box.end();
    box.asked[0]?.answer({ type: "server_browser_watch", stream_id: 5 });
    await settle();
    box.ready();
    expect(box.asked).toHaveLength(2);
    box.asked[1]?.answer({ type: "server_browser_watch", stream_id: 1 });
    await settle();
    // The first connection's stream means nothing on this one.
    box.still(5, 1);
    expect(seen).toEqual([]);
    box.ended(1, "tab_closed");
    expect(seen.at(-1)).toMatchObject({ status: "ended", ended: "tab_closed" });
    box.end();
    box.ready();
    expect(box.asked).toHaveLength(2);
  });
});
