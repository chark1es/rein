import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ConnectSignInOutcome, RelayLinkStatus } from "@/gen";

vi.mock("@/lib/store/appStore", () => ({
  getClient: vi.fn(),
  onClientChange: () => () => {},
}));
vi.mock("./remoteStore", () => ({
  connectProviders: vi.fn(),
  refreshMachines: vi.fn(),
  remoteStore: { getState: vi.fn(), subscribe: () => () => {} },
  shellKind: () => "desktop",
  useRemote: vi.fn(),
}));

import type { ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import {
  type ComputerSignIn,
  type ComputerSignInDeps,
  computerSignInTarget,
  createComputerSignIn,
  SIGN_IN_POLL_MS,
  SIGN_IN_WAIT_MS,
  signedInSessionKey,
  watchComputerSignIn,
} from "./computerSignIn";

/** The local daemon connection an attempt asks. */
const DAEMON = { name: "local daemon" } as unknown as ReinClient;

const TARGET = { connectUrl: "https://connect.example.com", userId: "user-1", client: DAEMON };

function status(partial: Partial<RelayLinkStatus> & Pick<RelayLinkStatus, "state">) {
  return { attempts: 0, ...partial } as RelayLinkStatus;
}

const started: ConnectSignInOutcome = {
  outcome: "started",
  grant_id: "grant-1",
  user_code: "ABCD-1234",
  verification_uri: "https://idp.example.com/device",
  expires_in: 600,
};

/** An error as `connect.ts` raises it for a non-2xx answer. */
function connectError(status: number, code: string): Error {
  return Object.assign(new Error(code), { code, status, hint: null });
}

const unknownRequest = () =>
  new ReinRequestError({ code: "invalid_request", message: "unknown variant", hint: "" });

type Fakes = {
  [K in keyof ComputerSignInDeps]: ReturnType<typeof vi.fn> & ComputerSignInDeps[K];
};

function fakes(overrides: Partial<ComputerSignInDeps> = {}): Fakes {
  let clock = 0;
  const deps = {
    target: vi.fn(() => TARGET),
    relayStatus: vi.fn(async () => status({ state: "not_signed_in" })),
    supported: vi.fn(() => true),
    provider: vi.fn(async () => "orbit"),
    start: vi.fn(async () => started),
    cancel: vi.fn(async () => {}),
    approve: vi.fn(async () => null),
    onReachable: vi.fn(),
    delay: vi.fn(async (ms: number) => {
      clock += ms;
    }),
    now: vi.fn(() => clock),
    ...overrides,
  };
  return deps as unknown as Fakes;
}

describe("computer sign-in", () => {
  it("starts, approves with the app's session, and waits for the link", async () => {
    const deps = fakes();
    deps.relayStatus
      .mockResolvedValueOnce(status({ state: "not_signed_in" }))
      .mockResolvedValueOnce(
        status({ state: "not_signed_in", sign_in: { state: "waiting", connect_url: "x" } }),
      )
      .mockResolvedValueOnce(status({ state: "connected" }));
    const runner = createComputerSignIn(deps);

    await expect(runner.run({ auto: true })).resolves.toBe("done");

    expect(deps.start).toHaveBeenCalledWith(DAEMON, {
      connect_url: TARGET.connectUrl,
      provider: "orbit",
      expected_user_id: "user-1",
      replace: false,
    });
    expect(deps.approve).toHaveBeenCalledWith(TARGET, "grant-1", "ABCD-1234");
    expect(deps.delay).toHaveBeenNthCalledWith(1, 200);
    expect(deps.delay).toHaveBeenNthCalledWith(2, 500);
    expect(runner.getPhase()).toEqual({ kind: "reachable" });
  });

  it("refreshes the account's computers once this one is reachable", async () => {
    // The app can pair a phone with this computer only once its new entry is
    // in the list, without a restart.
    const deps = fakes({ approve: vi.fn(async () => "machine-new") });
    deps.relayStatus
      .mockResolvedValueOnce(status({ state: "not_signed_in" }))
      .mockResolvedValueOnce(status({ state: "connected" }));
    const runner = createComputerSignIn(deps);
    await runner.run({ auto: true });
    expect(runner.getPhase()).toEqual({ kind: "reachable", machineId: "machine-new" });
    expect(deps.onReachable).toHaveBeenCalledTimes(1);
    expect(deps.onReachable).toHaveBeenCalledWith("machine-new");

    // A failure, or a computer that needed nothing, refreshes nothing.
    deps.start.mockResolvedValueOnce({ outcome: "already_signed_in" });
    await runner.run({ auto: true });
    deps.approve.mockRejectedValueOnce(connectError(403, "grant_code_mismatch"));
    await runner.run();
    expect(deps.onReachable).toHaveBeenCalledTimes(1);
  });

  it("does nothing for a remote machine, a phone or a signed-out app", async () => {
    const deps = fakes({ target: vi.fn(() => null) });
    const runner = createComputerSignIn(deps);
    await runner.run({ auto: true });
    expect(deps.relayStatus).not.toHaveBeenCalled();
    expect(deps.start).not.toHaveBeenCalled();
    expect(runner.getPhase()).toEqual({ kind: "idle" });
  });

  it("leaves a computer that is already signed in to this account alone", async () => {
    const deps = fakes({
      relayStatus: vi.fn(async () => status({ state: "connected" })),
      start: vi.fn(async (): Promise<ConnectSignInOutcome> => ({ outcome: "already_signed_in" })),
    });
    const runner = createComputerSignIn(deps);
    const phases: string[] = [];
    runner.subscribe(() => phases.push(runner.getPhase().kind));
    await runner.run({ auto: true });
    expect(deps.approve).not.toHaveBeenCalled();
    // Nothing flashes for a computer that needed nothing.
    expect(phases).toEqual(["idle"]);
  });

  it("shows another account plainly, and switches only when asked", async () => {
    const deps = fakes({
      relayStatus: vi.fn(async () => status({ state: "connected" })),
      start: vi.fn(
        async (): Promise<ConnectSignInOutcome> => ({
          outcome: "signed_in_elsewhere",
          connect_url: TARGET.connectUrl,
          conflict: "different_account",
        }),
      ),
    });
    const runner = createComputerSignIn(deps);
    await runner.run({ auto: true });
    expect(runner.getPhase()).toEqual({
      kind: "elsewhere",
      conflict: "different_account",
      connectUrl: TARGET.connectUrl,
    });
    expect(deps.approve).not.toHaveBeenCalled();

    deps.start.mockResolvedValueOnce(started);
    deps.relayStatus
      .mockResolvedValueOnce(status({ state: "connected" }))
      .mockResolvedValueOnce(
        status({ state: "connecting", sign_in: { state: "signed_in", connect_url: "x" } }),
      );
    await runner.run({ replace: true });
    expect(deps.start).toHaveBeenLastCalledWith(DAEMON, expect.objectContaining({ replace: true }));
    expect(runner.getPhase()).toEqual({ kind: "reachable" });
  });

  it("falls back to the reind login hint on an older daemon", async () => {
    const deps = fakes({
      start: vi.fn(async () => {
        throw unknownRequest();
      }),
    });
    const runner = createComputerSignIn(deps);
    await runner.run({ auto: true });
    expect(runner.getPhase()).toEqual({ kind: "unsupported" });
    expect(deps.approve).not.toHaveBeenCalled();

    // A daemon that does not even know the status request.
    const older = fakes({
      relayStatus: vi.fn(async () => {
        throw unknownRequest();
      }),
    });
    const olderRunner = createComputerSignIn(older);
    await olderRunner.run({ auto: true });
    expect(olderRunner.getPhase()).toEqual({ kind: "unsupported" });
    expect(older.start).not.toHaveBeenCalled();
  });

  it("never asks a daemon that does not offer it, and keeps the reind login hint", async () => {
    // A daemon from before ADR-096 omits `hello.connect_sign_in`: asking it
    // would get an answer on frame id 0 and wait out the deadline.
    const deps = fakes({ supported: vi.fn(() => false) });
    const runner = createComputerSignIn(deps);
    await expect(runner.run({ auto: true })).resolves.toBe("done");
    expect(runner.getPhase()).toEqual({ kind: "unsupported" });
    expect(deps.provider).not.toHaveBeenCalled();
    expect(deps.start).not.toHaveBeenCalled();
    expect(deps.delay).not.toHaveBeenCalled();

    // Already linked through `reind login`: nothing to say.
    deps.relayStatus.mockResolvedValueOnce(status({ state: "connected" }));
    await runner.run({ auto: true });
    expect(runner.getPhase()).toEqual({ kind: "idle" });
  });

  it("falls back on an older relay and stops the daemon's grant", async () => {
    const deps = fakes({
      approve: vi.fn(async () => {
        throw connectError(404, "connect_error");
      }),
    });
    const runner = createComputerSignIn(deps);
    await runner.run({ auto: true });
    expect(runner.getPhase()).toEqual({ kind: "unsupported" });
    expect(deps.cancel).toHaveBeenCalledTimes(1);
  });

  it("names why the daemon's sign-in failed, and a key held by another account", async () => {
    const deps = fakes();
    deps.relayStatus
      .mockResolvedValueOnce(status({ state: "not_signed_in" }))
      .mockResolvedValueOnce(
        status({
          state: "not_signed_in",
          sign_in: { state: "failed", connect_url: "x", error: "denied" },
        }),
      );
    const runner = createComputerSignIn(deps);
    await runner.run({ auto: true });
    expect(runner.getPhase()).toEqual({ kind: "failed", reason: "denied" });

    deps.approve.mockRejectedValueOnce(connectError(403, "device_key_claimed"));
    deps.relayStatus.mockResolvedValueOnce(status({ state: "not_signed_in" }));
    await runner.run();
    expect(runner.getPhase()).toMatchObject({ kind: "elsewhere", conflict: "different_account" });

    deps.approve.mockRejectedValueOnce(connectError(403, "grant_code_mismatch"));
    await runner.run();
    expect(runner.getPhase()).toEqual({ kind: "failed", reason: "refused" });
  });

  it("gives up after a bounded wait and stops the grant", async () => {
    const deps = fakes();
    const runner = createComputerSignIn(deps);
    await runner.run({ auto: true });
    expect(runner.getPhase()).toEqual({ kind: "failed", reason: "timeout" });
    expect(deps.cancel).toHaveBeenCalled();
    const totalWaited = deps.delay.mock.calls.reduce((sum, [ms]) => sum + ms, 0);
    expect(totalWaited).toBeGreaterThanOrEqual(SIGN_IN_WAIT_MS);
    expect(totalWaited).toBeLessThan(SIGN_IN_WAIT_MS + SIGN_IN_POLL_MS);
  });

  it("retries on the button after a failure, and shows progress at once", async () => {
    const deps = fakes({
      approve: vi.fn(async () => {
        throw connectError(503, "unavailable");
      }),
    });
    const runner = createComputerSignIn(deps);
    await runner.run({ auto: true });
    expect(runner.getPhase()).toEqual({ kind: "failed", reason: "unreachable" });

    deps.approve.mockResolvedValueOnce(undefined);
    deps.relayStatus
      .mockResolvedValueOnce(status({ state: "not_signed_in" }))
      .mockResolvedValueOnce(status({ state: "connected" }));
    const pressed = runner.run();
    expect(runner.getPhase()).toEqual({ kind: "working" });
    // A second press while it runs joins the same run.
    expect(runner.run()).toBe(pressed);
    await pressed;
    expect(runner.getPhase()).toEqual({ kind: "reachable" });
    expect(deps.start).toHaveBeenCalledTimes(2);
  });

  it("reports a daemon it could not ask as transient on an automatic run", async () => {
    const deps = fakes({
      relayStatus: vi.fn(async () => {
        throw new ReinRequestError({
          code: "internal",
          message: "timed out",
          hint: "",
          client: { kind: "requestTimeout" },
        } as never);
      }),
    });
    const runner = createComputerSignIn(deps);
    await expect(runner.run({ auto: true })).resolves.toBe("transient");
    expect(runner.getPhase()).toEqual({ kind: "idle" });
  });
});

describe("computer sign-in across sessions", () => {
  /** A promise the test settles by hand. */
  function deferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((done) => {
      resolve = done;
    });
    return { promise, resolve };
  }

  const ACCOUNT_A = TARGET;
  const otherRelay = {
    connectUrl: "https://other-connect.example.com",
    userId: "user-2",
    client: DAEMON,
  };
  const otherAccount = { ...TARGET, userId: "user-3" };

  for (const [name, accountB] of [
    ["another relay", otherRelay],
    ["the same relay with another account", otherAccount],
  ] as const) {
    it(`a sign-in as B on ${name} never joins A's pending enrolment`, async () => {
      let signedIn: typeof ACCOUNT_A | null = ACCOUNT_A;
      const startA = deferred<ConnectSignInOutcome>();
      const startedB: ConnectSignInOutcome = { ...started, grant_id: "grant-B" };
      const deps = fakes({ target: vi.fn(() => signedIn) });
      deps.start.mockImplementationOnce(() => startA.promise).mockResolvedValueOnce(startedB);
      deps.relayStatus
        .mockResolvedValueOnce(status({ state: "not_signed_in" }))
        .mockResolvedValueOnce(status({ state: "not_signed_in" }))
        .mockResolvedValueOnce(status({ state: "connected" }));
      const runner = createComputerSignIn(deps);

      // A's automatic run asks the daemon and waits on it.
      const runA = runner.run({ auto: true });
      await vi.waitFor(() => expect(deps.start).toHaveBeenCalledTimes(1));

      // A signs out; B signs in. B gets an attempt of its own.
      signedIn = null;
      runner.reset();
      signedIn = accountB;
      const runB = runner.run({ auto: true });
      expect(runB).not.toBe(runA);
      await expect(runB).resolves.toBe("done");
      expect(deps.start).toHaveBeenLastCalledWith(
        DAEMON,
        expect.objectContaining({
          connect_url: accountB.connectUrl,
          expected_user_id: accountB.userId,
        }),
      );
      expect(runner.getPhase()).toEqual({ kind: "reachable" });

      // A's daemon answer arrives late: it approves nothing and says nothing.
      startA.resolve(started);
      await expect(runA).resolves.toBe("stale");
      expect(deps.approve).toHaveBeenCalledTimes(1);
      expect(deps.approve).toHaveBeenCalledWith(accountB, "grant-B", "ABCD-1234");
      expect(runner.getPhase()).toEqual({ kind: "reachable" });
    });
  }

  it("a session change while A waits for its link ends A without a word", async () => {
    let signedIn: typeof ACCOUNT_A | null = ACCOUNT_A;
    const link = deferred<RelayLinkStatus>();
    const deps = fakes({ target: vi.fn(() => signedIn) });
    deps.relayStatus
      .mockResolvedValueOnce(status({ state: "not_signed_in" }))
      .mockImplementationOnce(() => link.promise);
    const runner = createComputerSignIn(deps);
    const runA = runner.run({ auto: true });
    await vi.waitFor(() => expect(deps.relayStatus).toHaveBeenCalledTimes(2));
    expect(runner.getPhase()).toEqual({ kind: "working" });

    signedIn = otherAccount;
    link.resolve(status({ state: "connected" }));
    await expect(runA).resolves.toBe("stale");
    // A's success is not reported to B.
    expect(runner.getPhase()).toEqual({ kind: "working" });
  });

  it("an attempt whose daemon connection was replaced never approves", async () => {
    let signedIn: typeof ACCOUNT_A | null = ACCOUNT_A;
    const startA = deferred<ConnectSignInOutcome>();
    const deps = fakes({ target: vi.fn(() => signedIn) });
    deps.start.mockImplementationOnce(() => startA.promise);
    const runner = createComputerSignIn(deps);
    const runA = runner.run({ auto: true });
    await vi.waitFor(() => expect(deps.start).toHaveBeenCalledTimes(1));

    // The app moved to a new connection (a remote machine, or a restarted
    // daemon): the old attempt is over.
    signedIn = { ...ACCOUNT_A, client: { name: "another daemon" } as unknown as ReinClient };
    startA.resolve(started);
    await expect(runA).resolves.toBe("stale");
    expect(deps.approve).not.toHaveBeenCalled();
  });
});

