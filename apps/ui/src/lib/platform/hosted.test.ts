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

describe("what the hosted app can open (ADR-098)", () => {
  it("refuses every plain socket in the hosted app, loopback included, on https or http", async () => {
    const { hostedPageCannotOpen } = await import("./hosted");
    const page = (origin: string) =>
      vi.stubGlobal("window", {
        location: { origin, protocol: new URL(origin).protocol, search: "", pathname: "/" },
        navigator: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0" },
      });
    page("https://relay.example");
    expect(hostedPageCannotOpen("ws://192.168.1.2:47800/secure")).toBe(false);
    expect(hostedPageCannotOpen("ws://127.0.0.1:47800/secure")).toBe(false);
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    for (const origin of ["https://relay.example", "http://relay.example"]) {
      page(origin);
      for (const socket of [
        "ws://192.168.1.2:47800/secure",
        "ws://atlas.tail1.ts.net:47800/secure",
        "ws://127.0.0.1:47800/secure",
        "ws://localhost:47800/secure",
        "ws://[::1]:47800/secure",
      ]) {
        expect(hostedPageCannotOpen(socket), `${origin} ${socket}`).toBe(true);
      }
      expect(hostedPageCannotOpen("wss://atlas.example/secure")).toBe(false);
    }
  });
});

describe("which relay the hosted app takes (ADR-098)", () => {
  const ODD = [
    "mailto:relay@example.com",
    "javascript:alert(1)",
    "data:text/html,hi",
    "rein://pair?c=https://other.example",
    "ftp://other.example",
    "not a url",
    "https://",
    "",
  ];

  it("names another http(s) relay's web app and ignores everything else, never throwing", async () => {
    const { hostedKeepsOwnRelay, otherRelayApp } = await import("./hosted");
    browserTab();
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    vi.stubEnv("BASE_URL", "/app/");
    expect(otherRelayApp("https://other.example/x")).toBe("https://other.example/app/");
    expect(otherRelayApp("http://other.example:8080")).toBe("http://other.example:8080/app/");
    expect(otherRelayApp("https://relay.example/")).toBeNull();
    expect(hostedKeepsOwnRelay("https://relay.example/")).toBe(false);
    expect(hostedKeepsOwnRelay("https://other.example")).toBe(true);
    for (const raw of [...ODD, null, undefined]) {
      expect(() => otherRelayApp(raw), String(raw)).not.toThrow();
      expect(otherRelayApp(raw), String(raw)).toBeNull();
      expect(hostedKeepsOwnRelay(raw), String(raw)).toBe(true);
    }
  });

  it("changes nothing outside the hosted app", async () => {
    const { hostedKeepsOwnRelay, otherRelayApp } = await import("./hosted");
    browserTab();
    for (const raw of ["https://other.example", ...ODD]) {
      expect(otherRelayApp(raw)).toBeNull();
      expect(hostedKeepsOwnRelay(raw)).toBe(false);
    }
  });
});

describe("hosted app: direct pairings and daemon tokens it can open (ADR-098)", () => {
  const key = (seed: number) => String(seed).repeat(64).slice(0, 64);
  const uri = (endpoint: string) =>
    `rein://pair?e=${encodeURIComponent(endpoint)}&d=${key(1)}&p=${key(2)}`;

  it("takes only an endpoint the page dials as wss:", async () => {
    const { hostedRefusesPairing } = await import("./hosted");
    browserTab();
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    for (const endpoint of ["wss://atlas.example", "https://atlas.example:8443", "WSS://atlas"]) {
      expect(hostedRefusesPairing(uri(endpoint)), endpoint).toBe(false);
    }
    for (const endpoint of [
      "ws://192.168.1.20:47801",
      "ws://127.0.0.1:47801",
      "http://atlas.example",
      "atlas.example:47801",
      "ftp://atlas.example",
    ]) {
      expect(hostedRefusesPairing(uri(endpoint)), endpoint).toBe(true);
    }
    // The decoder keeps the last `e`; so does the gate.
    expect(hostedRefusesPairing(`${uri("wss://a.example")}&e=ws%3A%2F%2Fb`)).toBe(true);
    for (const odd of ["", "rein://pair", "rein://pair?d=00&p=00", "rein://pair?e=%E0%A4%A"]) {
      expect(() => hostedRefusesPairing(odd)).not.toThrow();
      expect(hostedRefusesPairing(odd), odd).toBe(true);
    }
  });

  it("drops a saved pairing only when no path it has can be opened", async () => {
    const { hostedRefusesSavedPairing } = await import("./hosted");
    browserTab();
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    const saved = (endpoint: string, relay: string | null) => JSON.stringify({ endpoint, relay });
    expect(hostedRefusesSavedPairing(saved("ws://10.0.0.2:47801", null))).toBe(true);
    expect(hostedRefusesSavedPairing(saved("10.0.0.2:47801", "10.0.0.3:443"))).toBe(true);
    expect(hostedRefusesSavedPairing(saved("ws://10.0.0.2:47801", "wss://relay.example"))).toBe(
      false,
    );
    expect(hostedRefusesSavedPairing(saved("wss://atlas.example", null))).toBe(false);
    expect(hostedRefusesSavedPairing("not json")).toBe(false);
    expect(hostedRefusesSavedPairing("null")).toBe(false);
  });

  it("takes a daemon token only for a wss: daemon", async () => {
    const { hostedRefusesDaemon } = await import("./hosted");
    browserTab();
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    expect(hostedRefusesDaemon(null)).toBe(true);
    expect(hostedRefusesDaemon("ws://127.0.0.1:47800/ws")).toBe(true);
    expect(hostedRefusesDaemon("garbage")).toBe(true);
    expect(hostedRefusesDaemon("wss://atlas.example/ws")).toBe(false);
  });

  it("refuses nothing outside the hosted app", async () => {
    const { hostedRefusesDaemon, hostedRefusesPairing, hostedRefusesSavedPairing } = await import(
      "./hosted"
    );
    browserTab();
    expect(hostedRefusesPairing(uri("ws://192.168.1.20:47801"))).toBe(false);
    expect(hostedRefusesPairing("")).toBe(false);
    expect(hostedRefusesSavedPairing(JSON.stringify({ endpoint: "ws://x", relay: null }))).toBe(
      false,
    );
    expect(hostedRefusesDaemon(null)).toBe(false);
  });
});
