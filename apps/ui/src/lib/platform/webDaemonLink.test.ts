// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DIRECT_LINK } from "@/test/directPairingWasm";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";

/**
 * `?daemon=` and `?token=` (ADR-230). In a browser tab anything can link to
 * the page, so neither value may change which daemon the tab dials or
 * replace the saved token without the person's yes; the desktop shell's own
 * boot URL (`?daemon=…&token=…&wsl_primary=…`, ADR-220) keeps working with
 * no prompt.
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

// Built at run time: secret-shaped values are never literals.
const secret = (...parts: string[]) => parts.join("-");
const SAVED = secret("saved", "daemon", "token");
const FROM_LINK = secret("token", "from", "a", "page");

const enc = encodeURIComponent;
const ADD_ROUTE = { kind: "placeholder", surface: "add", path: "/add" };

let idb: FakeIndexedDb;

beforeEach(() => {
  vi.resetModules();
  idb = fakeIndexedDb();
  vi.stubGlobal("indexedDB", idb.factory);
  vi.stubEnv("VITE_REIN_WEB_HOSTED", "");
  window.localStorage.clear();
  window.sessionStorage.clear();
  window.history.replaceState({}, "", "/");
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.doUnmock("@/features/demo/demoMode");
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

/** A fresh page load at `path`, through the real boot. */
async function boot(path: string) {
  vi.resetModules();
  window.history.replaceState({}, "", path);
  const mobile = await import("./mobile");
  await mobile.preparePlatform();
  const secrets = await import("./secrets");
  const offers = await import("./linkOffer");
  const daemonLink = await import("./daemonLink");
  const { readBootConfig } = await import("@/lib/client/config");
  const { getState } = await import("@/lib/store/appStore");
  raised.length = 0;
  mobile.reportLaunchLinkFailures();
  mobile.reportLaunchLinkFailures();
  return {
    secrets,
    offers,
    daemonLink,
    config: readBootConfig(),
    route: getState().ui.route,
    toasts: [...raised],
  };
}

/** A browser that already uses the default daemon with a saved token. */
async function savedToken() {
  const first = await boot("/");
  await first.secrets.setSecret("rein.token", SAVED);
}

