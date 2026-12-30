// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { setLocalePreference } from "@/lib/i18n";
import {
  OTA_STAGED_EVENT,
  type OtaBridge,
  type OtaStatus,
  phoneOtaBridge,
  shortBundleId,
} from "@/lib/platform/phoneOta";
import { pushToast } from "@/lib/toast";

vi.mock("@/lib/toast", () => ({ pushToast: vi.fn() }));
vi.mock("@/lib/drafts", () => ({ flushDrafts: vi.fn() }));

import { flushDrafts } from "@/lib/drafts";
import {
  noteLinkArrived,
  OTA_APPLY_AWAY_MS,
  OTA_APPLY_DELAY_MS,
} from "@/lib/platform/otaSafeApply";

import {
  applyPhoneOta,
  checkPhoneOta,
  resetPhoneOtaForTests,
  startPhoneOta,
  usePhoneOta,
} from "./phoneOtaStore";

function otaStatus(overrides: Partial<OtaStatus> = {}): OtaStatus {
  return {
    enabled: true,
    appVersion: "2.3.0",
    fingerprint: "f".repeat(64),
    source: "embedded",
    activeId: null,
    activeCreatedAt: null,
    pending: null,
    lastCheckAt: null,
    lastError: null,
    checking: false,
    rolledBack: null,
    ...overrides,
  };
}

const staged = (id: string) => ({ id, createdAt: 1_800_000_000, uiVersion: "2.3.0" });

