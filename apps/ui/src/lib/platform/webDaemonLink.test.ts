// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type FakeIndexedDb, fakeIndexedDb } from "@/test/indexedDb";

/**
 * `?daemon=` and `?token=` (ADR-230). In a browser tab anything can link to
 * the page, so neither value may change which daemon the tab dials or
 * replace the saved token without the person's yes; the desktop shell's own
 * boot URL (`?daemon=…&token=…&wsl_primary=…`, ADR-220) keeps working with
 * no prompt.
 */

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
