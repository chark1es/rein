// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";
import { isDemoConnectUrl } from "./demoMode";

/** What a page's storage is reached by, as the browser gives it to a new one. */
const AREAS = ["localStorage", "sessionStorage", "indexedDB", "BroadcastChannel"] as const;
let given: Array<[string, PropertyDescriptor | undefined]>;
let idb: FakeIndexedDb;
let restarts = 0;

function newPage(): void {
  for (const [name, descriptor] of given) {
    if (descriptor) Object.defineProperty(window, name, descriptor);
    else Reflect.deleteProperty(window, name);
  }
  Reflect.deleteProperty(window, Symbol.for("rein.storageNamespace"));
}

/** The app starts: a new page, over what this device has stored. */
async function start() {
  newPage();
  vi.resetModules();
  const demo = await import("./demoMode");
  vi.spyOn(demo.demoNavigation, "restart").mockImplementation(() => {
    restarts += 1;
  });
  demo.settleDemoStorage();
  return demo;
}

beforeEach(() => {
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
  given = AREAS.map((name) => [name, Object.getOwnPropertyDescriptor(window, name)]);
  restarts = 0;
  localStorage.clear();
  sessionStorage.clear();
});

afterEach(() => {
  newPage();
  localStorage.clear();
  sessionStorage.clear();
  vi.unstubAllGlobals();
});

describe("the demo relay URL", () => {
  it.each([
    "demo.example.com",
    "https://demo.example.com",
    "https://demo.example.com/",
    "https://demo.example.com///",
    "demo.example.com/",
    "http://demo.example.com",
    "DEMO.EXAMPLE.COM",
    "HTTPS://Demo.Example.Com/",
    "  https://demo.example.com  ",
  ])("starts the demo for %j", (url) => {
    expect(isDemoConnectUrl(url)).toBe(true);
  });

  it.each([
    "https://rein.spwnd.dev",
    "rein.spwnd.dev",
    "demo.example.org",
    "https://demo.example.org",
    "example.com",
    "https://example.com",
    "notdemo.example.com",
    "https://demo.example.com.attacker.dev",
    "https://demo.example.com/v1",
    "https://demo.example.com:8443",
    "wss://demo.example.com",
    "",
    "   ",
    null,
    undefined,
  ])("leaves %j a real relay", (url) => {
    expect(isDemoConnectUrl(url)).toBe(false);
  });
});

/** Opens a database, as a feature that keeps something does. */
function database(name: string): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const opening = indexedDB.open(name, 1);
    opening.onsuccess = () => resolve(opening.result);
    opening.onerror = () => reject(opening.error);
  });
}

