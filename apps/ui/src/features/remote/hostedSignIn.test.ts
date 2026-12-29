import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/lib/i18n";
import type { RemoteCredentials } from "./connect";

/**
 * The hosted web app (ADR-098) is served by a relay at `/app/`. It signs in to
 * that relay and comes back through `<origin>/app/auth/callback`.
 */

const relay = vi.hoisted(() => ({
  starts: [] as Array<{ url: string; redirect: string }>,
  completions: [] as string[],
}));

vi.mock("@/lib/store/appStore", () => ({
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: vi.fn(),
  navigate: vi.fn(),
  getState: () => ({ focus: null, elsewhere: {}, connection: { status: "offline" } }),
  restartConnection: vi.fn(),
}));

vi.mock("./connect", async (original) => ({
  ...(await original<typeof import("./connect")>()),
  deviceRegistration: vi.fn(async (kind: string, name: string) => ({
    name,
    kind,
    proof_public_key: "proof",
    noise_static_public_key: "noise",
    platform: "web",
    machine_name: null,
  })),
  readCredentials: vi.fn(async () => null),
  connectProviders: vi.fn(async () => []),
  startLogin: vi.fn(async (url: string, _provider: string, redirect: string) => {
    relay.starts.push({ url, redirect });
    return { provider: "orbit", authorize_url: "https://id.example/authorize", state: "s1" };
  }),
  completeLogin: vi.fn(
    async (_url: string, _p: string, state: string, _c: string, redirect: string) => {
      relay.completions.push(redirect);
      if (state !== "ok") throw new Error("exchange stubbed");
      return {
        tokens: {
          access_token: ["access", "e2e"].join("-"),
          refresh_token: ["refresh", "e2e"].join("-"),
          expires_in: 3600,
          token_type: "Bearer",
        },
        user: { id: "u1", email: "u@example.com", display_name: "U", avatar_url: null },
        device: { id: "d1", name: "web", kind: "web", platform: "web" },
      };
    },
  ),
  writeCredentials: vi.fn(async () => {}),
  ConnectClient: class {
    connectUrl: string;
    user: RemoteCredentials["user"];
    device: RemoteCredentials["device"];
    constructor(credentials: RemoteCredentials) {
      this.connectUrl = credentials.connectUrl;
      this.user = credentials.user;
      this.device = credentials.device;
    }
    async listMachines() {
      return [];
    }
    async me() {
      return {
        user: { id: "u1", email: "u@example.com", display_name: "U", avatar_url: null },
        devices: [],
      };
    }
    async machines() {
      return [];
    }
    async linkedMachines() {
      return null;
    }
    async listPairings() {
      return [];
    }
  },
}));

function savedAccount(): RemoteCredentials {
  return {
    connectUrl: "https://relay.example",
    tokens: {
      access_token: ["access", "e2e"].join("-"),
      refresh_token: ["refresh", "e2e"].join("-"),
      expires_in: 3600,
      token_type: "Bearer",
    },
    expires_at: Date.now() + 3_600_000,
    user: { id: "u1", email: "u@example.com", display_name: "U", avatar_url: null },
    device: {
      id: "d1",
      name: "web",
      kind: "web",
      platform: "web",
      machine_id: null,
      proof_public_key: "proof",
      noise_static_public_key: "noise",
      created_at: new Date(0).toISOString(),
      last_seen: null,
      revoked_at: null,
      scopes: [],
    },
  };
}

function memoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (key) => map.get(key) ?? null,
    key: (index) => [...map.keys()][index] ?? null,
    removeItem: (key) => {
      map.delete(key);
    },
    setItem: (key, value) => {
      map.set(key, value);
    },
  };
}

type FakeWindow = {
  sessionStorage: Storage;
  location: {
    pathname: string;
    search: string;
    assign: ReturnType<typeof vi.fn>;
    replace: ReturnType<typeof vi.fn>;
  };
  history: { replaceState: ReturnType<typeof vi.fn> };
  dispatchEvent: ReturnType<typeof vi.fn>;
};