describe("a browser tab opened with `?daemon=` / `?token=`", () => {
  it("only offers someone else's daemon: nothing is stored and the daemon in use stays", async () => {
    await savedToken();
    const page = await boot(
      `/t/abc?daemon=${enc("wss://evil.example/ws")}&token=${FROM_LINK}&theme=dark`,
    );

    // Off the address bar, every other parameter kept; a reload keeps neither.
    expect(window.location.search).toBe("?theme=dark");
    expect(window.location.href).not.toContain(FROM_LINK);
    expect(page.secrets.peekSecret("rein.token")).toBe(SAVED);
    expect(page.secrets.peekSecret("rein.pairing")).toBeNull();
    expect(page.config).toMatchObject({ daemonUrl: null, token: SAVED, secure: false });
    const offer = page.offers.currentLinkOffer();
    expect(offer).toMatchObject({
      kind: "daemon",
      daemon: "wss://evil.example/ws",
      host: "evil.example",
      current: "127.0.0.1:47800",
      tokenOnly: false,
      plaintextRemote: false,
    });
    // The offer's name carries no secret.
    expect(offer?.raw).not.toContain(FROM_LINK);
    expect(page.route).toEqual(ADD_ROUTE);
    expect(page.toasts).toEqual([]);
  });

  it.each([
    ["ws://evil.example:47800/ws", true],
    ["ws://192.168.1.24:47800/ws", true],
    ["ws://localhost.evil.example/ws", true],
    ["ws://127.0.0.1:47801/ws", false],
    ["ws://[::1]:47800/ws", false],
    ["wss://atlas.example.ts.net/ws", false],
  ])("warns about plain ws:// off this computer (%s → %s)", async (address, warned) => {
    const page = await boot(`/?daemon=${enc(address)}&token=${FROM_LINK}`);
    expect(page.offers.currentLinkOffer()).toMatchObject({
      kind: "daemon",
      plaintextRemote: warned,
    });
  });

  it("never overwrites the saved token with a token-only link: it asks first", async () => {
    await savedToken();
    const page = await boot(`/?token=${FROM_LINK}`);
    expect(window.location.search).toBe("");
    expect(page.secrets.peekSecret("rein.token")).toBe(SAVED);
    expect(page.config.token).toBe(SAVED);
    expect(page.offers.currentLinkOffer()).toMatchObject({
      kind: "daemon",
      daemon: "ws://127.0.0.1:47800/ws",
      tokenOnly: true,
    });
  });

  it("never hands the saved token to another daemon", async () => {
    await savedToken();
    const page = await boot(`/?daemon=${enc("ws://127.0.0.1:47801/ws")}`);
    const offer = page.offers.currentLinkOffer();
    expect(offer).toMatchObject({ kind: "daemon", token: null, tokenOnly: false });

    // Even on a yes, the other daemon gets no token.
    const taken = page.offers.takeLinkOffer(offer as NonNullable<typeof offer>);
    const reload = vi.fn();
    await page.daemonLink.acceptDaemonLink(taken as never, reload);
    expect(reload).toHaveBeenCalledOnce();
    const next = await boot("/");
    expect(next.config).toMatchObject({ daemonUrl: "ws://127.0.0.1:47801/ws", token: null });
  });

  it("stores nothing on a no, and a reload offers nothing", async () => {
    await savedToken();
    const page = await boot(`/?daemon=${enc("wss://evil.example/ws")}&token=${FROM_LINK}`);
    page.offers.dismissLinkOffer();
    expect(page.secrets.peekSecret("rein.token")).toBe(SAVED);

    const again = await boot("/t/abc");
    expect(again.offers.currentLinkOffer()).toBeNull();
    expect(again.secrets.peekSecret("rein.token")).toBe(SAVED);
    expect(again.secrets.peekSecret("rein.pairing")).toBeNull();
    expect(again.config).toMatchObject({ daemonUrl: null, token: SAVED });
  });

  it("uses the daemon from then on only after a yes", async () => {
    const page = await boot(`/?daemon=${enc("ws://127.0.0.1:47801/ws")}&token=${FROM_LINK}`);
    const offer = page.offers.currentLinkOffer();
    const taken = page.offers.takeLinkOffer(offer as NonNullable<typeof offer>);
    expect(taken).toBe(offer);
    // A second tap acts on nothing.
    expect(page.offers.takeLinkOffer(offer as NonNullable<typeof offer>)).toBeNull();
    const reload = vi.fn();
    await page.daemonLink.acceptDaemonLink(taken as never, reload);
    expect(reload).toHaveBeenCalledOnce();

    const next = await boot("/");
    expect(next.config).toMatchObject({ daemonUrl: "ws://127.0.0.1:47801/ws", token: FROM_LINK });
    // The same link again changes nothing, so it asks nothing.
    const same = await boot(`/?daemon=${enc("ws://127.0.0.1:47801/ws")}&token=${FROM_LINK}`);
    expect(same.offers.currentLinkOffer()).toBeNull();
    expect(same.toasts).toEqual([]);
    expect(window.location.search).toBe("");
  });

  it("takes a link that changes nothing off the address bar without asking", async () => {
    await savedToken();
    const page = await boot(`/?daemon=${enc("ws://127.0.0.1:47800/ws")}&token=${SAVED}&theme=dark`);
    expect(window.location.search).toBe("?theme=dark");
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.toasts).toEqual([]);
    expect(page.config).toMatchObject({ daemonUrl: null, token: SAVED });
  });

  it("strips empty values and offers nothing", async () => {
    const page = await boot("/?daemon=&token=&theme=dark");
    expect(window.location.search).toBe("?theme=dark");
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.toasts).toEqual([]);
  });

  const HOSTILE: Record<string, string> = {
    "two daemons": `daemon=${enc("ws://127.0.0.1:47800/ws")}&daemon=${enc("ws://evil.example/ws")}`,
    "two tokens": `token=${SAVED}&token=${FROM_LINK}`,
    "an empty and a real token": `token=&token=${FROM_LINK}`,
    "a user name that reads as loopback": `daemon=${enc("ws://127.0.0.1:47800@evil.example/ws")}&token=${FROM_LINK}`,
    "an http address": `daemon=${enc("http://evil.example/ws")}&token=${FROM_LINK}`,
    "a script URL": `daemon=${enc(["java", "script:alert(1)"].join(""))}`,
    "a double-encoded address": `daemon=${enc(enc("ws://evil.example/ws"))}`,
    "an address with a fragment": `daemon=${enc("ws://evil.example/ws#x")}`,
    "an address with a bare fragment": `daemon=${enc("ws://127.0.0.1:47800/ws#")}`,
    "a scheme-relative address": `daemon=${enc("//evil.example/ws")}`,
  };

  it.each(Object.entries(HOSTILE))(
    "refuses %s with no offer, nothing stored, and says so once",
    async (_, query) => {
      await savedToken();
      const page = await boot(`/t/abc?${query}&theme=dark`);
      expect(window.location.search).toBe("?theme=dark");
      expect(page.offers.currentLinkOffer()).toBeNull();
      expect(page.secrets.peekSecret("rein.token")).toBe(SAVED);
      expect(page.secrets.peekSecret("rein.pairing")).toBeNull();
      expect(page.config).toMatchObject({ daemonUrl: null, token: SAVED });
      expect(page.route).not.toEqual(ADD_ROUTE);
      expect(page.toasts).toHaveLength(1);
      expect(page.toasts[0]).toMatchObject({ title: "Couldn't use that link" });
    },
  );

  it("drops the daemon and token of a link that also has a `?pair=`", async () => {
    await savedToken();
    const page = await boot(
      `/?daemon=${enc("wss://evil.example/ws")}&token=${FROM_LINK}&pair=${enc("not a link")}`,
    );
    expect(window.location.search).toBe("");
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.secrets.peekSecret("rein.token")).toBe(SAVED);
    expect(page.config).toMatchObject({ daemonUrl: null, token: SAVED });
  });

  it("never reads the daemon or token straight from the address bar", async () => {
    window.history.replaceState(
      {},
      "",
      `/?daemon=${enc("ws://evil.example/ws")}&token=${FROM_LINK}&wsl_primary=Ubuntu`,
    );
    const { readBootConfig } = await import("@/lib/client/config");
    expect(readBootConfig()).toMatchObject({ daemonUrl: null, token: null, wslPrimary: null });
  });

  it("makes no offer in the demo, which dials no daemon", async () => {
    vi.doMock("@/features/demo/demoMode", async (importOriginal) => ({
      ...(await importOriginal<typeof import("@/features/demo/demoMode")>()),
      isDemoMode: () => true,
    }));
    const page = await boot(`/?daemon=${enc("wss://evil.example/ws")}&token=${FROM_LINK}`);
    expect(window.location.search).toBe("");
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.secrets.peekSecret("rein.token")).toBeNull();
  });

  it("asks nothing after a daemon chosen inside the app (Connect by URL) restarts the page", async () => {
    await boot("/");
    const mobile = await import("./mobile");
    // What `adoptDaemon` commits: saved first, then the address put on the URL.
    await mobile.commitPairing(
      { daemon: "ws://192.168.1.5:47800/ws", token: FROM_LINK },
      { beforeMount: true },
    );
    const page = await boot(`${window.location.pathname}${window.location.search}`);
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.toasts).toEqual([]);
    expect(window.location.search).toBe("");
    expect(page.config).toMatchObject({ daemonUrl: "ws://192.168.1.5:47800/ws", token: FROM_LINK });
  });

  it("ignores a saved record whose address cannot be dialed", async () => {
    const first = await boot("/");
    await first.secrets.setSecret(
      "rein.pairing",
      JSON.stringify({ daemon: "http://evil.example/ws", token: FROM_LINK }),
    );
    const page = await boot("/");
    expect(page.config.daemonUrl).toBeNull();
  });
});

