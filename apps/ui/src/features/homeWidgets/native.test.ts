// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HomeWidget, HomeWidgetsView } from "@/gen";

/**
 * The widgets from a daemon's list to the phone's copy (ADR-276), with a
 * fake store, fake connections and a fake phone shell. Each test loads the
 * modules afresh, since they keep what they heard in module state.
 */

type Connection = { status: string; error: { code: string } | null };
type FakeState = {
  focus: string | null;
  connection: Connection;
  machines: Record<string, unknown>;
  elsewhere: Record<string, { connection: Connection }>;
};

const fake = vi.hoisted(() => ({
  state: null as unknown as FakeState,
  listeners: new Set<() => void>(),
  clients: {} as Record<string, unknown>,
  invoke: null as unknown as ReturnType<typeof vi.fn>,
}));

vi.mock("@/lib/platform/push", () => ({ deviceAlertsPlatform: () => "android" }));
vi.mock("@/features/demo/demoMode", () => ({ isDemoMode: () => false }));
vi.mock("@/lib/platform/tauri", () => ({ tauriInternals: () => ({ invoke: fake.invoke }) }));
vi.mock("@/lib/store/appStore", () => ({
  getState: () => fake.state,
  store: {
    subscribe: (listener: () => void) => {
      fake.listeners.add(listener);
      return () => fake.listeners.delete(listener);
    },
  },
  connectedMachines: (state: FakeState) => [
    ...(state.focus === null ? [] : [state.focus]),
    ...Object.keys(state.elsewhere),
  ],
  clientFor: (key: string | null) => fake.clients[key ?? ""] ?? null,
}));

const ONLINE: Connection = { status: "online", error: null };

function change(next: Partial<FakeState>): void {
  fake.state = { ...fake.state, ...next };
  for (const listener of [...fake.listeners]) listener();
}

function widget(id: string, over: Partial<HomeWidget> = {}): HomeWidget {
  return {
    id,
    title: `Widget ${id}`,
    value: "7 of 9",
    rows: [],
    thread_id: "th_1",
    updated_at: "2026-12-26T10:00:00Z",
    ...over,
  };
}

/** One computer's connection: it answers with its list and pushes changes. */
function computer(widgets: HomeWidget[], revision = 1) {
  const pushes = new Set<(view: HomeWidgetsView) => void>();
  const readies = new Set<() => void>();
  const connection = {
    view: { revision, widgets } as HomeWidgetsView,
    request: vi.fn(async (): Promise<unknown> => ({ type: "home_widgets", view: connection.view })),
    onHomeWidgets: (listener: (view: HomeWidgetsView) => void) => {
      pushes.add(listener);
      return () => pushes.delete(listener);
    },
    onReady: (listener: () => void) => {
      readies.add(listener);
      return () => readies.delete(listener);
    },
    push(view: HomeWidgetsView) {
      for (const listener of pushes) listener(view);
    },
    reconnect(view: HomeWidgetsView) {
      connection.view = view;
      for (const listener of readies) listener();
    },
  };
  return connection;
}

type Synced = {
  widgets: { id: string; url: string; title: string; at: number }[];
  words: { choose: string };
};
function synced(): Synced[] {
  return fake.invoke.mock.calls
    .filter((call) => call[0] === "home_widgets_sync")
    .map((call) => (call[1] as { snapshot: Synced }).snapshot);
}
const last = () => synced().at(-1);

async function start() {
  vi.resetModules();
  const { startHomeWidgets } = await import("./native");
  startHomeWidgets();
  await vi.advanceTimersByTimeAsync(1_000);
}

