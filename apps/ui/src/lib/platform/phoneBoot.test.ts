// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  BAD_ENDPOINT_DIRECT_LINK,
  DIRECT_LINK,
  FRAGMENT_DIRECT_LINK,
  TRUNCATED_DIRECT_LINK,
} from "@/test/directPairingWasm";

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", async () =>
  (await import("@/test/directPairingWasm")).fakeTransportWasm(),
);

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
  window.sessionStorage.clear();
  window.history.replaceState({}, "", "/");
  document.body.innerHTML = "";
});

afterEach(() => {
  vi.unstubAllGlobals();
});

/**
 * Boots the platform layer as the Android app, with these cold-start links.
 * Pass the `writes` of an earlier boot to reload the same app: the native
 * store keeps its values, and the shell still answers with its launch link.
 */
async function bootPhone(
  links: string[] = [],
  writes = new Map<string, string>(),
  { appLoaded = false }: { appLoaded?: boolean } = {},
) {
  vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(ANDROID_USER_AGENT);
  const invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => {
    if (command === "deep_link_current") return links;
    if (command === "push_take_pending_link") return { url: null };
    // The shell answers the bare value, `Option<String>` from Rust.
    if (command === "secret_get") return writes.get(String(args?.key)) ?? null;
    if (command === "secret_set") {
      writes.set(String(args?.key), String(args?.value));
      return null;
    }
    if (command === "secret_delete") {
      writes.delete(String(args?.key));
      return null;
    }
    return null;
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  // `main.tsx` imports the app, and with it the remote store, before the
  // platform layer boots.
  if (appLoaded) await import("@/features/remote/remoteStore");
  // The adapter reads the shell once when it loads, so import after the stub.
  const mobile = await import("./mobile");
  await mobile.preparePlatform();
  return { invoke, writes, mobile };
}

/** A page reload: every module starts again, the native side does not. */
function reload(): void {
  vi.resetModules();
  window.history.replaceState({}, "", "/");
}

/**
 * Android kills the process, and the app is reopened from Recents: the page
 * and its session storage start afresh, the app's storage stays, and the
 * activity is recreated from the intent that first opened it.
 */
function restoreFromRecents(): void {
  reload();
  window.sessionStorage.clear();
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

describe("a computer added after the app started", () => {
  it("leaves the empty home with no reload, and returns to it when forgotten", async () => {
    vi.stubGlobal(
      "WebSocket",
      class {
        readyState = 0;
        addEventListener(): void {}
        removeEventListener(): void {}
        close(): void {}
        send(): void {}
      },
    );
    await bootPhone();
    const store = await import("@/lib/store/appStore");
    store.startConnection();
    expect(store.getState().noComputer).toBe(true);

    // What every hand-off ends in: something to connect to, then a rebuild.
    const { rememberSecret, forgetSecret } = await import("./secrets");
    rememberSecret("rein.token", "tok");
    store.restartConnection();
    expect(store.getState().noComputer).toBe(false);
    // Its threads are on their way: home shows them loading, not an empty list.
    expect(store.getState().loadingThreads).toBe(true);

    forgetSecret("rein.token");
    store.restartConnection();
    expect(store.getState().noComputer).toBe(true);
  });
});

describe("cold-start links on the phone", () => {
  it("hands a rein-connect pairing to the remote store and opens Add a computer", async () => {
    const link =
      "rein://pair?c=https%3A%2F%2Frelay.example&m=m-orion&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE";
    await bootPhone([link]);
    expectNoPairingUi();
    const { takeConnectPair } = await import("./pending");
    expect(takeConnectPair()).toBe(link);
    const { getState } = await import("@/lib/store/appStore");
    expect(getState().ui.route).toEqual({ kind: "placeholder", surface: "add", path: "/add" });
  });

  it("keeps a direct LAN/Tailscale pairing for the client bootstrap", async () => {
    await bootPhone([DIRECT_LINK]);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBe(DIRECT_LINK);
    const { readBootConfig } = await import("@/lib/client/config");
    const { connectionTarget, needsComputer } = await import("./phoneStart");
    expect(needsComputer(readBootConfig())).toBe(false);
    expect(connectionTarget(readBootConfig())).toBe("secure");
  });

  it("puts a direct pairing in place of the rein-connect machine in use", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    await bootPhone([DIRECT_LINK]);
    const { readBootConfig } = await import("@/lib/client/config");
    const { connectionTarget } = await import("./phoneStart");
    expect(connectionTarget(readBootConfig())).toBe("secure");
  });

  it("tells the remote store, already loaded, that the machine in use gave way", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    await bootPhone([DIRECT_LINK], new Map(), { appLoaded: true });
    const { getRemoteState } = await import("@/features/remote/remoteStore");
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(getRemoteState().active).toBeNull();
  });

  it("refuses a direct link that does not decode, keeps the machine in use, and says why", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    const { mobile } = await bootPhone([TRUNCATED_DIRECT_LINK]);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);

    // Said once the app (and its toaster) is up.
    mobile.reportLaunchLinkFailures();
    const { lastToast } = await import("@/test/toasts");
    expect(lastToast()).toMatchObject({
      title: "Couldn't use that link",
      description: expect.stringContaining("This pairing link is incomplete or damaged."),
    });
  });

  it("refuses a direct link whose address cannot be dialed, keeping the machine in use", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    const { mobile } = await bootPhone([BAD_ENDPOINT_DIRECT_LINK]);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
    mobile.reportLaunchLinkFailures();
    const { lastToast } = await import("@/test/toasts");
    expect(lastToast()).toMatchObject({
      description: expect.stringContaining("This pairing link is incomplete or damaged."),
    });
  });

  it("refuses a direct link whose address has a fragment, keeping the machine in use", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    await bootPhone([FRAGMENT_DIRECT_LINK]);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
  });

  it("words a launch link's failure in the language loaded by the time it is shown", async () => {
    const { mobile } = await bootPhone([TRUNCATED_DIRECT_LINK]);
    // The catalogue for the phone's language loads after the link was read.
    const { setLocalePreference } = await import("@/lib/i18n");
    await setLocalePreference("es");
    try {
      mobile.reportLaunchLinkFailures();
      const { lastToast } = await import("@/test/toasts");
      expect(lastToast()).toMatchObject({
        title: "No se pudo usar ese enlace",
        description: expect.stringContaining(
          "Este enlace de vinculación está incompleto o dañado.",
        ),
      });
    } finally {
      await setLocalePreference("en");
    }
  });

  it("says why a malformed daemon link that opened the app was not used", async () => {
    const { mobile, writes } = await bootPhone(["rein://connect?daemon=ws%3A%2F%2Fx"]);
    expect(writes.has("rein.token")).toBe(false);
    mobile.reportLaunchLinkFailures();
    const { lastToast } = await import("@/test/toasts");
    expect(lastToast()).toMatchObject({
      title: "Couldn't use that link",
      description:
        "This pairing link has no daemon address or token. Copy the whole link from the host again.",
    });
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

describe("a launch link is acted on once, across reloads and restarts", () => {
  it("keeps the pairing chosen after a cold-start direct link", async () => {
    // Opened by link A; then the person pairs with B from Add a computer.
    const first = await bootPhone([DIRECT_LINK]);
    const chosen = DIRECT_LINK.replace("one-time", "chosen-later");
    first.writes.set("rein.secure.pairing-uri", chosen);

    // Leaving the demo (or any reload) restarts the page; Android still
    // answers `getCurrent` with link A.
    reload();
    await bootPhone([DIRECT_LINK], first.writes);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBe(chosen);
  });

  it("does not commit a cold-start daemon link again over a newer daemon", async () => {
    const link = "rein://connect?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=tok-old";
    const first = await bootPhone([link]);
    first.writes.set("rein.token", "tok-new");
    first.writes.set(
      "rein.pairing",
      JSON.stringify({ daemon: "ws://10.0.2.2:47800/ws", token: "tok-new" }),
    );

    reload();
    const second = await bootPhone([link], first.writes);
    expect(second.writes.get("rein.token")).toBe("tok-new");
  });

  it("does not reopen a thread from an alert tapped while the app was running", async () => {
    await bootPhone();
    const tap = "rein://thread/t-42";
    window.dispatchEvent(new CustomEvent("rein-deep-link", { detail: [tap] }));
    const store = await import("@/lib/store/appStore");
    const opened = vi.spyOn(store, "openThread");
    await vi.waitFor(() => expect(opened).toHaveBeenCalledWith("t-42"));

    // The plugin now answers `getCurrent` with the tap's link.
    reload();
    await bootPhone([tap]);
    const again = await import("@/lib/store/appStore");
    const reopened = vi.spyOn(again, "openThread");
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(reopened).not.toHaveBeenCalled();
  });

  it("does not replay a pairing link when Android restores the app from Recents", async () => {
    // Opened by a direct link; then the person picks a rein-connect machine.
    const first = await bootPhone([DIRECT_LINK]);
    first.writes.delete("rein.secure.pairing-uri");
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);

    restoreFromRecents();
    const second = await bootPhone([DIRECT_LINK], first.writes);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(second.writes.has("rein.secure.pairing-uri")).toBe(false);
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
  });

  it("keeps fingerprints of links, never the links", async () => {
    await bootPhone([DIRECT_LINK]);
    const kept = window.localStorage.getItem("rein.deep-links.delivered") ?? "";
    expect(kept).not.toBe("");
    expect(kept).not.toContain("one-time");
    expect(kept).not.toContain("rein://");
  });

  it("opens the thread of a new alert tapped after the app was closed", async () => {
    // An alert for t-42 opened the app; later the app is closed, and another
    // alert for the same thread opens it again with the same link.
    await bootPhone(["rein://thread/t-42"]);
    restoreFromRecents();
    vi.useFakeTimers();
    try {
      await bootPhone(["rein://thread/t-42"]);
      const store = await import("@/lib/store/appStore");
      const opened = vi.spyOn(store, "openThread");
      vi.runAllTimers();
      expect(opened).toHaveBeenCalledWith("t-42");
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("the emulator script's daemon link, in a debug build", () => {
  it("replaces a stored direct pairing, which boot would otherwise prefer", async () => {
    const writes = new Map([
      ["rein.secure.pin", JSON.stringify({ endpoint: "192.168.1.24:47800", daemonPublic: "ab" })],
    ]);
    await bootPhone(
      ["rein://connect?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=tok-emu&launch=1"],
      writes,
    );
    const { readBootConfig } = await import("@/lib/client/config");
    expect(readBootConfig().secure).toBe(false);
    expect(readBootConfig().token).toBe("tok-emu");
    expect(writes.has("rein.secure.pin")).toBe(false);
  });

  it("puts the daemon in place of the rein-connect machine in use", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    await bootPhone(["rein://connect?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=tok-emu"]);
    const { readBootConfig } = await import("@/lib/client/config");
    expect(readBootConfig().remote).toBe(false);
    expect(readBootConfig().token).toBe("tok-emu");
  });
});

describe("a daemon link in a release build", () => {
  beforeEach(() => {
    vi.doMock("./phoneStart", async (importOriginal) => ({
      ...(await importOriginal<typeof import("./phoneStart")>()),
      DEV_CONNECT: false,
    }));
  });

  afterEach(() => {
    vi.doUnmock("./phoneStart");
  });

  it("leaves the computer in use in place: another app's link cannot move the phone", async () => {
    const pin = JSON.stringify({ endpoint: "192.168.1.24:47800", daemonPublic: "ab" });
    const writes = new Map([["rein.secure.pin", pin]]);
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    await bootPhone(
      ["rein://connect?daemon=ws%3A%2F%2F127.0.0.1%3A47800%2Fws&token=tok-other"],
      writes,
    );
    expect(writes.get("rein.secure.pin")).toBe(pin);
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
    // Stored, for when that computer is gone.
    expect(writes.get("rein.token")).toBe("tok-other");
  });
});

describe("warm links on the phone", () => {
  it("acts on a pairing link opened again while the app runs", async () => {
    const link = "rein://connect?daemon=ws%3A%2F%2F10.0.2.2%3A47800%2Fws&token=again";
    const first = await bootPhone([link]);
    first.writes.set("rein.token", "tok-newer");
    first.writes.set(
      "rein.pairing",
      JSON.stringify({ daemon: "ws://10.0.2.2:47800/ws", token: "tok-newer" }),
    );
    restoreFromRecents();
    const second = await bootPhone([link], first.writes);
    expect(second.writes.get("rein.token")).toBe("tok-newer");

    // The person opens the same link on purpose: a fresh delivery.
    window.dispatchEvent(new CustomEvent("rein-deep-link", { detail: [link] }));
    await vi.waitFor(() => expect(second.writes.get("rein.token")).toBe("again"));
  });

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
