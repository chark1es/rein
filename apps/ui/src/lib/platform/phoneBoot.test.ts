// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * The phone app's start (ADR-083): it always opens on home, draws nothing in
 * front of React, and still consumes every kind of `rein://` link.
 */

const ANDROID_USER_AGENT =
  "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Mobile Safari/537.36";

const ACTIVE_REMOTE = JSON.stringify({
  connectUrl: "https://relay.example",
  machineId: "m-atlas",
  machineName: "atlas",
  daemonNoiseKey: "ab".repeat(32),
  addresses: ["relay:https://relay.example"],
  online: true,
  relay: true,
});

beforeEach(() => {
  vi.resetModules();
  window.localStorage.clear();
  window.history.replaceState({}, "", "/");
  document.body.innerHTML = "";
});

afterEach(() => {
  vi.unstubAllGlobals();
});

/** Boots the platform layer as the Android app, with these cold-start links. */
async function bootPhone(links: string[] = []) {
  vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(ANDROID_USER_AGENT);
  const writes = new Map<string, string>();
  const invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => {
    if (command === "deep_link_current") return links;
    if (command === "push_take_pending_link") return { url: null };
    if (command === "secret_get") return { value: writes.get(String(args?.key)) ?? null };
    if (command === "secret_set") {
      writes.set(String(args?.key), String(args?.value));
      return null;
    }
    return null;
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  // The adapter reads the shell once when it loads, so import after the stub.
  const mobile = await import("./mobile");
  await mobile.preparePlatform();
  return { invoke, writes };
}

/** Nothing outside React: no overlay, no form, no field. */
function expectNoPairingUi(): void {
  expect(document.getElementById("rein-connect")).toBeNull();
  expect(document.querySelectorAll("input, form, button")).toHaveLength(0);
}

describe("a phone with a rein-connect machine", () => {
  it("opens on home and reconnects to it, with no pairing screen", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    await bootPhone();
    expectNoPairingUi();

    const { readBootConfig } = await import("@/lib/client/config");
    const { needsComputer } = await import("./phoneStart");
    expect(readBootConfig().remote).toBe(true);
    expect(needsComputer(readBootConfig())).toBe(false);
    const { getState } = await import("@/lib/store/appStore");
    expect(getState().ui.route).toEqual({ kind: "inbox" });
  });
});

describe("a phone with nothing configured", () => {
  it("opens on the empty home and dials nothing", async () => {
    const sockets = vi.fn();
    vi.stubGlobal("WebSocket", sockets);
    await bootPhone();
    expectNoPairingUi();

    const { getState, startConnection } = await import("@/lib/store/appStore");
    startConnection();
    expect(getState().noComputer).toBe(true);
    expect(getState().loadingThreads).toBe(false);
    expect(getState().ui.route).toEqual({ kind: "inbox" });
    expect(sockets).not.toHaveBeenCalled();
  });
});

describe("cold-start links on the phone", () => {
  it("hands a rein-connect pairing to the remote store and opens Add a computer", async () => {
    const link = "rein://pair?c=https%3A%2F%2Frelay.example&m=m-orion&k=bW9jaw";
    await bootPhone([link]);
    expectNoPairingUi();
    const { takeConnectPair } = await import("./pending");
    expect(takeConnectPair()).toBe(link);
    const { getState } = await import("@/lib/store/appStore");
    expect(getState().ui.route).toEqual({ kind: "placeholder", surface: "add", path: "/add" });
  });

  it("keeps a direct LAN/Tailscale pairing for the client bootstrap", async () => {
    const link = "rein://pair?e=ws%3A%2F%2F192.168.1.24%3A47800&d=abcd&p=one-time";
    await bootPhone([link]);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBe(link);
    const { readBootConfig } = await import("@/lib/client/config");
    const { needsComputer } = await import("./phoneStart");
    expect(needsComputer(readBootConfig())).toBe(false);
  });

  it("stores a daemon URL and token from the emulator script's link", async () => {
    const { writes } = await bootPhone([
      "rein://connect?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=tok-123",
    ]);
    expect(writes.get("rein.token")).toBe("tok-123");
    expect(JSON.parse(writes.get("rein.pairing") ?? "{}")).toEqual({
      daemon: "ws://127.0.0.1:47800/ws",
      token: "tok-123",
    });
  });

  it("keeps a sign-in callback for the remote store", async () => {
    await bootPhone(["rein://callback?code=c-1&state=s-1"]);
    const { takeOidcCallback } = await import("./pending");
    expect(takeOidcCallback()).toEqual({ code: "c-1", state: "s-1" });
  });
});

describe("warm links on the phone", () => {
  it("commits a daemon link and says so when a link is broken", async () => {
    const { writes } = await bootPhone();
    window.dispatchEvent(
      new CustomEvent("rein-deep-link", {
        detail: ["rein://connect?daemon=ws%3A%2F%2F10.0.2.2%3A47800%2Fws&token=warm"],
      }),
    );
    await vi.waitFor(() => expect(writes.get("rein.token")).toBe("warm"));

    window.dispatchEvent(
      new CustomEvent("rein-deep-link", { detail: ["rein://connect?daemon=ws%3A%2F%2Fx"] }),
    );
    const { lastToast } = await import("@/test/toasts");
    await vi.waitFor(() =>
      expect(lastToast()).toMatchObject({
        title: "Couldn't use that link",
        description:
          "This pairing link has no daemon address or token. Copy the whole link from the host again.",
      }),
    );
    expectNoPairingUi();
  });
});
