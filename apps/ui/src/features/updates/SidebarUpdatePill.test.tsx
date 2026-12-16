// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { setLocalePreference } from "@/lib/i18n";
import type { AppUpdateBridge, AppUpdateState } from "@/lib/platform/appUpdate";
import { store } from "@/lib/store/appStore";

vi.mock("@/lib/toast", () => ({ pushToast: vi.fn() }));

/**
 * The local daemon's answers to the restart check: nothing running, and the
 * install hold taken (ADR-161) unless `installs` run.
 */
const daemon = vi.hoisted(() => ({ installs: 0 }));
const listThreads = vi.hoisted(() =>
  vi.fn(async (body: { type: string }): Promise<unknown> => {
    if (body.type === "hold_installs_for_restart") {
      return {
        type: "install_hold",
        held: daemon.installs === 0,
        installs_running: daemon.installs,
      };
    }
    if (body.type === "release_install_hold") return { type: "ack" };
    return { type: "threads", threads: [] };
  }),
);
vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  getClient: () => ({ request: listThreads }),
}));

import { AppUpdateRestartDialog } from "./AppUpdateRestartDialog";
import {
  applyUpdateState,
  connectAppUpdateBridgeForTests,
  holdAppRestart,
  requestAppRestart,
  resetAppUpdateStoreForTests,
} from "./appUpdateStore";
import { SidebarUpdatePill } from "./SidebarUpdatePill";

function state(overrides: Partial<AppUpdateState> = {}): AppUpdateState {
  return {
    enabled: true,
    status: "idle",
    currentVersion: "1.0.0",
    availableVersion: null,
    downloadedVersion: null,
    releaseNotes: null,
    downloadPercent: null,
    checkedAt: null,
    message: null,
    errorContext: null,
    canRetry: false,
    autoCheck: true,
    notAppliedVersion: null,
    revision: 0,
    ...overrides,
  };
}

const ready = state({
  status: "downloaded",
  availableVersion: "1.1.0",
  downloadedVersion: "1.1.0",
  downloadPercent: 100,
  canRetry: true,
});

function bridge(): AppUpdateBridge {
  return {
    state: vi.fn(async () => ready),
    check: vi.fn(async () => ready),
    download: vi.fn(async () => ready),
    install: vi.fn(async () => ready),
    setAuto: vi.fn(async () => ready),
    onState: vi.fn(async () => () => undefined),
  };
}

function pill(): string {
  return screen.getByRole("status").textContent ?? "";
}

beforeEach(() => {
  resetAppUpdateStoreForTests();
  daemon.installs = 0;
  // The local daemon is connected and idle unless a test says otherwise.
  const current = store.getState();
  store.setState({
    ...current,
    connection: { ...current.connection, status: "online" },
    loadingThreads: false,
    threads: {},
  });
});

afterEach(async () => {
  cleanup();
  resetAppUpdateStoreForTests();
  await setLocalePreference("en");
});

