// @vitest-environment jsdom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { LocalServersView } from "@/gen";
import {
  holdServers,
  resetServersStore,
  type ServersState,
  useThreadServers,
  watchedThreads,
} from "./serversStore";

type Request = {
  type: string;
  request: { type: string; thread_id?: string | null; background?: boolean };
};

function fakeClient(name: string) {
  const ready = new Set<() => void>();
  const stop = new Set<() => void>();
  return {
    name,
    localServers: true,
    onReady: (listener: () => void) => {
      ready.add(listener);
      return () => ready.delete(listener);
    },
    onStop: (listener: () => void) => {
      stop.add(listener);
      return () => stop.delete(listener);
    },
    reconnect: () => {
      for (const listener of [...ready]) listener();
    },
    request: vi.fn(async (body: Request) => {
      const threadId = body.request.thread_id;
      if (body.request.type !== "watch" || !threadId) return { type: "ack" };
      const view: LocalServersView = {
        thread_id: threadId,
        servers: [
          {
            port: name === "a" ? 5173 : 8000,
            all_interfaces: false,
            process_name: "node",
            pid: 1,
            source: { kind: "agent" },
          },
        ],
        discovery: "on",
        tunnel: "available",
      };
      return { type: "local_servers", view };
    }),
  };
}

type Fake = ReturnType<typeof fakeClient>;

const app = vi.hoisted(() => ({
  current: null as unknown,
  keys: new Map<unknown, string>(),
  changes: new Set<(client: unknown) => void>(),
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => app.current,
  onClientChange: (listener: (client: unknown) => void) => {
    app.changes.add(listener);
    return () => app.changes.delete(listener);
  },
  clientMachineKey: (client: unknown) => app.keys.get(client) ?? null,
}));

function switchTo(client: Fake) {
  app.current = client;
  for (const listener of [...app.changes]) listener(client);
}

/** `watch t1`, `unwatch t1`: what the client asked its computer, in order. */
const watches = (client: Fake) =>
  client.request.mock.calls
    .map(([body]) => body.request)
    .filter((request) => request.type === "watch" || request.type === "unwatch")
    .map((request) => `${request.type} ${request.thread_id ?? "-"}`);

/** Past the store's release wait. */
const released = () => act(async () => await new Promise((resolve) => setTimeout(resolve, 300)));

let seen: ServersState | null = null;
function Probe({ threadId }: { threadId: string }) {
  seen = useThreadServers(threadId);
  return null;
}

let root: Root | null = null;
const flush = () => act(async () => await new Promise((resolve) => setTimeout(resolve, 0)));

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  resetServersStore();
  app.keys.clear();
  seen = null;
  root = createRoot(document.createElement("div"));
});

afterEach(() => {
  act(() => root?.unmount());
  resetServersStore();
});

describe("switching computers", () => {
  it("ends the old computer's watch and asks the new one, never showing the old list under it", async () => {
    const a = fakeClient("a");
    const b = fakeClient("b");
    app.current = a;
    act(() => root?.render(<Probe threadId="t1" />));
    await flush();
    expect(watches(a)).toEqual(["watch t1"]);
    expect(seen?.view?.servers[0]?.port).toBe(5173);

    // The view keeps its thread id; the client in front changed.
    act(() => switchTo(b));
    expect(seen?.status).toBe("loading");
    await flush();
    expect(watches(b)).toEqual(["watch t1"]);
    expect(seen?.view?.servers[0]?.port).toBe(8000);
    // The old daemon is told to stop scanning once nothing there needs it.
    await released();
    expect(watches(a)).toEqual(["watch t1", "unwatch t1"]);
    expect(watchedThreads(a as never)).toEqual([]);
  });

  it("asks a new client for the same computer for the same thread", async () => {
    const before = fakeClient("a");
    const after = fakeClient("a");
    app.current = before;
    act(() => root?.render(<Probe threadId="t1" />));
    await flush();
    act(() => switchTo(after));
    await flush();
    await released();
    expect(watches(before)).toEqual(["watch t1", "unwatch t1"]);
    expect(watches(after)).toEqual(["watch t1"]);
    expect(seen?.status).toBe("ready");
  });
});

describe("a hidden window", () => {
  const show = (state: "hidden" | "visible") => {
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => state });
    document.dispatchEvent(new Event("visibilitychange"));
  };
  afterEach(() => show("visible"));

  it("keeps its watches in the background and watches again when shown", async () => {
    const a = fakeClient("a");
    app.current = a;
    act(() => root?.render(<Probe threadId="t1" />));
    await flush();
    const release = holdServers(a as never, "t2", () => undefined);
    await flush();
    const paces = () =>
      a.request.mock.calls
        .map(([body]) => body.request)
        .filter((request) => request.type === "watch")
        .map((request) => `${request.thread_id} ${request.background ? "bg" : "fg"}`);
    expect(paces()).toEqual(["t1 fg", "t2 fg"]);
    act(() => show("hidden"));
    await flush();
    expect(paces().slice(2).sort()).toEqual(["t1 bg", "t2 bg"]);
    // A thread watched while hidden starts in the background too.
    const third = holdServers(a as never, "t3", () => undefined);
    await flush();
    expect(paces().at(-1)).toBe("t3 bg");
    act(() => show("visible"));
    await flush();
    expect(paces().slice(5).sort()).toEqual(["t1 fg", "t2 fg", "t3 fg"]);
    // The list stays on screen throughout.
    expect(seen?.status).toBe("ready");
    release();
    third();
  });
});

describe("a forward's own watch", () => {
  it("keeps a thread watched after its last view closes, and hears every change", async () => {
    const a = fakeClient("a");
    app.current = a;
    act(() => root?.render(<Probe threadId="t1" />));
    await flush();
    const heard: number[][] = [];
    const release = holdServers(a as never, "t1", (view) =>
      heard.push(view.servers.map((server) => server.port)),
    );
    // The view's answer is heard at once.
    expect(heard).toEqual([[5173]]);
    act(() => root?.render(null));
    await released();
    // The panel closed; the forward still follows the thread.
    expect(watches(a)).toEqual(["watch t1"]);
    // A reconnect watches it again, and the forward hears the answer.
    a.reconnect();
    await flush();
    expect(watches(a)).toEqual(["watch t1", "watch t1"]);
    expect(heard).toEqual([[5173], [5173]]);
    release();
    await released();
    expect(watches(a)).toEqual(["watch t1", "watch t1", "unwatch t1"]);
  });

  it("follows a second thread alongside the panel's", async () => {
    const a = fakeClient("a");
    app.current = a;
    act(() => root?.render(<Probe threadId="t1" />));
    await flush();
    const release = holdServers(a as never, "t2", () => undefined);
    await flush();
    expect(watches(a)).toEqual(["watch t1", "watch t2"]);
    expect(watchedThreads(a as never).sort()).toEqual(["t1", "t2"]);
    release();
    await released();
    expect(watches(a)).toEqual(["watch t1", "watch t2", "unwatch t2"]);
    expect(watchedThreads(a as never)).toEqual(["t1"]);
  });
});
