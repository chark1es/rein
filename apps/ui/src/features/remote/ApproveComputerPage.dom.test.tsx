// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { StrictMode } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import "@/lib/i18n";
import { getState as getAppState } from "@/lib/store/appStore";
import { installPopupStubs, stubPhoneLayout } from "@/test/popups";
import { getRemoteState, remoteStore } from "./remoteStore";

const client = vi.hoisted(() => ({
  lookupDeviceGrant: vi.fn(),
  approveDeviceGrantByCode: vi.fn(),
}));

vi.mock("./session", async (original) => ({
  ...(await original<typeof import("./session")>()),
  currentConnectClient: () => client,
  loadConnectClient: async () => client,
}));

import { ApproveComputerPage } from "./ApproveComputerPage";

await ensureNamespaces(["pairing", "settings"]);

beforeAll(installPopupStubs);
afterEach(cleanup);

beforeEach(() => {
  client.lookupDeviceGrant.mockReset();
  client.approveDeviceGrantByCode.mockReset();
  window.history.replaceState(null, "", "/approve?code=g795-s6kt");
  remoteStore.setState({
    ...getRemoteState(),
    phase: "signed_in",
    user: { id: "user-1", email: "me@example.com", display_name: null, avatar_url: null },
    machines: [],
  });
});

const grant = {
  grant_id: "grant-1",
  machine_name: "build-box",
  platform: "linux",
  user_code: "G795-S6KT",
  expires_at: new Date(Date.now() + 5 * 60_000).toISOString(),
};

const renderPage = () =>
  render(
    <StrictMode>
      <ApproveComputerPage />
    </StrictMode>,
  );

describe("approving a computer from the link `reind up` printed (ADR-121)", () => {
  it("looks the link's code up, shows the computer, and approves it", async () => {
    client.lookupDeviceGrant.mockResolvedValue(grant);
    client.approveDeviceGrantByCode.mockResolvedValue({
      device: { machine_id: "machine-1" },
    });
    await act(async () => {
      renderPage();
    });
    expect(client.lookupDeviceGrant).toHaveBeenCalledWith("G795-S6KT");
    expect(screen.getByText("build-box")).toBeTruthy();
    expect(screen.getByText("G795-S6KT")).toBeTruthy();
    expect(screen.getByText(/Only approve a computer you just set up yourself/)).toBeTruthy();

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Approve build-box" }));
    });
    expect(client.approveDeviceGrantByCode).toHaveBeenCalledWith("G795-S6KT");
    expect(screen.getByText("build-box is approved")).toBeTruthy();
  });

  it("says so when no computer waits with the code", async () => {
    client.lookupDeviceGrant.mockRejectedValue(
      Object.assign(new Error("nope"), { code: "grant_not_found", status: 404 }),
    );
    await act(async () => {
      renderPage();
    });
    expect(screen.getByRole("alert").textContent).toContain(
      "No computer is waiting with that code",
    );
    expect(client.approveDeviceGrantByCode).not.toHaveBeenCalled();
  });

  it("asks a signed-out person to sign in first", () => {
    remoteStore.setState({ ...getRemoteState(), phase: "signed_out", user: null });
    renderPage();
    expect(screen.getByText("Sign in to your rein account first.")).toBeTruthy();
    expect(client.lookupDeviceGrant).not.toHaveBeenCalled();
  });

  it("has a back button to Account & relay on a phone, where it is a pushed screen", () => {
    stubPhoneLayout(true);
    try {
      renderPage();
      fireEvent.click(screen.getByRole("button", { name: "Account & relay" }));
      expect(getAppState().ui.route).toMatchObject({ path: "/settings/account" });
    } finally {
      stubPhoneLayout(false);
    }
  });

  it("has no phone nav on a desktop", () => {
    renderPage();
    expect(screen.queryByRole("button", { name: "Account & relay" })).toBeNull();
  });

  it("ignores a stale lookup response when the page unmounts before it lands", async () => {
    let resolveLookup: ((value: typeof grant) => void) | null = null;
    client.lookupDeviceGrant.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveLookup = resolve;
        }),
    );
    const view = renderPage();
    await act(async () => {
      await Promise.resolve();
    });
    expect(client.lookupDeviceGrant).toHaveBeenCalled();
    view.unmount();
    await act(async () => {
      resolveLookup?.(grant);
      await Promise.resolve();
    });
    // No unhandled rejection or state update on unmounted component.
    expect(client.approveDeviceGrantByCode).not.toHaveBeenCalled();
  });
});