describe("a daemon link where boot dials something else first", () => {
  const ACTIVE = {
    connectUrl: "https://connect.example",
    machineId: "m-orion",
    machineName: "orion",
    daemonNoiseKey: "cd".repeat(32),
    addresses: [],
    online: true,
    relay: true,
  };
  const OTHER = "ws://127.0.0.1:47801/ws";

  /** Accepts the offer on screen as the card's Connect does, without the reload. */
  async function yes(page: Awaited<ReturnType<typeof boot>>) {
    const offer = page.offers.currentLinkOffer();
    const taken = page.offers.takeLinkOffer(offer as NonNullable<typeof offer>);
    const reload = vi.fn();
    await page.daemonLink.acceptDaemonLink(taken as never, reload);
    expect(reload).toHaveBeenCalledOnce();
  }

  async function storedPairing() {
    const first = await boot("/");
    await first.secrets.setSecret("rein.secure.pairing-uri", DIRECT_LINK);
    expect((await boot("/")).config).toMatchObject({ localSecure: true, pairing: DIRECT_LINK });
  }

  it("names a stored direct pairing on the card, not the plaintext daemon", async () => {
    await storedPairing();
    const page = await boot(`/?daemon=${enc(OTHER)}&token=${FROM_LINK}`);
    expect(page.offers.currentLinkOffer()).toMatchObject({
      kind: "daemon",
      daemon: OTHER,
      replaces: {
        remote: null,
        direct: { id: "ab".repeat(32), endpoint: "ws://192.168.1.24:47800", label: null },
      },
    });
  });

  it("boots on the new daemon after a yes, with the direct pairing gone", async () => {
    await storedPairing();
    const page = await boot(`/?daemon=${enc(OTHER)}&token=${FROM_LINK}`);
    await yes(page);
    const next = await boot("/");
    expect(next.secrets.peekSecret("rein.secure.pairing-uri")).toBeNull();
    expect(next.config).toMatchObject({
      daemonUrl: OTHER,
      token: FROM_LINK,
      pairing: null,
      localSecure: false,
      secure: false,
      remote: false,
    });
  });

  it("asks even for the daemon and token already saved, while a direct pairing is dialed", async () => {
    await savedToken();
    const first = await boot("/");
    await first.secrets.setSecret(
      "rein.secure.pin",
      JSON.stringify({
        endpoint: "ws://192.168.1.30:47800",
        daemonPublic: "ef".repeat(32),
        label: "atlas",
      }),
    );
    const page = await boot(`/?daemon=${enc("ws://127.0.0.1:47800/ws")}&token=${SAVED}`);
    expect(page.offers.currentLinkOffer()).toMatchObject({
      kind: "daemon",
      tokenOnly: false,
      replaces: { direct: { label: "atlas" } },
    });
    await yes(page);
    const next = await boot("/");
    expect(next.secrets.peekSecret("rein.secure.pin")).toBeNull();
    expect(next.config).toMatchObject({ daemonUrl: null, token: SAVED, localSecure: false });
  });

  it("names the rein-connect computer in front, and a yes puts the daemon in front", async () => {
    await savedToken();
    window.localStorage.setItem("rein.remote.active", JSON.stringify(ACTIVE));
    expect((await boot("/")).config).toMatchObject({ remote: true });
    const page = await boot(`/?daemon=${enc(OTHER)}&token=${FROM_LINK}`);
    expect(page.offers.currentLinkOffer()).toMatchObject({
      kind: "daemon",
      replaces: { remote: { id: "m-orion", name: "orion" }, direct: null },
    });
    await yes(page);
    const next = await boot("/");
    expect(window.localStorage.getItem("rein.remote.active")).toBeNull();
    expect(next.config).toMatchObject({
      daemonUrl: OTHER,
      token: FROM_LINK,
      remote: false,
      secure: false,
    });
  });

  it("asks nothing for this tab's own daemon while a rein-connect computer is in front", async () => {
    await savedToken();
    window.localStorage.setItem("rein.remote.active", JSON.stringify(ACTIVE));
    const page = await boot(`/?daemon=${enc("ws://127.0.0.1:47800/ws")}&token=${SAVED}`);
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.config).toMatchObject({ remote: true });
  });

  it("changes nothing on a no: the pairing, the computer in front and the token stay", async () => {
    await savedToken();
    await storedPairing();
    window.localStorage.setItem("rein.remote.active", JSON.stringify(ACTIVE));
    const before = (await boot("/")).config;
    const page = await boot(`/?daemon=${enc(OTHER)}&token=${FROM_LINK}`);
    expect(page.offers.currentLinkOffer()).toMatchObject({
      replaces: { remote: { name: "orion" }, direct: { id: "ab".repeat(32) } },
    });
    page.offers.dismissLinkOffer();
    const next = await boot("/");
    expect(next.secrets.peekSecret("rein.secure.pairing-uri")).toBe(DIRECT_LINK);
    expect(next.secrets.peekSecret("rein.token")).toBe(SAVED);
    expect(next.secrets.peekSecret("rein.pairing")).toBeNull();
    expect(window.localStorage.getItem("rein.remote.active")).not.toBeNull();
    expect(next.config).toEqual(before);
  });
});

