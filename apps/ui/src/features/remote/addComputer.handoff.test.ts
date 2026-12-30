// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * What Add a computer does once a value is handed on (ADR-083): it lands on
 * home, it switches to the computer the person chose, a link that does not
 * decode changes nothing, and the demo writes no pairing that would outlive it.
 */

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", async () =>
  (await import("@/test/directPairingWasm")).fakeTransportWasm(),
);

const remote = vi.hoisted(() => ({
  restartOnOwnWayIn: vi.fn(),
  pairMachine: vi.fn(async () => false),
  pairByCode: vi.fn(async () => false),
}));

vi.mock("./remoteStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./remoteStore")>();
  return { ...actual, ...remote };
});

// The real commit writes the token and replaces the page URL; jsdom cannot
// navigate, so this keeps the writes and records the address it would load.
const commits = vi.hoisted(() => ({ urls: [] as string[] }));
vi.mock("@/lib/platform/mobile", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/platform/mobile")>();
  const { setSecret } = await import("@/lib/platform/secrets");
  return {
    ...actual,
    commitPairing: vi.fn(async (pairing: { daemon: string; token: string }) => {
      await setSecret("rein.token", pairing.token);
      await setSecret("rein.pairing", JSON.stringify(pairing));
      const url = new URL(window.location.href);
      url.searchParams.set("daemon", pairing.daemon);
      commits.urls.push(`${url.pathname}${url.search}`);
    }),
  };
});

import { readBootConfig } from "@/lib/client/config";
import { notePinReplaced } from "@/lib/client/secure";
import "@/lib/i18n";
import { forgetSecret, peekSecret, rememberSecret } from "@/lib/platform/secrets";
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { getState, navigate } from "@/lib/store/appStore";
import { endRefusals, refusalOf } from "@/lib/store/refusals";
import {
  BAD_ENDPOINT_DIRECT_LINK,
  DIRECT_LINK as DIRECT,
  FRAGMENT_DIRECT_LINK,
  TRUNCATED_DIRECT_LINK,
} from "@/test/directPairingWasm";
import { applyAddInput } from "./addComputer";

const PIN = JSON.stringify({ daemon: "ab".repeat(32) });

const ACTIVE_REMOTE = JSON.stringify({
  connectUrl: "https://relay.example",
  machineId: "m-atlas",
  machineName: "atlas",
  daemonNoiseKey: "ab".repeat(32),
  addresses: [],
  online: true,
  relay: true,
});

beforeEach(() => {
  window.localStorage.clear();
  window.history.replaceState({}, "", "/");
  navigate(ADD_COMPUTER_ROUTE);
  commits.urls = [];
  remote.restartOnOwnWayIn.mockClear();
});

afterEach(() => {
  vi.restoreAllMocks();
  for (const key of [
    "rein.secure.pairing-uri",
    "rein.secure.pin",
    "rein.secure.session",
    "rein.token",
    "rein.pairing",
  ]) {
    forgetSecret(key);
  }
});

