// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * What Add a computer does once a value is handed on (ADR-083): it lands on
 * home, it switches to the computer the person chose, and the demo writes no
 * pairing that would outlive it.
 */

const remote = vi.hoisted(() => ({
  forgetMachine: vi.fn(),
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
import "@/lib/i18n";
import { forgetSecret, peekSecret, rememberSecret } from "@/lib/platform/secrets";
import { ADD_COMPUTER_ROUTE } from "@/lib/router";
import { getState, navigate } from "@/lib/store/appStore";
import { applyAddInput, page } from "./addComputer";

const DIRECT = "rein://pair?e=ws%3A%2F%2F192.168.1.24%3A47800&d=abcd&p=one-time";
const PIN = JSON.stringify({ daemon: "ab".repeat(32) });

let reload: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
  window.localStorage.clear();
  window.history.replaceState({}, "", "/");
  navigate(ADD_COMPUTER_ROUTE);
  commits.urls = [];
  reload = vi.spyOn(page, "reload").mockImplementation(() => undefined);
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
  it("restarts on home, not on Add a computer", async () => {
    expect(window.location.pathname).toBe("/add");
    await applyAddInput({ kind: "direct", raw: DIRECT });

    expect(peekSecret("rein.secure.pairing-uri")).toBe(DIRECT);
    expect(reload).toHaveBeenCalledOnce();
    // The reload loads whatever the address bar says.
    expect(window.location.pathname).toBe("/");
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
    expect(remote.forgetMachine).toHaveBeenCalledOnce();
    // Home, whether the commit reloads (from `/`) or not.
    expect(commits.urls).toEqual(["/?daemon=ws%3A%2F%2F10.0.2.2%3A47800%2Fws"]);
    expect(getState().ui.route).toEqual({ kind: "inbox" });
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
    expect(reload).not.toHaveBeenCalled();
    expect(window.location.pathname).toBe("/add");
  });

  it("refuses a daemon URL and token, keeping the real pairing", async () => {
    rememberSecret("rein.secure.pin", PIN);
    await expect(
      applyAddInput({ kind: "daemon", daemon: "10.0.2.2:47800", token: "tok" }),
    ).rejects.toThrow("Not available in demo mode.");
    expect(peekSecret("rein.secure.pin")).toBe(PIN);
    expect(peekSecret("rein.token")).toBeNull();
    expect(remote.forgetMachine).not.toHaveBeenCalled();
    expect(commits.urls).toEqual([]);
  });
});