function fakeBridge(status: () => OtaStatus): OtaBridge & {
  markHealthy: ReturnType<typeof vi.fn>;
  applyNow: ReturnType<typeof vi.fn>;
} {
  return {
    status: vi.fn(async () => status()),
    check: vi.fn(async () => ({ outcome: "staged" as const, status: status() })),
    applyNow: vi.fn(async () => undefined),
    markHealthy: vi.fn(async () => undefined),
  };
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

beforeEach(async () => {
  resetPhoneOtaForTests();
  window.localStorage.clear();
  vi.mocked(pushToast).mockClear();
  await setLocalePreference("en");
});

afterEach(() => {
  resetPhoneOtaForTests();
});

describe("phone interface updates", () => {
  it("confirms the running interface as soon as the app has rendered", async () => {
    const bridge = fakeBridge(() => otaStatus());
    await startPhoneOta(bridge);
    expect(bridge.markHealthy).toHaveBeenCalledTimes(1);
    // Starting again (a re-render, StrictMode) does not repeat it.
    await startPhoneOta(bridge);
    expect(bridge.markHealthy).toHaveBeenCalledTimes(1);
  });

  it("waits for the core thread chunk to resolve before confirming OTA probation", async () => {
    const bridge = fakeBridge(() => otaStatus());
    let resolveReady!: () => void;
    const readyPromise = new Promise<void>((resolve) => {
      resolveReady = resolve;
    });
    const boot = startPhoneOta(bridge, () => readyPromise);
    await flush();
    expect(bridge.markHealthy).not.toHaveBeenCalled();

    resolveReady();
    await boot;
    expect(bridge.markHealthy).toHaveBeenCalledTimes(1);
  });

  it("leaves the OTA bundle on probation when the core thread chunk fails to load", async () => {
    const bridge = fakeBridge(() => otaStatus());
    await startPhoneOta(bridge, () => Promise.reject(new Error("chunk evaluation failed")));
    expect(bridge.markHealthy).not.toHaveBeenCalled();
    expect(bridge.status).toHaveBeenCalledTimes(1);
  });

  it("announces each staged update once, also across reloads", async () => {
    let current = otaStatus({ pending: staged("1800000000-abcdef123456") });
    const bridge = fakeBridge(() => current);
    await startPhoneOta(bridge);
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(vi.mocked(pushToast).mock.calls[0]?.[0]).toMatchObject({
      title: "An update is ready",
      action: { label: "Restart" },
    });

    // The shell announces the same staging again: no second toast.
    window.dispatchEvent(new CustomEvent(OTA_STAGED_EVENT, { detail: current.pending?.id }));
    await flush();
    expect(pushToast).toHaveBeenCalledTimes(1);

    // A reload of the page: the stored id keeps it quiet.
    resetPhoneOtaForTests();
    await startPhoneOta(fakeBridge(() => current));
    expect(pushToast).toHaveBeenCalledTimes(1);

    // A newer staged update is news.
    current = otaStatus({ pending: staged("1900000000-123456abcdef") });
    window.dispatchEvent(new CustomEvent(OTA_STAGED_EVENT, { detail: current.pending?.id }));
    await flush();
    expect(pushToast).toHaveBeenCalledTimes(2);
  });

  it("announces an update staged before the page listened, from its first read", async () => {
    // The shell staged it and raised its event while the page was still
    // booting: nobody heard the event.
    window.dispatchEvent(new CustomEvent(OTA_STAGED_EVENT, { detail: "1800000000-abcdef123456" }));
    const bridge = fakeBridge(() => otaStatus({ pending: staged("1800000000-abcdef123456") }));
    await startPhoneOta(bridge);
    expect(pushToast).toHaveBeenCalledTimes(1);
  });

  it("announces an update staged between listening and the first read once", async () => {
    let current = otaStatus();
    const bridge = fakeBridge(() => current);
    // Staging completes while the app confirms its interface: after the
    // listener is in place, before the status is read.
    bridge.markHealthy.mockImplementationOnce(async () => {
      current = otaStatus({ pending: staged("1800000000-abcdef123456") });
      window.dispatchEvent(new CustomEvent(OTA_STAGED_EVENT, { detail: current.pending?.id }));
    });
    await startPhoneOta(bridge);
    await flush();
    expect(pushToast).toHaveBeenCalledTimes(1);
  });

  it("announces once even when storage is unavailable", async () => {
    const getItem = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    try {
      const current = otaStatus({ pending: staged("1800000000-abcdef123456") });
      await startPhoneOta(fakeBridge(() => current));
      window.dispatchEvent(new CustomEvent(OTA_STAGED_EVENT, { detail: current.pending?.id }));
      await flush();
      expect(pushToast).toHaveBeenCalledTimes(1);
    } finally {
      getItem.mockRestore();
      setItem.mockRestore();
    }
  });

  it("does not toast an update found by a check the person started in About", async () => {
    let current = otaStatus();
    const bridge = fakeBridge(() => current);
    await startPhoneOta(bridge);
    current = otaStatus({ pending: staged("1800000000-abcdef123456") });
    await checkPhoneOta();
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("restarts into the staged update, and says so when it cannot", async () => {
    const bridge = fakeBridge(() => otaStatus({ pending: staged("1800000000-abcdef123456") }));
    window.localStorage.setItem("rein.ota.announced", "1800000000-abcdef123456");
    await startPhoneOta(bridge);
    await applyPhoneOta();
    expect(bridge.applyNow).toHaveBeenCalledTimes(1);

    bridge.applyNow.mockRejectedValueOnce(new Error("no interface update is ready"));
    resetPhoneOtaForTests();
    await startPhoneOta(bridge);
    await applyPhoneOta();
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ variant: "error", title: "Couldn't restart into the update." }),
    );
  });

  it("has no bridge off the phone", () => {
    expect(phoneOtaBridge()).toBeNull();
    expect(typeof usePhoneOta).toBe("function");
  });

  it("shortens a bundle id to its commit", () => {
    expect(shortBundleId("1800000000-abcdef123456")).toBe("abcdef1");
    expect(shortBundleId("odd")).toBe("odd");
  });
});

