// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { LocalServersView } from "@/gen";

const servers = vi.hoisted(() => ({
  view: null as LocalServersView | null,
  plan: { kind: "tunnel" } as { kind: string; reason?: string },
  release: vi.fn(),
  preview: vi.fn(async () => ({ port: 5173, url: "http://127.0.0.1:54001/", via: "tunnel" })),
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ isMock: false, sameComputer: false }),
  getState: () => ({ threads: {}, ui: { route: { kind: "inbox" } } }),
  appendToComposer: vi.fn(),
  setPanelTab: vi.fn(),
  onClientChange: () => () => undefined,
}));
vi.mock("@/features/servers/serversStore", () => ({
  latestServers: () => servers.view,
  holdServers: () => () => undefined,
  serversStatus: () => ({ status: "loading", view: null, error: null }),
}));
vi.mock("@/features/servers/openServer", () => ({
  planFor: () => servers.plan,
  serverPreview: servers.preview,
  showForwardedPage: () => servers.release,
}));

import { answer } from "./agentHost";
import type { BrowserBridge, TabEvent, TabLayout } from "./bridge";
import { closeTab, openTab, setBrowserBridgeForTests, setStage, takeControl } from "./controller";
import { findTab, getTabs, resetTabs } from "./tabs";

type Calls = {
  open: { tab: string; url: string; ephemeral: boolean }[];
  layout: { tab: string; layout: TabLayout }[];
  call: { tab: string; method: string; args: unknown }[];
  close: string[];
};

function fakeBridge(options: { refuse?: string; page?: (method: string) => unknown } = {}) {
  const listeners = new Set<(event: TabEvent) => void>();
  const calls: Calls = { open: [], layout: [], call: [], close: [] };
  const emit = (event: TabEvent) => {
    for (const listener of listeners) listener(event);
  };
  const bridge: BrowserBridge = {
    kind: "native",
    capabilities: async () => ({ supported: true, screenshots: true }),
    open: async (tab, url, ephemeral) => {
      if (options.refuse) throw new Error(options.refuse);
      calls.open.push({ tab, url, ephemeral });
      queueMicrotask(() => emit({ kind: "loaded", tab, url }));
    },
    layout: async (tab, layout) => {
      calls.layout.push({ tab, layout });
    },
    navigate: async (tab, url) => {
      queueMicrotask(() => emit({ kind: "loaded", tab, url }));
    },
    go: async () => undefined,
    reload: async () => undefined,
    focus: async () => undefined,
    call: async (tab, method, args) => {
      calls.call.push({ tab, method, args });
      return options.page?.(method) ?? { ok: true };
    },
    screenshot: async () => new Blob([]),
    close: async (tab) => {
      calls.close.push(tab);
    },
    closeAll: async () => undefined,
    listen: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
  return { bridge, calls, emit };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function view(ports: number[]): LocalServersView {
  return {
    thread_id: "t1",
    servers: ports.map((port) => ({
      port,
      all_interfaces: false,
      process_name: "node",
      pid: 1,
      source: { kind: "agent" },
    })),
    discovery: "on",
    tunnel: "available",
  };
}

beforeEach(() => {
  resetTabs();
  servers.view = view([5173]);
  servers.plan = { kind: "tunnel" };
  servers.release.mockClear();
});

afterEach(() => {
  setBrowserBridgeForTests(undefined);
});

describe("opening pages", () => {
  it("loads another computer's listed port through its forward and shows the server's address", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    const opened = openTab("t1", "localhost:5173/settings");
    expect(opened.ok).toBe(true);
    await settle();
    await settle();
    expect(calls.open).toEqual([
      expect.objectContaining({ url: "http://127.0.0.1:54001/settings", ephemeral: false }),
    ]);
    const tab = getTabs().tabs[0];
    expect(tab?.forwarded).toEqual({ port: 5173, origin: "http://127.0.0.1:54001" });
    // The page loaded on the forward reads as the server's own address.
    expect(tab?.url).toBe("http://localhost:5173/settings");
    expect(tab?.loading).toBe(false);
    // Closing the tab lets go of the forward.
    if (tab) closeTab(tab.id);
    expect(servers.release).toHaveBeenCalled();
  });

  it("refuses a port the thread did not start, without dialling anything", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    openTab("t1", "localhost:3000");
    await settle();
    await settle();
    expect(calls.open).toEqual([]);
    expect(servers.preview).not.toHaveBeenCalledWith(
      expect.anything(),
      "t1",
      { port: 3000 },
      expect.anything(),
    );
    expect(getTabs().tabs[0]?.problem).toEqual({
      kind: "unreachable",
      reason: "notListed",
      port: 3000,
    });
  });

  it("says why a computer's tunnel cannot be used", async () => {
    const { bridge } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    servers.plan = { kind: "blocked", reason: "turnedOff" };
    openTab("t1", "localhost:5173");
    await settle();
    expect(getTabs().tabs[0]?.problem).toEqual({
      kind: "unreachable",
      reason: "turnedOff",
      port: 5173,
    });
  });

  it("opens other sites directly, and an agent's tab keeps nothing", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    openTab("t1", "example.com");
    openTab("t1", "https://example.org/", { owner: "agent" });
    await settle();
    expect(calls.open).toEqual([
      expect.objectContaining({ url: "https://example.com/", ephemeral: false }),
      expect.objectContaining({ url: "https://example.org/", ephemeral: true }),
    ]);
  });

  it("shows the shell's refusal of the app's own origin", async () => {
    const { bridge } = fakeBridge({ refuse: "refused:app_origin" });
    setBrowserBridgeForTests(bridge);
    openTab("t1", "http://tauri.localhost/");
    await settle();
    expect(getTabs().tabs[0]?.problem).toEqual({ kind: "refused", reason: "app_origin" });
  });

  it("refuses what is not an address before the shell sees it", () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    expect(openTab("t1", "file:///etc/hosts")).toEqual({ ok: false, reason: "address" });
    expect(calls.open).toEqual([]);
  });
});

