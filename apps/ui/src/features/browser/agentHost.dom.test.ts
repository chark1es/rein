// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BrowserAgentSettings, BrowserCallResult, ClientRequest, ProtoError } from "@/gen";
import type { BrowserCall, ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import { BrowserDaemon } from "@/test/browserDaemon";

/** The computer in front (its client) and who hears when another comes forward. */
const app = vi.hoisted(() => ({
  client: null as unknown,
  listeners: new Set<() => void>(),
}));
/** Server-list lookups waiting for an answer, which each test gives when it chooses. */
const lookups = vi.hoisted(() => ({ held: [] as ((view: unknown) => void)[] }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => app.client ?? { isMock: false, sameComputer: true },
  clientFor: () => ({ isMock: false, sameComputer: true }),
  frontMachine: () => "box",
  sliceFor: () => ({ threads: {} }),
  getState: () => ({ threads: {}, ui: { route: { kind: "inbox" } } }),
  appendToComposer: vi.fn(),
  setPanelTab: vi.fn(),
  onClientChange: (listener: () => void) => {
    app.listeners.add(listener);
    return () => app.listeners.delete(listener);
  },
}));
vi.mock("@/features/servers/serversStore", () => ({
  latestServers: () => null,
  holdServers: (_client: unknown, _thread: string, listener: (view: unknown) => void) => {
    lookups.held.push(listener);
    return () => undefined;
  },
  serversStatus: () => ({ status: "loading", view: null, error: null }),
}));
vi.mock("@/features/servers/openServer", () => ({
  planFor: () => ({ kind: "local" }),
  serverPreview: vi.fn(),
  showForwardedPage: () => () => undefined,
}));

import { hostForTests, startAgentHost, stopAgentHostForTests } from "./agentHost";
import type { BrowserBridge, TabEvent } from "./bridge";
import {
  closeTab,
  goBack,
  goForward,
  navigateTab,
  openTab,
  releaseControl,
  reloadTab,
  setBrowserBridgeForTests,
  takeControl,
} from "./controller";
import { getTabs, resetTabs } from "./tabs";

type Browser = Extract<ClientRequest, { type: "browser" }>["request"];

/** A connection to a computer whose agent browser setting is `on`. */
function fakeClient(on: { value: boolean }) {
  const sent: Browser[] = [];
  const replies: { callId: number; result: BrowserCallResult }[] = [];
  const ready = new Set<() => void>();
  const sessionEnd = new Set<() => void>();
  const changed = new Set<(settings: BrowserAgentSettings) => void>();
  const calls = new Set<(call: BrowserCall) => void>();
  /** Answers to `host` held until the test lets them go. */
  const hostAnswers: (() => void)[] = [];
  let holdHost = false;
  /** Calls whose reply comes after the computer stopped waiting. */
  const late = new Set<number>();
  const client = {
    browserAgent: true,
    request: async (body: ClientRequest) => {
      if (body.type !== "browser") throw new Error("not a browser request");
      const request = body.request;
      sent.push(request);
      if (request.type === "get_settings") {
        return { type: "browser_settings", settings: { agent_access: on.value }, editable: true };
      }
      if (request.type === "reply") {
        replies.push({ callId: Number(request.call_id), result: request.result });
        if (late.has(Number(request.call_id))) {
          throw new ReinRequestError({
            code: "not_found",
            message: "no agent call is waiting for this reply",
            hint: "",
            retryable: false,
          } as ProtoError);
        }
      }
      if (request.type === "host" && request.enabled && holdHost) {
        await new Promise<void>((resolve) => hostAnswers.push(resolve));
      }
      return { type: "ack" };
    },
    onReady: (listener: () => void) => {
      ready.add(listener);
      return () => ready.delete(listener);
    },
    onSessionEnd: (listener: () => void) => {
      sessionEnd.add(listener);
      return () => sessionEnd.delete(listener);
    },
    onBrowserAgentChanged: (listener: (settings: BrowserAgentSettings) => void) => {
      changed.add(listener);
      return () => changed.delete(listener);
    },
    onBrowserCall: (listener: (call: BrowserCall) => void) => {
      calls.add(listener);
      return () => calls.delete(listener);
    },
  };
  return {
    client: client as unknown as ReinClient,
    sent,
    replies,
    answerLate: (callId: number) => late.add(callId),
    holdHostAnswers: () => {
      holdHost = true;
    },
    releaseHost: () => {
      for (const done of hostAnswers.splice(0)) done();
    },
    call: (call: BrowserCall) => {
      for (const listener of [...calls]) listener(call);
    },
    ready: () => {
      for (const listener of [...ready]) listener();
    },
    changed: (settings: BrowserAgentSettings) => {
      for (const listener of [...changed]) listener(settings);
    },
    listening: () => calls.size,
  };
}

