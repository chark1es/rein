import { afterEach, describe, expect, it, vi } from "vitest";

import { APP_DOCUMENT_MESSAGE } from "./document";
import { type AppDocumentLink, attachAppDocumentLink, type LinkStop } from "./documentLink";

type Listener = (event: { source: unknown; data: unknown; ports: MessagePort[] }) => void;

/** A host window and a frame whose window the test controls. */
function rig(loads: 1 | 2 = 1) {
  const listeners = new Set<Listener>();
  const loadListeners = new Set<() => void>();
  const frameWindow = { name: "frame" } as unknown as Window;
  const host = {
    location: { origin: "https://rein.test" } as Location,
    addEventListener: (_type: string, listener: Listener) => listeners.add(listener),
    removeEventListener: (_type: string, listener: Listener) => listeners.delete(listener),
  };
  const frame = {
    contentWindow: frameWindow as Window | null,
    addEventListener: (_type: "load", listener: () => void) => loadListeners.add(listener),
    removeEventListener: (_type: "load", listener: () => void) => loadListeners.delete(listener),
  };
  const delivered: unknown[] = [];
  const stops: LinkStop[] = [];
  const loaderRequests: unknown[] = [];
  let ready = 0;
  const link = attachAppDocumentLink(frame, {
    proof: "proof-1",
    loads,
    timeoutMs: 1000,
    deliver: (data) => delivered.push(data),
    onReady: () => {
      ready += 1;
    },
    onStop: (reason) => stops.push(reason),
    onLoaderRequest: (source) => loaderRequests.push(source),
    host: host as never,
  });
  const fromFrame = (data: unknown, ports: MessagePort[] = [], source: unknown = frameWindow) => {
    for (const listener of [...listeners]) listener({ source, data, ports });
  };
  const load = () => {
    for (const listener of [...loadListeners]) listener();
  };
  return {
    link,
    frame,
    delivered,
    stops,
    loaderRequests,
    ready: () => ready,
    fromFrame,
    load,
    listeners,
  };
}

/** The document side of the bootstrap: answers probes while `live`. */
function bootDocument(r: ReturnType<typeof rig>, proof = "proof-1") {
  const channel = new MessageChannel();
  const state = { live: true, received: [] as unknown[] };
  channel.port1.onmessage = (event: MessageEvent) => {
    const data = event.data as { alive?: number; message?: unknown; origin?: string };
    // `document.open()` replaced the document: its check fails, it closes.
    if (!state.live) {
      channel.port1.postMessage({ closed: true });
      channel.port1.close();
      return;
    }
    if ("alive" in data) channel.port1.postMessage({ alive: data.alive });
    else state.received.push(data);
  };
  r.fromFrame({ type: APP_DOCUMENT_MESSAGE, proof }, [channel.port2]);
  return { channel, state };
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 5));

let open: AppDocumentLink[] = [];
afterEach(() => {
  for (const link of open) link.dispose();
  open = [];
  vi.useRealTimers();
});

describe("the app document link", () => {
  it("acts on a message only after the bound document confirms it is still there", async () => {
    const r = rig();
    open.push(r.link);
    r.load();
    const doc = bootDocument(r);
    expect(r.ready()).toBe(1);
    r.fromFrame({ jsonrpc: "2.0", id: 1, method: "ui/initialize" });
    expect(r.delivered).toEqual([]);
    await tick();
    expect(r.delivered).toEqual([{ jsonrpc: "2.0", id: 1, method: "ui/initialize" }]);

    // Replies go over the private port, never to the window with "*".
    r.link.post({ jsonrpc: "2.0", id: 1, result: {} });
    await tick();
    expect(doc.state.received).toEqual([
      { message: { jsonrpc: "2.0", id: 1, result: {} }, origin: "https://rein.test" },
    ]);
    doc.channel.port1.close();
  });

  it("drops a message from a document written over the bound one, and stops", async () => {
    const r = rig();
    open.push(r.link);
    r.load();
    const doc = bootDocument(r);
    // The app calls document.open(): same window, new document.
    doc.state.live = false;
    r.fromFrame({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "x" } });
    await tick();
    expect(r.delivered).toEqual([]);
    expect(r.stops).toEqual(["navigated"]);
    expect(r.link.live()).toBe(false);
  });

  it("stops on any later load of the frame and posts nothing after", async () => {
    const r = rig();
    open.push(r.link);
    r.load();
    const doc = bootDocument(r);
    r.load();
    expect(r.stops).toEqual(["navigated"]);
    r.link.post({ jsonrpc: "2.0", method: "ui/notifications/tool-result" });
    r.fromFrame({ jsonrpc: "2.0", id: 3, method: "ping" });
    await tick();
    expect(doc.state.received).toEqual([]);
    expect(r.delivered).toEqual([]);
    expect(r.listeners.size).toBe(0);
    doc.channel.port1.close();
  });

  it("stops when the bound page goes away", async () => {
    const r = rig();
    open.push(r.link);
    r.load();
    const doc = bootDocument(r);
    doc.channel.port1.postMessage({ closed: true });
    await tick();
    expect(r.stops).toEqual(["navigated"]);
    doc.channel.port1.close();
  });

  it("refuses a handshake without the proof or a port, and anything before it", () => {
    const wrong = rig();
    open.push(wrong.link);
    const channel = new MessageChannel();
    wrong.fromFrame({ type: APP_DOCUMENT_MESSAGE, proof: "guessed" }, [channel.port2]);
    expect(wrong.stops).toEqual(["missing"]);
    expect(wrong.ready()).toBe(0);
    channel.port1.close();

    const early = rig();
    open.push(early.link);
    early.fromFrame({ jsonrpc: "2.0", id: 1, method: "ui/initialize" });
    expect(early.stops).toEqual(["missing"]);
  });

  it("ignores messages from any other window", async () => {
    const r = rig();
    open.push(r.link);
    r.fromFrame({ type: APP_DOCUMENT_MESSAGE, proof: "proof-1" }, [], { name: "other" });
    expect(r.stops).toEqual([]);
    expect(r.ready()).toBe(0);
  });

  it("gives up when no port arrives in time", () => {
    vi.useFakeTimers();
    const r = rig();
    open.push(r.link);
    r.load();
    vi.advanceTimersByTime(1001);
    expect(r.stops).toEqual(["missing"]);
  });

  it("answers the hosted loader once and allows its one extra load", async () => {
    const r = rig(2);
    open.push(r.link);
    r.load();
    r.fromFrame({ type: "rein:preview-loader" });
    r.fromFrame({ type: "rein:preview-loader" });
    // A second ask is not the handshake: the link stops.
    expect(r.loaderRequests).toHaveLength(1);
    expect(r.stops).toEqual(["missing"]);

    const ok = rig(2);
    open.push(ok.link);
    ok.load();
    ok.fromFrame({ type: "rein:preview-loader" });
    const doc = bootDocument(ok);
    ok.load();
    expect(ok.stops).toEqual([]);
    ok.load();
    expect(ok.stops).toEqual(["navigated"]);
    await tick();
    doc.channel.port1.close();
  });
});