describe("placing pages", () => {
  it("shows the front tab of the thread on stage and hides the rest", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    openTab("t1", "example.com");
    openTab("t1", "example.org");
    openTab("t2", "example.net");
    await settle();
    calls.layout.length = 0;
    setStage({ threadId: "t1", rect: { x: 10, y: 20, width: 300, height: 400 }, covered: false });
    const front = getTabs().active.t1;
    const shown = calls.layout.filter((call) => call.layout.visible);
    expect(shown.map((call) => call.tab)).toEqual([front]);
    expect(shown[0]?.layout).toMatchObject({ x: 10, y: 20, width: 300, height: 400, zoom: 1 });
    // One of rein's own menus over the panel hides the native page.
    calls.layout.length = 0;
    setStage({ threadId: "t1", rect: { x: 10, y: 20, width: 300, height: 400 }, covered: true });
    expect(calls.layout).toEqual([
      { tab: front, layout: expect.objectContaining({ visible: false }) },
    ]);
    setStage(null);
  });
});

describe("an agent's calls", () => {
  const open = async (threadId: string) => {
    const result = await answer({ callId: 1, threadId, op: { op: "open", url: "example.com" } });
    if (result.result !== "ok" || !result.tab) throw new Error(JSON.stringify(result));
    return result.tab;
  };

  it("opens its own tab, which only its thread may use", async () => {
    const { bridge } = fakeBridge({
      page: () => ({ text: '- button "Go" [ref=e1]', title: "Home" }),
    });
    setBrowserBridgeForTests(bridge);
    const tab = await open("t1");
    expect(findTab(getTabs(), tab)?.owner).toBe("agent");
    const mine = await answer({ callId: 2, threadId: "t1", op: { op: "snapshot", tab } });
    expect(mine).toMatchObject({ result: "ok", text: expect.stringContaining("ref=e1") });
    const theirs = await answer({ callId: 3, threadId: "t2", op: { op: "snapshot", tab } });
    expect(theirs).toMatchObject({ result: "err", code: "no_tab" });
  });

  it("never touches the person's own tab", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    const opened = openTab("t1", "example.com");
    if (!opened.ok) throw new Error("open");
    await settle();
    const result = await answer({
      callId: 1,
      threadId: "t1",
      op: { op: "click", tab: opened.tabId, element: "e1" },
    });
    expect(result).toMatchObject({ result: "err", code: "no_tab" });
    expect(calls.call.filter((call) => call.method === "click")).toEqual([]);
  });

  it("waits while the person has control, but may still read the page", async () => {
    const { bridge, calls } = fakeBridge({
      page: (method) => (method === "snapshot" ? { text: "" } : { ok: true }),
    });
    setBrowserBridgeForTests(bridge);
    const tab = await open("t1");
    await takeControl(tab);
    for (const op of [
      { op: "click" as const, tab, element: "e1" },
      { op: "type" as const, tab, element: "e1", text: "x", submit: false },
      { op: "navigate" as const, tab, url: "example.org" },
    ]) {
      expect(await answer({ callId: 1, threadId: "t1", op })).toMatchObject({
        result: "err",
        code: "person_has_control",
      });
    }
    expect(calls.call.some((call) => call.method === "click" || call.method === "type")).toBe(
      false,
    );
    expect(await answer({ callId: 2, threadId: "t1", op: { op: "snapshot", tab } })).toMatchObject({
      result: "ok",
    });
  });

  it("says an element is stale rather than clicking something else", async () => {
    const { bridge } = fakeBridge({
      page: (method) => (method === "click" ? { error: "stale" } : { ok: true }),
    });
    setBrowserBridgeForTests(bridge);
    const tab = await open("t1");
    expect(
      await answer({ callId: 2, threadId: "t1", op: { op: "click", tab, element: "e9" } }),
    ).toMatchObject({ result: "err", code: "stale_element" });
  });
});