describe("switching to a staged interface at a safe return (WP39)", () => {
  let visibility: DocumentVisibilityState = "visible";
  let clock = 1_000_000;

  beforeEach(() => {
    visibility = "visible";
    clock = 1_000_000;
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => visibility,
    });
    vi.spyOn(Date, "now").mockImplementation(() => clock);
    vi.mocked(flushDrafts).mockClear();
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  /** Lets the return's short wait run out, and what follows settle. */
  const settle = () => vi.advanceTimersByTimeAsync(OTA_APPLY_DELAY_MS);

  function away(ms: number): void {
    visibility = "hidden";
    document.dispatchEvent(new Event("visibilitychange"));
    clock += ms;
    visibility = "visible";
    document.dispatchEvent(new Event("visibilitychange"));
  }

  it("writes drafts, then switches on its own once the app was away a while", async () => {
    const order: string[] = [];
    const bridge = fakeBridge(() => otaStatus({ pending: staged("1800000000-abcdef0123") }));
    bridge.applyNow.mockImplementation(async () => {
      order.push("apply");
    });
    vi.mocked(flushDrafts).mockImplementation(() => {
      order.push("flush");
    });
    await startPhoneOta(bridge);

    away(OTA_APPLY_AWAY_MS - 1);
    await settle();
    expect(bridge.applyNow).not.toHaveBeenCalled();

    away(OTA_APPLY_AWAY_MS);
    await settle();
    expect(order).toEqual(["flush", "apply"]);
    expect(bridge.applyNow).toHaveBeenCalledWith({ automatic: true });
    // Nothing to tell the person when it could not switch.
    expect(pushToast).not.toHaveBeenCalledWith(expect.objectContaining({ variant: "error" }));
  });

  it("leaves the page alone when the person begins to type while the shell answers", async () => {
    const bridge = fakeBridge(() => otaStatus({ pending: staged("1800000000-abcdef0123") }));
    await startPhoneOta(bridge);
    let answer: (status: OtaStatus) => void = () => undefined;
    vi.mocked(bridge.status).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const asked = vi.mocked(bridge.status).mock.calls.length;
    away(OTA_APPLY_AWAY_MS);
    await settle();
    expect(bridge.status).toHaveBeenCalledTimes(asked + 1);
    document.dispatchEvent(new Event("keydown"));
    answer(otaStatus({ pending: staged("1800000000-abcdef0123") }));
    await settle();
    expect(flushDrafts).not.toHaveBeenCalled();
    expect(bridge.applyNow).not.toHaveBeenCalled();
    // Nothing of that is left at the next return.
    away(OTA_APPLY_AWAY_MS);
    await settle();
    expect(bridge.applyNow).toHaveBeenCalledTimes(1);
  });

  it("does nothing at a return when no update is staged", async () => {
    const bridge = fakeBridge(() => otaStatus());
    await startPhoneOta(bridge);
    away(OTA_APPLY_AWAY_MS);
    await settle();
    expect(bridge.applyNow).not.toHaveBeenCalled();
    expect(flushDrafts).not.toHaveBeenCalled();
  });

  it("stays quiet when the shell holds the update back", async () => {
    const bridge = fakeBridge(() => otaStatus({ pending: staged("1800000000-abcdef0123") }));
    bridge.applyNow.mockRejectedValue("the interface update will be tried again later");
    await startPhoneOta(bridge);
    vi.mocked(pushToast).mockClear();
    away(OTA_APPLY_AWAY_MS);
    await settle();
    expect(bridge.applyNow).toHaveBeenCalledTimes(1);
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("leaves the page alone when a link or notification tap comes with the return", async () => {
    const bridge = fakeBridge(() => otaStatus({ pending: staged("1800000000-abcdef0123") }));
    await startPhoneOta(bridge);
    // The link lands a moment after the page shows again.
    away(OTA_APPLY_AWAY_MS);
    noteLinkArrived();
    await settle();
    expect(bridge.applyNow).not.toHaveBeenCalled();
    // ... or just before it does.
    visibility = "hidden";
    document.dispatchEvent(new Event("visibilitychange"));
    clock += OTA_APPLY_AWAY_MS;
    noteLinkArrived();
    visibility = "visible";
    document.dispatchEvent(new Event("visibilitychange"));
    await settle();
    expect(bridge.applyNow).not.toHaveBeenCalled();
    // A plain return later applies.
    away(OTA_APPLY_AWAY_MS);
    await settle();
    expect(bridge.applyNow).toHaveBeenCalledTimes(1);
  });
});