describe("automatic computer sign-in", () => {
  type Ready = () => void;
  function client() {
    const ready = new Set<Ready>();
    return {
      onReady: vi.fn((listener: Ready) => {
        ready.add(listener);
        return () => ready.delete(listener);
      }),
      fireReady: () => {
        for (const listener of ready) listener();
      },
    };
  }

  let device: string | null;
  let storeListener: (() => void) | null;
  let clientListener: ((client: ReinClient) => void) | null;
  let current: ReturnType<typeof client>;
  let runner: ComputerSignIn & { run: ReturnType<typeof vi.fn> };
  let stop: () => void;

  const watch = () =>
    watchComputerSignIn(runner, {
      subscribe: (listener) => {
        storeListener = listener;
        return () => {
          storeListener = null;
        };
      },
      signedInSession: () => device,
      onClientChange: (listener) => {
        clientListener = listener;
        return () => {
          clientListener = null;
        };
      },
      current: () => current as unknown as ReinClient,
    });

  beforeEach(() => {
    device = null;
    storeListener = null;
    clientListener = null;
    current = client();
    runner = {
      getPhase: () => ({ kind: "idle" }),
      subscribe: () => () => {},
      run: vi.fn(async () => "done" as const),
      reset: vi.fn(),
    };
  });

  afterEach(() => stop?.());

  it("runs once after sign-in, not again on a reconnect of the same connection", async () => {
    stop = watch();
    expect(runner.run).not.toHaveBeenCalled();

    device = "desktop-1";
    storeListener?.();
    expect(runner.run).toHaveBeenCalledTimes(1);
    expect(runner.run).toHaveBeenCalledWith({ auto: true });

    current.fireReady();
    current.fireReady();
    storeListener?.();
    await Promise.resolve();
    expect(runner.run).toHaveBeenCalledTimes(1);
  });

  it("runs at app start when already signed in, and on a new local connection", async () => {
    device = "desktop-1";
    stop = watch();
    expect(runner.run).toHaveBeenCalledTimes(1);

    const next = client();
    current = next;
    clientListener?.(next as unknown as ReinClient);
    expect(runner.run).toHaveBeenCalledTimes(1);
    next.fireReady();
    expect(runner.run).toHaveBeenCalledTimes(2);
  });

  it("starts over on a new sign-in and resets on sign-out", () => {
    device = "desktop-1";
    stop = watch();
    device = null;
    storeListener?.();
    expect(runner.reset).toHaveBeenCalled();
    device = "desktop-2";
    storeListener?.();
    expect(runner.run).toHaveBeenCalledTimes(2);
  });

  it("a run that ends after the next sign-in never touches that sign-in's record", async () => {
    let finishA!: (result: "transient") => void;
    runner.run.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishA = resolve;
        }),
    );
    device = "user-a";
    stop = watch();
    expect(runner.run).toHaveBeenCalledTimes(1);

    device = "user-b";
    storeListener?.();
    expect(runner.run).toHaveBeenCalledTimes(2);
    await Promise.resolve();

    // A's run comes back as transient after B's started: B's connection
    // stays tried, so a ready connection does not start B a second time.
    finishA("transient");
    await Promise.resolve();
    await Promise.resolve();
    current.fireReady();
    expect(runner.run).toHaveBeenCalledTimes(2);
  });

  it("tries again when the daemon could not be asked", async () => {
    runner.run.mockResolvedValueOnce("transient");
    device = "desktop-1";
    stop = watch();
    await Promise.resolve();
    await Promise.resolve();
    current.fireReady();
    expect(runner.run).toHaveBeenCalledTimes(2);
    current.fireReady();
    expect(runner.run).toHaveBeenCalledTimes(2);
  });
});

