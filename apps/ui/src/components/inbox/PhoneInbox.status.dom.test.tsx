// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import { PhoneConnectionStatus } from "@/components/shell/PhoneConnectionStatus";
import { Toaster } from "@/components/ui/sonner";
import { clientProto } from "@/lib/client/errors";
import type { ConnectionSnapshot } from "@/lib/client/types";
import * as appStore from "@/lib/store/appStore";
import { emptySlice, getState, store } from "@/lib/store/appStore";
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
  vi.restoreAllMocks();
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
  render(
    <>
      <Toaster />
      <PhoneConnectionStatus threadsOnScreen />
      <PhoneInbox />
    </>,
  );
}

describe("the phone connection icon", () => {
  it("keeps the recovery action and diagnostics behind the icon", async () => {
    show({ status: "offline", error: clientProto("unauthorized", "unauthorized") });
    expect(screen.queryByRole("button", { name: "Open settings" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "atlas no longer accepts this device" }));
    const details = (await screen.findByRole("region", { name: "Connection details" })).textContent;
    expect(details).toContain("Pair this device with atlas again from Settings → Hosts & devices.");
    expect(details).toContain("Reasonauth_expired");
    fireEvent.click(screen.getByRole("button", { name: "Open settings" }));
    expect(getState().ui.route).toMatchObject({ path: "/settings/hosts" });
  });

  it("offers Retry now when the client stopped retrying", async () => {
    show({ status: "offline" });
    fireEvent.click(screen.getByRole("button", { name: "Can't reach atlas" }));
    expect(await screen.findByRole("button", { name: "Retry now" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(
      screen.getByRole("button", { name: "Can't reach atlas" }).getAttribute("aria-expanded"),
    ).toBe("false");
  });

  it("distinguishes a device without network from a machine still reconnecting", async () => {
    onLine = false;
    show({ error: clientProto("internal", "noAnswer") });
    fireEvent.click(screen.getByRole("button", { name: "This device is offline" }));
    expect(await screen.findByRole("region", { name: "Connection details" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Retry now" })).toBeNull();
  });

  it("shows the saved time on demand during the first connection", async () => {
    store.setState({
      ...getState(),
      savedData: { savedAt: new Date(2026, 11, 6, 13, 58).getTime(), hostKey: "h" },
    });
    show({ status: "connecting", lastConnectedAt: null, downSince: null, error: null });
    const icon = screen.getByRole("button", { name: "Connecting to atlas" });
    expect(icon.querySelector(".animate-spin")).toBeTruthy();
    expect(screen.queryByText(/Showing saved threads/)).toBeNull();
    fireEvent.click(icon);
    expect(await screen.findByText("Showing saved threads from 13:58")).toBeTruthy();
  });

  it("names the background computer while its saved inbox is catching up", async () => {
    const other = emptySlice();
    store.setState({
      ...getState(),
      machines: {
        asleep: {
          key: "asleep",
          name: "Laptop",
          kind: "account",
          machineId: "laptop",
          alwaysOn: false,
        },
        other: { key: "other", name: "orion", kind: "account", machineId: "other", alwaysOn: true },
      },
      elsewhere: {
        asleep: { ...other, connection: { ...other.connection, status: "degraded" } },
        other: {
          ...other,
          loadingThreads: false,
          connection: { ...other.connection, status: "connecting" },
          savedData: { savedAt: new Date(2026, 11, 6, 13, 58).getTime(), hostKey: "other" },
        },
      },
    });
    show({ status: "online" });
    fireEvent.click(screen.getByRole("button", { name: "Connecting to orion" }));
    expect(await screen.findByText("Showing saved threads from 13:58")).toBeTruthy();
    const { asleep, other: orion } = getState().elsewhere;
    if (!asleep || !orion) throw new Error("missing test machine");
    const online = { ...orion, connection: { ...orion.connection, status: "online" as const } };
    act(() => store.setState({ ...getState(), elsewhere: { asleep, other: online } }));
    expect(document.querySelector(".q-ph-connection .animate-spin")).toBeTruthy();
    act(() =>
      store.setState({
        ...getState(),
        elsewhere: { asleep, other: { ...online, savedData: null } },
      }),
    );
    expect(document.querySelector(".q-ph-connection")).toBeNull();
  });

  it("offers to retry the list when the machine connects but refreshing saved threads fails", async () => {
    const retry = vi.spyOn(appStore, "retryThreadList").mockImplementation(() => {});
    store.setState({
      ...getState(),
      savedData: { savedAt: new Date(2026, 11, 6, 13, 58).getTime(), hostKey: "h" },
      threadsError: clientProto("internal", "noAnswer"),
    });
    show({ status: "online" });
    const icon = screen.getByRole("button", { name: "Couldn’t refresh threads · atlas" });
    expect(icon.querySelector(".animate-spin")).toBeNull();
    fireEvent.click(icon);
    expect(await screen.findByText("Showing saved threads from 13:58")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry now" }));
    expect(retry).toHaveBeenCalledWith(getState().focus);
    act(() => store.setState({ ...getState(), loadingThreads: true }));
    expect(document.querySelector(".q-ph-connection .animate-spin")).toBeTruthy();
    act(() =>
      store.setState({ ...getState(), loadingThreads: false, savedData: null, threadsError: null }),
    );
    expect(document.querySelector(".q-ph-connection")).toBeNull();
  });

  it("leaves the header in place for a drop that heals within a second", async () => {
    vi.useFakeTimers();
    show({ status: "degraded", downSince: Date.now(), lastConnectedAt: Date.now() - 5000 });
    await act(() => vi.advanceTimersByTimeAsync(750));
    expect(document.querySelector(".q-ph-connection")).toBeNull();
    act(() =>
      store.setState({ ...getState(), connection: { ...getState().connection, status: "online" } }),
    );
    await act(() => vi.advanceTimersByTimeAsync(500));
    expect(document.querySelector(".q-ph-connection")).toBeNull();
  });

  it("signals a pending list even after the machine is online without a saved list", () => {
    show({ status: "online" });
    act(() => store.setState({ ...getState(), loadingThreads: true }));
    expect(
      screen
        .getByRole("button", { name: "Refreshing threads · atlas" })
        .querySelector(".animate-spin"),
    ).toBeTruthy();
    act(() => store.setState({ ...getState(), loadingThreads: false }));
    expect(document.querySelector(".q-ph-connection")).toBeNull();
  });

  it("offers retry for the background computer after a long outage", () => {
    const other = emptySlice();
    store.setState({
      ...getState(),
      machines: {
        other: { key: "other", name: "orion", kind: "account", machineId: "other", alwaysOn: true },
      },
      elsewhere: {
        other: {
          ...other,
          connection: { ...other.connection, status: "degraded", downSince: Date.now() - 30000 },
          lastSyncAt: new Date(2026, 11, 6, 13, 58).getTime(),
        },
      },
    });
    const reconnectNow = vi.fn();
    const client = vi
      .spyOn(appStore, "clientFor")
      .mockReturnValue({ reconnectNow } as unknown as ReturnType<typeof appStore.getClient>);
    show({ status: "online" });
    fireEvent.click(screen.getByRole("button", { name: "Can't reach orion" }));
    expect(screen.getByText(/Showing saved threads from 13:58/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry now" }));
    expect(client).toHaveBeenCalledWith("other");
    expect(reconnectNow).toHaveBeenCalledOnce();
  });

  it("keeps long retries in the nav row and clears the icon on recovery", async () => {
    vi.useFakeTimers();
    show({ downSince: Date.now(), lastConnectedAt: Date.now() - 10_000 });
    await act(() => vi.advanceTimersByTimeAsync(60_000));
    const icon = screen.getByRole("button", { name: "Reconnecting to atlas" });
    expect(icon.querySelector(".animate-spin")).toBeTruthy();
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
    act(() =>
      store.setState({ ...getState(), connection: { ...getState().connection, status: "online" } }),
    );
    expect(document.querySelector(".q-ph-connection")).toBeNull();
  });
});