async function hostedApp(pathname: string, search = "", session = memoryStorage()) {
  vi.stubEnv("BASE_URL", "/app/");
  vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
  vi.stubGlobal("window", {
    localStorage: memoryStorage(),
    sessionStorage: session,
    navigator: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0" },
    location: {
      origin: "https://relay.example",
      pathname,
      search,
      assign: vi.fn(),
      replace: vi.fn(),
    },
    history: { replaceState: vi.fn() },
    addEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  });
  vi.resetModules();
  const store = await import("./remoteStore");
  return { store, window: window as unknown as FakeWindow };
}

/** The other-relay notice as the shell's toaster gets it. */
function otherRelayNotice(url: string) {
  return {
    variant: "info",
    title: i18n.t("shell:pairingErrors.otherRelayApp", { url }),
    ttlMs: 20_000,
  };
}

function otherRelayToasts(pushToast: unknown) {
  return (pushToast as ReturnType<typeof vi.fn>).mock.calls
    .map(([toast]) => toast as { title: string })
    .filter((toast) => toast.title.includes("another rein-connect relay"));
}

afterEach(() => {
  relay.starts.length = 0;
  relay.completions.length = 0;
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe("hosted web app sign-in", () => {
  it("shares the first credential read and client with the relay dial", async () => {
    const { store } = await hostedApp("/app/");
    const { readCredentials } = await import("./connect");
    const { loadConnectClient, currentConnectClient } = await import("./session");
    vi.mocked(readCredentials).mockClear().mockResolvedValueOnce(savedAccount());

    store.initializeRemote();
    const dialing = await loadConnectClient();
    await vi.waitFor(() => expect(store.getRemoteState().lastSyncAt).not.toBeNull());
    expect(readCredentials).toHaveBeenCalledTimes(1);
    expect(dialing).not.toBeNull();
    expect(currentConnectClient()).toBe(dialing);
  });

  it("uses the relay that served the page", async () => {
    const { store } = await hostedApp("/app/");
    expect(store.DEFAULT_CONNECT_URL).toBe("https://relay.example");
    expect(store.getRemoteState().connectUrl).toBe("https://relay.example");
  });

  it("starts with the callback under the base and remembers where it was", async () => {
    const { store, window: page } = await hostedApp("/app/t/thr_1", "?x=1");
    await store.signIn("orbit");
    expect(relay.starts).toEqual([
      { url: "https://relay.example", redirect: "https://relay.example/app/auth/callback" },
    ]);
    expect(page.location.assign).toHaveBeenCalledWith("https://id.example/authorize");
    const pending = JSON.parse(page.sessionStorage.getItem("rein.remote.pending-login") ?? "{}");
    expect(pending.returnTo).toBe("/app/t/thr_1?x=1");
    expect(pending.redirectUri).toBe("https://relay.example/app/auth/callback");
  });

  it("finishes on /app/auth/callback and puts the base root back", async () => {
    const session = memoryStorage();
    session.setItem(
      "rein.remote.pending-login",
      JSON.stringify({
        provider: "orbit",
        state: "s1",
        redirectUri: "https://relay.example/app/auth/callback",
        connectUrl: "https://relay.example",
        returnTo: "/app/",
      }),
    );
    const { store, window: page } = await hostedApp(
      "/app/auth/callback",
      "?error=access_denied&error_description=Denied",
      session,
    );
    store.initializeRemote();
    await vi.waitFor(() => expect(page.history.replaceState).toHaveBeenCalledWith({}, "", "/app/"));
    expect(store.getRemoteState().error).toEqual({ kind: "sent", text: "Denied" });
    // The router follows the address it now shows.
    expect(page.dispatchEvent).toHaveBeenCalledWith(expect.objectContaining({ type: "popstate" }));
    expect(page.location.replace).not.toHaveBeenCalled();
  });

  it("reloads into the base root after a sign-in that started there", async () => {
    const session = memoryStorage();
    session.setItem(
      "rein.remote.pending-login",
      JSON.stringify({
        provider: "orbit",
        state: "ok",
        redirectUri: "https://relay.example/app/auth/callback",
        connectUrl: "https://relay.example",
        returnTo: "/app/",
      }),
    );
    const { store, window: page } = await hostedApp(
      "/app/auth/callback",
      "?code=c1&state=ok",
      session,
    );
    store.initializeRemote();
    // The router read the callback path at boot, so the page reloads even
    // for the base root rather than only rewriting the address.
    await vi.waitFor(() => expect(page.location.replace).toHaveBeenCalledWith("/app/"));
    expect(page.history.replaceState).not.toHaveBeenCalled();
  });

  it("reloads into a dot-free return path inside the base", async () => {
    const session = memoryStorage();
    session.setItem(
      "rein.remote.pending-login",
      JSON.stringify({
        provider: "orbit",
        state: "ok",
        redirectUri: "https://relay.example/app/auth/callback",
        connectUrl: "https://relay.example",
        returnTo: "/app/settings/../t/thr_1",
      }),
    );
    const { store, window: page } = await hostedApp(
      "/app/auth/callback",
      "?code=c1&state=ok",
      session,
    );
    store.initializeRemote();
    await vi.waitFor(() => expect(page.location.replace).toHaveBeenCalledWith("/app/t/thr_1"));
  });

  it("exchanges the code with the redirect it started with", async () => {
    const session = memoryStorage();
    session.setItem(
      "rein.remote.pending-login",
      JSON.stringify({
        provider: "orbit",
        state: "s1",
        redirectUri: "https://relay.example/app/auth/callback",
        connectUrl: "https://relay.example",
        returnTo: "/app/",
      }),
    );
    const { store } = await hostedApp("/app/auth/callback", "?code=c1&state=s1", session);
    store.initializeRemote();
    await vi.waitFor(() =>
      expect(relay.completions).toEqual(["https://relay.example/app/auth/callback"]),
    );
  });

  it("ignores the site's root callback path", async () => {
    const { store, window: page } = await hostedApp("/auth/callback", "?code=c1&state=s1");
    store.initializeRemote();
    await Promise.resolve();
    expect(relay.completions).toEqual([]);
    expect(page.history.replaceState).not.toHaveBeenCalled();
  });

  it("signs in only to its own relay, whatever ?connect= names, and says so once", async () => {
    const { store } = await hostedApp("/app/", "?connect=https%3A%2F%2Fother.example");
    const { pushToast } = await import("@/lib/store/appStore");
    vi.mocked(pushToast).mockClear();
    expect(store.getRemoteState().connectUrl).toBe("https://relay.example");
    store.initializeRemote();
    store.initializeRemote();
    expect(otherRelayToasts(pushToast)).toEqual([otherRelayNotice("https://other.example/app/")]);
    await vi.waitFor(() => expect(store.getRemoteState().phase).toBe("signed_out"));
    expect(store.getRemoteState().connectUrl).toBe("https://relay.example");
    expect(store.getRemoteState().error).toBeNull();
  });

  it("says so signed in too, on any screen, and a refresh doesn't take it back", async () => {
    const { store } = await hostedApp(
      "/app/settings/hosts",
      "?connect=https%3A%2F%2Fother.example",
    );
    const connect = await import("./connect");
    const { pushToast } = await import("@/lib/store/appStore");
    vi.mocked(pushToast).mockClear();
    vi.mocked(connect.readCredentials).mockResolvedValueOnce(savedAccount());
    store.initializeRemote();
    await vi.waitFor(() => expect(store.getRemoteState().lastSyncAt).not.toBeNull());
    expect(store.getRemoteState().phase).toBe("signed_in");
    await store.refresh();
    expect(otherRelayToasts(pushToast)).toEqual([otherRelayNotice("https://other.example/app/")]);
  });

  it.each([
    "mailto%3Arelay%40example.com",
    "javascript%3Aalert(1)",
    "data%3Atext%2Fhtml%2Chi",
    "rein%3A%2F%2Fpair",
    "%25%25garbage",
    "https%3A%2F%2F",
  ])("boots on its own relay when ?connect=%s is no relay", async (value) => {
    const { readCredentials } = await import("./connect");
    const { store } = await hostedApp("/app/", `?connect=${value}`);
    const reads = vi.mocked(readCredentials).mock.calls.length;
    expect(() => store.initializeRemote()).not.toThrow();
    expect(store.getRemoteState().error).toBeNull();
    // The account still loads: boot went on to read the credentials.
    await vi.waitFor(() => expect(store.getRemoteState().phase).toBe("signed_out"));
    expect(vi.mocked(readCredentials).mock.calls.length).toBe(reads + 1);
    expect(store.getRemoteState().connectUrl).toBe("https://relay.example");
  });

  it("offers no other relay", async () => {
    const { store } = await hostedApp("/app/");
    for (const odd of ["mailto:relay@example.com", "javascript:alert(1)", "rein://x", "nope"]) {
      store.setConnectUrl(odd);
      expect(store.getRemoteState().connectUrl).toBe("https://relay.example");
    }
    store.setConnectUrl("https://other.example");
    expect(store.getRemoteState().connectUrl).toBe("https://relay.example");
    store.setConnectUrl("https://relay.example/");
    expect(store.getRemoteState().connectUrl).toBe("https://relay.example");
  });

  it("sends a pairing link for another relay to that relay's web app", async () => {
    const { store } = await hostedApp("/app/add");
    const link = (relayUrl: string) =>
      `rein://pair?c=${encodeURIComponent(relayUrl)}&m=m-orion&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE&e=1999999999`;
    const { pushToast } = await import("@/lib/store/appStore");
    vi.mocked(pushToast).mockClear();
    expect(await store.pairMachine(link("https://other.example"))).toBe(false);
    expect(otherRelayToasts(pushToast)).toEqual([otherRelayNotice("https://other.example/app/")]);
    expect(store.getRemoteState().connectUrl).toBe("https://relay.example");
    // A link whose relay can't be read keeps this relay.
    expect(await store.pairMachine(link("https://"))).toBe(false);
    expect(store.getRemoteState().error).toEqual({ kind: "notPairingLinkOrCode" });
    // Worded for a link or code someone pasted: there is no QR code here.
    const { remoteErrorText } = await import("./remoteError");
    const { setLocalePreference } = await import("@/lib/i18n");
    const error = store.getRemoteState().error;
    expect(error && remoteErrorText(error)).toBe("That isn't a rein pairing link or code.");
    try {
      for (const locale of ["es", "zh-CN", "ja"] as const) {
        await setLocalePreference(locale);
        expect(error && remoteErrorText(error), locale).toBe(
          i18n.t("shell:pairingLinkErrors.notPairingLink"),
        );
        expect(error && remoteErrorText(error), locale).not.toMatch(/QR|二维码/);
      }
    } finally {
      await setLocalePreference("en");
    }
    expect(store.getRemoteState().connectUrl).toBe("https://relay.example");
    // Its own relay's link goes on to sign-in as before.
    expect(await store.pairMachine(link("https://relay.example"))).toBe(false);
    expect(store.getRemoteState().error).toEqual({ kind: "signInToScan" });
  });
});

describe("the relay chooser outside the hosted app", () => {
  it("still takes another relay on desktop and phone builds", async () => {
    vi.stubGlobal("window", {
      localStorage: memoryStorage(),
      sessionStorage: memoryStorage(),
      navigator: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0" },
      location: { origin: "http://localhost:1420", pathname: "/", search: "" },
      history: { replaceState: vi.fn() },
      addEventListener: vi.fn(),
    });
    vi.resetModules();
    const store = await import("./remoteStore");
    store.setConnectUrl("https://other.example");
    expect(store.getRemoteState().connectUrl).toBe("https://other.example");
  });
});
