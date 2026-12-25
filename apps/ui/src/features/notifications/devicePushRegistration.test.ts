// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

import type { ConnectClient } from "@/features/remote/connect";
import { remoteStore } from "@/features/remote/remoteStore";
import { setConnectClient } from "@/features/remote/session";

import {
  deviceFinishedAlertsEnabled,
  REGISTRATION_REFRESH_MS,
  registerDeviceAlerts,
  setDeviceFinishedAlerts,
} from "./devicePush";

type Shell = { permission: string; token: string; appVersion: string; clears?: boolean };

/** An Android shell whose permission, token and version a test can change. */
function stubShell(initial: Partial<Shell> = {}): Shell {
  const shell: Shell = { permission: "granted", token: "token-1", appVersion: "2.7.0", ...initial };
  vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
    "Mozilla/5.0 (Linux; Android 14; Pixel 8)",
  );
  vi.stubGlobal("__TAURI_INTERNALS__", {
    invoke: vi.fn(async (command: string) => {
      if (command === "push_token") return shell.token;
      if (command !== "push_status") return null;
      return {
        available: true,
        permission: shell.permission,
        token: shell.token,
        channel: true,
        appVersion: shell.appVersion,
        clears: shell.clears,
      };
    }),
  });
  return shell;
}

function connect(deviceId = "device-1") {
  const registerPushDevice = vi.fn(async () => undefined);
  const deregisterPushDevice = vi.fn(async () => undefined);
  setConnectClient({
    device: { id: deviceId },
    registerPushDevice,
    deregisterPushDevice,
    pushStatus: vi.fn(async () => ({ configured: true, devices: 1, registered: true })),
  } as unknown as ConnectClient);
  return { registerPushDevice, deregisterPushDevice };
}

afterEach(() => {
  setConnectClient(null);
  window.localStorage.clear();
  remoteStore.setState({ ...remoteStore.getState(), phase: "loading" });
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function signedIn(): void {
  window.localStorage.setItem("rein.push.deviceAlerts", "1");
  remoteStore.setState({ ...remoteStore.getState(), phase: "signed_in" });
}

describe("phone alert registration follows the OS permission (ADR-221)", () => {
  it("removes a phone an older build registered, once, after the update", async () => {
    // Today's build registered this phone with the OS permission denied and
    // stored no record of it: nothing here says a row exists on Connect.
    stubShell({ permission: "denied" });
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).not.toHaveBeenCalled();
    expect(relay.deregisterPushDevice).toHaveBeenCalledOnce();
    expect(relay.deregisterPushDevice).toHaveBeenCalledWith("device-1");
    expect(window.localStorage.getItem("rein.push.deregisterPending")).toBeNull();

    // Later launches and foregrounds while still denied send nothing.
    await registerDeviceAlerts({ onlyIfChanged: true });
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.deregisterPushDevice).toHaveBeenCalledOnce();
    expect(relay.registerPushDevice).not.toHaveBeenCalled();
  });

  it("retries a removal Connect did not confirm on the next visit", async () => {
    stubShell({ permission: "denied" });
    signedIn();
    const relay = connect();
    relay.deregisterPushDevice.mockRejectedValueOnce(new Error("offline"));
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.deregisterPushDevice).toHaveBeenCalledOnce();
    expect(window.localStorage.getItem("rein.push.deregisterPending")).toBe("1");

    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.deregisterPushDevice).toHaveBeenCalledTimes(2);
    expect(window.localStorage.getItem("rein.push.deregisterPending")).toBeNull();

    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.deregisterPushDevice).toHaveBeenCalledTimes(2);
  });

  it("leaves Connect alone while denied with the switch off", async () => {
    stubShell({ permission: "denied" });
    remoteStore.setState({ ...remoteStore.getState(), phase: "signed_in" });
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.deregisterPushDevice).not.toHaveBeenCalled();
  });

  it("removes this phone from Connect once the OS permission is turned off", async () => {
    const shell = stubShell();
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledOnce();

    shell.permission = "denied";
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledOnce();
    expect(relay.deregisterPushDevice).toHaveBeenCalledWith("device-1");
    expect(window.localStorage.getItem("rein.push.deregisterPending")).toBeNull();

    // Allowed again: the phone is registered again at once.
    shell.permission = "granted";
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(2);

    // Turned off again: that new registration is removed too.
    shell.permission = "denied";
    await registerDeviceAlerts({ onlyIfChanged: true });
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.deregisterPushDevice).toHaveBeenCalledTimes(2);
  });

  it("does not register before the person was asked", async () => {
    stubShell({ permission: "default" });
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).not.toHaveBeenCalled();
  });
});

