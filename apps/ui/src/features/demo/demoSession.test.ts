// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

/**
 * Demo mode end to end, against the real stores and the real mock daemon:
 * a signed-in demo account, one computer, sample threads, a streamed reply,
 * and not one fetch or WebSocket on the way (ADR-069).
 */

afterEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  vi.unstubAllGlobals();
});

describe("a demo session", () => {
  it("runs on this device alone, from entering to leaving", { timeout: 30_000 }, async () => {
    localStorage.clear();
    const fetchSpy = vi.fn(() => Promise.reject(new Error("no network in demo mode")));
    const socketSpy = vi.fn(() => {
      throw new Error("no sockets in demo mode");
    });
    vi.stubGlobal("fetch", fetchSpy);
    vi.stubGlobal("WebSocket", socketSpy);

    const demo = await import("./demoMode");
    const restart = vi.spyOn(demo.demoNavigation, "restart").mockImplementation(() => undefined);
    const remote = await import("@/features/remote/remoteStore");

    // Typing the demo URL into the relay field is the switch.
    remote.setConnectUrl("HTTPS://demo.example.com/");
    expect(restart).toHaveBeenCalledTimes(1);
    // The relay field kept its real value: nothing was probed there.
    expect(remote.getRemoteState().connectUrl).toBe(remote.DEFAULT_CONNECT_URL);

    // The next start: storage is settled before anything reads it.
    demo.settleDemoStorage();
    expect(demo.isDemoMode()).toBe(true);

    const config = await import("@/lib/client/config");
    expect(config.readBootConfig()).toMatchObject({ remote: false, secure: false, pairing: null });

    const app = await import("@/lib/store/appStore");
    remote.initializeRemote();
    app.startConnection();

    const account = remote.getRemoteState();
    expect(account.phase).toBe("signed_in");
    expect(account.user).toMatchObject({
      display_name: "Demo reviewer",
      email: "demo@example.com",
    });
    expect(account.connectUrl).toBe(demo.DEMO_CONNECT_URL);
    expect(account.machines.map((machine) => [machine.name, machine.online])).toEqual([
      ["atlas", true],
    ]);

    await vi.waitFor(() => expect(app.getState().connection.status).toBe("online"), {
      timeout: 5_000,
    });
    await vi.waitFor(() => expect(app.getState().loadingThreads).toBe(false), { timeout: 5_000 });
    const threads = Object.values(app.getState().threads);
    expect(threads.map((thread) => thread.thread_id).sort()).toEqual([
      "thr_a",
      "thr_h",
      "thr_j",
      "thr_l",
      "thr_p",
    ]);
    expect(new Set(threads.map((thread) => thread.host))).toEqual(new Set(["atlas"]));
    expect(new Set(threads.map((thread) => thread.workspace_path))).toEqual(
      new Set(["/home/you/code/demo-app"]),
    );
    expect(Object.keys(app.getState().hosts)).toEqual(["atlas"]);

    // The project picker has the demo project.
    const projects = await app.getClient().request({ type: "list_projects", host: "atlas" });
    expect(projects).toMatchObject({
      projects: [{ name: "demo-app", path: "/home/you/code/demo-app" }],
    });

    // A message gets the mock agent's streamed reply.
    app.ensureThread("thr_h");
    await vi.waitFor(() => expect(app.getState().logs.thr_h?.loaded).toBe(true), {
      timeout: 5_000,
    });
    const before = new Set(app.getState().logs.thr_h?.turns.map((turn) => turn.id));
    await app.sendMessage("thr_h", "Show me what you can do.");
    await vi.waitFor(
      () => {
        const turns = app.getState().logs.thr_h?.turns ?? [];
        const cue = turns.find(
          (turn) =>
            !before.has(turn.id) &&
            turn.items.some(
              (item) =>
                item.kind === "message" &&
                item.role === "user" &&
                item.text === "Show me what you can do.",
            ),
        );
        const reply = turns.find((turn) => turn.id === cue?.forkTurnId);
        expect(reply?.status).toBe("completed");
        expect(
          reply?.items.some(
            (item) => item.kind === "message" && item.role === "assistant" && item.text.length > 20,
          ),
        ).toBe(true);
      },
      { timeout: 15_000, interval: 100 },
    );

    // Account calls answer from the sample account or refuse; none reach a relay.
    await expect(remote.refresh()).resolves.toBe(true);
    await expect(remote.refreshMachines()).resolves.toBe(true);
    const connect = await import("@/features/remote/connect");
    await expect(connect.listProviders("https://rein.spwnd.dev")).rejects.toThrow(
      "Not available in demo mode.",
    );
    const push = await import("@/features/notifications/devicePushLabels");
    expect(push.deviceToggleUsable(null, true, false)).toBe(false);
    expect(push.deviceStatusLine(null, true)).toBe("Not available in demo mode.");

    expect(fetchSpy).not.toHaveBeenCalled();
    expect(socketSpy).not.toHaveBeenCalled();

    // Signing out of the demo account leaves the demo.
    await remote.signOut();
    expect(restart).toHaveBeenCalledTimes(2);
    demo.settleDemoStorage();
    expect(demo.isDemoMode()).toBe(false);
    expect(localStorage.length).toBe(0);
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(socketSpy).not.toHaveBeenCalled();
  });

  it("deleting the demo account confirms and leaves the demo, offline", async () => {
    localStorage.clear();
    const fetchSpy = vi.fn(() => Promise.reject(new Error("no network in demo mode")));
    const socketSpy = vi.fn(() => {
      throw new Error("no sockets in demo mode");
    });
    vi.stubGlobal("fetch", fetchSpy);
    vi.stubGlobal("WebSocket", socketSpy);

    const demo = await import("./demoMode");
    const restart = vi.spyOn(demo.demoNavigation, "restart").mockImplementation(() => undefined);
    restart.mockClear();
    const remote = await import("@/features/remote/remoteStore");
    remote.setConnectUrl("demo.example.com");
    demo.settleDemoStorage();
    remote.initializeRemote();
    expect(remote.getRemoteState().phase).toBe("signed_in");

    await expect(remote.deleteAccount()).resolves.toEqual({ ok: true });

    expect(restart).toHaveBeenCalledTimes(2);
    demo.settleDemoStorage();
    expect(demo.isDemoMode()).toBe(false);
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(socketSpy).not.toHaveBeenCalled();
  });
});
