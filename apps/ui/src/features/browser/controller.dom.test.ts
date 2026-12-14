// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { LocalServersView } from "@/gen";

/** The connected computers, the one in front, and the forwards a server gets. */
const world = vi.hoisted(() => {
  const remote = { isMock: false, sameComputer: false, name: "remote" };
  return {
    remote,
    clients: new Map<string, unknown>([["box", remote]]),
    front: "box" as string,
    threads: { t1: { host: "h1", thread_id: "t1" }, t2: { host: "h1", thread_id: "t2" } } as Record<
      string,
      unknown
    >,
  };
});

const servers = vi.hoisted(() => ({
  view: null as LocalServersView | null,
  plan: { kind: "tunnel" } as { kind: string; reason?: string },
  release: vi.fn(),
  /** Each server port's forward (its local port); a later start gets a new one. */
  forwards: new Map<number, number>([[5173, 54001]]),
  preview: vi.fn(async (_client: unknown, _thread: string, server: { port: number }) => ({
    port: server.port,
    url: `http://127.0.0.1:${servers.forwards.get(server.port) ?? 59999}/`,
    via: "tunnel",
  })),
}));

const drafts = vi.hoisted(() => ({
  added: [] as { tray: string; names: string[]; client: unknown }[],
  appended: [] as { threadId: string; text: string }[],
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => world.clients.get(world.front),
  clientFor: (key: string | null) => world.clients.get(key ?? world.front) ?? null,
  frontMachine: () => world.front,
  sliceFor: () => ({ threads: world.threads }),
  getState: () => ({ threads: world.threads, ui: { route: { kind: "inbox" } } }),
  appendToComposer: (threadId: string, text: string) => drafts.appended.push({ threadId, text }),
  setPanelTab: vi.fn(),
  onClientChange: () => () => undefined,
}));
vi.mock("@/features/attachments/use-attachments", () => ({
  addAttachmentFiles: (tray: string, files: File[], client: unknown) => {
    drafts.added.push({ tray, names: files.map((file) => file.name), client });
    return files.map((_, index) => `att-${index}`);
  },
  requestAnnotate: vi.fn(),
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
import type { BrowserBridge, NavPolicy, OpenOptions, TabEvent, TabLayout } from "./bridge";
import {
  annotatePage,
  ComputerChanged,
  closeTab,
  goBack,
  openTab,
  reloadTab,
  setBrowserBridgeForTests,
  setStage,
  takeControl,
} from "./controller";
import { findTab, getTabs, resetTabs } from "./tabs";

type Calls = {
  open: ({ tab: string; url: string; layout: TabLayout } & OpenOptions)[];
  layout: { tab: string; layout: TabLayout }[];
  navigate: { tab: string; url: string }[];
  policy: { tab: string; policy: NavPolicy }[];
  call: { tab: string; method: string; args: unknown }[];
  close: string[];
  reload: string[];
};

function fakeBridge(
  options: {
    refuse?: string;
    page?: (method: string, args: unknown) => unknown;
    screenshot?: () => Promise<Blob>;
  } = {},
) {
  const listeners = new Set<(event: TabEvent) => void>();
  const calls: Calls = {
    open: [],
    layout: [],
    navigate: [],
    policy: [],
    call: [],
    close: [],
    reload: [],
  };
  const emit = (event: TabEvent) => {
    for (const listener of listeners) listener(event);
  };
  const bridge: BrowserBridge = {
    kind: "native",
    capabilities: async () => ({ supported: true, screenshots: true, private_tabs: true }),
    open: async (tab, url, layout, opened) => {
      if (options.refuse) throw new Error(options.refuse);
      calls.open.push({ tab, url, layout, ...opened });
      queueMicrotask(() => emit({ kind: "loaded", tab, url }));
    },
    policy: async (tab, policy) => {
      calls.policy.push({ tab, policy });
    },
    layout: async (tab, layout) => {
      calls.layout.push({ tab, layout });
    },
    navigate: async (tab, url) => {
      calls.navigate.push({ tab, url });
      queueMicrotask(() => emit({ kind: "loaded", tab, url }));
    },
    go: async () => undefined,
    reload: async (tab) => {
      calls.reload.push(tab);
    },
    focus: async () => undefined,
    call: async (tab, method, args) => {
      calls.call.push({ tab, method, args });
      return options.page?.(method, args) ?? { ok: true };
    },
    screenshot: options.screenshot ?? (async () => new Blob([])),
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

const settle = async () => {
  for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setTimeout(resolve, 0));
};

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

const REMOTE_ONLY = (forward: number | null): NavPolicy => ({
  any_loopback: false,
  loopback_ports: forward === null ? [] : [forward],
  private: false,
});

beforeEach(() => {
  resetTabs();
  servers.view = view([5173]);
  servers.plan = { kind: "tunnel" };
  servers.release.mockClear();
  servers.preview.mockClear();
  servers.forwards = new Map([[5173, 54001]]);
  world.remote.sameComputer = false;
  world.clients = new Map([["box", world.remote]]);
  world.front = "box";
  drafts.added = [];
  drafts.appended = [];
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
    expect(calls.open).toEqual([
      expect.objectContaining({
        url: "http://127.0.0.1:54001/settings",
        ephemeral: false,
        // The shell lets its pages reach this desktop only through the forward.
        policy: REMOTE_ONLY(54001),
        initScript: null,
      }),
    ]);
    const tab = getTabs().tabs[0];
    expect(tab?.machine).toBe("box");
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
    expect(calls.open).toEqual([]);
    expect(servers.preview).not.toHaveBeenCalled();
    expect(getTabs().tabs[0]?.problem).toEqual({
      kind: "unreachable",
      reason: "notListed",
      port: 3000,
    });
  });

  it("reads every loopback name as the thread's computer, never this desktop", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    for (const alias of [
      "http://localhost.:5173/a",
      "http://x.localhost:5173/a",
      "http://0.0.0.0:5173/a",
      "http://127.0.0.2:5173/a",
      "http://[::ffff:7f00:1]:5173/a",
      "http://[::ffff:127.0.0.1]:5173/a",
    ]) {
      openTab("t1", alias);
    }
    await settle();
    expect(calls.open.map((call) => call.url)).toEqual(
      Array(6).fill("http://127.0.0.1:54001/a"),
    );
    // An unlisted port under another name is still refused.
    openTab("t1", "http://a.localhost:11434/");
    await settle();
    expect(getTabs().tabs.at(-1)?.problem).toMatchObject({ reason: "notListed", port: 11434 });
    expect(calls.open).toHaveLength(6);
  });

  it("never opens this desktop's own network for a thread on another computer", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    openTab("t1", "http://192.168.1.10:8080/");
    await settle();
    expect(calls.open).toEqual([]);
    expect(getTabs().tabs[0]?.problem).toEqual({ kind: "refused", reason: "private" });
  });

  it("refuses another computer's localhost over HTTPS instead of rewriting it to HTTP", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    openTab("t1", "https://localhost:5173/");
    await settle();
    expect(calls.open).toEqual([]);
    expect(getTabs().tabs[0]?.problem).toEqual({
      kind: "unreachable",
      reason: "https",
      port: 5173,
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

  it("opens other sites directly, and an agent's tab keeps nothing and starts locked", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    openTab("t1", "example.com");
    openTab("t1", "https://example.org/", { owner: "agent" });
    await settle();
    expect(calls.open).toEqual([
      expect.objectContaining({
        url: "https://example.com/",
        ephemeral: false,
        policy: REMOTE_ONLY(null),
        initScript: null,
      }),
      expect.objectContaining({ url: "https://example.org/", ephemeral: true }),
    ]);
    expect(calls.open[1]?.initScript).toContain("__reinLock");
  });

  it("shows the shell's refusal of the app's own origin", async () => {
    // On the thread's own computer the address reaches the shell, which refuses it.
    world.remote.sameComputer = true;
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

describe("on the thread's own computer", () => {
  beforeEach(() => {
    world.remote.sameComputer = true;
  });

  it("a person's tab opens any localhost", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    openTab("t1", "localhost:8384");
    await settle();
    expect(calls.open).toEqual([
      expect.objectContaining({
        url: "http://localhost:8384/",
        policy: { any_loopback: true, loopback_ports: [], private: true },
      }),
    ]);
  });

  it("an agent's tab reaches only the ports its thread's server list names", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    openTab("t1", "localhost:5173", { owner: "agent" });
    openTab("t1", "localhost:8384", { owner: "agent" });
    await settle();
    expect(calls.open).toEqual([
      expect.objectContaining({
        url: "http://localhost:5173/",
        policy: { any_loopback: false, loopback_ports: [5173], private: true },
      }),
    ]);
    expect(getTabs().tabs[1]?.problem).toMatchObject({ reason: "notListed", port: 8384 });
  });
});

describe("a page's own navigation", () => {
  const forwardedTab = async () => {
    const { bridge, calls, emit } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    const opened = openTab("t1", "localhost:5173/");
    if (!opened.ok) throw new Error("open");
    await settle();
    return { calls, emit, tabId: opened.tabId };
  };

  it("routes a link to the thread's listed server through its forward", async () => {
    servers.view = view([5173, 3000]);
    servers.forwards.set(3000, 54002);
    const { calls, emit, tabId } = await forwardedTab();
    // The shell refused the page's absolute link to this desktop's :3000.
    emit({
      kind: "blocked",
      tab: tabId,
      url: "http://localhost:3000/callback?code=1",
      reason: "not_forwarded",
      top: true,
    });
    await settle();
    // The policy first, then the forward, never the desktop's own port.
    expect(calls.policy.at(-1)).toEqual({ tab: tabId, policy: REMOTE_ONLY(54002) });
    expect(calls.navigate).toEqual([{ tab: tabId, url: "http://127.0.0.1:54002/callback?code=1" }]);
    expect(findTab(getTabs(), tabId)?.url).toBe("http://localhost:3000/callback?code=1");
  });

  it("keeps a redirect or link to an unlisted port refused", async () => {
    const { calls, emit, tabId } = await forwardedTab();
    emit({ kind: "blocked", tab: tabId, url: "http://localhost:8384/", reason: "not_forwarded" });
    await settle();
    expect(calls.navigate).toEqual([]);
    expect(findTab(getTabs(), tabId)?.problem).toEqual({
      kind: "unreachable",
      reason: "notListed",
      port: 8384,
    });
  });

  it("leaves the page alone when only one of its frames was refused (macOS)", async () => {
    const { bridge, calls, emit } = fakeBridge({
      page: (method, args) =>
        method === "frameOf"
          ? { frame: (args as { url: string }).url === "file:///x" }
          : { ok: true },
    });
    setBrowserBridgeForTests(bridge);
    const opened = openTab("t1", "example.com");
    if (!opened.ok) throw new Error("open");
    await settle();
    emit({ kind: "blocked", tab: opened.tabId, url: "file:///x", reason: "scheme", top: null });
    await settle();
    expect(findTab(getTabs(), opened.tabId)?.problem).toBeNull();
    // The page's own move to a scheme it never loads is the tab's problem.
    emit({ kind: "blocked", tab: opened.tabId, url: "file:///y", reason: "scheme", top: null });
    await settle();
    expect(findTab(getTabs(), opened.tabId)?.problem).toEqual({
      kind: "refused",
      reason: "scheme",
    });
    expect(calls.navigate).toEqual([]);
  });

  it("goes Back through a live forward after the one the page used retired", async () => {
    const { calls, emit, tabId } = await forwardedTab();
    // The person moved on to a public site; the forward retired since.
    await import("./controller").then(({ navigateTab }) => navigateTab(tabId, "example.com"));
    await settle();
    expect(calls.policy.at(-1)?.policy).toEqual(REMOTE_ONLY(null));
    servers.forwards.set(5173, 54007);
    await goBack(tabId);
    // History brings back the old forward's address, which the shell refuses.
    emit({
      kind: "blocked",
      tab: tabId,
      url: "http://127.0.0.1:54001/",
      reason: "not_forwarded",
      top: true,
    });
    await settle();
    expect(calls.navigate.at(-1)).toEqual({ tab: tabId, url: "http://127.0.0.1:54007/" });
    expect(calls.policy.at(-1)?.policy).toEqual(REMOTE_ONLY(54007));
    expect(findTab(getTabs(), tabId)?.url).toBe("http://localhost:5173/");
  });

  it("reloads a forwarded page through the forward the tunnel has now", async () => {
    const { calls, tabId } = await forwardedTab();
    // The tunnel was turned off and on: the server has a new forward.
    servers.forwards.set(5173, 54009);
    await reloadTab(tabId);
    await settle();
    expect(calls.reload).toEqual([]);
    expect(calls.navigate.at(-1)).toEqual({ tab: tabId, url: "http://127.0.0.1:54009/" });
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

  it("gives a tab opened out of sight a real page size, so it can be captured", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    // No Browser tab on screen yet: an agent works in the background.
    openTab("t2", "example.com", { owner: "agent" });
    await settle();
    expect(calls.open[0]?.layout).toEqual({
      x: 0,
      y: 0,
      width: 1280,
      height: 800,
      zoom: 1,
      visible: false,
    });
    // Once the Browser tab has shown pages, a hidden tab takes its size.
    setStage({ threadId: "t1", rect: { x: 40, y: 60, width: 700, height: 500 }, covered: false });
    setStage(null);
    openTab("t2", "example.org", { owner: "agent" });
    await settle();
    expect(calls.open[1]?.layout).toEqual({
      x: 40,
      y: 60,
      width: 700,
      height: 500,
      zoom: 1,
      visible: false,
    });
    // Hiding keeps a shown tab's size.
    openTab("t1", "example.net");
    await settle();
    setStage({ threadId: "t1", rect: { x: 0, y: 0, width: 640, height: 480 }, covered: false });
    setStage(null);
    expect(calls.layout.at(-1)?.layout).toMatchObject({ width: 640, height: 480, visible: false });
  });
});

describe("capturing for the draft", () => {
  it("adds a screenshot through the computer the capture started on", async () => {
    const { bridge } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    const opened = openTab("t1", "example.com");
    if (!opened.ok) throw new Error("open");
    await settle();
    await annotatePage(opened.tabId);
    expect(drafts.added).toEqual([
      { tray: expect.stringContaining("h1"), names: [expect.any(String)], client: world.remote },
    ]);
  });

  it("adds nothing when another computer comes to the front during the capture", async () => {
    let finish: (blob: Blob) => void = () => undefined;
    const { bridge } = fakeBridge({
      screenshot: () =>
        new Promise<Blob>((resolve) => {
          finish = resolve;
        }),
    });
    setBrowserBridgeForTests(bridge);
    const opened = openTab("t1", "example.com");
    if (!opened.ok) throw new Error("open");
    await settle();
    const pending = annotatePage(opened.tabId);
    // The person switches computers while the shell captures.
    world.clients.set("other", { isMock: false, sameComputer: true, name: "other" });
    world.front = "other";
    finish(new Blob([]));
    await expect(pending).rejects.toBeInstanceOf(ComputerChanged);
    expect(drafts.added).toEqual([]);
  });

  it("adds nothing when the tab's computer disconnected during the capture", async () => {
    let finish: (blob: Blob) => void = () => undefined;
    const { bridge } = fakeBridge({
      screenshot: () =>
        new Promise<Blob>((resolve) => {
          finish = resolve;
        }),
    });
    setBrowserBridgeForTests(bridge);
    const opened = openTab("t1", "example.com");
    if (!opened.ok) throw new Error("open");
    await settle();
    const pending = annotatePage(opened.tabId);
    // The same computer reconnected with a new client.
    world.clients.set("box", { isMock: false, sameComputer: false, name: "box again" });
    finish(new Blob([]));
    await expect(pending).rejects.toBeInstanceOf(ComputerChanged);
    expect(drafts.added).toEqual([]);
  });
});

describe("an agent's calls", () => {
  const open = async (threadId: string, url = "example.com") => {
    const result = await answer({ callId: 1, threadId, op: { op: "open", url } }, "box");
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
    const mine = await answer({ callId: 2, threadId: "t1", op: { op: "snapshot", tab } }, "box");
    expect(mine).toMatchObject({ result: "ok", text: expect.stringContaining("ref=e1") });
    const theirs = await answer({ callId: 3, threadId: "t2", op: { op: "snapshot", tab } }, "box");
    expect(theirs).toMatchObject({ result: "err", code: "no_tab" });
    // Nor may the same thread id on another computer.
    const elsewhere = await answer(
      { callId: 4, threadId: "t1", op: { op: "snapshot", tab } },
      "other",
    );
    expect(elsewhere).toMatchObject({ result: "err", code: "no_tab" });
  });

  it("never touches the person's own tab", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    const opened = openTab("t1", "example.com");
    if (!opened.ok) throw new Error("open");
    await settle();
    const result = await answer(
      { callId: 1, threadId: "t1", op: { op: "click", tab: opened.tabId, element: "e1" } },
      "box",
    );
    expect(result).toMatchObject({ result: "err", code: "no_tab" });
    expect(calls.call.filter((call) => call.method === "click")).toEqual([]);
  });

  it("leaves nothing behind when its page does not open, however often it tries", async () => {
    const { bridge, calls } = fakeBridge();
    setBrowserBridgeForTests(bridge);
    for (let i = 0; i < 14; i += 1) {
      const result = await answer(
        { callId: i, threadId: "t1", op: { op: "open", url: "localhost:3000" } },
        "box",
      );
      expect(result).toMatchObject({ result: "err", code: "unreachable" });
    }
    expect(getTabs().tabs).toEqual([]);
    expect(calls.close).toHaveLength(14);
    // The app's room is all still there.
    expect(await open("t1")).toEqual(expect.any(String));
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
      expect(await answer({ callId: 1, threadId: "t1", op }, "box")).toMatchObject({
        result: "err",
        code: "person_has_control",
      });
    }
    expect(calls.call.some((call) => call.method === "click" || call.method === "type")).toBe(
      false,
    );
    expect(
      await answer({ callId: 2, threadId: "t1", op: { op: "snapshot", tab } }, "box"),
    ).toMatchObject({ result: "ok" });
  });

  it("says an element is stale rather than clicking something else", async () => {
    const { bridge } = fakeBridge({
      page: (method) => (method === "click" ? { error: "stale" } : { ok: true }),
    });
    setBrowserBridgeForTests(bridge);
    const tab = await open("t1");
    expect(
      await answer({ callId: 2, threadId: "t1", op: { op: "click", tab, element: "e9" } }, "box"),
    ).toMatchObject({ result: "err", code: "stale_element" });
  });
});
