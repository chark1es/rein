// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import { clientProto } from "@/lib/client/errors";
import type { ConnectionSnapshot } from "@/lib/client/types";
import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { PhoneInbox } from "./PhoneInbox";

const initial = getState();
let onLine = true;

beforeAll(installPopupStubs);
beforeEach(() => {
  onLine = true;
  Object.defineProperty(window.navigator, "onLine", { configurable: true, get: () => onLine });
});
afterEach(() => {
  cleanup();
  store.setState(initial);
  vi.useRealTimers();
});

/** The phone inbox on a computer named atlas, with this connection. */
function show(connection: Partial<ConnectionSnapshot>): void {
  store.setState({
    ...getState(),
    noComputer: false,
    loadingThreads: false,
    localHostId: "host_atlas",
    hosts: {
      host_atlas: {
        host_id: "host_atlas",
        name: "atlas",
      } as ReturnType<typeof getState>["hosts"][string],
    },
    connection: {
      ...getState().connection,
      status: "degraded",
      attempt: 2,
      downSince: Date.now() - 5_000,
      ...connection,
    },
    ui: { ...getState().ui, route: { kind: "inbox" } },
  });
  render(<PhoneInbox />);
}

describe("the phone inbox's connection line per reason (ADR-092)", () => {
  it("names a refused device and offers Open settings", () => {
    show({ status: "offline", error: clientProto("unauthorized", "unauthorized") });
    expect(screen.getByRole("status").textContent).toBe("atlas no longer accepts this device");
    fireEvent.click(screen.getByRole("button", { name: "Open settings" }));
    expect(getState().ui.route).toMatchObject({ path: "/settings/hosts" });
  });

  it("shows Details with the steps for a refused device", () => {
    show({ status: "offline", error: clientProto("unauthorized", "unauthorized") });
    const toggle = screen.getByRole("button", { name: "Details" });
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(toggle.textContent).toBe("Hide details");
    const details = screen.getByRole("region", { name: "Connection details" }).textContent;
    expect(details).toContain("Pair this device with atlas again from Settings → Hosts & devices.");
    expect(details).toContain("Reasonauth_expired");
  });

  it("says this device is offline with no action and no stale last error", () => {
    onLine = false;
    show({ error: clientProto("internal", "noAnswer") });
    expect(screen.getByRole("status").textContent).toBe(
      "This device is offline, showing saved threads",
    );
    expect(screen.queryByRole("button", { name: "Retry now" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Details" }));
    const details = screen.getByRole("region", { name: "Connection details" }).textContent;
    expect(details).toContain("Reasonnetwork");
    expect(details).not.toContain("Last error");
  });

  it("gives a relay restart its quiet grace before naming it", async () => {
    vi.useFakeTimers();
    show({
      downSince: Date.now(),
      lastClose: { code: 1012, reason: "relay_restarting" },
    });
    expect(screen.queryByRole("status")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(3_500));
    expect(screen.queryByRole("status")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(600));
    expect(screen.getByRole("status").textContent).toBe("Reconnecting to atlas, retrying");
    expect(screen.getByRole("button", { name: "Retry now" })).toBeTruthy();
  });
});