describe("phone alert registration is sent only when something changed (ADR-221)", () => {
  it("sends an unchanged registration once, then again only after a day", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    stubShell();
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledOnce();

    vi.setSystemTime(Date.now() + REGISTRATION_REFRESH_MS);
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(2);
  });

  it("sends again when the clock was set back past the last send", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    stubShell();
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledOnce();

    vi.setSystemTime(Date.now() - 60 * 60 * 1000);
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(2);
    // The send stored the corrected time, so the skip applies again.
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(2);
  });

  it("sends a rotated token, a new app version or another device at once", async () => {
    const shell = stubShell();
    signedIn();
    let relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    shell.token = "token-2";
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(2);
    expect(relay.registerPushDevice).toHaveBeenLastCalledWith(
      expect.objectContaining({ token: "token-2" }),
    );

    shell.appVersion = "2.8.0";
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(3);

    relay = connect("device-2");
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledOnce();
  });

  it("never stores the push token itself", async () => {
    stubShell({ token: "token-secret-shape" });
    signedIn();
    connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    const stored = window.localStorage.getItem("rein.push.lastRegistration") ?? "";
    expect(stored).not.toBe("");
    expect(stored).not.toContain("token-secret-shape");
  });

  it("always sends when the person turns the switch on", async () => {
    stubShell();
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    await registerDeviceAlerts();
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(2);
  });
});

describe("muting finished alerts (ADR-269)", () => {
  it("asks for every alert until the person mutes finished ones", async () => {
    stubShell();
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenLastCalledWith(
      expect.objectContaining({ finished: true }),
    );
  });

  it("sends the choice at once, and an unchanged one not again", async () => {
    stubShell();
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });

    expect((await setDeviceFinishedAlerts(false)).error).toBeNull();
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(2);
    expect(relay.registerPushDevice).toHaveBeenLastCalledWith(
      expect.objectContaining({ finished: false }),
    );
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(2);

    await setDeviceFinishedAlerts(true);
    expect(relay.registerPushDevice).toHaveBeenLastCalledWith(
      expect.objectContaining({ finished: true }),
    );
  });

  it("keeps a choice Connect did not take, says why, and sends it on the next visit", async () => {
    stubShell();
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });

    relay.registerPushDevice.mockRejectedValueOnce(new Error("offline"));
    expect((await setDeviceFinishedAlerts(false)).error).toBe("offline");
    expect(deviceFinishedAlertsEnabled()).toBe(false);

    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(3);
    expect(relay.registerPushDevice).toHaveBeenLastCalledWith(
      expect.objectContaining({ finished: false }),
    );
  });

  it("tells Connect the build clears notifications only when the shell says so", async () => {
    const shell = stubShell();
    signedIn();
    const relay = connect();
    // A newer interface in an older shell, which would show the frame.
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenLastCalledWith(
      expect.objectContaining({ clears: false }),
    );
    shell.clears = true;
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).toHaveBeenCalledTimes(2);
    expect(relay.registerPushDevice).toHaveBeenLastCalledWith(
      expect.objectContaining({ clears: true }),
    );
  });

  it("registers nothing while Device notifications are off", async () => {
    stubShell();
    remoteStore.setState({ ...remoteStore.getState(), phase: "signed_in" });
    const relay = connect();
    await setDeviceFinishedAlerts(false);
    expect(relay.registerPushDevice).not.toHaveBeenCalled();
    expect(deviceFinishedAlertsEnabled()).toBe(false);
  });
});