function nativeBridge({ loads = false }: { loads?: boolean } = {}) {
  const opened: string[] = [];
  const closed: string[] = [];
  /** Every address the shell was told to go to, after the first. */
  const navigated: string[] = [];
  const listeners = new Set<(event: TabEvent) => void>();
  /** Each tab's history in the shell: its pages and the one it shows. */
  const histories = new Map<string, { pages: string[]; at: number }>();
  /** The shell commits and finishes the page at `url`, as a real one reports it. */
  const arrive = (tab: string, url: string) => {
    queueMicrotask(() => {
      for (const listener of listeners) listener({ kind: "loading", tab, url });
      for (const listener of listeners) listener({ kind: "loaded", tab, url });
    });
  };
  const bridge: BrowserBridge = {
    kind: "native",
    capabilities: async () => ({ supported: true, screenshots: true, private_tabs: true }),
    open: async (tab, url) => {
      opened.push(tab);
      histories.set(tab, { pages: [url], at: 0 });
      // A shell whose pages load (else each open stays settling).
      if (loads) {
        queueMicrotask(() => {
          for (const listener of listeners) listener({ kind: "loaded", tab, url });
        });
      }
    },
    policy: async () => undefined,
    layout: async () => undefined,
    navigate: async (tab, url) => {
      navigated.push(url);
      const history = histories.get(tab);
      if (history) {
        history.pages = [...history.pages.slice(0, history.at + 1), url];
        history.at = history.pages.length - 1;
      }
      if (loads) {
        queueMicrotask(() => {
          for (const listener of listeners) listener({ kind: "loaded", tab, url });
        });
      }
    },
    go: async (tab, delta) => {
      const history = histories.get(tab);
      const page = history?.pages[history.at + delta];
      if (!history || page === undefined) return;
      history.at += delta;
      if (loads) arrive(tab, page);
    },
    reload: async (tab) => {
      const history = histories.get(tab);
      const page = history?.pages[history.at];
      if (loads && page !== undefined) arrive(tab, page);
    },
    focus: async () => undefined,
    call: async () => ({ ok: true }),
    evaluate: async () => null,
    dialog: async () => undefined,
    appearance: async () => undefined,
    screenshot: async () => new Blob([]),
    find: async () => null,
    keys: async () => undefined,
    showDownload: async () => undefined,
    close: async (tab) => {
      closed.push(tab);
    },
    closeAll: async () => undefined,
    listen: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
  return { bridge, opened, closed, navigated };
}

const settle = async () => {
  for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setTimeout(resolve, 0));
};

const OPEN: BrowserCall = { callId: 7, threadId: "t1", op: { op: "open", url: "example.com" } };

let stop: (() => void) | null = null;

beforeEach(() => {
  resetTabs();
  lookups.held = [];
});

afterEach(() => {
  stop?.();
  stop = null;
  stopAgentHostForTests();
  app.client = null;
  app.listeners.clear();
  setBrowserBridgeForTests(undefined);
});

