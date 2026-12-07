// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * The hosted web app opened with a `?pair=` it can never use (ADR-098): the
 * link is stripped and not stored, the computer in use stays selected, and
 * the shell says why once.
 */

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", async () =>
  (await import("@/test/directPairingWasm")).fakeTransportWasm(),
);

const ACTIVE_REMOTE = JSON.stringify({
  connectUrl: "https://relay.example",
  machineId: "m-atlas",
  machineName: "atlas",
  daemonNoiseKey: "ab".repeat(32),
  addresses: ["relay:https://relay.example"],
  online: true,
  relay: true,
});

const hexKey = (seed: number) =>
  Array.from({ length: 32 }, (_, index) =>
    ((seed + index) % 256).toString(16).padStart(2, "0"),
  ).join("");

const pairing = (endpoint: string) =>
  `rein://pair?e=${encodeURIComponent(endpoint)}&d=${hexKey(1)}&p=${hexKey(2)}`;

beforeEach(() => {
  vi.resetModules();
  vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
  window.localStorage.clear();
  window.sessionStorage.clear();
  window.history.replaceState({}, "", "/");
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});

describe("a hosted tab opened with a direct ws:// pairing", () => {
  it("strips it, keeps the machine in use and says so once", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    const uri = pairing("ws://192.168.1.20:47801");
    window.history.replaceState({}, "", `/app/t/abc?pair=${encodeURIComponent(uri)}`);

    const mobile = await import("./mobile");
    await mobile.preparePlatform();

    expect(window.location.search).toBe("");
    expect(window.location.pathname).toBe("/app/t/abc");
    const { peekSecret } = await import("./secrets");
    expect(peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(peekSecret("rein.secure.pending")).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
    const { readBootConfig } = await import("@/lib/client/config");
    expect(readBootConfig()).toMatchObject({ pairing: null, remote: true });

    const { shownToasts } = await import("@/test/toasts");
    const before = shownToasts().length;
    mobile.reportLaunchLinkFailures();
    mobile.reportLaunchLinkFailures();
    const raised = shownToasts().slice(before);
    expect(raised).toHaveLength(1);
    expect(raised[0]).toMatchObject({
      title: "Couldn't use that link",
      description: expect.stringContaining("only opens encrypted connections"),
    });
  });

  it("never selects one read straight from the address bar", async () => {
    window.history.replaceState(
      {},
      "",
      `/app/?pair=${encodeURIComponent(pairing("ws://192.168.1.20:47801"))}&token=boot-token`,
    );
    const { readBootConfig } = await import("@/lib/client/config");
    expect(readBootConfig()).toMatchObject({ pairing: null, secure: false, token: null });

    const good = pairing("wss://atlas.example.ts.net");
    window.history.replaceState({}, "", `/app/?pair=${encodeURIComponent(good)}`);
    expect(readBootConfig()).toMatchObject({ pairing: good, secure: true });
  });
});
