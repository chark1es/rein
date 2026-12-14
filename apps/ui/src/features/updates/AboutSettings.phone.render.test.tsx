// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import type { OtaBridge, OtaStatus } from "@/lib/platform/phoneOta";

vi.mock("@/lib/toast", () => ({ pushToast: vi.fn() }));
vi.mock("@/lib/store/appStore", () => ({
  useApp: <T,>(selector: (state: { serverVersion: string | null }) => T) =>
    selector({ serverVersion: "2.3.0" }),
  getState: () => ({ threads: {} }),
}));
// The phone shell, without a Tauri webview.
vi.mock("@/lib/platform/appUpdate", async (original) => ({
  ...(await original<typeof import("@/lib/platform/appUpdate")>()),
  updateShell: () => "mobile",
}));
vi.mock("@/features/hostUpdates/HostUpdates", () => ({ OtherMachinesField: () => null }));

import { AboutSettings } from "./AboutSettings";
import { resetPhoneOtaForTests, startPhoneOta } from "./phoneOtaStore";

await ensureNamespaces(["settings"]);

function bridge(enabled: boolean): OtaBridge {
  const status: OtaStatus = {
    enabled,
    appVersion: "2.3.0",
    fingerprint: enabled ? "f".repeat(64) : null,
    source: "embedded",
    activeId: null,
    activeCreatedAt: null,
    pending: null,
    lastCheckAt: null,
    lastError: null,
    checking: false,
    rolledBack: null,
  };
  return {
    status: vi.fn(async () => status),
    check: vi.fn(async () => ({ outcome: "upToDate" as const, status })),
    applyNow: vi.fn(async () => undefined),
    markHealthy: vi.fn(async () => undefined),
  };
}

beforeEach(async () => {
  resetPhoneOtaForTests();
  await setLocalePreference("en");
});

afterEach(() => {
  cleanup();
  resetPhoneOtaForTests();
});

describe("About on the phone", () => {
  it("says the interface also updates on its own when interface updates are on", async () => {
    await startPhoneOta(bridge(true));
    render(<AboutSettings />);
    expect(
      screen.getByText(
        "The app updates through the App Store and Google Play. Its interface also updates on its own.",
      ),
    ).toBeTruthy();
    expect(screen.getByText("Interface")).toBeTruthy();
    expect(
      screen.queryByText("Mobile updates come through the App Store and Google Play."),
    ).toBeNull();
  });

  it("keeps the store-only sentence on a build without interface updates", async () => {
    await startPhoneOta(bridge(false));
    render(<AboutSettings />);
    expect(
      screen.getByText("Mobile updates come through the App Store and Google Play."),
    ).toBeTruthy();
    expect(screen.queryByText("Interface")).toBeNull();
  });
});
