import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const grant = vi.hoisted(() => ({
  polls: 0,
  // The next poll's answer; a test resolves it when it wants.
  answer: null as null | ((value: unknown) => void),
}));

vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: vi.fn(),
  navigate: vi.fn(),
  getState: () => ({ focus: null, elsewhere: {}, connection: { status: "offline" } }),
  restartConnection: vi.fn(),
}));

vi.mock("./connect", async (original) => ({
  ...(await original<typeof import("./connect")>()),
  deviceRegistration: vi.fn(async () => ({ name: "test", kind: "web" })),
  startDeviceGrant: vi.fn(async () => ({
    grant_id: "grant_1",
    user_code: "ABCD-EFGH",
    verification_uri: "https://id.example/device",
    verification_uri_complete: "https://id.example/device?user_code=ABCD-EFGH",
    expires_in: 600,
    interval: 1,
  })),
  pollDeviceGrant: vi.fn(() => {
    grant.polls += 1;
    return new Promise((resolve) => {
      grant.answer = resolve;
    });
  }),
}));

import { pollDeviceGrant, startDeviceGrant } from "./connect";
import { cancelLogin, getRemoteState, signInWithDeviceCode } from "./remoteStore";

const APPROVED = {
  status: "approved",
  tokens: { access_token: "a", refresh_token: "r", expires_in: 3600 },
  user: { id: "u_1", email: "someone@example.com", display_name: "Someone" },
  device: { id: "dev_1", name: "test" },
};

beforeEach(() => {
  vi.useFakeTimers();
  grant.polls = 0;
  grant.answer = null;
  vi.stubGlobal("window", { localStorage: undefined, location: { search: "" } });
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("cancelling a device-code sign-in", () => {
  it("stops polling the grant", async () => {
    await signInWithDeviceCode("orbit");
    expect(getRemoteState().login?.userCode).toBe("ABCD-EFGH");
    cancelLogin();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(grant.polls).toBe(0);
    expect(getRemoteState().login).toBeNull();
  });

  it("ignores an approval that arrives after cancel", async () => {
    await signInWithDeviceCode("orbit");
    await vi.advanceTimersByTimeAsync(1_000);
    expect(grant.polls).toBe(1);
    cancelLogin();
    grant.answer?.(APPROVED);
    await vi.advanceTimersByTimeAsync(5_000);
    const state = getRemoteState();
    expect(state.user).toBeNull();
    expect(state.phase).toBe("signed_out");
    expect(grant.polls).toBe(1);
  });

  it("ignores a slow startDeviceGrant that resolves after cancel", async () => {
    type StartResp = Awaited<ReturnType<typeof startDeviceGrant>>;
    const gate: { resolve: ((value: StartResp) => void) | null } = { resolve: null };
    vi.mocked(startDeviceGrant).mockImplementationOnce(
      () =>
        new Promise<StartResp>((resolve) => {
          gate.resolve = resolve;
        }),
    );
    const pending = signInWithDeviceCode("orbit");
    await vi.advanceTimersByTimeAsync(0);
    expect(gate.resolve).not.toBeNull();
    cancelLogin();
    gate.resolve?.({
      grant_id: "grant_late",
      user_code: "LATE-CODE",
      verification_uri: "https://id.example/device",
      verification_uri_complete: "https://id.example/device?user_code=LATE-CODE",
      expires_in: 600n,
      interval: 1n,
    });
    expect(await pending).toBeNull();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(getRemoteState().login).toBeNull();
    expect(getRemoteState().phase).toBe("signed_out");
    expect(grant.polls).toBe(0);
  });

  it("retries transient poll errors and clears login on terminal poll failure", async () => {
    vi.mocked(pollDeviceGrant)
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockRejectedValueOnce(Object.assign(new Error("unavailable"), { status: 503 }))
      .mockRejectedValueOnce(Object.assign(new Error("bad grant"), { status: 400 }));
    await signInWithDeviceCode("orbit");
    expect(getRemoteState().login?.grantId).toBe("grant_1");

    // First poll: network error -> stays waiting for retry (backoff to 2s)
    await vi.advanceTimersByTimeAsync(1_000);
    expect(getRemoteState().login?.grantId).toBe("grant_1");
    expect(getRemoteState().phase).toBe("signing_in");

    // Second poll: 503 -> stays waiting for retry (backoff to 4s)
    await vi.advanceTimersByTimeAsync(2_000);
    expect(getRemoteState().login?.grantId).toBe("grant_1");
    expect(getRemoteState().phase).toBe("signing_in");

    // Third poll: terminal 400 -> surfaces error AND clears login so UI leaves DeviceCodePanel
    await vi.advanceTimersByTimeAsync(4_000);
    expect(getRemoteState().phase).toBe("error");
    expect(getRemoteState().login).toBeNull();
    expect(getRemoteState().busy).toBeNull();
  });
});
