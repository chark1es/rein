// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const toast = vi.hoisted(() => ({ push: vi.fn(), dismiss: vi.fn() }));

vi.mock("@/lib/toast", () => ({
  pushToast: toast.push,
  dismissToast: toast.dismiss,
}));

import { EVENT_DAEMON_STATE, showDaemonState, startDaemonStateNotice } from "./daemonState";

type Listener = (message: { payload: unknown }) => void;

describe("the local daemon's state from the desktop shell", () => {
  let listeners: Map<number, Listener>;
  let invoke: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    toast.push.mockReset();
    toast.dismiss.mockReset();
    listeners = new Map();
    let next = 1;
    invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => {
      if (command === "plugin:event|listen") {
        expect(args?.event).toBe(EVENT_DAEMON_STATE);
        return 7;
      }
      if (command === "daemon_state") return { failure: "newer_data" };
      return undefined;
    });
    vi.stubGlobal("__TAURI_INTERNALS__", {
      invoke,
      transformCallback: (callback: Listener) => {
        const id = next++;
        listeners.set(id, callback);
        return id;
      },
    });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("shows a failure the shell knew before the page loaded", async () => {
    const stop = startDaemonStateNotice();
    await vi.waitFor(() => expect(toast.push).toHaveBeenCalledTimes(1));
    const shown = toast.push.mock.calls[0]?.[0];
    expect(shown.variant).toBe("error");
    expect(shown.id).toBe("local-daemon-failure");
    expect(shown.ttlMs).toBe(Number.POSITIVE_INFINITY);
    expect(shown.title).toBeTruthy();
    expect(shown.description).toBeTruthy();
    stop();
  });

  it("follows the shell's events, and clears once the daemon runs again", async () => {
    invoke.mockImplementation(async (command: string) =>
      command === "plugin:event|listen"
        ? 7
        : command === "daemon_state"
          ? { failure: null }
          : undefined,
    );
    const stop = startDaemonStateNotice();
    await vi.waitFor(() => expect(listeners.size).toBe(1));
    expect(toast.push).not.toHaveBeenCalled();
    const deliver = [...listeners.values()][0];
    deliver?.({ payload: { failure: "newer_data" } });
    expect(toast.push).toHaveBeenCalledTimes(1);
    deliver?.({ payload: { failure: null } });
    expect(toast.dismiss).toHaveBeenCalledWith("local-daemon-failure");
    stop();
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("plugin:event|unlisten", {
        event: EVENT_DAEMON_STATE,
        eventId: 7,
      }),
    );
  });

  it("says a damaged file is kept, and where it is when the shell knows", () => {
    showDaemonState({ failure: "damaged_data", folder: "/home/ada/.local/share/rein" });
    const shown = toast.push.mock.calls[0]?.[0];
    expect(shown.variant).toBe("error");
    expect(shown.ttlMs).toBe(Number.POSITIVE_INFINITY);
    expect(shown.description).toContain("/home/ada/.local/share/rein");
    expect(shown.description).toContain("events.db-wal");
    showDaemonState({ failure: "damaged_data" });
    expect(toast.push.mock.calls[1]?.[0].description).toBeTruthy();
  });

  it("ignores a shell without the command", async () => {
    invoke.mockImplementation(async (command: string) => {
      if (command === "plugin:event|listen") return 7;
      throw new Error("command daemon_state not found");
    });
    const stop = startDaemonStateNotice();
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith("daemon_state"));
    expect(toast.push).not.toHaveBeenCalled();
    stop();
  });

  it("does nothing outside the desktop shell", () => {
    vi.unstubAllGlobals();
    const stop = startDaemonStateNotice();
    expect(toast.push).not.toHaveBeenCalled();
    stop();
    showDaemonState({ failure: null });
    expect(toast.dismiss).toHaveBeenCalledTimes(1);
  });
});
