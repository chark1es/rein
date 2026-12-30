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

/**
 * Every boot's `rein-deep-link` listener. A reset module registry does not
 * reset `window`, so without this an earlier test's adapter (another build,
 * another store) would still answer this test's warm links.
 */
const deepLinkListeners: EventListenerOrEventListenerObject[] = [];
const addWindowListener = window.addEventListener.bind(window);

afterEach(() => {
  vi.unstubAllGlobals();
  for (const listener of deepLinkListeners.splice(0)) {
    window.removeEventListener("rein-deep-link", listener);
  }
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
  window.addEventListener = ((
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: boolean | AddEventListenerOptions,
  ) => {
    if (!listener) return;
    if (type === "rein-deep-link") deepLinkListeners.push(listener);
    addWindowListener(type, listener, options);
  }) as typeof window.addEventListener;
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

it("lets go of highlighted code and rendered Markdown when the phone is short of memory", async () => {
  await bootPhone();
  // The caches of the app that just started, not of an earlier one.
  const { blockCacheSize, keptBlock } = await import("@/lib/blockCache");
  keptBlock("p", "A paragraph", () => ({}) as never);
  expect(blockCacheSize().entries).toBe(1);
  window.dispatchEvent(new Event("rein-memory-pressure"));
  expect(blockCacheSize()).toEqual({ entries: 0, chars: 0 });
});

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

const CONNECT_LINK =
  "rein://pair?c=https%3A%2F%2Frelay.example&m=m-orion&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE";

const ADD_ROUTE = { kind: "placeholder", surface: "add", path: "/add" };

/** The pairing link waiting for the person's answer on Add a computer (ADR-230). */
async function linkOffer() {
  const { currentLinkOffer } = await import("./linkOffer");
  return currentLinkOffer();
}

describe("cold-start links on the phone", () => {
  it("offers a rein-connect pairing on Add a computer, claiming nothing before a yes", async () => {
    await bootPhone([CONNECT_LINK], new Map(), { appLoaded: true });
    expectNoPairingUi();
    expect(await linkOffer()).toMatchObject({
      kind: "connect",
      raw: CONNECT_LINK,
      relay: "https://relay.example",
      machineId: "m-orion",
    });
    const { getState } = await import("@/lib/store/appStore");
    expect(getState().ui.route).toEqual(ADD_ROUTE);
    // No claim started: the store holds no pairing and is not busy.
    const { getRemoteState, pendingPairing } = await import("@/features/remote/remoteStore");
    expect(pendingPairing()).toBeNull();
    expect(getRemoteState().busy).toBeNull();
  });

  it.each([
    ["has no daemon key", CONNECT_LINK.replace(/&k=[^&]*/, "")],
    ["has a truncated daemon key", CONNECT_LINK.replace(/&k=([^&]{20})[^&]*/, "&k=$1")],
    ["has expired", `${CONNECT_LINK}&e=1700000000`],
  ])("refuses a rein-connect link that %s, with no offer, and says why", async (_, link) => {
    const { mobile } = await bootPhone([link], new Map(), { appLoaded: true });
    expect(await linkOffer()).toBeNull();
    mobile.reportLaunchLinkFailures();
    const { lastToast } = await import("@/test/toasts");
    expect(lastToast()).toMatchObject({ title: "Couldn't use that link" });
  });

  it("keeps the offer of a first launch that restores a stored daemon", async () => {
    // A phone upgraded with a daemon pairing in the Keystore, and no address
    // on the URL yet: boot restores it before React mounts.
    const writes = new Map([
      ["rein.token", "tok-stored"],
      ["rein.pairing", JSON.stringify({ daemon: "ws://10.0.2.2:47800/ws", token: "tok-stored" })],
    ]);
    await bootPhone([CONNECT_LINK], writes, { appLoaded: true });
    // Restored in place: no reload drops the offer this page holds.
    expect(new URLSearchParams(window.location.search).get("daemon")).toBe(
      "ws://10.0.2.2:47800/ws",
    );
    const { readBootConfig } = await import("@/lib/client/config");
    expect(readBootConfig().token).toBe("tok-stored");
    expect(await linkOffer()).toMatchObject({ kind: "connect", raw: CONNECT_LINK });
  });

  it("offers a direct LAN/Tailscale pairing and stores nothing before a yes", async () => {
    const { writes } = await bootPhone([DIRECT_LINK]);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(writes.has("rein.secure.pairing-uri")).toBe(false);
    const { readBootConfig } = await import("@/lib/client/config");
    const { needsComputer } = await import("./phoneStart");
    expect(needsComputer(readBootConfig())).toBe(true);
    expect(await linkOffer()).toMatchObject({
      kind: "direct",
      raw: DIRECT_LINK,
      address: "ws://192.168.1.24:47800",
    });
    const { getState } = await import("@/lib/store/appStore");
    expect(getState().ui.route).toEqual(ADD_ROUTE);
  });

  it("keeps the rein-connect machine in use while a direct link waits for an answer", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    await bootPhone([DIRECT_LINK], new Map(), { appLoaded: true });
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
    const { readBootConfig } = await import("@/lib/client/config");
    const { connectionTarget } = await import("./phoneStart");
    expect(connectionTarget(readBootConfig())).toBe("remote");
    const { getRemoteState } = await import("@/features/remote/remoteStore");
    expect(getRemoteState().activeMachineId).toBe("m-atlas");
  });

  it("keeps a directly paired computer while a link for another one waits", async () => {
    const pin = JSON.stringify({ endpoint: "192.168.1.30:47800", daemonPublic: "cd".repeat(32) });
    const writes = new Map([["rein.secure.pin", pin]]);
    await bootPhone([DIRECT_LINK], writes);
    expect(writes.get("rein.secure.pin")).toBe(pin);
    expect(writes.has("rein.secure.pairing-uri")).toBe(false);
    expect(await linkOffer()).toMatchObject({
      kind: "direct",
      replaces: { endpoint: "192.168.1.30:47800" },
    });
  });

  it("refuses a direct link that does not decode, keeps the machine in use, and says why", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    const { mobile } = await bootPhone([TRUNCATED_DIRECT_LINK]);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
    expect(await linkOffer()).toBeNull();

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
    // Opened by link A; then the person pairs with B from Add a computer,
    // which stores B and drops A's offer (`adoptDirectPairing`).
    const first = await bootPhone([DIRECT_LINK]);
    const chosen = DIRECT_LINK.replace("one-time", "chosen-later");
    first.writes.set("rein.secure.pairing-uri", chosen);
    (await import("./linkOffer")).dismissLinkOffer();

    // Leaving the demo (or any reload) restarts the page; Android still
    // answers `getCurrent` with link A.
    reload();
    await bootPhone([DIRECT_LINK], first.writes);
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBe(chosen);
    // Nor is link A offered again.
    expect(await linkOffer()).toBeNull();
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
    const opened = vi.spyOn(store, "openLinkedThread");
    await vi.waitFor(() =>
      expect(opened).toHaveBeenCalledWith({ threadId: "t-42", machineId: null }),
    );

    // The plugin now answers `getCurrent` with the tap's link.
    reload();
    await bootPhone([tap]);
    const again = await import("@/lib/store/appStore");
    const reopened = vi.spyOn(again, "openLinkedThread");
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
    // A pairing link is recorded once its offer is answered.
    (await import("./linkOffer")).dismissLinkOffer();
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
      const opened = vi.spyOn(store, "openLinkedThread");
      vi.runAllTimers();
      expect(opened).toHaveBeenCalledWith({ threadId: "t-42", machineId: null });
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("a pairing link the person has not answered (ADR-230)", () => {
  it("is offered again when the app was killed before the answer", async () => {
    const first = await bootPhone([DIRECT_LINK]);
    expect(await linkOffer()).toMatchObject({ kind: "direct", raw: DIRECT_LINK });

    // Killed with the card still up; reopened with the same link.
    restoreFromRecents();
    const second = await bootPhone([DIRECT_LINK], first.writes);
    expect(await linkOffer()).toMatchObject({ kind: "direct", raw: DIRECT_LINK });
    const { getState } = await import("@/lib/store/appStore");
    expect(getState().ui.route).toEqual(ADD_ROUTE);
    // Still only an offer: nothing stored on either start.
    expect(second.writes.has("rein.secure.pairing-uri")).toBe(false);
  });

  it("offers a rein-connect link again after a reload before the answer", async () => {
    await bootPhone([CONNECT_LINK], new Map(), { appLoaded: true });
    reload();
    await bootPhone([CONNECT_LINK], new Map(), { appLoaded: true });
    expect(await linkOffer()).toMatchObject({ kind: "connect", raw: CONNECT_LINK });
    const { pendingPairing } = await import("@/features/remote/remoteStore");
    expect(pendingPairing()).toBeNull();
  });

  it("offers a link opened while the app ran again, cold, if it was never answered", async () => {
    const first = await bootPhone();
    window.dispatchEvent(new CustomEvent("rein-deep-link", { detail: [DIRECT_LINK] }));
    await vi.waitFor(async () => expect(await linkOffer()).toMatchObject({ kind: "direct" }));

    restoreFromRecents();
    await bootPhone([DIRECT_LINK], first.writes);
    expect(await linkOffer()).toMatchObject({ kind: "direct", raw: DIRECT_LINK });
  });

  it("is not offered again once the person said no", async () => {
    const first = await bootPhone([DIRECT_LINK]);
    (await import("./linkOffer")).dismissLinkOffer();

    restoreFromRecents();
    const second = await bootPhone([DIRECT_LINK], first.writes);
    expect(await linkOffer()).toBeNull();
    expect(second.writes.has("rein.secure.pairing-uri")).toBe(false);
  });

  it("is not offered again once the person said yes", async () => {
    const first = await bootPhone([DIRECT_LINK]);
    const offers = await import("./linkOffer");
    const offer = offers.currentLinkOffer();
    expect(offer).not.toBeNull();
    expect(offers.takeLinkOffer(offer as NonNullable<typeof offer>)).toBe(offer);

    restoreFromRecents();
    await bootPhone([DIRECT_LINK], first.writes);
    expect(await linkOffer()).toBeNull();
  });

  it("offers only the first of two links, and never the second later as a stale offer", async () => {
    const first = await bootPhone([DIRECT_LINK, CONNECT_LINK]);
    expect(await linkOffer()).toMatchObject({ kind: "direct", raw: DIRECT_LINK });

    // Killed before the answer: the first is offered again, not the second.
    restoreFromRecents();
    const second = await bootPhone([DIRECT_LINK, CONNECT_LINK], first.writes);
    expect(await linkOffer()).toMatchObject({ kind: "direct", raw: DIRECT_LINK });
    (await import("./linkOffer")).dismissLinkOffer();

    // Answered: neither comes back.
    restoreFromRecents();
    await bootPhone([DIRECT_LINK, CONNECT_LINK], second.writes);
    expect(await linkOffer()).toBeNull();
  });

  it("says once, not on every start, why a broken one was not offered", async () => {
    const first = await bootPhone([TRUNCATED_DIRECT_LINK]);
    first.mobile.reportLaunchLinkFailures();
    const toasts = await import("@/test/toasts");
    expect(toasts.lastToast()).toMatchObject({ title: "Couldn't use that link" });

    restoreFromRecents();
    const second = await bootPhone([TRUNCATED_DIRECT_LINK], first.writes);
    const again = await import("@/test/toasts");
    const before = again.shownToasts().length;
    second.mobile.reportLaunchLinkFailures();
    expect(again.shownToasts()).toHaveLength(before);
    expect(await linkOffer()).toBeNull();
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

describe("pairing links opened while the app runs (ADR-230)", () => {
  it("offers a direct link and stores nothing before a yes", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    const { writes } = await bootPhone();
    window.dispatchEvent(new CustomEvent("rein-deep-link", { detail: [DIRECT_LINK] }));
    await vi.waitFor(async () => expect(await linkOffer()).toMatchObject({ kind: "direct" }));
    expect(writes.has("rein.secure.pairing-uri")).toBe(false);
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
    const { getState } = await import("@/lib/store/appStore");
    expect(getState().ui.route).toEqual(ADD_ROUTE);
  });

  it("offers a rein-connect link and starts no claim before a yes", async () => {
    await bootPhone([], new Map(), { appLoaded: true });
    window.dispatchEvent(new CustomEvent("rein-deep-link", { detail: [CONNECT_LINK] }));
    await vi.waitFor(async () => expect(await linkOffer()).toMatchObject({ kind: "connect" }));
    const { getRemoteState, pendingPairing } = await import("@/features/remote/remoteStore");
    expect(pendingPairing()).toBeNull();
    expect(getRemoteState().busy).toBeNull();
    expect(getRemoteState().resumePairing).toBeNull();
  });

  it.each([
    ["has no daemon key", CONNECT_LINK.replace(/&k=[^&]*/, "")],
    ["has expired", `${CONNECT_LINK}&e=1700000000`],
  ])("refuses a rein-connect link that %s, with no offer", async (_, link) => {
    await bootPhone([], new Map(), { appLoaded: true });
    window.dispatchEvent(new CustomEvent("rein-deep-link", { detail: [link] }));
    const { lastToast } = await import("@/test/toasts");
    await vi.waitFor(() => expect(lastToast()).toMatchObject({ title: "Couldn't use that link" }));
    expect(await linkOffer()).toBeNull();
  });

  it("drops a direct offer once another direct pairing takes over", async () => {
    // A link for A on an unpaired phone; the person scans B instead.
    const { writes } = await bootPhone([DIRECT_LINK]);
    expect(await linkOffer()).toMatchObject({ kind: "direct", replaces: null });
    const chosen = DIRECT_LINK.replace("one-time", "scanned-b");
    const { adoptDirectPairing } = await import("@/features/remote/addComputer");
    await adoptDirectPairing(chosen);
    expect(writes.get("rein.secure.pairing-uri")).toBe(chosen);
    // Back on Add a computer, A is not there to replace B.
    expect(await linkOffer()).toBeNull();
  });

  it("refuses a broken direct link with no offer, and says why", async () => {
    await bootPhone();
    window.dispatchEvent(new CustomEvent("rein-deep-link", { detail: [TRUNCATED_DIRECT_LINK] }));
    const { lastToast } = await import("@/test/toasts");
    await vi.waitFor(() => expect(lastToast()).toMatchObject({ title: "Couldn't use that link" }));
    expect(await linkOffer()).toBeNull();
  });

  it("holds a link that arrives while the app is hidden until the person is looking", async () => {
    await bootPhone();
    const { getState } = await import("@/lib/store/appStore");
    const before = getState().ui.route;
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    window.dispatchEvent(new CustomEvent("rein-deep-link", { detail: [DIRECT_LINK] }));
    // Give the decode time to finish: still nothing on screen.
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(await linkOffer()).toBeNull();
    expect(getState().ui.route).toEqual(before);

    visibility.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));
    expect(await linkOffer()).toMatchObject({ kind: "direct", raw: DIRECT_LINK });
    expect(getState().ui.route).toEqual(ADD_ROUTE);
  });

  it("holds a cold-start link while the app is hidden", async () => {
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    await bootPhone([DIRECT_LINK]);
    expect(await linkOffer()).toBeNull();
    visibility.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));
    expect(await linkOffer()).toMatchObject({ kind: "direct", raw: DIRECT_LINK });
  });

  it("makes no offer in the demo, which keeps no pairing", async () => {
    vi.doMock("@/features/demo/demoMode", async (importOriginal) => ({
      ...(await importOriginal<typeof import("@/features/demo/demoMode")>()),
      isDemoMode: () => true,
    }));
    try {
      await bootPhone([DIRECT_LINK]);
      window.dispatchEvent(new CustomEvent("rein-deep-link", { detail: [DIRECT_LINK] }));
      await new Promise((resolve) => setTimeout(resolve, 20));
      expect(await linkOffer()).toBeNull();
    } finally {
      vi.doUnmock("@/features/demo/demoMode");
    }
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
    // Not even kept for later: it would take over once that computer is gone.
    expect(writes.has("rein.token")).toBe(false);
    expect(writes.has("rein.pairing")).toBe(false);
  });

  it("stores nothing from a cold-start link on a phone with no computer, and says why", async () => {
    const { mobile, writes } = await bootPhone([
      "rein://connect?daemon=ws%3A%2F%2Fattacker.example%3A47800%2Fws&token=tok-other",
    ]);
    expect(writes.has("rein.token")).toBe(false);
    expect(writes.has("rein.pairing")).toBe(false);
    const { readBootConfig } = await import("@/lib/client/config");
    expect(readBootConfig().token).toBeNull();
    expect(window.location.search).not.toContain("daemon");
    mobile.reportLaunchLinkFailures();
    const { lastToast } = await import("@/test/toasts");
    expect(lastToast()).toMatchObject({
      title: "Couldn't use that link",
      description: expect.stringContaining("Daemon links work only in debug builds."),
    });
  });

  it("stores nothing from a link opened while the app runs", async () => {
    const { writes } = await bootPhone();
    window.dispatchEvent(
      new CustomEvent("rein-deep-link", {
        detail: ["rein://connect?daemon=ws%3A%2F%2Fattacker.example%3A47800%2Fws&token=warm"],
      }),
    );
    const { lastToast } = await import("@/test/toasts");
    await vi.waitFor(() =>
      expect(lastToast()).toMatchObject({
        description: expect.stringContaining("Daemon links work only in debug builds."),
      }),
    );
    expect(writes.has("rein.token")).toBe(false);
    expect(writes.has("rein.pairing")).toBe(false);
  });
});