/** Puts one computer in front, connected. */
function inFront(key: string, connection: ReturnType<typeof computer>) {
  fake.clients = { [key]: connection };
  fake.state = { focus: key, connection: ONLINE, machines: { [key]: {} }, elsewhere: {} };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(Date.parse("2026-12-26T12:00:00Z"));
  window.localStorage.clear();
  fake.listeners.clear();
  fake.invoke = vi.fn(async (command: string) =>
    command === "home_widgets_status" ? { available: true } : null,
  );
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("the phone's copy of the widgets", () => {
  it("writes the list with a link the app built from the thread", async () => {
    inFront("machine:B", computer([widget("a", { thread_id: "th/1" })]));
    await start();
    expect(last()?.widgets).toEqual([
      {
        id: "a",
        title: "Widget a",
        value: "7 of 9",
        rows: [],
        url: "rein://thread/B/th%2F1",
        at: Date.parse("2026-12-26T10:00:00Z"),
      },
    ]);
  });

  it("follows pushes, once per burst, and drops one older than it shows", async () => {
    const connection = computer([widget("a")], 3);
    inFront("local", connection);
    await start();
    expect(synced()).toHaveLength(1);
    expect(last()?.widgets[0]?.url).toBe("rein://thread/th_1");
    connection.push({ revision: 4, widgets: [widget("a", { title: "Four" })] });
    connection.push({ revision: 5, widgets: [widget("a", { title: "Five" })] });
    connection.push({ revision: 4, widgets: [widget("a", { title: "Four" })] });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(synced()).toHaveLength(2);
    expect(last()?.widgets[0]?.title).toBe("Five");
    // A restarted daemon counts from the start again.
    connection.reconnect({ revision: 1, widgets: [] });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(last()?.widgets).toEqual([]);
  });

  it("writes nothing before a computer answered", async () => {
    const connection = computer([]);
    connection.request.mockRejectedValue(new Error("not connected"));
    inFront("machine:B", connection);
    await start();
    expect(synced()).toEqual([]);
  });

  it("keeps a sleeping computer's widgets over a restart of the app, for 30 days", async () => {
    inFront("machine:B", computer([widget("b")]));
    await start();
    fake.listeners.clear();

    inFront("machine:A", computer([widget("a")]));
    await start();
    expect(last()?.widgets.map((one) => one.id)).toEqual(["a", "b"]);
    fake.listeners.clear();

    vi.setSystemTime(Date.parse("2027-01-26T12:00:00Z"));
    inFront("machine:A", computer([widget("a")]));
    await start();
    expect(last()?.widgets.map((one) => one.id)).toEqual(["a"]);
  });

  it("takes a computer's widgets off the phone when it is released or refuses it", async () => {
    inFront("machine:A", computer([widget("a")]));
    await start();
    expect(last()?.widgets).toHaveLength(1);
    // Signed out, removed or switched off.
    change({ focus: "local", machines: { local: {} } });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(last()?.widgets).toEqual([]);
    expect(window.localStorage.getItem("rein.homeWidgets")).toBeNull();
    fake.listeners.clear();

    inFront("machine:A", computer([widget("a")]));
    await start();
    change({ connection: { status: "offline", error: { code: "unauthorized" } } });
    await vi.advanceTimersByTimeAsync(1_000);
    expect(last()?.widgets).toEqual([]);
  });

  it("reports an offline widget owner without removing from the computer in front", async () => {
    const front = computer([widget("a")]);
    inFront("machine:B", front);
    await start();
    front.request.mockClear();
    const { removeHomeWidget } = await import("./store");
    await expect(removeHomeWidget("machine:A", "a")).rejects.toMatchObject({
      proto: { client: { kind: "notConnected" } },
    });
    expect(front.request).not.toHaveBeenCalled();
  });

  it("removes on this device's own computer while none is in front", async () => {
    const own = computer([widget("a")]);
    fake.clients = { "": own };
    fake.state = { focus: null, connection: ONLINE, machines: {}, elsewhere: {} };
    await start();
    const { removeHomeWidget } = await import("./store");
    own.request.mockRejectedValueOnce(new Error("refused"));
    await expect(removeHomeWidget("local", "a")).rejects.toThrow("refused");

    // Its own connection kept in the background is the one `local` names.
    const kept = computer([widget("a")]);
    fake.clients = { "": own, local: kept };
    change({ elsewhere: { local: { connection: ONLINE } } });
    own.request.mockClear();
    kept.request.mockClear();
    await removeHomeWidget("local", "a");
    expect(own.request).not.toHaveBeenCalled();
    expect(kept.request).toHaveBeenCalledWith({
      type: "home_widgets",
      request: { type: "remove", id: "a" },
    });
  });
});