describe("a direct LAN/Tailscale pairing from Add a computer", () => {
  it("connects in place and lands on home, not on Add a computer", async () => {
    expect(window.location.pathname).toBe("/add");
    await applyAddInput({ kind: "direct", raw: DIRECT });

    expect(peekSecret("rein.secure.pairing-uri")).toBe(DIRECT);
    // The machine in use gives way and the client is rebuilt on the pairing;
    // no page reload, so the launch link is never read again.
    expect(remote.restartOnOwnWayIn).toHaveBeenCalledOnce();
    expect(window.location.pathname).toBe("/");
    expect(getState().ui.route).toEqual({ kind: "inbox" });
  });

  it("refuses a link with a truncated daemon key before anything changes", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    rememberSecret("rein.secure.pin", PIN);

    await expect(applyAddInput({ kind: "direct", raw: TRUNCATED_DIRECT_LINK })).rejects.toThrow(
      "This pairing link is incomplete or damaged.",
    );

    // The rein-connect machine in use, the pinned daemon, and the screen.
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
    expect(remote.restartOnOwnWayIn).not.toHaveBeenCalled();
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(peekSecret("rein.secure.pin")).toBe(PIN);
    expect(window.location.pathname).toBe("/add");
  });

  it.each([
    ["names another scheme", BAD_ENDPOINT_DIRECT_LINK],
    ["has a fragment", FRAGMENT_DIRECT_LINK],
  ])("refuses a link whose address %s before anything changes", async (_why, link) => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    rememberSecret("rein.secure.pin", PIN);

    await expect(applyAddInput({ kind: "direct", raw: link })).rejects.toThrow(
      "This pairing link is incomplete or damaged.",
    );

    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
    expect(remote.restartOnOwnWayIn).not.toHaveBeenCalled();
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(peekSecret("rein.secure.pin")).toBe(PIN);
    expect(window.location.pathname).toBe("/add");
  });
});

describe("the debug build's daemon URL form", () => {
  it("switches to that daemon even with a direct pairing stored", async () => {
    rememberSecret("rein.secure.pin", PIN);
    rememberSecret("rein.secure.pairing-uri", DIRECT);
    expect(readBootConfig().secure).toBe(true);

    await applyAddInput({ kind: "daemon", daemon: "10.0.2.2:47800", token: "tok" });

    // Boot would otherwise still pick the pinned daemon over the token.
    const config = readBootConfig();
    expect(config.secure).toBe(false);
    expect(config.token).toBe("tok");
    expect(remote.restartOnOwnWayIn).toHaveBeenCalledOnce();
    // Home, whether the commit reloads (from `/`) or not.
    expect(commits.urls).toEqual(["/?daemon=ws%3A%2F%2F10.0.2.2%3A47800%2Fws"]);
    expect(getState().ui.route).toEqual({ kind: "inbox" });
  });
});

describe("a direct pairing that takes another one's place", () => {
  it("leaves the notice of what was written for the first, through the transport's own clean-up", async () => {
    const pin = { endpoint: "ws://192.168.1.4:47800", daemonPublic: "key_a", label: null };
    rememberSecret("rein.secure.pin", JSON.stringify({ ...pin, relay: null }));
    await applyAddInput({ kind: "direct", raw: DIRECT });
    expect(refusalOf("paired:key_a")).toMatchObject({ replaced: true });
    // The new pairing's first dial, and its handshake.
    notePinReplaced("key_b");
    notePinReplaced("key_b");
    expect(refusalOf("paired:key_a")).toMatchObject({ replaced: true });
    // Paired with the first one again: nothing is out of reach any more.
    endRefusals((target) => target === "paired:key_a");
    expect(refusalOf("paired:key_a")).toBeNull();
  });
});

describe("demo mode (ADR-069)", () => {
  beforeEach(() => {
    window.localStorage.setItem(
      "rein.demo",
      JSON.stringify({ phase: "active", previousConnectUrl: null }),
    );
  });

  it("refuses a direct pairing before writing anything", async () => {
    await expect(applyAddInput({ kind: "direct", raw: DIRECT })).rejects.toThrow(
      "Not available in demo mode.",
    );
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(remote.restartOnOwnWayIn).not.toHaveBeenCalled();
    expect(window.location.pathname).toBe("/add");
  });

  it("refuses a daemon URL and token, keeping the real pairing", async () => {
    rememberSecret("rein.secure.pin", PIN);
    await expect(
      applyAddInput({ kind: "daemon", daemon: "10.0.2.2:47800", token: "tok" }),
    ).rejects.toThrow("Not available in demo mode.");
    expect(peekSecret("rein.secure.pin")).toBe(PIN);
    expect(peekSecret("rein.token")).toBeNull();
    expect(remote.restartOnOwnWayIn).not.toHaveBeenCalled();
    expect(commits.urls).toEqual([]);
  });
});
