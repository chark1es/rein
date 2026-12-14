// @vitest-environment jsdom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { LocalServersView } from "@/gen";
import { resetServersStore, type ServersState, useThreadServers } from "./serversStore";

type Request = { type: string; request: { type: string; thread_id?: string | null } };

function fakeClient(name: string) {
  const ready = new Set<() => void>();
  return {
    name,
    localServers: true,
    onReady: (listener: () => void) => {
      ready.add(listener);
      return () => ready.delete(listener);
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

const watches = (client: Fake) =>
  client.request.mock.calls
    .map(([body]) => body.request)
    .filter((request) => request.type === "watch")
    .map((request) => request.thread_id ?? null);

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
  it("ends the old computer's watch and never shows its list under the new one", async () => {
    const a = fakeClient("a");
    const b = fakeClient("b");
    app.keys.set(a, "machine-a");
    app.keys.set(b, "machine-b");
    app.current = a;
    act(() => root?.render(<Probe threadId="t1" />));
    await flush();
    expect(watches(a)).toEqual(["t1"]);
    expect(seen?.view?.servers[0]?.port).toBe(5173);

    await act(async () => switchTo(b));
    await flush();
    // The old daemon is told to stop scanning; the new one is not asked
    // about a thread id that names nothing there.
    expect(watches(a)).toEqual(["t1", null]);
    expect(watches(b)).toEqual([]);
    expect(seen?.status).toBe("loading");

    // The view re-renders with the new computer's thread.
    act(() => root?.render(<Probe threadId="u1" />));
    await flush();
    expect(watches(b)).toEqual(["u1"]);
    expect(watches(a)).toEqual(["t1", null]);
    expect(seen?.view?.servers[0]?.port).toBe(8000);
  });

  it("keeps watching the same thread through a new client for the same computer", async () => {
    const before = fakeClient("a");
    const after = fakeClient("a");
    app.keys.set(before, "machine-a");
    app.keys.set(after, "machine-a");
    app.current = before;
    act(() => root?.render(<Probe threadId="t1" />));
    await flush();
    await act(async () => switchTo(after));
    await flush();
    expect(watches(before)).toEqual(["t1", null]);
    expect(watches(after)).toEqual(["t1"]);
    expect(seen?.status).toBe("ready");
  });
});