describe("the default daemon's saved token", () => {
  it("stays saved through a yes to another daemon, and comes back with it", async () => {
    await savedToken();
    const away = await boot(`/?daemon=${enc("ws://127.0.0.1:47801/ws")}`);
    let offer = away.offers.currentLinkOffer();
    await away.daemonLink.acceptDaemonLink(
      away.offers.takeLinkOffer(offer as NonNullable<typeof offer>) as never,
      vi.fn(),
    );
    const there = await boot("/");
    expect(there.secrets.peekSecret("rein.token")).toBe(SAVED);
    expect(there.config).toMatchObject({ daemonUrl: "ws://127.0.0.1:47801/ws", token: null });

    // A link back to the default daemon, with no token: it says the saved one is used.
    const back = await boot(`/?daemon=${enc("ws://127.0.0.1:47800/ws")}`);
    offer = back.offers.currentLinkOffer();
    expect(offer).toMatchObject({ kind: "daemon", usesSavedToken: true, token: null });
    await back.daemonLink.acceptDaemonLink(
      back.offers.takeLinkOffer(offer as NonNullable<typeof offer>) as never,
      vi.fn(),
    );
    const home = await boot("/");
    expect(home.secrets.peekSecret("rein.pairing")).toBeNull();
    expect(home.config).toMatchObject({ daemonUrl: null, token: SAVED });
  });
});