describe("hosting agents' tabs", () => {
  it("refuses a call that comes before the computer accepted the offer", async () => {
    const { bridge, opened } = nativeBridge();
    setBrowserBridgeForTests(bridge);
    const computer = fakeClient({ value: true });
    computer.holdHostAnswers();
    stop = hostForTests(computer.client, "box");
    await settle();
    // Offered, not yet accepted: an unsolicited call touches nothing.
    computer.call(OPEN);
    await settle();
    expect(opened).toEqual([]);
    expect(computer.replies).toEqual([
      { callId: 7, result: expect.objectContaining({ result: "err", code: "failed" }) },
    ]);
    // Accepted: calls are acted on.
    computer.releaseHost();
    await settle();
    computer.call({ ...OPEN, callId: 8 });
    await settle();
    expect(opened).toHaveLength(1);
  });

  it("offers all it can do, and answers an op it does not know instead of staying silent", async () => {
    const { bridge } = nativeBridge({ loads: true });
    setBrowserBridgeForTests(bridge);
    const computer = fakeClient({ value: true });
    stop = hostForTests(computer.client, "box");
    await settle();
    expect(computer.sent).toContainEqual({
      type: "host",
      enabled: true,
      version: 3,
      page_actions: true,
    });
    computer.call(OPEN);
    await settle();
    const tab = getTabs().tabs[0]?.id;
    // From a newer computer.
    const op = { op: "teleport", tab } as unknown as BrowserCall["op"];
    computer.call({ callId: 3, threadId: "t1", op });
    await settle();
    expect(computer.replies.at(-1)).toEqual({
      callId: 3,
      result: expect.objectContaining({ result: "err", code: "failed" }),
    });
  });

  it("never hosts while the setting is off", async () => {
    const { bridge, opened } = nativeBridge();
    setBrowserBridgeForTests(bridge);
    const computer = fakeClient({ value: false });
    stop = hostForTests(computer.client, "box");
    await settle();
    expect(computer.sent.some((request) => request.type === "host")).toBe(false);
    computer.call(OPEN);
    await settle();
    expect(opened).toEqual([]);
    expect(computer.replies[0]?.result).toMatchObject({ result: "err" });
  });

  it("stops acting once the setting turns off on any device, and offers again when it turns on", async () => {
    const { bridge, opened } = nativeBridge();
    setBrowserBridgeForTests(bridge);
    const setting = { value: true };
    const computer = fakeClient(setting);
    stop = hostForTests(computer.client, "box");
    await settle();
    setting.value = false;
    computer.changed({ agent_access: false });
    computer.call(OPEN);
    await settle();
    expect(opened).toEqual([]);
    // Turned on from the phone: the open desktop offers again without a reconnect.
    const offers = computer.sent.filter((request) => request.type === "host").length;
    setting.value = true;
    computer.changed({ agent_access: true });
    await settle();
    expect(computer.sent.filter((request) => request.type === "host")).toHaveLength(offers + 1);
    computer.call({ ...OPEN, callId: 9 });
    await settle();
    expect(opened).toHaveLength(1);
  });

  it("hears nothing from a computer that is no longer in front", async () => {
    const { bridge, opened } = nativeBridge();
    setBrowserBridgeForTests(bridge);
    const first = fakeClient({ value: true });
    const second = fakeClient({ value: true });
    app.client = first.client;
    // As the Browser tab starts it: the app hosts for the computer in front.
    startAgentHost();
    await settle();
    expect(first.sent.some((request) => request.type === "host" && request.enabled)).toBe(true);
    // Another computer came to the front.
    app.client = second.client;
    for (const listener of [...app.listeners]) listener();
    await settle();
    expect(first.listening()).toBe(0);
    expect(first.sent.at(-1)).toEqual({ type: "host", enabled: false });
    first.call(OPEN);
    await settle();
    expect(opened).toEqual([]);
    // The one now in front is offered the tabs, and its calls are answered.
    expect(second.sent.some((request) => request.type === "host" && request.enabled)).toBe(true);
    second.call(OPEN);
    await settle();
    expect(opened).toHaveLength(1);
  });

  it("closes an agent's tab whose page is still opening when the session ends", async () => {
    const { bridge, opened, closed } = nativeBridge();
    setBrowserBridgeForTests(bridge);
    const computer = fakeClient({ value: true });
    stop = hostForTests(computer.client, "box");
    await settle();
    computer.call(OPEN);
    await settle();
    expect(getTabs().tabs).toHaveLength(1);
    // The setting is turned off on another device before the page loaded.
    computer.changed({ agent_access: false });
    await settle();
    expect(getTabs().tabs).toEqual([]);
    expect(opened).toHaveLength(1);
    expect(closed).toContain(opened[0]);
    expect(computer.replies.at(-1)?.result).toMatchObject({ result: "err", code: "no_tab" });
  });

  it("closes a tab whose open the computer stopped waiting for", async () => {
    const { bridge, opened, closed } = nativeBridge({ loads: true });
    setBrowserBridgeForTests(bridge);
    const computer = fakeClient({ value: true });
    stop = hostForTests(computer.client, "box");
    await settle();
    computer.answerLate(OPEN.callId);
    computer.call(OPEN);
    await vi.waitFor(() => expect(computer.replies.at(-1)?.result).toMatchObject({ result: "ok" }));
    await settle();
    // The agent never got its id: no tab, no native page, no forward stays.
    expect(opened).toHaveLength(1);
    expect(closed).toContain(opened[0]);
    expect(getTabs().tabs).toEqual([]);
    // A reply that arrives in time keeps its tab.
    computer.call({ ...OPEN, callId: 9 });
    await vi.waitFor(() => expect(getTabs().tabs).toHaveLength(1));
    await settle();
    expect(getTabs().tabs).toHaveLength(1);
  });

  it("tells the computer when the person closes an agent's tab", async () => {
    const { bridge } = nativeBridge();
    setBrowserBridgeForTests(bridge);
    const computer = fakeClient({ value: true });
    stop = hostForTests(computer.client, "box");
    await settle();
    computer.call(OPEN);
    // The page "loads": the fake shell reports nothing, so the open waits;
    // mark it loaded the way the shell would.
    await settle();
    const tab = getTabs().tabs[0];
    if (!tab) throw new Error("no tab");
    const { patchTab, setTabs } = await import("./tabs");
    setTabs((state) => patchTab(state, tab.id, { loading: false, live: true }));
    await settle();
    expect(computer.replies.at(-1)?.result).toMatchObject({ result: "ok", tab: tab.id });
    closeTab(tab.id);
    await settle();
    expect(computer.sent.at(-1)).toEqual({ type: "tab_closed", tab: tab.id });
  });
});

