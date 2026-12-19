// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";

/**
 * The hosted web app opened with a `?pair=` (ADR-098): it goes through the
 * same full decode and endpoint check as Add a computer (`readDirectLink`)
 * before it is offered (ADR-230, `webPairOffer.test.ts`). One that fails is
 * stripped and not offered, the computer in use stays selected, and the
 * shell says why once.
 */

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));
vi.mock("@/gen/transport-wasm/rein_transport_wasm", async () =>
  (await import("@/test/directPairingWasm")).fakeTransportWasm(),
);

/** Every toast raised, even one that replaces the same message on screen. */
const raised = vi.hoisted(() => [] as Array<{ title: string; description: string | undefined }>);
vi.mock("@/lib/toast", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/toast")>();
  return {
    ...actual,
    pushToast: (input: { title: string; description?: string }) => {
      raised.push({ title: input.title, description: input.description });
      return 0;
    },
  };
});

const ACTIVE_REMOTE = JSON.stringify({
  connectUrl: "https://relay.example",
  machineId: "m-atlas",
  machineName: "atlas",
  daemonNoiseKey: "ab".repeat(32),
  addresses: ["relay:https://relay.example"],
  online: true,
  relay: true,
});

const hexKey = (seed: number, length = 32) =>
  Array.from({ length }, (_, index) => ((seed + index) % 256).toString(16).padStart(2, "0")).join(
    "",
  );

const pairing = (endpoint: string, psk = hexKey(2)) =>
  `rein://pair?e=${encodeURIComponent(endpoint)}&d=${hexKey(1)}&p=${psk}`;

/** Links that must never displace a working computer, by what is wrong with them. */
const BAD_LINKS: Record<string, string> = {
  "a plain ws:// socket": pairing("ws://192.168.1.20:47801"),
  "a truncated secret": pairing("wss://atlas.example.ts.net", hexKey(2, 20)),
  "wss:// with no host": pairing("wss://"),
  "a fragment": pairing("wss://atlas.example.ts.net/secure#notes"),
  garbage: "not a pairing link",
};

const PIN = JSON.stringify({
  endpoint: "wss://atlas.example.ts.net",
  daemonPublic: hexKey(9),
  label: "atlas",
  relay: null,
});

let idb: FakeIndexedDb;

beforeEach(() => {
  vi.resetModules();
  vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
  window.localStorage.clear();
  window.sessionStorage.clear();
  window.history.replaceState({}, "", "/");
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});

/** A fresh page load at `path`, through the real boot. */
async function boot(path: string) {
  vi.resetModules();
  window.history.replaceState({}, "", path);
  const mobile = await import("./mobile");
  await mobile.preparePlatform();
  const secrets = await import("./secrets");
  const { readBootConfig } = await import("@/lib/client/config");
  raised.length = 0;
  mobile.reportLaunchLinkFailures();
  mobile.reportLaunchLinkFailures();
  return { secrets, config: readBootConfig(), toasts: [...raised] };
}

describe("a hosted tab opened with a direct pairing it can't use", () => {
  it("strips it, keeps the machine in use and says so once", async () => {
    window.localStorage.setItem("rein.remote.active", ACTIVE_REMOTE);
    const uri = pairing("ws://192.168.1.20:47801");
    const { secrets, config, toasts } = await boot(`/app/t/abc?pair=${encodeURIComponent(uri)}`);

    expect(window.location.search).toBe("");
    expect(window.location.pathname).toBe("/app/t/abc");
    expect(secrets.peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(secrets.peekSecret("rein.secure.pending")).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).toBe(ACTIVE_REMOTE);
    expect(config).toMatchObject({ pairing: null, remote: true });
    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toMatchObject({
      title: "Couldn't use that link",
      description: expect.stringContaining("only opens encrypted connections"),
    });
  });

  it.each(Object.entries(BAD_LINKS))("keeps the pinned computer for %s", async (_, link) => {
    const first = await boot("/app/");
    await first.secrets.setSecret("rein.secure.pin", PIN);

    const { secrets, config, toasts } = await boot(
      `/app/t/abc?pair=${encodeURIComponent(link)}&theme=dark`,
    );
    expect(window.location.search).toBe("?theme=dark");
    expect(secrets.peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(secrets.peekSecret("rein.secure.pending")).toBeNull();
    expect(secrets.peekSecret("rein.secure.pin")).toBe(PIN);
    expect(config).toMatchObject({ pairing: null, secure: true });
    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toMatchObject({ title: "Couldn't use that link" });

    // A reload is clean: the pin, nothing pending, nothing to say.
    const again = await boot("/app/t/abc");
    expect(again.secrets.peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(again.secrets.peekSecret("rein.secure.pin")).toBe(PIN);
    expect(again.toasts).toHaveLength(0);
  });

  it("offers one that decodes, and stores nothing before a yes (ADR-230)", async () => {
    const good = pairing("wss://atlas.example.ts.net");
    const { secrets, config, toasts } = await boot(`/app/?pair=${encodeURIComponent(good)}`);
    expect(window.location.search).toBe("");
    expect(secrets.peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(config).toMatchObject({ pairing: null, secure: false });
    const { currentLinkOffer } = await import("./linkOffer");
    expect(currentLinkOffer()).toMatchObject({ kind: "direct", raw: good });
    expect(toasts).toHaveLength(0);
  });

  it("never selects one read straight from the address bar", async () => {
    window.history.replaceState(
      {},
      "",
      `/app/?pair=${encodeURIComponent(pairing("ws://192.168.1.20:47801"))}&token=boot-token`,
    );
    const { readBootConfig } = await import("@/lib/client/config");
    expect(readBootConfig()).toMatchObject({ pairing: null, secure: false, token: null });

    // Not even one that would decode: only boot's decoder stores a pairing.
    const good = pairing("wss://atlas.example.ts.net");
    window.history.replaceState({}, "", `/app/?pair=${encodeURIComponent(good)}`);
    expect(readBootConfig()).toMatchObject({ pairing: null, secure: false });
  });
});
