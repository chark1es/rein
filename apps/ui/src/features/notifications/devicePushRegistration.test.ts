// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

import type { ConnectClient } from "@/features/remote/connect";
import { remoteStore } from "@/features/remote/remoteStore";
import { setConnectClient } from "@/features/remote/session";

import { REGISTRATION_REFRESH_MS, registerDeviceAlerts } from "./devicePush";

type Shell = { permission: string; token: string; appVersion: string };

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
  it("registers nothing while notifications are off in the OS settings", async () => {
    stubShell({ permission: "denied" });
    signedIn();
    const relay = connect();
    await registerDeviceAlerts({ onlyIfChanged: true });
    expect(relay.registerPushDevice).not.toHaveBeenCalled();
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
