// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BrowserAgentSettings, BrowserCallResult, ClientRequest } from "@/gen";
import type { BrowserCall, ReinClient } from "@/lib/client/client";
import type { ConnectionSnapshot } from "@/lib/client/types";

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ isMock: false, sameComputer: true }),
  clientFor: () => ({ isMock: false, sameComputer: true }),
  frontMachine: () => "box",
  sliceFor: () => ({ threads: {} }),
  getState: () => ({ threads: {}, ui: { route: { kind: "inbox" } } }),
  appendToComposer: vi.fn(),
  setPanelTab: vi.fn(),
  onClientChange: () => () => undefined,
}));
vi.mock("@/features/servers/serversStore", () => ({
  latestServers: () => null,
  holdServers: () => () => undefined,
  serversStatus: () => ({ status: "loading", view: null, error: null }),
}));
vi.mock("@/features/servers/openServer", () => ({
  planFor: () => ({ kind: "local" }),
  serverPreview: vi.fn(),
  showForwardedPage: () => () => undefined,
}));

import { hostForTests } from "./agentHost";
import type { BrowserBridge } from "./bridge";
import { closeTab, setBrowserBridgeForTests } from "./controller";
import { getTabs, resetTabs } from "./tabs";

type Browser = Extract<ClientRequest, { type: "browser" }>["request"];

/** A connection to a computer whose agent browser setting is `on`. */
function fakeClient(on: { value: boolean }) {
  const sent: Browser[] = [];
  const replies: { callId: number; result: BrowserCallResult }[] = [];
  const ready = new Set<() => void>();
  const status = new Set<(snapshot: ConnectionSnapshot) => void>();
  const changed = new Set<(settings: BrowserAgentSettings) => void>();
  const calls = new Set<(call: BrowserCall) => void>();
  /** Answers to `host` held until the test lets them go. */
  const hostAnswers: (() => void)[] = [];
  let holdHost = false;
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
    onStatus: (listener: (snapshot: ConnectionSnapshot) => void) => {
      status.add(listener);
      return () => status.delete(listener);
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
    status: (value: ConnectionSnapshot["status"]) => {
      for (const listener of [...status]) listener({ status: value } as ConnectionSnapshot);
    },
    changed: (settings: BrowserAgentSettings) => {
      for (const listener of [...changed]) listener(settings);
    },
    listening: () => calls.size,
  };
}

function nativeBridge() {
  const opened: string[] = [];
  const bridge: BrowserBridge = {
    kind: "native",
    capabilities: async () => ({ supported: true, screenshots: true, private_tabs: true }),
    open: async (tab) => {
      opened.push(tab);
    },
    policy: async () => undefined,
    layout: async () => undefined,
    navigate: async () => undefined,
    go: async () => undefined,
    reload: async () => undefined,
    focus: async () => undefined,
    call: async () => ({ ok: true }),
    screenshot: async () => new Blob([]),
    close: async () => undefined,
    closeAll: async () => undefined,
    listen: () => () => undefined,
  };
  return { bridge, opened };
}

const settle = async () => {
  for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setTimeout(resolve, 0));
};

const OPEN: BrowserCall = { callId: 7, threadId: "t1", op: { op: "open", url: "example.com" } };

let stop: (() => void) | null = null;

beforeEach(() => {
  resetTabs();
});

afterEach(() => {
  stop?.();
  stop = null;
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

  it("stops acting when the connection drops, until the next hello is accepted", async () => {
    const { bridge, opened } = nativeBridge();
    setBrowserBridgeForTests(bridge);
    const computer = fakeClient({ value: true });
    stop = hostForTests(computer.client, "box");
    await settle();
    computer.status("offline");
    computer.call(OPEN);
    await settle();
    expect(opened).toEqual([]);
    computer.ready();
    await settle();
    computer.call({ ...OPEN, callId: 10 });
    await settle();
    expect(opened).toHaveLength(1);
  });

  it("hears nothing from a computer that is no longer in front", async () => {
    const { bridge, opened } = nativeBridge();
    setBrowserBridgeForTests(bridge);
    const computer = fakeClient({ value: true });
    stop = hostForTests(computer.client, "box");
    await settle();
    // Another computer came to the front.
    stop();
    stop = null;
    expect(computer.listening()).toBe(0);
    expect(computer.sent.at(-1)).toEqual({ type: "host", enabled: false });
    computer.call(OPEN);
    await settle();
    expect(opened).toEqual([]);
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