describe("Connect by URL in a browser tab", () => {
  it("keeps the default daemon's token, and a no-token link back to it uses that token", async () => {
    await savedToken();
    const { adoptDaemon } = await import("@/features/remote/addComputer");
    await adoptDaemon("ws://192.168.1.5:47800/ws", FROM_LINK);
    const there = await boot("/");
    expect(there.secrets.peekSecret("rein.token")).toBe(SAVED);
    expect(there.config).toMatchObject({
      daemonUrl: "ws://192.168.1.5:47800/ws",
      token: FROM_LINK,
    });

    const back = await boot(`/?daemon=${enc("ws://127.0.0.1:47800/ws")}`);
    const offer = back.offers.currentLinkOffer();
    expect(offer).toMatchObject({ kind: "daemon", usesSavedToken: true, token: null });
    await back.daemonLink.acceptDaemonLink(
      back.offers.takeLinkOffer(offer as NonNullable<typeof offer>) as never,
      vi.fn(),
    );
    const home = await boot("/");
    expect(home.config).toMatchObject({ daemonUrl: null, token: SAVED });
  });
});

describe("a yes to a daemon link", () => {
  it("restarts without the link's `?secure=`, `?relay=` or `?connect=`", async () => {
    const { inboxRestartAddress } = await import("./daemonLink");
    expect(
      inboxRestartAddress("?secure=1&theme=dark&relay=1&connect=https%3A%2F%2Fc.example"),
    ).toBe("/?theme=dark");
    expect(inboxRestartAddress("?secure=1")).toBe("/");
  });

  it("dials the consented daemon in plain text even if the link said `?secure=1`", async () => {
    const page = await boot(
      `/?secure=1&daemon=${enc("ws://127.0.0.1:47801/ws")}&token=${FROM_LINK}`,
    );
    const offer = page.offers.currentLinkOffer();
    await page.daemonLink.acceptDaemonLink(
      page.offers.takeLinkOffer(offer as NonNullable<typeof offer>) as never,
      vi.fn(),
    );
    const next = await boot(page.daemonLink.inboxRestartAddress(window.location.search));
    expect(next.config).toMatchObject({
      daemonUrl: "ws://127.0.0.1:47801/ws",
      token: FROM_LINK,
      localSecure: false,
    });
  });

  it("leaves the direct pairing and the computer in front alone when saving fails", async () => {
    await savedToken();
    const first = await boot("/");
    await first.secrets.setSecret("rein.secure.pairing-uri", DIRECT_LINK);
    const active = { machineId: "m-orion", machineName: "orion" };
    window.localStorage.setItem(
      "rein.remote.active",
      JSON.stringify({
        connectUrl: "https://connect.example",
        ...active,
        daemonNoiseKey: "cd".repeat(32),
        addresses: [],
        online: true,
        relay: true,
      }),
    );
    const page = await boot(`/?daemon=${enc("ws://127.0.0.1:47801/ws")}&token=${FROM_LINK}`);
    const offer = page.offers.currentLinkOffer();
    const taken = page.offers.takeLinkOffer(offer as NonNullable<typeof offer>);
    const setSecret = vi.spyOn(page.secrets, "setSecret").mockRejectedValue(new Error("locked"));
    const reload = vi.fn();
    await expect(page.daemonLink.acceptDaemonLink(taken as never, reload)).rejects.toThrow(
      "locked",
    );
    setSecret.mockRestore();
    expect(reload).not.toHaveBeenCalled();
    expect(page.secrets.peekSecret("rein.secure.pairing-uri")).toBe(DIRECT_LINK);
    expect(page.secrets.peekSecret("rein.pairing")).toBeNull();
    expect(page.secrets.peekSecret("rein.token")).toBe(SAVED);
    expect(window.localStorage.getItem("rein.remote.active")).not.toBeNull();
  });
});

