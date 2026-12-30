// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { remoteStore } from "@/features/remote/remoteStore";
import type { MachineSummary, ProtoError } from "@/gen";
import type { ConnectionSnapshot } from "@/lib/client/types";

const mock = vi.hoisted(() => ({
  state: {
    connection: {} as Record<string, unknown>,
    noComputer: false,
    localHostId: "host_atlas" as string | null,
    hosts: { host_atlas: { host_id: "host_atlas", name: "atlas" } } as Record<string, unknown>,
    lastSyncAt: null as number | null,
    savedData: null as { savedAt: number; hostKey: string } | null,
    ui: { layout: { sidebarOpen: true } },
  },
  reconnectNow: vi.fn(),
  wakeForPresence: vi.fn(),
  navigate: vi.fn(),
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  getClient: () => ({ reconnectNow: mock.reconnectNow, wakeForPresence: mock.wakeForPresence }),
  navigate: mock.navigate,
}));

import { APP_VERSION } from "@/lib/client/client";
import { diagnoseConnection } from "@/lib/client/connectionStatus";
import { clientProto, protoError } from "@/lib/client/errors";
import { setLocalePreference } from "@/lib/i18n";
import { OfflineBanner } from "./OfflineBanner";
import { sidebarSpeaksFor } from "./useConnectionProblem";

/** The current mock connection, diagnosed as the shell would. */
function diagnosed() {
  return diagnoseConnection({
    snapshot: mock.state.connection as unknown as ConnectionSnapshot,
    deviceOnline: true,
    remote: null,
  });
}

const initialRemote = remoteStore.getState();

function connection(next: Partial<ConnectionSnapshot>): void {
  mock.state.connection = {
    status: "degraded",
    attempt: 1,
    transport: "encrypted",
    lastConnectedAt: null,
    lastEventAt: null,
    latencyMs: null,
    error: null,
    // Down long enough that reconnecting is no longer just loading.
    downSince: Date.now() - 60_000,
    nextRetryAt: null,
    lastClose: null,
    ...next,
  };
}

function machine(online: boolean, extra: Record<string, unknown> = {}): MachineSummary {
  return {
    id: "m_atlas",
    name: "atlas",
    online,
    last_seen: null,
    daemon_device_id: null,
    hosts: [],
    addresses: [],
    ...extra,
  } as MachineSummary;
}

function remote(next: Partial<ReturnType<typeof remoteStore.getState>> = {}): void {
  remoteStore.setState({
    ...initialRemote,
    phase: "signed_in",
    active: {
      connectUrl: "https://connect.example",
      machineId: "m_atlas",
      machineName: "atlas",
      daemonNoiseKey: "00",
      addresses: [],
      online: true,
      relay: true,
    },
    activeMachineId: "m_atlas",
    ...next,
  });
}

let onLine = true;

beforeEach(() => {
  connection({});
  mock.state.noComputer = false;
  mock.state.lastSyncAt = null;
  mock.state.savedData = null;
  mock.state.ui.layout.sidebarOpen = true;
  mock.reconnectNow.mockClear();
  mock.navigate.mockClear();
  mock.wakeForPresence.mockClear();
  onLine = true;
  Object.defineProperty(window.navigator, "onLine", { configurable: true, get: () => onLine });
});

afterEach(async () => {
  cleanup();
  remoteStore.setState(initialRemote);
  vi.useRealTimers();
  await act(() => setLocalePreference("system"));
});

const text = () => screen.getByRole("status").textContent;

