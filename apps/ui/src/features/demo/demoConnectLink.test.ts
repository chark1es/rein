// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

afterEach(() => {
  localStorage.clear();
  window.history.replaceState({}, "", "/");
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
});

describe("a ?connect=demo.example.com link", () => {
  it("starts the demo without ever putting the demo URL in the relay field", async () => {
    window.history.replaceState({}, "", "/?connect=https%3A%2F%2Fdemo.example.com%2F");
    const fetchSpy = vi.fn(() => Promise.reject(new Error("no network")));
    vi.stubGlobal("fetch", fetchSpy);

    const demo = await import("./demoMode");
    const restart = vi.spyOn(demo.demoNavigation, "restart").mockImplementation(() => undefined);
    const remote = await import("@/features/remote/remoteStore");

    // The sign-in form can render before `initializeRemote` runs; it must see
    // a real relay, not the switch.
    expect(remote.getRemoteState().connectUrl).toBe(remote.DEFAULT_CONNECT_URL);

    remote.initializeRemote();
    expect(restart).toHaveBeenCalledTimes(1);
    demo.settleDemoStorage();
    expect(demo.isDemoMode()).toBe(true);
    expect(fetchSpy).not.toHaveBeenCalled();
  });
});

describe("the demo switch in the hosted web app (ADR-098)", () => {
  it("sends a ?connect=demo.example.com boot link to the sandboxed /demo/, writing nothing", async () => {
    vi.resetModules();
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    window.history.replaceState({}, "", "/?connect=demo.example.com");
    const fetchSpy = vi.fn(() => Promise.reject(new Error("no network")));
    vi.stubGlobal("fetch", fetchSpy);

    const demo = await import("./demoMode");
    const restart = vi.spyOn(demo.demoNavigation, "restart").mockImplementation(() => undefined);
    const sandbox = vi
      .spyOn(demo.demoNavigation, "openSandbox")
      .mockImplementation(() => undefined);
    const remote = await import("@/features/remote/remoteStore");

    remote.initializeRemote();
    expect(sandbox).toHaveBeenCalledTimes(1);
    expect(restart).not.toHaveBeenCalled();
    expect(localStorage.length).toBe(0);
    demo.settleDemoStorage();
    expect(demo.isDemoMode()).toBe(false);
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("sends a pairing link naming the demo relay there too", async () => {
    vi.resetModules();
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    const demo = await import("./demoMode");
    const sandbox = vi
      .spyOn(demo.demoNavigation, "openSandbox")
      .mockImplementation(() => undefined);
    const remote = await import("@/features/remote/remoteStore");
    const link = `rein://pair?c=https://demo.example.com&m=atlas&k=${"a".repeat(43)}&p=view&e=${
      Math.floor(Date.now() / 1000) + 600
    }`;

    expect(await remote.pairMachine(link)).toBe(false);
    expect(sandbox).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem("rein.demo")).toBeNull();
  });
});
