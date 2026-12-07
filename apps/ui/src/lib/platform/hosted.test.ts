import { afterEach, describe, expect, it, vi } from "vitest";
import type { BootConfig } from "@/lib/client/config";
import { hostedRelayUrl, isHostedWeb } from "./hosted";
import { hasLocalDaemon, needsComputer } from "./phoneStart";
import { scannerAvailable } from "./scanner";

const NOTHING: BootConfig = {
  mock: false,
  scenario: "default",
  token: null,
  daemonUrl: null,
  theme: null,
  secure: false,
  pairing: null,
  relay: null,
  connectUrl: null,
  remote: false,
};

function browserTab(origin = "https://relay.example") {
  vi.stubGlobal("window", {
    location: { origin, search: "", pathname: "/" },
    navigator: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0" },
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
}

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});

describe("hosted web app (ADR-098)", () => {
  it("is only the build that asks for it, in a browser tab", () => {
    browserTab();
    expect(isHostedWeb()).toBe(false);
    expect(hostedRelayUrl()).toBeNull();
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    expect(isHostedWeb()).toBe(true);
    expect(hostedRelayUrl()).toBe("https://relay.example");
  });

  it("is never a Tauri shell, even if one loaded the bundle", () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    vi.stubGlobal("window", {
      location: { origin: "tauri://localhost", search: "" },
      navigator: { userAgent: "Mozilla/5.0 (Macintosh)" },
      __TAURI_INTERNALS__: { invoke: vi.fn(), transformCallback: vi.fn() },
    });
    expect(isHostedWeb()).toBe(false);
  });

  it("has no local daemon, so with no computer it parks on the empty home", () => {
    browserTab();
    expect(hasLocalDaemon()).toBe(true);
    expect(needsComputer(NOTHING)).toBe(false);
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    expect(hasLocalDaemon()).toBe(false);
    expect(needsComputer(NOTHING)).toBe(true);
    expect(needsComputer({ ...NOTHING, remote: true })).toBe(false);
  });

  it("offers no QR scan", () => {
    browserTab();
    expect(scannerAvailable()).toBe(true);
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    expect(scannerAvailable()).toBe(false);
  });

  it("hides this computer's network access", async () => {
    browserTab();
    const { networkAccessVisible } = await import("@/features/remote/NetworkAccess");
    expect(networkAccessVisible("direct", false, "web")).toBe(true);
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    expect(networkAccessVisible("direct", false, "web")).toBe(false);
  });
});
