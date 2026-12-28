import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { AppUpdateBridge, AppUpdateState } from "@/lib/platform/appUpdate";

const pushToast = vi.hoisted(() => vi.fn());
vi.mock("@/lib/toast", () => ({ pushToast }));

/**
 * What the restart check reads: the connection status from the app store and
 * the local daemon's answer to `list_threads`, not the cached thread list.
 */
type Row = { thread_id: string; parent_thread_id?: string; active_turn_id?: string };
const daemon = vi.hoisted(() => ({
  status: "online",
  /** The cached list on screen, which the check must not trust. */
  cached: {} as Record<string, { active_turn_id?: string }>,
  request: vi.fn(),
  listeners: new Set<() => void>(),
  /** Changes the connection status, telling the app store's listeners. */
  connect(status: string) {
    this.status = status;
    for (const listener of [...this.listeners]) listener();
  },
}));
vi.mock("@/lib/store/appStore", () => ({
  store: {
    subscribe: (listener: () => void) => {
      daemon.listeners.add(listener);
      return () => daemon.listeners.delete(listener);
    },
  },
  getState: () => ({
    threads: daemon.cached,
    connection: { status: daemon.status },
    loadingThreads: false,
  }),
  getClient: () => ({ request: daemon.request }),
}));

/**
 * How the local daemon answers: `rows` for the turns, and the install hold
 * the restart takes (ADR-161), refused while `installs` run.
 */
function answers(rows: Row[], installs = 0): void {
  daemon.request.mockImplementation(async (body: { type: string }) =>
    respond(body, rows, installs),
  );
}

function respond(body: { type: string }, rows: Row[] = [], installs = 0): unknown {
  if (body.type === "hold_installs_for_restart") {
    return { type: "install_hold", held: installs === 0, installs_running: installs };
  }
  if (body.type === "release_install_hold") return { type: "ack" };
  return { type: "threads", threads: rows };
}

/** The requests of `type` the daemon got. */
function sent(type: string): Array<Record<string, unknown>> {
  return daemon.request.mock.calls
    .map(([body]) => body as Record<string, unknown>)
    .filter((body) => body.type === type);
}

/** How the page connects: the desktop shell's loopback daemon unless a test switches. */
const boot = vi.hoisted(() => ({ remote: false }));
vi.mock("@/lib/client/config", () => ({
  DEFAULT_WS_URL: "ws://127.0.0.1:47800/ws",
  readBootConfig: () => ({
    daemonUrl: boot.remote ? null : "ws://127.0.0.1:47800/ws",
    remote: boot.remote,
    secure: boot.remote,
  }),
}));

/** The bridge `startAppUpdates` finds in the shell. */
const platformBridge = vi.hoisted(() => ({ current: null as AppUpdateBridge | null }));
vi.mock("@/lib/platform/appUpdate", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform/appUpdate")>()),
  appUpdateBridge: async () => platformBridge.current,
}));

import {
  applyUpdateState,
  checkForAppUpdates,
  connectAppUpdateBridgeForTests,
  getAppUpdateView,
  holdAppRestart,
  installAppUpdate,
  localRunningTurnCount,
  requestAppRestart,
  resetAppUpdateStoreForTests,
  restartWhenFree,
  setRestartConfirming,
  startAppUpdates,
} from "./appUpdateStore";

function state(overrides: Partial<AppUpdateState> = {}): AppUpdateState {
  return {
    enabled: true,
    status: "idle",
    currentVersion: "1.0.0",
    availableVersion: null,
    downloadedVersion: null,
    releaseNotes: null,
    downloadPercent: null,
    checkedAt: null,
    message: null,
    errorContext: null,
    canRetry: false,
    autoCheck: true,
    notAppliedVersion: null,
    revision: 0,
    ...overrides,
  };
}