describe("the desktop shell's own boot URL (ADR-220)", () => {
  function stubDesktopShell() {
    const keychain = new Map<string, string>();
    const invoke = async (
      command: string,
      args: { service?: string; account?: string; secret?: string } = {},
    ) => {
      const id = `${args.service}/${args.account}`;
      if (command === "keychain_get") return keychain.get(id) ?? null;
      if (command === "keychain_set") {
        keychain.set(id, args.secret ?? "");
        return null;
      }
      if (command === "keychain_delete") {
        keychain.delete(id);
        return null;
      }
      return null;
    };
    (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
      invoke,
      transformCallback: () => 0,
    };
    return keychain;
  }

  it("keeps connecting with no prompt: token saved, daemon and WSL primary read", async () => {
    const keychain = stubDesktopShell();
    const token = secret("desktop", "boot", "token");
    const page = await boot(
      `/?daemon=${enc("ws://127.0.0.1:47801/ws")}&token=${token}&wsl_primary=Ubuntu`,
    );
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.toasts).toEqual([]);
    expect(page.route).not.toEqual(ADD_ROUTE);
    // The token leaves the address bar for the keychain; the daemon stays.
    const params = new URLSearchParams(window.location.search);
    expect(params.has("token")).toBe(false);
    expect(params.get("daemon")).toBe("ws://127.0.0.1:47801/ws");
    expect(params.get("wsl_primary")).toBe("Ubuntu");
    expect(keychain.get("rein/rein.token")).toBe(token);
    expect(page.config).toMatchObject({
      daemonUrl: "ws://127.0.0.1:47801/ws",
      token,
      wslPrimary: "Ubuntu",
      localSecure: false,
    });
  });

  it("follows a new boot URL (another port or token) with no prompt", async () => {
    stubDesktopShell();
    await boot(`/?daemon=${enc("ws://127.0.0.1:47800/ws")}&token=${secret("first")}`);
    const token = secret("second");
    const page = await boot(`/?daemon=${enc("ws://127.0.0.1:47802/ws")}&token=${token}`);
    expect(page.offers.currentLinkOffer()).toBeNull();
    expect(page.config).toMatchObject({ daemonUrl: "ws://127.0.0.1:47802/ws", token });
  });
});