describe("SidebarUpdatePill", () => {
  it("never renders without the desktop shell", () => {
    applyUpdateState(ready);
    const { container } = render(<SidebarUpdatePill />);
    expect(container.innerHTML).toBe("");
  });

  it("renders nothing when there is nothing to do", () => {
    connectAppUpdateBridgeForTests(bridge());
    applyUpdateState(state({ status: "up-to-date" }));
    const { container } = render(<SidebarUpdatePill />);
    expect(container.innerHTML).toBe("");
  });

  it("shows the download progress", () => {
    connectAppUpdateBridgeForTests(bridge());
    applyUpdateState(
      state({ status: "downloading", availableVersion: "1.1.0", downloadPercent: 42 }),
    );
    render(<SidebarUpdatePill />);
    expect(pill()).toBe("Downloading update… 42%");
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("offers Restart to update once downloaded, in the accent", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(ready);
    render(<SidebarUpdatePill />);
    expect(pill()).toBe("rein 1.1.0 is readyRestart to update");
    const restart = screen.getByRole("button", { name: "Restart to update" });
    expect(restart.className).toContain("primary");
    fireEvent.click(restart);
    await vi.waitFor(() => expect(active.install).toHaveBeenCalledWith("1.1.0"));
  });

  it("disables Restart to update while Update all updates other machines", () => {
    connectAppUpdateBridgeForTests(bridge());
    applyUpdateState(ready);
    render(<SidebarUpdatePill />);
    let release = () => {};
    act(() => {
      release = holdAppRestart();
    });
    expect(pill()).toBe("Updating other machines firstRestart to update");
    const restart = screen.getByRole("button", { name: "Restart to update" }) as HTMLButtonElement;
    expect(restart.disabled).toBe(true);
    act(() => release());
    expect(pill()).toBe("rein 1.1.0 is readyRestart to update");
    expect(restart.disabled).toBe(false);
  });

  it("opens the release notes from the version", async () => {
    connectAppUpdateBridgeForTests(bridge());
    applyUpdateState({ ...ready, releaseNotes: "Faster restarts." });
    render(<SidebarUpdatePill />);
    fireEvent.click(screen.getByRole("button", { name: "rein 1.1.0 is ready" }));
    expect(await screen.findByText("Faster restarts.")).toBeTruthy();
  });

  it("says an update did not install from startup, and retries with a check", () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(state({ notAppliedVersion: "1.1.0", autoCheck: false }));
    render(<SidebarUpdatePill />);
    expect(pill()).toBe("Update 1.1.0 didn't installTry again");
    const retry = screen.getByRole("button", { name: "Try again" });
    expect(retry.className).toContain("secondary");
    fireEvent.click(retry);
    expect(active.check).toHaveBeenCalledTimes(1);
    expect(active.install).not.toHaveBeenCalled();
  });

  it("does not start a second check while one runs", () => {
    connectAppUpdateBridgeForTests(bridge());
    applyUpdateState(state({ notAppliedVersion: "1.1.0", status: "checking" }));
    render(<SidebarUpdatePill />);
    const retry = screen.getByRole("button", { name: "Try again" }) as HTMLButtonElement;
    expect(retry.disabled).toBe(true);
  });

  it("offers Restart to update once the retried download is ready", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState({ ...ready, notAppliedVersion: "1.1.0" });
    render(<SidebarUpdatePill />);
    expect(pill()).toBe("Update 1.1.0 didn't installRestart to update");
    fireEvent.click(screen.getByRole("button", { name: "Restart to update" }));
    await vi.waitFor(() => expect(active.install).toHaveBeenCalledWith("1.1.0"));
  });

  it("asks in neutral words when this computer's turns are unknown", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(ready);
    const current = store.getState();
    store.setState({ ...current, connection: { ...current.connection, status: "offline" } });
    render(<AppUpdateRestartDialog />);
    await act(() => requestAppRestart());
    // Nothing could be counted: the question names installs too (GPT r4 P2).
    expect(
      screen.getByText(
        "Running agents on this computer will stop, and rein comes back on 1.1.0. Any agent install or update running here stops halfway too, and won't resume on its own.",
      ),
    ).toBeTruthy();
    expect(active.install).not.toHaveBeenCalled();
  });

  /**
   * GPT r4 P2: a Codex turn runs while another device installs OpenCode
   * here. The turn pauses and continues; the install does not, and the
   * question says so before the person agrees.
   */
  it("names a running install next to a turn that continues", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(ready);
    daemon.installs = 1;
    listThreads.mockResolvedValueOnce({
      type: "threads",
      threads: [{ active_turn_id: "turn_a" }],
    } as never);
    store.setState({ ...store.getState(), continueAfterRestart: true });
    render(<AppUpdateRestartDialog />);
    await act(() => requestAppRestart());
    expect(
      screen.getByText(
        "1 thread is running. It pauses while rein restarts. On 1.1.0 it continues on its own, or waits for you to press Continue if it can’t. 1 agent install is running here too. Restarting stops it halfway, and it won't resume on its own.",
      ),
    ).toBeTruthy();
    expect(active.install).not.toHaveBeenCalled();
    // The count came from the hold request; the daemon refused it, so
    // nothing is left to give back.
    const types = listThreads.mock.calls.map(([body]) => body.type);
    expect(types).toContain("hold_installs_for_restart");
    await act(() => setLocalePreference("ja"));
    expect(
      screen.getByText(
        "1 件のスレッドが実行中です。rein の再起動中は一時停止します。1.1.0 では、ほとんどは自動で続行し、残りは「続行」を押すまで待機します。このコンピューターでは 1 件のエージェントのインストールも実行中です。再起動すると途中で停止し、自動では再開しません。",
      ),
    ).toBeTruthy();
  });

  it("says the restart stops an agent install running on this computer", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(ready);
    daemon.installs = 1;
    render(<AppUpdateRestartDialog />);
    await act(() => requestAppRestart());
    expect(
      screen.getByText(
        "1 agent install is running on this computer. Restarting stops it halfway, and rein comes back on 1.1.0.",
      ),
    ).toBeTruthy();
    expect(active.install).not.toHaveBeenCalled();
  });

  it("says running turns pause when this computer continues them", async () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(ready);
    listThreads.mockResolvedValueOnce({
      type: "threads",
      threads: [{ active_turn_id: "turn_a" }, { active_turn_id: "turn_b" }],
    } as never);
    store.setState({ ...store.getState(), continueAfterRestart: true });
    render(<AppUpdateRestartDialog />);
    await act(() => requestAppRestart());
    expect(
      screen.getByText(
        "2 threads are running. They pause while rein restarts. On 1.1.0, most continue on their own; the rest wait for you to press Continue.",
      ),
    ).toBeTruthy();
    expect(active.install).not.toHaveBeenCalled();
  });

  it("words the not-installed notice in every language", async () => {
    connectAppUpdateBridgeForTests(bridge());
    applyUpdateState(state({ notAppliedVersion: "1.1.0" }));
    render(<SidebarUpdatePill />);
    await act(() => setLocalePreference("es"));
    expect(pill()).toBe("La actualización 1.1.0 no se instalóVolver a intentarlo");
    await act(() => setLocalePreference("ja"));
    expect(pill()).toBe("アップデート 1.1.0 はインストールされませんでしたもう一度試す");
    await act(() => setLocalePreference("zh-CN"));
    expect(pill()).toBe("更新 1.1.0 未能安装再试一次");
  });

  it("retries a failed download with a quiet button", () => {
    const active = bridge();
    connectAppUpdateBridgeForTests(active);
    applyUpdateState(
      state({ status: "available", availableVersion: "1.1.0", errorContext: "download" }),
    );
    render(<SidebarUpdatePill />);
    expect(pill()).toBe("rein 1.1.0 did not downloadRetry");
    const retry = screen.getByRole("button", { name: "Retry" });
    expect(retry.className).toContain("secondary");
    fireEvent.click(retry);
    expect(active.download).toHaveBeenCalled();
  });

  it("reports a failed install with a retry", () => {
    connectAppUpdateBridgeForTests(bridge());
    applyUpdateState({ ...ready, errorContext: "install" });
    render(<SidebarUpdatePill />);
    expect(pill()).toBe("rein 1.1.0 did not installTry again");
  });

  it("words every state in the active language", async () => {
    connectAppUpdateBridgeForTests(bridge());
    applyUpdateState(ready);
    render(<SidebarUpdatePill />);
    await act(() => setLocalePreference("es"));
    expect(pill()).toBe("rein 1.1.0 está listaReiniciar para actualizar");
    await act(() => setLocalePreference("ja"));
    expect(pill()).toBe("rein 1.1.0 の準備ができました再起動してアップデート");
  });
});
