// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import type { AppUpdateBridge, AppUpdateState } from "@/lib/platform/appUpdate";

vi.mock("@/lib/toast", () => ({ pushToast: vi.fn() }));
// "Update all" also updates every machine's harnesses (ADR-161); not under test here.
vi.mock("@/features/harnesses/fleetHarnessStore", () => ({
  updateHarnessesEverywhere: async () => undefined,
}));
vi.mock("@/lib/store/appStore", () => ({
  useApp: <T,>(selector: (state: { serverVersion: string | null }) => T) =>
    selector({ serverVersion: "1.0.0" }),
  getState: () => ({ threads: {} }),
}));

import { AboutSettings } from "./AboutSettings";
import {
  applyUpdateState,
  connectAppUpdateBridgeForTests,
  resetAppUpdateStoreForTests,
} from "./appUpdateStore";

await ensureNamespaces(["settings"]);

const ready: AppUpdateState = {
  enabled: true,
  status: "downloaded",
  currentVersion: "1.0.0",
  availableVersion: "1.1.0",
  downloadedVersion: "1.1.0",
  releaseNotes: null,
  downloadPercent: 100,
  checkedAt: null,
  message: null,
  errorContext: null,
  canRetry: true,
  autoCheck: true,
  notAppliedVersion: null,
  revision: 1,
};

function bridge(): AppUpdateBridge {
  return {
    state: vi.fn(async () => ready),
    check: vi.fn(async () => ({ ...ready, revision: 2 })),
    download: vi.fn(async () => ready),
    install: vi.fn(async () => ready),
    setAuto: vi.fn(async () => ready),
    onState: vi.fn(async () => () => undefined),
  };
}

beforeEach(async () => {
  resetAppUpdateStoreForTests();
  await setLocalePreference("en");
});

afterEach(() => {
  cleanup();
  resetAppUpdateStoreForTests();
});

describe("AboutSettings", () => {
  it("retries an update that did not install with a check", () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState({
      ...ready,
      status: "idle",
      availableVersion: null,
      downloadedVersion: null,
      downloadPercent: null,
      notAppliedVersion: "1.1.0",
      autoCheck: false,
    });
    render(<AboutSettings />);

    expect(screen.getByRole("status").textContent).toBe("Update 1.1.0 didn't install");
    const retry = screen.getByRole("button", { name: "Try again" });
    expect(retry.className).toContain("secondary");
    fireEvent.click(retry);
    expect(active.check).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: "Restart to update" })).toBeNull();
  });

  it("keeps Check for updates next to Restart to update once a download is ready", () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(ready);
    render(<AboutSettings />);

    const restart = screen.getByRole("button", { name: "Restart to update" });
    const check = screen.getByRole("button", { name: "Check for updates" });
    expect(restart.className).toContain("primary");
    expect(check.className).toContain("secondary");
    expect((check as HTMLButtonElement).disabled).toBe(false);

    fireEvent.click(check);
    expect(active.check).toHaveBeenCalledTimes(1);
    expect(active.install).not.toHaveBeenCalled();
  });
});
