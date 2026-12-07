// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * The hosted web app (ADR-098) never runs the demo in its own document: the
 * switch sends the page to the relay's sandboxed `/demo/` and writes nothing,
 * and a demo record an earlier build left behind is removed, never run, and
 * never restored over what the app saved since.
 */

const DEMO_KEY = "rein.demo";

function stubLocation(href: string) {
  const url = new URL(href);
  const replace = vi.fn();
  vi.spyOn(window, "location", "get").mockReturnValue({
    ...window.location,
    href: url.href,
    origin: url.origin,
    protocol: url.protocol,
    pathname: url.pathname,
    search: url.search,
    hash: url.hash,
    replace,
  } as unknown as Location);
  return replace;
}

async function loadDemo(base = "/app/") {
  vi.resetModules();
  vi.stubEnv("BASE_URL", base);
  return import("./demoMode");
}

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
});

afterEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("the demo switch in the hosted web app", () => {
  it("sends the page to the sandboxed /demo/ and writes nothing", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    const replace = stubLocation("https://relay.example/app/?connect=demo.example.com");
    const demo = await loadDemo();
    localStorage.setItem("rein.theme", "dark");

    expect(demo.enterDemoMode("https://relay.example")).toBe(true);
    expect(replace).toHaveBeenCalledWith("https://relay.example/demo/");
    expect(localStorage.getItem(DEMO_KEY)).toBeNull();
    expect(Object.keys(localStorage)).toEqual(["rein.theme"]);

    // The next start of the hosted app is the real app.
    demo.settleDemoStorage();
    expect(demo.isDemoMode()).toBe(false);
  });

  it("drops a switch an earlier build left that never started", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    const demo = await loadDemo();
    localStorage.setItem(DEMO_KEY, JSON.stringify({ phase: "entering", previousConnectUrl: null }));
    localStorage.setItem("rein.theme", "dark");

    demo.settleDemoStorage();
    expect(localStorage.getItem(DEMO_KEY)).toBeNull();
    expect(localStorage.getItem("rein.theme")).toBe("dark");
    expect(demo.isDemoMode()).toBe(false);
  });

  it("removes a demo record an earlier build ran, with its snapshot, and keeps what the app has now", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    const demo = await loadDemo();
    for (const phase of ["active", "exiting"]) {
      localStorage.clear();
      localStorage.setItem(
        DEMO_KEY,
        JSON.stringify({
          phase,
          previousConnectUrl: "https://relay.example",
          snapshot: { "rein.theme": "dark", "rein.remote.active": '{"machineId":"old"}' },
        }),
      );
      // What the real app saved after that record was left: a newer value
      // for a key in the snapshot, and a key the snapshot never had.
      localStorage.setItem("rein.theme", "light");
      localStorage.setItem("rein.remote.active", '{"machineId":"new"}');
      localStorage.setItem("rein.sidebar.width", "312");
      expect(demo.isDemoMode(), phase).toBe(false);

      demo.settleDemoStorage();
      expect(demo.isDemoMode(), phase).toBe(false);
      expect(localStorage.getItem(DEMO_KEY), phase).toBeNull();
      expect(localStorage.getItem("rein.theme"), phase).toBe("light");
      expect(localStorage.getItem("rein.remote.active"), phase).toBe('{"machineId":"new"}');
      expect(localStorage.getItem("rein.sidebar.width"), phase).toBe("312");
      expect(Object.keys(localStorage).sort(), phase).toEqual([
        "rein.remote.active",
        "rein.sidebar.width",
        "rein.theme",
      ]);
      // No relay from the old record comes back either.
      expect(demo.takeDemoReturnUrl(), phase).toBeNull();
    }
  });

  it("forgets an active record with no snapshot to put back", async () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    const demo = await loadDemo();
    localStorage.setItem(DEMO_KEY, JSON.stringify({ phase: "active", previousConnectUrl: null }));
    demo.settleDemoStorage();
    expect(localStorage.getItem(DEMO_KEY)).toBeNull();
    expect(demo.isDemoMode()).toBe(false);
  });
});

describe("restarting into or out of the demo", () => {
  it("stays inside a build under a sub-path", async () => {
    const replace = stubLocation(
      "https://relay.example/demo/t/one?connect=demo.example.com&keep=1#x",
    );
    const demo = await loadDemo("/demo/");
    demo.demoNavigation.restart();
    expect(replace).toHaveBeenCalledWith("https://relay.example/demo/?keep=1");
  });

  it("goes to the root of a build served at /", async () => {
    const replace = stubLocation("https://relay.example/settings/general");
    const demo = await loadDemo("/");
    demo.demoNavigation.restart();
    expect(replace).toHaveBeenCalledWith("https://relay.example/");
  });

  it("still restarts into the demo outside the hosted app", async () => {
    const replace = stubLocation("https://relay.example/");
    const demo = await loadDemo("/");
    expect(demo.enterDemoMode(null)).toBe(true);
    expect(replace).toHaveBeenCalledWith("https://relay.example/");
    expect(localStorage.getItem(DEMO_KEY)).not.toBeNull();
    demo.settleDemoStorage();
    expect(demo.isDemoMode()).toBe(true);
  });
});