describe("entering and leaving demo mode", () => {
  it("runs from the next start, and leaves the real session as it was", async () => {
    localStorage.setItem("rein.theme", "dark");
    localStorage.setItem("rein.remote.active", '{"machineId":"real"}');
    const before = await start();
    expect(before.enterDemoMode("https://relay.example.net")).toBe(true);
    expect(restarts).toBe(1);
    // The switch takes effect on the next start, not in the page that made it.
    expect(before.isDemoMode()).toBe(false);

    const demo = await start();
    expect(demo.isDemoMode()).toBe(true);
    // The other tab is still the real session, whatever the record says now.
    expect(before.isDemoMode()).toBe(false);
    localStorage.setItem("rein.theme", "light");
    localStorage.removeItem("rein.remote.active");
    localStorage.setItem("rein.drafts.thr_a", "demo draft");
    demo.exitDemoMode();
    expect(restarts).toBe(2);

    const after = await start();
    expect(after.isDemoMode()).toBe(false);
    expect({ ...localStorage }).toEqual({
      "rein.theme": "dark",
      "rein.remote.active": '{"machineId":"real"}',
    });
    // The relay URL typed before the demo comes back once.
    expect(after.takeDemoReturnUrl()).toBe("https://relay.example.net");
    expect(after.takeDemoReturnUrl()).toBeNull();
  });

  it("shows nothing kept of the real computers, and sends none of its replies", async () => {
    const before = await start();
    const refusal = { computer: "machine:m_1", since: 1, name: "studio", host: "h", left: true };
    localStorage.setItem("rein.refused.computers", JSON.stringify({ "machine:m_1": refusal }));
    localStorage.setItem(
      "rein.heldReplies.v1.h.t_1.c_1",
      JSON.stringify({
        clientMessageId: "c_1",
        text: "for studio",
        attachments: [],
        at: "2026-01-01T00:00:00.000Z",
        since: Date.now(),
        daemonMachineId: null,
        maybeSent: false,
        maybeSentUnkeyed: false,
        status: "waiting",
      }),
    );
    (await database("rein-kept-work")).close();
    before.enterDemoMode(null);

    const demo = await start();
    expect(demo.isDemoMode()).toBe(true);
    const { refusalOf } = await import("@/lib/store/refusals");
    const { readAllHeldReplies } = await import("@/lib/store/heldReplies");
    expect(refusalOf("machine:m_1")).toBeNull();
    expect(readAllHeldReplies()).toEqual([]);
    expect(await indexedDB.databases()).toEqual([]);
    // What the demo keeps goes to a database of its own, which goes with it.
    (await database("rein-kept-work")).close();
    expect(idb.databases.size).toBe(2);
    demo.exitDemoMode();

    await start();
    expect(localStorage.getItem("rein.heldReplies.v1.h.t_1.c_1")).toContain("for studio");
    await vi.waitFor(() => expect([...idb.databases.keys()]).toEqual(["rein-kept-work"]));
  });

  it("puts the real session back that an older build's demo wrote over", async () => {
    localStorage.setItem("rein.theme", "light");
    localStorage.setItem("rein.drafts.thr_a", "demo draft");
    const snapshot = { "rein.theme": "dark" };
    localStorage.setItem(
      "rein.demo",
      JSON.stringify({ phase: "active", previousConnectUrl: null, snapshot }),
    );
    // The app was updated while the demo ran: it goes on, beside the real session.
    const demo = await start();
    expect(demo.isDemoMode()).toBe(true);
    expect(localStorage.length).toBe(0);
    demo.exitDemoMode();
    await start();
    expect({ ...localStorage }).toEqual({ "rein.theme": "dark" });
  });

  it.each([
    ["crashes", new Error("the app was closed")],
    ["is refused by storage", new DOMException("full", "QuotaExceededError")],
  ])("starts over, with nothing lost, when putting it back %s", async (_how, failure) => {
    localStorage.setItem("rein.theme", "light");
    const snapshot = { "rein.theme": "dark", "rein.token": "real", "rein.locale": "es" };
    localStorage.setItem(
      "rein.demo",
      JSON.stringify({ phase: "exiting", previousConnectUrl: null, snapshot }),
    );
    const setItem = Storage.prototype.setItem;
    const refused = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      key,
      value,
    ) {
      if (key === "rein.token") throw failure;
      setItem.call(this, key, value);
    });
    // Only part of the real session is there, so it does not run on that.
    expect((await start()).isDemoMode()).toBe(true);
    refused.mockRestore();
    expect((await start()).isDemoMode()).toBe(false);
    expect({ ...localStorage }).toEqual(snapshot);
  });

  it("does not remember the demo URL as the relay to return to", async () => {
    const before = await start();
    before.enterDemoMode(before.DEMO_CONNECT_URL);
    (await start()).exitDemoMode();
    expect((await start()).takeDemoReturnUrl()).toBeNull();
  });

  it("forgets a switch that never started", async () => {
    const before = await start();
    before.enterDemoMode(null);
    before.exitDemoMode();
    expect((await start()).isDemoMode()).toBe(false);
    expect(localStorage.getItem("rein.demo")).toBeNull();
  });

  it("does nothing on a start with no switch pending", async () => {
    localStorage.setItem("rein.theme", "dark");
    expect((await start()).isDemoMode()).toBe(false);
    expect({ ...localStorage }).toEqual({ "rein.theme": "dark" });
  });

  it("ignores a damaged record", async () => {
    localStorage.setItem("rein.demo", "{not json");
    expect((await start()).isDemoMode()).toBe(false);
    localStorage.setItem("rein.demo", '{"phase":"sideways"}');
    expect((await start()).isDemoMode()).toBe(false);
  });
});