const downloaded = state({
  status: "downloaded",
  availableVersion: "1.1.0",
  downloadedVersion: "1.1.0",
  downloadPercent: 100,
  canRetry: true,
});

function bridge(overrides: Partial<AppUpdateBridge> = {}): AppUpdateBridge {
  return {
    state: vi.fn(async () => state()),
    check: vi.fn(async () => state({ status: "up-to-date" })),
    download: vi.fn(async () => state()),
    install: vi.fn(async () => downloaded),
    setAuto: vi.fn(async () => state()),
    onState: vi.fn(async () => () => undefined),
    ...overrides,
  };
}

beforeEach(() => {
  resetAppUpdateStoreForTests();
  pushToast.mockClear();
  daemon.request.mockReset();
  answers([]);
});

afterEach(() => {
  daemon.cached = {};
  daemon.status = "online";
  daemon.listeners.clear();
  platformBridge.current = null;
  boot.remote = false;
});

describe("app update store", () => {
  it("announces a finished download once, with a Restart action", () => {
    connectAppUpdateBridgeForTests(bridge());
    applyUpdateState(state({ status: "downloading", availableVersion: "1.1.0" }));
    expect(pushToast).not.toHaveBeenCalled();

    applyUpdateState(downloaded);
    expect(pushToast).toHaveBeenCalledTimes(1);
    const toast = pushToast.mock.calls[0]?.[0];
    expect(toast.title).toBe("rein 1.1.0 is ready");
    expect(toast.action.label).toBe("Restart");

    // A later check that keeps the download does not announce it again.
    applyUpdateState({ ...downloaded, status: "checking" });
    applyUpdateState(downloaded);
    expect(pushToast).toHaveBeenCalledTimes(1);
  });

  it("never announces on web, where nothing is connected", () => {
    applyUpdateState(downloaded);
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("restarts straight away only when the local daemon says nothing runs", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    answers([{ thread_id: "thr_idle" }, { thread_id: "thr_child", parent_thread_id: "thr_idle" }]);
    await requestAppRestart();
    expect(active.install).toHaveBeenCalledWith("1.1.0");
    expect(getAppUpdateView().confirming).toBe(false);
    // It asked the daemon itself, children included, and did not wait long.
    expect(daemon.request).toHaveBeenCalledWith(
      expect.objectContaining({
        type: "list_threads",
        filter: expect.objectContaining({ include_children: true, include_snoozed: true }),
      }),
      { timeoutMs: 2_000 },
    );
  });

  /**
   * GPT r3 P1: an install another device starts after the turns were counted
   * must not be stopped halfway. The count and the closing of installs are
   * one step on the daemon, and the restart takes it after the turns check.
   */
  it("holds installs closed before it restarts, and gives the hold back when it did not", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    answers([]);
    // The shell answers only when the install did not happen, here with the
    // download still there.
    expect(await requestAppRestart()).toEqual({ kind: "failed" });
    expect(active.install).toHaveBeenCalledWith("1.1.0");
    const types = daemon.request.mock.calls.map(([body]) => (body as { type: string }).type);
    expect(types).toEqual([
      "list_threads",
      "terminal_list",
      "hold_installs_for_restart",
      "release_install_hold",
    ]);
    // The shell answered: the restart did not happen, so the same hold ends.
    expect(sent("release_install_hold")[0]?.hold_id).toBe(
      sent("hold_installs_for_restart")[0]?.hold_id,
    );
  });

  it("asks first while a terminal is open, whose command the restart would end", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    daemon.request.mockImplementation(async (body: { type: string }) => {
      if (body.type === "terminal_list") {
        return { type: "terminals", terminals: [{ alive: true }, { alive: false }] };
      }
      if (body.type === "hold_installs_for_restart") {
        return { type: "install_hold", held: true, installs_running: 0 };
      }
      return body.type === "list_threads" ? { type: "threads", threads: [] } : { type: "ack" };
    });
    expect(await requestAppRestart()).toEqual({ kind: "blocked", reason: "terminals", count: 1 });
    expect(getAppUpdateView()).toMatchObject({ confirming: true, openTerminals: 1 });
    expect(active.install).not.toHaveBeenCalled();
    // The installs were only held for the question.
    expect(sent("release_install_hold")).toHaveLength(1);
  });

  /**
   * Opus r4 P2-1: the shell may check and download a newer release before it
   * stops reind, which can take longer than the daemon keeps a hold. The
   * hold is taken again meanwhile, and given back once the shell answers.
   */
  it("keeps installs held while the shell takes longer than a hold lasts", async () => {
    vi.useFakeTimers();
    try {
      // The daemon's holds by id, each ending a minute after it was taken.
      const holds = new Map<string, number>();
      const admits = () => [...holds.values()].every((until) => until <= Date.now());
      daemon.request.mockImplementation(async (body: { type: string; hold_id?: string }) => {
        if (body.type === "hold_installs_for_restart" && body.hold_id) {
          holds.set(body.hold_id, Date.now() + 60_000);
          return { type: "install_hold", held: true, installs_running: 0 };
        }
        if (body.type === "release_install_hold" && body.hold_id) {
          holds.delete(body.hold_id);
          return { type: "ack" };
        }
        return { type: "threads", threads: [] };
      });
      let answer: (value: AppUpdateState) => void = () => undefined;
      const active = bridge({
        install: vi.fn(
          () =>
            new Promise<AppUpdateState>((resolve) => {
              answer = resolve;
            }),
        ),
      });
      connectAppUpdateBridgeForTests(active);
      applyUpdateState(downloaded);
      const restart = requestAppRestart();
      await vi.advanceTimersByTimeAsync(0);
      expect(active.install).toHaveBeenCalled();
      // A two-and-a-half-minute download: no install gets in at any point.
      for (let elapsed = 0; elapsed < 150_000; elapsed += 5_000) {
        await vi.advanceTimersByTimeAsync(5_000);
        expect(admits()).toBe(false);
      }
      const ids = new Set(sent("hold_installs_for_restart").map((body) => body.hold_id));
      expect(ids.size).toBe(1);
      // The shell answered: the restart did not happen, and the hold ends
      // now, not a minute later.
      answer(downloaded);
      await restart;
      await vi.advanceTimersByTimeAsync(0);
      expect(admits()).toBe(true);
      const taken = sent("hold_installs_for_restart").length;
      await vi.advanceTimersByTimeAsync(60_000);
      expect(sent("hold_installs_for_restart")).toHaveLength(taken);
      expect(admits()).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("says the restart failed when the shell rejects the install or returns its failure", async () => {
    const active = bridge({
      install: vi
        .fn()
        .mockRejectedValueOnce(new Error("no updater"))
        .mockResolvedValueOnce({ ...downloaded, status: "error", errorContext: "install" })
        .mockResolvedValueOnce(state({ status: "up-to-date" })),
    });
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    expect(await requestAppRestart()).toEqual({ kind: "failed" });
    expect(await requestAppRestart()).toEqual({ kind: "failed" });
    expect(getAppUpdateView().update?.status).toBe("error");
    // Nothing left to install: there is nothing to try again.
    expect(await requestAppRestart()).toEqual({ kind: "restarting" });
  });

  it("gives back a hold taken for a batch that no longer counts", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    let valid = true;
    daemon.request.mockImplementation(async (body: { type: string }) => {
      // The account is left while the hold is on its way.
      if (body.type === "hold_installs_for_restart") valid = false;
      return respond(body);
    });
    expect(await restartWhenFree(() => valid)).toEqual({ kind: "skipped" });
    await Promise.resolve();
    expect(active.install).not.toHaveBeenCalled();
    expect(sent("release_install_hold")[0]?.hold_id).toBe(
      sent("hold_installs_for_restart")[0]?.hold_id,
    );
  });

  /**
   * Opus r4 nit: the app may sit in front of a daemon it does not own (a
   * service, a cargo install), which its restart leaves running, hold and
   * all. The relaunched app gives the hold back once that daemon answers.
   */
  it("gives back, after the relaunch, the hold a restart left on the daemon", async () => {
    const saved = new Map<string, string>();
    vi.stubGlobal("window", {
      localStorage: {
        getItem: (key: string) => saved.get(key) ?? null,
        setItem: (key: string, value: string) => saved.set(key, value),
        removeItem: (key: string) => saved.delete(key),
      },
    });
    try {
      // The shell stops what it owns, installs and relaunches: the page
      // never hears back.
      const active = bridge({ install: vi.fn(() => new Promise<AppUpdateState>(() => undefined)) });
      connectAppUpdateBridgeForTests(active);
      applyUpdateState(downloaded);
      void requestAppRestart();
      await vi.waitFor(() => expect(active.install).toHaveBeenCalled());
      const holdId = sent("hold_installs_for_restart")[0]?.hold_id;
      expect(holdId).toBeTruthy();
      expect(sent("release_install_hold")).toHaveLength(0);

      // The relaunched app, still connecting to the daemon that kept running.
      resetAppUpdateStoreForTests();
      daemon.request.mockClear();
      daemon.status = "connecting";
      platformBridge.current = bridge();
      await startAppUpdates();
      expect(sent("release_install_hold")).toHaveLength(0);
      daemon.connect("online");
      expect(sent("release_install_hold")).toEqual([
        { type: "release_install_hold", hold_id: holdId },
      ]);
      // Given back once: a later start has nothing to give back.
      daemon.connect("online");
      resetAppUpdateStoreForTests();
      await startAppUpdates();
      expect(sent("release_install_hold")).toHaveLength(1);
      expect(daemon.listeners.size).toBe(0);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("forgets the hold when the shell answers that the restart did not happen", async () => {
    const saved = new Map<string, string>();
    vi.stubGlobal("window", {
      localStorage: {
        getItem: (key: string) => saved.get(key) ?? null,
        setItem: (key: string, value: string) => saved.set(key, value),
        removeItem: (key: string) => saved.delete(key),
      },
    });
    try {
      connectAppUpdateBridgeForTests(bridge());
      applyUpdateState(downloaded);
      await requestAppRestart();
      expect(saved.size).toBe(0);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("asks, naming the installs it would stop, when the daemon refuses the hold", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    // No turn runs; an install another device started does.
    answers([], 2);
    expect(await requestAppRestart()).toEqual({ kind: "blocked", reason: "installs", count: 2 });
    expect(getAppUpdateView()).toMatchObject({ confirming: true, runningInstalls: 2 });
    expect(active.install).not.toHaveBeenCalled();
    expect(sent("release_install_hold")).toHaveLength(0);
  });

  it("asks when the daemon is too old to hold installs", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    daemon.request.mockImplementation(async (body: { type: string }) => {
      if (body.type === "list_threads") return { type: "threads", threads: [] };
      throw new Error("unknown request");
    });
    expect(await requestAppRestart()).toEqual({ kind: "blocked", reason: "unknown", count: null });
    expect(getAppUpdateView()).toMatchObject({
      confirming: true,
      runningCount: 0,
      runningInstalls: null,
    });
    expect(active.install).not.toHaveBeenCalled();
  });

  it("does not restart while Update all holds it, and closes an open question", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    setRestartConfirming(true);
    const release = holdAppRestart();
    const second = holdAppRestart();
    expect(getAppUpdateView()).toMatchObject({ restartHeld: true, confirming: false });
    // The pill, About, the toast and the question's own confirm all wait.
    await requestAppRestart();
    await installAppUpdate();
    setRestartConfirming(true);
    expect(getAppUpdateView().confirming).toBe(false);
    expect(active.install).not.toHaveBeenCalled();
    expect(daemon.request).not.toHaveBeenCalled();
    release();
    release();
    expect(getAppUpdateView().restartHeld).toBe(true);
    second();
    expect(getAppUpdateView().restartHeld).toBe(false);
    await requestAppRestart();
    expect(active.install).toHaveBeenCalledWith("1.1.0");
  });

  it("counts installs next to running turns, and gives back a hold it did not use", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    answers([{ thread_id: "thr_running", active_turn_id: "turn_1" }]);
    expect(await requestAppRestart()).toEqual({ kind: "blocked", reason: "turns", count: 1 });
    expect(getAppUpdateView()).toMatchObject({ runningCount: 1, runningInstalls: 0 });
    // The hold only counted: the question is open, so installs may start.
    expect(sent("release_install_hold")[0]?.hold_id).toBe(
      sent("hold_installs_for_restart")[0]?.hold_id,
    );
    setRestartConfirming(false);
    answers([{ thread_id: "thr_running", active_turn_id: "turn_1" }], 1);
    await requestAppRestart();
    expect(getAppUpdateView()).toMatchObject({ runningCount: 1, runningInstalls: 1 });
    expect(active.install).not.toHaveBeenCalled();
  });

  it("asks first while a turn is running", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    answers([{ thread_id: "thr_idle" }, { thread_id: "thr_running", active_turn_id: "turn_1" }]);

    await requestAppRestart();
    expect(getAppUpdateView().confirming).toBe(true);
    expect(getAppUpdateView().runningCount).toBe(1);
    expect(active.install).not.toHaveBeenCalled();
  });

  it("counts a running subagent child the thread list on screen hides", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    // After a reconnect only a delegated child is running: the cached
    // top-level list shows nothing running, the daemon knows better.
    daemon.cached = { thr_parent: {} };
    answers([
      { thread_id: "thr_parent" },
      { thread_id: "thr_child", parent_thread_id: "thr_parent", active_turn_id: "turn_9" },
    ]);

    expect(await localRunningTurnCount()).toBe(1);
    await requestAppRestart();
    expect(getAppUpdateView().confirming).toBe(true);
    expect(getAppUpdateView().runningCount).toBe(1);
    expect(active.install).not.toHaveBeenCalled();
  });

  it("asks in neutral words when the daemon's list fails or times out", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    // The cached list is empty, as a failed load leaves it; that is no proof.
    daemon.request.mockRejectedValue(new Error("request timed out"));

    expect(await localRunningTurnCount()).toBeNull();
    await requestAppRestart();
    expect(getAppUpdateView().confirming).toBe(true);
    expect(getAppUpdateView().runningCount).toBeNull();
    expect(active.install).not.toHaveBeenCalled();
  });

  it("asks first while another, idle machine is on screen", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    // The page now shows a remote machine with nothing running; the turn on
    // this computer is out of sight, but the update still stops it.
    boot.remote = true;

    expect(await localRunningTurnCount()).toBeNull();
    await requestAppRestart();
    expect(getAppUpdateView().confirming).toBe(true);
    expect(daemon.request).not.toHaveBeenCalled();
    expect(active.install).not.toHaveBeenCalled();
  });

  it("asks when the local daemon is not connected", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);

    daemon.status = "connecting";
    expect(await localRunningTurnCount()).toBeNull();
    await requestAppRestart();
    expect(getAppUpdateView().confirming).toBe(true);
    expect(daemon.request).not.toHaveBeenCalled();

    setRestartConfirming(false);
    expect(active.install).not.toHaveBeenCalled();
  });

  it("ignores a second click while the daemon is being asked", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(downloaded);
    let reply: (value: unknown) => void = () => undefined;
    daemon.request.mockImplementation((body: { type: string }) =>
      body.type === "list_threads"
        ? new Promise((resolve) => {
            reply = resolve;
          })
        : Promise.resolve(respond(body)),
    );
    const first = requestAppRestart();
    await requestAppRestart();
    expect(daemon.request).toHaveBeenCalledTimes(1);
    reply({ type: "threads", threads: [] });
    await first;
    expect(active.install).toHaveBeenCalledTimes(1);
  });

  it("runs one action at a time", async () => {
    let finish: (value: AppUpdateState) => void = () => undefined;
    const active = bridge({
      check: vi.fn(
        () =>
          new Promise<AppUpdateState>((resolve) => {
            finish = resolve;
          }),
      ),
    });
    connectAppUpdateBridgeForTests(active);
    const first = checkForAppUpdates();
    expect(getAppUpdateView().pending).toBe("check");
    void checkForAppUpdates();
    expect(active.check).toHaveBeenCalledTimes(1);
    finish(state({ status: "up-to-date" }));
    await first;
    expect(getAppUpdateView().pending).toBeNull();
    expect(getAppUpdateView().update?.status).toBe("up-to-date");
  });

  it("keeps a newer event when an older command reply lands after it", async () => {
    // A manual check replies `available`, but the download it started has
    // already reported `downloaded` through an event.
    let reply: (value: AppUpdateState) => void = () => undefined;
    const active = bridge({
      check: vi.fn(
        () =>
          new Promise<AppUpdateState>((resolve) => {
            reply = resolve;
          }),
      ),
    });
    connectAppUpdateBridgeForTests(active);
    const checking = checkForAppUpdates();
    applyUpdateState({ ...downloaded, revision: 5 });
    reply(state({ status: "available", availableVersion: "1.1.0", revision: 3 }));
    await checking;
    expect(getAppUpdateView().update?.status).toBe("downloaded");
    expect(getAppUpdateView().update?.revision).toBe(5);
  });

  it("drops an older event and accepts the same or a newer revision", () => {
    applyUpdateState(state({ status: "checking", revision: 4 }));
    applyUpdateState(state({ status: "idle", revision: 2 }));
    expect(getAppUpdateView().update?.status).toBe("checking");
    applyUpdateState(state({ status: "up-to-date", revision: 4 }));
    expect(getAppUpdateView().update?.status).toBe("up-to-date");
    applyUpdateState(state({ status: "available", availableVersion: "1.1.0", revision: 6 }));
    expect(getAppUpdateView().update?.status).toBe("available");
  });

  it("keeps a state the shell emits while startup is still fetching one", async () => {
    // The listener has to be in place before the snapshot is asked for:
    // a download finishing in between would otherwise never reach the view.
    let emit: (value: AppUpdateState) => void = () => undefined;
    let reply: (value: AppUpdateState) => void = () => undefined;
    platformBridge.current = bridge({
      onState: vi.fn(async (listener: (value: AppUpdateState) => void) => {
        emit = listener;
        return () => undefined;
      }),
      setAuto: vi.fn(
        () =>
          new Promise<AppUpdateState>((resolve) => {
            reply = resolve;
          }),
      ),
    });
    const starting = startAppUpdates();
    await vi.waitFor(() => expect(platformBridge.current?.setAuto).toHaveBeenCalled());
    emit({ ...downloaded, revision: 5 });
    reply(state({ status: "downloading", availableVersion: "1.1.0", revision: 3 }));
    await starting;
    const view = getAppUpdateView();
    expect(view.supported).toBe(true);
    expect(view.update?.status).toBe("downloaded");
    expect(view.update?.revision).toBe(5);
    // Ready before the page was connected: not announced as news.
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("stops listening when the shell has no updater commands", async () => {
    const unlisten = vi.fn();
    platformBridge.current = bridge({
      onState: vi.fn(async () => unlisten),
      setAuto: vi.fn(async () => {
        throw new Error("unknown command");
      }),
    });
    await startAppUpdates();
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(getAppUpdateView().supported).toBe(false);
  });
});
