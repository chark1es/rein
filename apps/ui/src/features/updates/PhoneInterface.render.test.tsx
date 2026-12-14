// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import type { OtaBridge, OtaStatus } from "@/lib/platform/phoneOta";

vi.mock("@/lib/toast", () => ({ pushToast: vi.fn() }));

import { interfaceStatusLine, PhoneInterfaceRows } from "./PhoneInterface";
import { resetPhoneOtaForTests, startPhoneOta } from "./phoneOtaStore";

await ensureNamespaces(["settings"]);

function status(overrides: Partial<OtaStatus> = {}): OtaStatus {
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

function bridge(current: OtaStatus): OtaBridge {
  return {
    status: vi.fn(async () => current),
    check: vi.fn(async () => ({ outcome: "upToDate" as const, status: current })),
    applyNow: vi.fn(async () => undefined),
    markHealthy: vi.fn(async () => undefined),
  };
}

beforeEach(async () => {
  resetPhoneOtaForTests();
  window.localStorage.clear();
  await setLocalePreference("en");
});

afterEach(() => {
  cleanup();
  resetPhoneOtaForTests();
});

describe("PhoneInterfaceRows", () => {
  it("shows nothing when this build has interface updates off", async () => {
    await startPhoneOta(bridge(status({ enabled: false })));
    const { container } = render(<PhoneInterfaceRows />);
    expect(container.textContent).toBe("");
  });

  it("shows the version, the built-in interface and a check", async () => {
    const api = bridge(status());
    await startPhoneOta(api);
    render(<PhoneInterfaceRows />);
    expect(screen.getByText("2.3.0")).toBeTruthy();
    expect(screen.getByText("Built in")).toBeTruthy();
    expect(screen.getByRole("status").textContent).toBe("Not checked yet");
    fireEvent.click(screen.getByRole("button", { name: "Check for updates" }));
    expect(api.check).toHaveBeenCalledTimes(1);
    expect(await screen.findByText("You're up to date")).toBeTruthy();
  });

  it("names a downloaded interface and offers Restart for a staged one", async () => {
    const api = bridge(
      status({
        source: "ota",
        activeId: "1800000000-abcdef123456",
        activeCreatedAt: 1_800_000_000,
        pending: { id: "1900000000-123456abcdef", createdAt: 1_900_000_000, uiVersion: "2.3.0" },
      }),
    );
    await startPhoneOta(api);
    render(<PhoneInterfaceRows />);
    expect(screen.getByText(/^Update abcdef1 \(/)).toBeTruthy();
    expect(screen.getByRole("status").textContent).toBe(
      "An update is downloaded. Restart to use it.",
    );
    fireEvent.click(screen.getByRole("button", { name: "Restart" }));
    expect(api.applyNow).toHaveBeenCalledTimes(1);
  });

  it("says plainly when an update was rolled back or a check failed", () => {
    const base = { pending: null, outcome: null } as const;
    expect(interfaceStatusLine({ ...base, status: status({ rolledBack: "1-a" }) })).toBe(
      "An update didn't start, so the previous interface is back.",
    );
    expect(interfaceStatusLine({ ...base, status: status({ lastError: "offline" }) })).toBe(
      "Couldn't check for updates.",
    );
    expect(
      interfaceStatusLine({ ...base, status: status({ lastCheckAt: 1_000 }) }, 1_000 + 5_000),
    ).toBe("Checked just now");
  });
});