describe("the machine this desktop's own daemon is signed in as (ADR-100)", () => {
  it("is passed on only while the app talks to its own daemon", async () => {
    const { watchLocalComputerMachine } = await import("./computerSignIn");
    const reported = vi.fn();
    const listeners: ((ready: { daemonMachineId: string | null }) => void)[] = [];
    let attached = true;
    const stop = watchLocalComputerMachine({
      onReady: (listener) => {
        listeners.push(listener);
        return () => undefined;
      },
      attached: () => attached,
      report: reported,
    });
    for (const ready of listeners) ready({ daemonMachineId: "machine-1" });
    expect(reported).toHaveBeenLastCalledWith("machine-1");
    attached = false;
    for (const ready of listeners) ready({ daemonMachineId: "machine-2" });
    expect(reported).toHaveBeenLastCalledWith(null);
    stop();
  });

  it("seeds from an already-completed local handshake when a delayed watcher subscribes", async () => {
    const { watchLocalComputerMachine } = await import("./localDaemon");
    const reported = vi.fn();
    const stop = watchLocalComputerMachine({
      onReady: () => () => undefined,
      currentReady: () => ({ daemonMachineId: "machine-early" }),
      attached: () => true,
      report: reported,
    });
    expect(reported).toHaveBeenCalledWith("machine-early");
    stop();
  });

  it("retries loading boot watchers after a transient dynamic-import failure", async () => {
    vi.useFakeTimers();
    try {
      const { loadBootWatchers } = await import("@/bootWatchersLoader");
      const start = vi.fn();
      let attempts = 0;
      const stop = loadBootWatchers(async () => {
        attempts += 1;
        if (attempts === 1) throw new Error("chunk fetch failed");
        return { startBootWatchers: start };
      }, [50]);

      await Promise.resolve();
      await Promise.resolve();
      expect(attempts).toBe(1);
      expect(start).not.toHaveBeenCalled();

      await vi.advanceTimersByTimeAsync(50);
      expect(attempts).toBe(2);
      expect(start).toHaveBeenCalledTimes(1);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("a desktop that waits for approval (ADR-121)", () => {
  it("signs the computer in once, after the device is let in", async () => {
    // The app's session as the store holds it: signed in, but this device
    // waits for another device's approval.
    const state = {
      phase: "signed_in" as const,
      user: { id: "user-1" },
      connectUrl: TARGET.connectUrl,
      device: { id: "desktop-1" },
      waiting: [{ device_id: "desktop-1" }],
    } as unknown as Parameters<typeof signedInSessionKey>[0];
    const deps = fakes({
      target: vi.fn(() => computerSignInTarget(state, DAEMON)),
      relayStatus: vi
        .fn()
        .mockResolvedValueOnce(status({ state: "not_signed_in" }))
        .mockResolvedValue(status({ state: "connected" })),
    });
    const runner = createComputerSignIn(deps);
    // Every run the watcher starts, so the test can wait for each to end.
    const runs: Promise<unknown>[] = [];
    const watched: ComputerSignIn = {
      ...runner,
      run: (options) => {
        const run = runner.run(options);
        runs.push(run);
        return run;
      },
    };
    let storeListener: (() => void) | null = null;
    const stop = watchComputerSignIn(watched, {
      subscribe: (listener) => {
        storeListener = listener;
        return () => {
          storeListener = null;
        };
      },
      signedInSession: () => signedInSessionKey(state),
      onClientChange: () => () => {},
      current: () => ({ onReady: () => () => {} }) as unknown as ReinClient,
    });
    await Promise.all(runs);
    expect(runner.getPhase()).toEqual({ kind: "idle" });
    // The relay would refuse the grant approval while the device waits.
    expect(deps.start).not.toHaveBeenCalled();
    expect(deps.approve).not.toHaveBeenCalled();

    // Another device lets it in: the next account read empties the list.
    state.waiting = [];
    (storeListener as (() => void) | null)?.();
    await Promise.all(runs);
    expect(runner.getPhase().kind).toBe("reachable");
    expect(deps.start).toHaveBeenCalledTimes(1);
    expect(deps.approve).toHaveBeenCalledTimes(1);

    // Later reads of the same approved session do not start it again.
    (storeListener as (() => void) | null)?.();
    await Promise.all(runs);
    expect(deps.start).toHaveBeenCalledTimes(1);
    stop();
  });

  it("starts a fresh attempt when replace=true is requested during an in-flight non-replacing run", async () => {
    const gate: { release: (() => void) | null } = { release: null };
    const relayStatus = vi
      .fn()
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            gate.release = () => resolve(status({ state: "not_signed_in" }));
          }),
      )
      .mockResolvedValueOnce(status({ state: "not_signed_in" }))
      .mockResolvedValue(status({ state: "connected" }));
    const deps = fakes({ relayStatus });
    const runner = createComputerSignIn(deps);

    const first = runner.run({ replace: false, auto: true });
    await Promise.resolve();
    const second = runner.run({ replace: true });
    expect(second).not.toBe(first);

    gate.release?.();
    const [firstResult, secondResult] = await Promise.all([first, second]);
    expect(firstResult).toBe("stale");
    expect(secondResult).toBe("done");
    expect(deps.start).toHaveBeenCalledWith(
      expect.anything(),
      expect.objectContaining({ connect_url: TARGET.connectUrl, replace: true }),
    );
    expect(runner.getPhase().kind).toBe("reachable");
  });

  it("polls quickly first (200ms) instead of waiting a full second after approval", async () => {
    const delays: number[] = [];
    const deps = fakes({
      relayStatus: vi
        .fn()
        .mockResolvedValueOnce(status({ state: "not_signed_in" }))
        .mockResolvedValueOnce(status({ state: "connecting" }))
        .mockResolvedValue(status({ state: "connected" })),
      delay: vi.fn(async (ms: number) => {
        delays.push(ms);
      }),
    });
    const runner = createComputerSignIn(deps);
    await runner.run();
    expect(delays[0]).toBe(200);
    expect(delays[1]).toBe(500);
    expect(runner.getPhase().kind).toBe("reachable");
  });
});