describe("connection banner (ADR-092)", () => {
  it("names the computer it cannot reach and retries on request", () => {
    connection({ error: clientProto("internal", "noAnswer") });
    render(<OfflineBanner />);
    expect(text()).toBe("Can't reach atlas · retrying");
    fireEvent.click(screen.getByRole("button", { name: "Retry now" }));
    expect(mock.reconnectNow).toHaveBeenCalled();
  });

  it("leaves the first ten seconds of reconnecting to the loading toast", async () => {
    vi.useFakeTimers();
    connection({ downSince: Date.now() });
    render(<OfflineBanner />);
    expect(screen.queryByRole("status")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(9_900));
    expect(screen.queryByRole("status")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(200));
    expect(text()).toBe("Can't reach atlas · retrying");
  });

  it("names a relay restart only once it takes too long", async () => {
    vi.useFakeTimers();
    connection({ downSince: Date.now(), lastClose: { code: 1012, reason: "relay_restarting" } });
    render(<OfflineBanner />);
    await act(() => vi.advanceTimersByTimeAsync(9_900));
    expect(screen.queryByRole("status")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(200));
    expect(text()).toBe("Reconnecting to atlas · retrying");
  });

  it("says this device is offline at once, with no action, showing saved threads", () => {
    onLine = false;
    connection({ downSince: Date.now() });
    mock.state.lastSyncAt = new Date(2026, 11, 6, 9, 41).getTime();
    // Beside the thread list (the sidebar hidden, so the banner speaks).
    mock.state.ui.layout.sidebarOpen = false;
    render(<OfflineBanner beside="threads" />);
    expect(text()).toBe("This device is offline · showing threads from 09:41");
    expect(screen.queryByRole("button", { name: "Retry now" })).toBeNull();
  });

  it("leaves the stale last error out when this device is offline", () => {
    onLine = false;
    connection({ error: clientProto("internal", "noAnswer") });
    render(<OfflineBanner />);
    fireEvent.click(screen.getByRole("button", { name: "Details" }));
    const details = screen.getByRole("region", { name: "Connection details" }).textContent;
    expect(details).toContain("Reasonnetwork");
    expect(details).not.toContain("Last error");
  });

  it("dates the saved threads after a problem, and leaves a first connect to the toast", () => {
    const savedAt = new Date(2026, 11, 6, 13, 58).getTime();
    mock.state.ui.layout.sidebarOpen = false;
    mock.state.savedData = { savedAt, hostKey: "host" };
    // A first connect: nothing is wrong yet, but the list is the saved copy.
    connection({ status: "connecting", attempt: 0, downSince: null });
    const { rerender } = render(<OfflineBanner beside="threads" />);
    expect(screen.queryByRole("status")).toBeNull();

    // A problem says it after its headline, instead of the last sync time.
    onLine = false;
    mock.state.lastSyncAt = new Date(2026, 11, 6, 9, 41).getTime();
    connection({ downSince: Date.now() });
    rerender(<OfflineBanner beside="threads" />);
    expect(text()).toBe("This device is offline · showing saved threads from 13:58");

    // Online, the reconcile is a moment away: no line.
    onLine = true;
    connection({ status: "online", downSince: null });
    rerender(<OfflineBanner beside="threads" />);
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("leaves saved threads unmentioned above pages that show no threads", () => {
    mock.state.savedData = { savedAt: new Date(2026, 11, 6, 13, 58).getTime(), hostKey: "host" };
    connection({ status: "connecting", attempt: 0, downSince: null });
    const { rerender } = render(<OfflineBanner beside="surface" />);
    expect(screen.queryByRole("status")).toBeNull();
    onLine = false;
    mock.state.lastSyncAt = new Date(2026, 11, 6, 9, 41).getTime();
    connection({ downSince: Date.now() });
    rerender(<OfflineBanner beside="surface" />);
    expect(text()).toBe("This device is offline");
  });

  it("says the computer is offline, and since when, from rein-connect's presence", () => {
    remote({
      linkedMachines: [
        machine(false, { last_seen_at: new Date(2026, 11, 6, 14, 2).toISOString() }),
      ],
    });
    render(<OfflineBanner />);
    expect(text()).toBe("atlas is offline · since 14:02 · retrying");
  });

  it("omits 'since' when the relay does not say", () => {
    remote({ machines: [machine(false)] });
    render(<OfflineBanner />);
    expect(text()).toBe("atlas is offline · retrying");
  });

  it("blames rein-connect when it does not answer", () => {
    remote({ relayReachable: false });
    render(<OfflineBanner />);
    expect(text()).toBe("Can't reach rein-connect · retrying");
  });

  it("asks the person to sign in again, and takes them there", () => {
    remote({ phase: "signed_out" });
    connection({ status: "degraded", downSince: Date.now() });
    render(<OfflineBanner />);
    // Blocked: no grace period, no "retrying".
    expect(text()).toBe("Sign in again to reach atlas");
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect(mock.navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "settings",
      path: "/settings/account",
    });
  });

  it("sends a refused device to Settings", () => {
    connection({ status: "offline", error: clientProto("unauthorized", "unauthorized") });
    render(<OfflineBanner />);
    expect(text()).toBe("atlas no longer accepts this device");
    fireEvent.click(screen.getByRole("button", { name: "Open settings" }));
    expect(mock.navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "settings",
      path: "/settings/hosts",
    });
  });

  it("opens details with steps, the hops and the facts, and copies them", async () => {
    const writeText = vi.fn(() => Promise.resolve());
    Object.defineProperty(window.navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    remote({ relayReachable: true });
    connection({ error: clientProto("internal", "noAnswer"), attempt: 3 });
    render(<OfflineBanner />);
    const toggle = screen.getByRole("button", { name: "Details" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");

    const details = screen.getByRole("region", { name: "Connection details" });
    expect(details.textContent).toContain("Make sure atlas is awake and rein is running on it.");
    // The path names the hop that stopped, and what was reached before it.
    expect(details.textContent).toContain(
      "PathThis device (reached)rein-connect (reached)atlas (stopped here)",
    );
    expect(details.textContent).toContain("Reasonhost_unreachable");
    expect(details.textContent).toContain("Attempts3");
    expect(details.textContent).toContain(`App version${APP_VERSION}`);

    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Copy details" }));
    });
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("Can't reach atlas"));
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("Reason: host_unreachable"));
    expect(screen.getByRole("button", { name: "Copied" })).toBeTruthy();
  });

  it("relabels in the active language, a daemon's own error included", async () => {
    connection({ status: "offline", error: protoError("unauthorized", "token revoked", null) });
    render(<OfflineBanner />);
    await act(() => setLocalePreference("es"));
    expect(text()).toBe("atlas ya no acepta este dispositivo");
    await act(() => setLocalePreference("ja"));
    expect(text()).toBe("atlas はこのデバイスを受け付けなくなりました");
    fireEvent.click(screen.getByRole("button", { name: "詳細" }));
    expect(screen.getByRole("region", { name: "接続の詳細" }).textContent).toContain(
      "token revoked",
    );
  });

  it("leaves a stopped connection beside the thread list to the sidebar's notice", () => {
    connection({ status: "offline", error: clientProto("internal", "offline") });
    const { rerender } = render(<OfflineBanner beside="threads" />);
    expect(screen.queryByRole("status")).toBeNull();
    mock.state.ui.layout.sidebarOpen = false;
    rerender(<OfflineBanner beside="threads" />);
    expect(text()).toBe("Can't reach atlas");
  });

  it("says a blocked reason beside the thread list even with the sidebar open", () => {
    mock.state.ui.layout.sidebarOpen = true;
    connection({
      status: "offline",
      error: clientProto("unauthorized", "unauthorized"),
      lastClose: { code: 4401, reason: "bad token" },
    });
    const { rerender } = render(<OfflineBanner beside="threads" />);
    expect(text()).toBe("atlas no longer accepts this device · its threads are hidden here");
    expect(screen.getByRole("button", { name: "Open settings" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Details" })).toBeTruthy();
    // The sidebar's generic notice stands down for it: one place only.
    expect(sidebarSpeaksFor(diagnosed(), "offline")).toBe(false);

    connection({
      status: "offline",
      error: clientProto("unsupported", "unsupportedVersion"),
      lastClose: { code: 4402, reason: "unsupported" },
    });
    rerender(<OfflineBanner beside="threads" />);
    expect(text()).toBe("atlas runs a rein version this app can't use");
    expect(screen.getByRole("button", { name: "Retry now" })).toBeTruthy();
  });

  it("words a 4403 from a switched-off computer as switched off, with Open settings", () => {
    connection({
      status: "offline",
      error: clientProto("forbidden", "relayHostDisabled"),
      lastClose: { code: 4403, reason: "host disabled" },
    });
    render(<OfflineBanner />);
    expect(text()).toBe("atlas is switched off");
    expect(screen.getByRole("button", { name: "Open settings" })).toBeTruthy();
  });

  it("says nothing while online, during a first connect, or with no computer", () => {
    connection({ status: "online", downSince: null });
    const { rerender } = render(<OfflineBanner />);
    expect(screen.queryByRole("status")).toBeNull();
    connection({ status: "connecting", attempt: 0, downSince: null });
    rerender(<OfflineBanner />);
    expect(screen.queryByRole("status")).toBeNull();
    connection({ error: clientProto("internal", "noAnswer") as ProtoError });
    mock.state.noComputer = true;
    rerender(<OfflineBanner />);
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("can be put away for one problem, and speaks up for the next (ADR-299)", () => {
    connection({ error: clientProto("internal", "noAnswer") as ProtoError });
    const { rerender } = render(<OfflineBanner />);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByRole("status")).toBeNull();
    // Still the same outage: it stays away.
    connection({ error: clientProto("internal", "noAnswer") as ProtoError, attempt: 9 });
    rerender(<OfflineBanner />);
    expect(screen.queryByRole("status")).toBeNull();
    // The link came back and dropped again.
    connection({ status: "online", downSince: null });
    rerender(<OfflineBanner />);
    connection({ error: clientProto("internal", "noAnswer") as ProtoError });
    rerender(<OfflineBanner />);
    expect(screen.queryByRole("status")).not.toBeNull();
  });

  it("shows a problem that was put away again once another has taken its place", () => {
    connection({ error: clientProto("internal", "noAnswer") as ProtoError });
    const { rerender } = render(<OfflineBanner />);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    onLine = false;
    rerender(<OfflineBanner />);
    expect(text()).toBe("This device is offline");
    onLine = true;
    rerender(<OfflineBanner />);
    expect(text()).toBe("Can't reach atlas · retrying");
  });

  it("wakes the client the moment rein-connect says the computer is back", () => {
    remote({ machines: [machine(false)] });
    render(<OfflineBanner />);
    expect(mock.wakeForPresence).not.toHaveBeenCalled();
    act(() => remote({ machines: [machine(true)] }));
    expect(mock.wakeForPresence).toHaveBeenCalledTimes(1);
  });
});