describe("hosting over a real connection", () => {
  const OPEN_OP = { op: "open", url: "example.com" } as const;
  let client: ReinClient | null = null;

  afterEach(() => {
    client?.stop();
    client = null;
  });

  /** A real client of `daemon`, hosting once the computer accepted. */
  const hosting = async (daemon: BrowserDaemon) => {
    client = daemon.client();
    const statuses: string[] = [];
    client.onStatus((snapshot) => statuses.push(snapshot.status));
    client.start();
    stop = hostForTests(client, "box");
    await vi.waitFor(() => expect(daemon.host()).toBeDefined());
    return statuses;
  };

  /** The socket drops; the client reconnects by itself and offers again. */
  const dropAndRehost = async (daemon: BrowserDaemon) => {
    const before = daemon.live();
    before?.drop();
    await vi.waitFor(() => {
      const host = daemon.host();
      expect(host && host !== before && !host.closed).toBe(true);
    });
  };

  it("stops acting when the socket drops, until the next connection's offer is accepted", async () => {
    const { bridge, opened } = nativeBridge({ loads: true });
    setBrowserBridgeForTests(bridge);
    const daemon = new BrowserDaemon({ agentAccess: true });
    await hosting(daemon);
    const before = daemon.live();
    // The next connection's offer waits for the computer's answer.
    daemon.holdHosts = true;
    before?.drop();
    await vi.waitFor(() => {
      const socket = daemon.live();
      expect(socket && socket !== before).toBe(true);
      expect(
        daemon.sent.some((sent) => sent.socket === socket && sent.request.type === "host"),
      ).toBe(true);
    });
    // A call on the new connection before the computer took this app as its
    // host again touches nothing.
    daemon.live()?.frame({ kind: "browser_call", call_id: 99, thread_id: "t1", op: OPEN_OP });
    await vi.waitFor(() => expect(daemon.replies.at(-1)?.callId).toBe(99));
    expect(daemon.replies.at(-1)?.result).toMatchObject({ result: "err", code: "failed" });
    expect(opened).toEqual([]);
    // Accepted: calls are acted on again.
    daemon.releaseHosts();
    await vi.waitFor(() => expect(daemon.host()).toBeDefined());
    const callId = daemon.call("t1", OPEN_OP);
    await vi.waitFor(() => expect(daemon.replies.at(-1)?.callId).toBe(callId));
    expect(daemon.replies.at(-1)?.result).toMatchObject({ result: "ok" });
    expect(opened).toHaveLength(1);
  });

  it("closes a session's agent tabs when its socket drops, so automatic reconnects never fill the app", async () => {
    const { bridge, opened, closed } = nativeBridge({ loads: true });
    setBrowserBridgeForTests(bridge);
    const daemon = new BrowserDaemon({ agentAccess: true });
    // The person's own tab stays through every reconnect.
    const mine = openTab("t1", "example.com", { machine: "box" });
    if (!mine.ok) throw new Error("open");
    const statuses = await hosting(daemon);
    for (let i = 0; i < 12; i += 1) {
      const callId = daemon.call("t1", OPEN_OP);
      await vi.waitFor(() => expect(daemon.replies.at(-1)?.callId).toBe(callId));
      expect(daemon.replies.at(-1)?.result).toMatchObject({ result: "ok" });
      await dropAndRehost(daemon);
    }
    // The real client never reads `offline` on such a drop: it goes
    // `degraded`, then `online`, and ends the session in between.
    expect(statuses).not.toContain("offline");
    expect(statuses).toContain("degraded");
    expect(getTabs().tabs.map((tab) => tab.id)).toEqual([mine.tabId]);
    for (const tab of opened.filter((tab) => tab !== mine.tabId)) expect(closed).toContain(tab);
  });

  it("keeps the agent's tabs while a degraded path keeps the session", async () => {
    const { bridge } = nativeBridge({ loads: true });
    setBrowserBridgeForTests(bridge);
    const daemon = new BrowserDaemon({ agentAccess: true });
    const statuses = await hosting(daemon);
    const callId = daemon.call("t1", OPEN_OP);
    await vi.waitFor(() => expect(daemon.replies.at(-1)?.callId).toBe(callId));
    const tab = (daemon.replies.at(-1)?.result as { tab?: string } | undefined)?.tab;
    // Every path is down for a moment; the encrypted session stays.
    daemon.live()?.status("degraded");
    daemon.live()?.status("online");
    await settle();
    expect(statuses).toContain("degraded");
    expect(getTabs().tabs.map((open) => open.id)).toEqual([tab]);
    // The computer still holds this host and its tab: the agent goes on using it.
    const snapshot = daemon.call("t1", { op: "snapshot", tab: tab ?? "" });
    await vi.waitFor(() => expect(daemon.replies.at(-1)?.callId).toBe(snapshot));
    expect(daemon.replies.at(-1)?.result).toMatchObject({ result: "ok", tab });
  });

  /** The agent's tab, opened and loaded through `daemon`. */
  const agentsTab = async (daemon: BrowserDaemon) => {
    const callId = daemon.call("t1", OPEN_OP);
    await vi.waitFor(() => expect(daemon.replies.at(-1)?.callId).toBe(callId));
    const tab = (daemon.replies.at(-1)?.result as { tab?: string } | undefined)?.tab;
    if (!tab) throw new Error("no tab");
    return tab;
  };
  const replyTo = (daemon: BrowserDaemon, callId: number | null) =>
    daemon.replies.find((reply) => reply.callId === callId)?.result;
  /** The thread's server list answers at last, naming the dev server on 5173. */
  const answerLookups = () => {
    for (const answer of lookups.held.splice(0)) {
      answer({ servers: [{ port: 5173, url: "http://localhost:5173/" }] });
    }
  };

  it("answers a navigate replaced during its lookup as superseded, and only the later one with its page", async () => {
    const { bridge, navigated } = nativeBridge({ loads: true });
    setBrowserBridgeForTests(bridge);
    const daemon = new BrowserDaemon({ agentAccess: true });
    await hosting(daemon);
    const tab = await agentsTab(daemon);
    // The dev server's address waits on the thread's server list ...
    const first = daemon.call("t1", { op: "navigate", tab, url: "localhost:5173" });
    await vi.waitFor(() => expect(lookups.held.length).toBeGreaterThan(0));
    // ... and the agent asks for another page meanwhile.
    const second = daemon.call("t1", { op: "navigate", tab, url: "example.org" });
    await vi.waitFor(() => {
      expect(replyTo(daemon, first)).toBeDefined();
      expect(replyTo(daemon, second)).toBeDefined();
    });
    expect(replyTo(daemon, first)).toMatchObject({
      result: "err",
      code: "failed",
      message: expect.stringMatching(/^superseded:/),
    });
    expect(replyTo(daemon, second)).toMatchObject({
      result: "ok",
      tab,
      url: expect.stringContaining("example.org"),
    });
    // The lookup's late answer sends the tab nowhere.
    answerLookups();
    await settle();
    expect(navigated.filter((url) => url.includes("5173"))).toEqual([]);
    expect(getTabs().tabs.find((open) => open.id === tab)?.url).toContain("example.org");
  });

  it("answers an agent's pending navigate as superseded when the person takes control and goes elsewhere", async () => {
    const { bridge } = nativeBridge({ loads: true });
    setBrowserBridgeForTests(bridge);
    const daemon = new BrowserDaemon({ agentAccess: true });
    await hosting(daemon);
    const tab = await agentsTab(daemon);
    const pending = daemon.call("t1", { op: "navigate", tab, url: "localhost:5173" });
    await vi.waitFor(() => expect(lookups.held.length).toBeGreaterThan(0));
    await takeControl(tab);
    expect(navigateTab(tab, "example.org")).toBe(true);
    await vi.waitFor(() => expect(replyTo(daemon, pending)).toBeDefined());
    expect(replyTo(daemon, pending)).toMatchObject({
      result: "err",
      code: "failed",
      message: expect.stringMatching(/^superseded:/),
    });
    answerLookups();
    await settle();
    expect(getTabs().tabs.find((open) => open.id === tab)?.url).toContain("example.org");
  });
  /**
   * The agent's navigate to the dev server waits on the thread's server list
   * while the person takes control and moves the tab with `move`. The agent
   * hears it was superseded; the list's late answer sends the shell nowhere,
   * and the tab stays on the page the person moved to.
   */
  const personMovesDuringLookup = async (
    prepare: (tab: string, daemon: BrowserDaemon) => Promise<void>,
    move: (tab: string) => Promise<void>,
    expected: string,
  ) => {
    const { bridge, navigated } = nativeBridge({ loads: true });
    setBrowserBridgeForTests(bridge);
    const daemon = new BrowserDaemon({ agentAccess: true });
    await hosting(daemon);
    const tab = await agentsTab(daemon);
    await prepare(tab, daemon);
    const pending = daemon.call("t1", { op: "navigate", tab, url: "localhost:5173" });
    await vi.waitFor(() => expect(lookups.held.length).toBeGreaterThan(0));
    await takeControl(tab);
    await move(tab);
    await vi.waitFor(() => expect(replyTo(daemon, pending)).toBeDefined());
    expect(replyTo(daemon, pending)).toMatchObject({
      result: "err",
      code: "failed",
      message: expect.stringMatching(/^superseded:/),
    });
    await settle();
    answerLookups();
    await settle();
    expect(navigated.filter((url) => url.includes("5173"))).toEqual([]);
    const now = getTabs().tabs.find((open) => open.id === tab);
    expect(now?.url).toContain(expected);
    expect(now?.loading).toBe(false);
  };
  /** The agent's own navigate, loaded. */
  const agentGoes = async (daemon: BrowserDaemon, tab: string, url: string) => {
    const callId = daemon.call("t1", { op: "navigate", tab, url });
    await vi.waitFor(() => expect(replyTo(daemon, callId)).toMatchObject({ result: "ok" }));
  };

  it("keeps the page the person went Back to when the agent's lookup answers late", async () => {
    await personMovesDuringLookup(
      (tab, daemon) => agentGoes(daemon, tab, "example.org"),
      (tab) => goBack(tab),
      "example.com",
    );
  });

  it("keeps the page the person went Forward to when the agent's lookup answers late", async () => {
    await personMovesDuringLookup(
      async (tab, daemon) => {
        await agentGoes(daemon, tab, "example.org");
        await takeControl(tab);
        await goBack(tab);
        await vi.waitFor(() =>
          expect(getTabs().tabs.find((open) => open.id === tab)?.url).toContain("example.com"),
        );
        // Given back, so the agent may navigate again.
        await releaseControl(tab);
      },
      (tab) => goForward(tab),
      "example.org",
    );
  });

  it("keeps the page the person reloaded when the agent's lookup answers late", async () => {
    await personMovesDuringLookup(
      async () => undefined,
      (tab) => reloadTab(tab),
      "example.com",
    );
  });
});
