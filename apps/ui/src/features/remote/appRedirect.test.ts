import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * The desktop and phone apps always sign in with `rein://callback`: the
 * provider redirects there and the OS hands the code back to the app. Only a
 * browser tab returns through its own `/auth/callback`.
 */

const relay = vi.hoisted(() => ({
  allowed: [] as string[],
  starts: [] as string[],
  refusal: "redirect_uri_not_allowed",
  /** Each start gets its own OIDC state, as the relay's do. */
  flows: 0,
  /** `[state, code, redirect]` of every code exchange. */
  completions: [] as [string, string, string][],
  /** When set, the next start waits for it before answering. */
  hold: null as Promise<void> | null,
  authorizeUrl: "https://id.example/authorize",
  /** When set, the next code exchange waits for it before answering. */
  exchangeHold: null as Promise<void> | null,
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
    platform: "ios",
    machine_name: null,
  })),
  readCredentials: vi.fn(async () => null),
  startLogin: vi.fn(async (_url: string, _provider: string, redirect: string) => {
    relay.starts.push(redirect);
    const hold = relay.hold;
    relay.hold = null;
    if (hold) await hold;
    if (!relay.allowed.includes(redirect)) {
      throw Object.assign(new Error("redirect_uri is not registered for this provider"), {
        code: relay.refusal,
        hint: null,
      });
    }
    relay.flows += 1;
    return {
      provider: "orbit",
      authorize_url: relay.authorizeUrl,
      state: `s${relay.flows}`,
    };
  }),
  startDeviceGrant: vi.fn(async () => {
    throw new Error("device grant stubbed");
  }),
  completeLogin: vi.fn(
    async (_url: string, _provider: string, state: string, code: string, redirect: string) => {
      relay.completions.push([state, code, redirect]);
      const hold = relay.exchangeHold;
      relay.exchangeHold = null;
      if (hold) await hold;
      // Stop before the session is established; only the exchange matters here.
      throw new Error("exchange stubbed");
    },
  ),
}));

import {
  OTA_APPLY_AWAY_MS,
  resetSafeApplyForTests,
  watchSafeApply,
} from "@/lib/platform/otaSafeApply";
import {
  getRemoteState,
  initializeRemote,
  remoteStore,
  setConnectUrl,
  signIn,
  signInWithDeviceCode,
} from "./remoteStore";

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

const opened: string[] = [];
let session: Storage;

let failOpener = false;
/** When set, the opener waits for it before answering. */
let holdOpener: Promise<void> | null = null;
/** The listener the view registered for the desktop shell's `rein://deep-link` event. */
let deepLinkListener: ((message: { payload: unknown }) => void) | null = null;

const USER_AGENTS = {
  phone: "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)",
  desktop: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15",
};

function stubApp(kind: keyof typeof USER_AGENTS) {
  session = memoryStorage();
  vi.stubGlobal("window", {
    localStorage: memoryStorage(),
    sessionStorage: session,
    navigator: { userAgent: USER_AGENTS[kind] },
    location: { origin: "tauri://localhost", pathname: "/", search: "", assign: vi.fn() },
    history: { replaceState: vi.fn() },
    addEventListener: vi.fn(),
    __TAURI_INTERNALS__: {
      invoke: vi.fn(async (command: string, args: { url?: string; event?: string }) => {
        if (command === "plugin:opener|open_url" && args.url) {
          if (failOpener) throw "no browser";
          opened.push(args.url);
          if (holdOpener) await holdOpener;
        }
        return null;
      }),
      transformCallback: (callback: (message: { payload: unknown }) => void) => {
        deepLinkListener = callback;
        return 1;
      },
    },
  });
}

function stubBrowser() {
  session = memoryStorage();
  vi.stubGlobal("window", {
    localStorage: memoryStorage(),
    sessionStorage: session,
    navigator: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0" },
    location: { origin: "https://app.test", pathname: "/", search: "", assign: vi.fn() },
    history: { replaceState: vi.fn() },
    addEventListener: vi.fn(),
  });
}

/** Delivers `rein://` URLs as the desktop shell's deep-link event does. */
async function openOnDesktop(...urls: string[]): Promise<void> {
  deliverOnDesktop(...urls);
  await vi.waitFor(() => expect(getRemoteState().busy).toBeNull());
}

/** Delivers without waiting for the form to settle. */
function deliverOnDesktop(...urls: string[]): void {
  if (!deepLinkListener) initializeRemote();
  expect(deepLinkListener).not.toBeNull();
  deepLinkListener?.({ payload: urls });
}

function gate(): { promise: Promise<void>; open: () => void } {
  let open = () => {};
  const promise = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { promise, open };
}

function pendingRedirect(): string | null {
  const raw = session.getItem("rein.remote.pending-login");
  return raw === null ? null : (JSON.parse(raw) as { redirectUri: string }).redirectUri;
}

beforeEach(() => {
  relay.starts = [];
  relay.completions = [];
  relay.refusal = "redirect_uri_not_allowed";
  failOpener = false;
  holdOpener = null;
  relay.hold = null;
  relay.authorizeUrl = "https://id.example/authorize";
  relay.exchangeHold = null;
  opened.length = 0;
  remoteStore.setState({
    ...remoteStore.getState(),
    phase: "signed_out",
    connectUrl: "https://relay.test",
    error: null,
    busy: null,
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe.each(["phone", "desktop"] as const)("%s sign-in redirect", (kind) => {
  beforeEach(() => stubApp(kind));

  it("always sends rein://callback and opens the system browser", async () => {
    relay.allowed = ["rein://callback"];
    await signIn("orbit");
    expect(relay.starts).toEqual(["rein://callback"]);
    expect(opened).toEqual(["https://id.example/authorize"]);
    expect(pendingRedirect()).toBe("rein://callback");
    // The form stays usable while the browser is open.
    expect(getRemoteState().phase).toBe("signed_out");
    expect(getRemoteState().busy).toBeNull();
  });

  it("never switches interfaces on the return from the sign-in browser (WP39)", async () => {
    relay.allowed = ["rein://callback"];
    resetSafeApplyForTests();
    const page = Object.assign(new EventTarget(), {
      visibilityState: "visible" as DocumentVisibilityState,
      activeElement: null,
    });
    let clock = 0;
    let applied = 0;
    const stop = watchSafeApply({
      document: page as unknown as Document,
      apply: () => {
        applied += 1;
      },
      now: () => clock,
      schedule: (run) => {
        run();
        return () => undefined;
      },
    });
    const away = () => {
      page.visibilityState = "hidden";
      page.dispatchEvent(new Event("visibilitychange"));
      clock += OTA_APPLY_AWAY_MS;
      page.visibilityState = "visible";
      page.dispatchEvent(new Event("visibilitychange"));
    };
    try {
      await signIn("orbit");
      expect(opened).toEqual(["https://id.example/authorize"]);
      away();
      expect(applied).toBe(0);
      // Only that return: a later one applies.
      away();
      expect(applied).toBe(1);
    } finally {
      stop();
      resetSafeApplyForTests();
    }
  });

  it("never falls back to another redirect when the relay refuses it", async () => {
    relay.allowed = ["h4rn://callback"];
    await signIn("orbit");
    expect(relay.starts).toEqual(["rein://callback"]);
    expect(getRemoteState().phase).toBe("error");
    expect(opened).toEqual([]);
  });
});

describe("desktop sign-in callback", () => {
  beforeEach(() => {
    stubApp("desktop");
    relay.allowed = ["rein://callback"];
  });

  it("finishes the sign-in from the rein://callback deep link, once", async () => {
    await signIn("orbit");
    const state = `s${relay.flows}`;
    const url = `rein://callback?code=c1&state=${state}`;
    await openOnDesktop(url);
    // A second delivery of the same link does not spend the flow again.
    await openOnDesktop(url);
    expect(relay.completions).toEqual([[state, "c1", "rein://callback"]]);
  });

  it("ignores a stale browser tab from an earlier attempt", async () => {
    await signIn("orbit");
    const stale = `s${relay.flows}`;
    await signIn("orbit");
    const current = `s${relay.flows}`;
    await openOnDesktop(`rein://callback?error=access_denied&state=${stale}`);
    expect(getRemoteState().phase).toBe("signed_out");
    expect(getRemoteState().error).toBeNull();
    await openOnDesktop(`rein://callback?code=c2&state=${current}`);
    expect(relay.completions).toEqual([[current, "c2", "rein://callback"]]);
  });

  it("ignores an old callback that lands while a new attempt is starting", async () => {
    await signIn("orbit");
    const old = `s${relay.flows}`;
    const start = gate();
    relay.hold = start.promise;
    const second = signIn("orbit");
    deliverOnDesktop(`rein://callback?code=old&state=${old}`);
    start.open();
    await second;
    const current = `s${relay.flows}`;
    await openOnDesktop(`rein://callback?code=new&state=${current}`);
    expect(relay.completions).toEqual([[current, "new", "rein://callback"]]);
  });

  it("ignores a callback with no state while an attempt is pending", async () => {
    await signIn("orbit");
    const current = `s${relay.flows}`;
    await openOnDesktop("rein://callback?error=access_denied");
    expect(getRemoteState().error).toBeNull();
    await openOnDesktop(`rein://callback?code=c3&state=${current}`);
    expect(relay.completions).toEqual([[current, "c3", "rein://callback"]]);
  });

  it("lets the real callback through after a truncated one", async () => {
    await signIn("orbit");
    const current = `s${relay.flows}`;
    await openOnDesktop(`rein://callback?state=${current}`);
    await openOnDesktop(`rein://callback?code=c4&state=${current}`);
    expect(relay.completions).toEqual([[current, "c4", "rein://callback"]]);
  });

  it("keeps a provider error that lands before the browser call returns", async () => {
    const opener = gate();
    holdOpener = opener.promise;
    const pending = signIn("orbit");
    await vi.waitFor(() => expect(opened).toHaveLength(1));
    deliverOnDesktop(`rein://callback?error=access_denied&state=s${relay.flows}`);
    opener.open();
    await pending;
    expect(getRemoteState().phase).toBe("error");
    expect(getRemoteState().busy).toBeNull();
  });

  it("does not let a stale tab overwrite a finished sign-in", async () => {
    remoteStore.setState({ ...remoteStore.getState(), phase: "signed_in" });
    await openOnDesktop("rein://callback?error=access_denied&state=gone");
    expect(getRemoteState().phase).toBe("signed_in");
    expect(getRemoteState().error).toBeNull();
  });

  it("keeps a failed retry's error when the old tab returns", async () => {
    await signIn("orbit");
    const old = `s${relay.flows}`;
    relay.allowed = [];
    await signIn("orbit");
    const failed = getRemoteState().error;
    expect(failed).not.toBeNull();
    await openOnDesktop(`rein://callback?code=old&state=${old}`);
    expect(getRemoteState().error).toEqual(failed);
    expect(relay.completions).toEqual([]);
  });

  it("drops an open browser sign-in once a device code is requested", async () => {
    await signIn("orbit");
    const old = `s${relay.flows}`;
    await signInWithDeviceCode("orbit");
    await openOnDesktop(`rein://callback?code=old&state=${old}`);
    expect(relay.completions).toEqual([]);
  });

  it("ends the old relay's sign-in when the relay changes after the browser opened", async () => {
    await signIn("orbit");
    const old = `s${relay.flows}`;
    setConnectUrl("https://other.test");
    expect(getRemoteState().connectUrl).toBe("https://other.test");
    await openOnDesktop(`rein://callback?code=old&state=${old}`);
    expect(relay.completions).toEqual([]);
  });

  it("keeps the sign-in when the same relay is applied again", async () => {
    await signIn("orbit");
    const current = `s${relay.flows}`;
    setConnectUrl("https://relay.test/");
    await openOnDesktop(`rein://callback?code=same&state=${current}`);
    expect(relay.completions).toEqual([[current, "same", "rein://callback"]]);
  });

  it("keeps the relay while a sign-in is starting", async () => {
    const start = gate();
    relay.hold = start.promise;
    const pending = signIn("orbit");
    setConnectUrl("https://other.test");
    expect(getRemoteState().connectUrl).toBe("https://relay.test");
    start.open();
    await pending;
    expect(opened).toEqual(["https://id.example/authorize"]);
  });

  it("keeps the relay while a code is exchanged", async () => {
    await signIn("orbit");
    const exchange = gate();
    relay.exchangeHold = exchange.promise;
    deliverOnDesktop(`rein://callback?code=c5&state=s${relay.flows}`);
    await vi.waitFor(() => expect(getRemoteState().busy?.kind).toBe("completingSignIn"));
    setConnectUrl("https://other.test");
    expect(getRemoteState().connectUrl).toBe("https://relay.test");
    exchange.open();
    await vi.waitFor(() => expect(getRemoteState().busy).toBeNull());
  });

  it("opens only a web page as the sign-in", async () => {
    relay.authorizeUrl = "file:///etc/passwd";
    await signIn("orbit");
    expect(opened).toEqual([]);
    expect(getRemoteState().phase).toBe("error");
  });

  it("reports a browser that cannot open instead of leaving the app", async () => {
    failOpener = true;
    await signIn("orbit");
    expect(window.location.assign).not.toHaveBeenCalled();
    expect(getRemoteState().phase).toBe("error");
    expect(getRemoteState().busy).toBeNull();
  });
});

describe("browser sign-in redirect", () => {
  it("returns through the page's own /auth/callback", async () => {
    stubBrowser();
    relay.allowed = ["https://app.test/auth/callback"];
    await signIn("orbit");
    expect(relay.starts).toEqual(["https://app.test/auth/callback"]);
    expect(window.location.assign).toHaveBeenCalledWith("https://id.example/authorize");
  });
});

describe("phone without a system browser", () => {
  it("falls back to opening the provider in the app", async () => {
    stubApp("phone");
    relay.allowed = ["rein://callback"];
    failOpener = true;
    await signIn("orbit");
    expect(relay.starts).toEqual(["rein://callback"]);
    expect(window.location.assign).toHaveBeenCalledWith("https://id.example/authorize");
  });
});

describe("browser /auth/callback", () => {
  it("shows a provider error that came back without a state", async () => {
    session = memoryStorage();
    session.setItem(
      "rein.remote.pending-login",
      JSON.stringify({
        provider: "orbit",
        state: "web1",
        redirectUri: "https://app.test/auth/callback",
        connectUrl: "https://relay.test",
        returnTo: "/",
      }),
    );
    vi.stubGlobal("window", {
      localStorage: memoryStorage(),
      sessionStorage: session,
      navigator: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0" },
      location: {
        origin: "https://app.test",
        pathname: "/auth/callback",
        search: "?error=access_denied&error_description=Denied",
        assign: vi.fn(),
        replace: vi.fn(),
      },
      history: { replaceState: vi.fn() },
      addEventListener: vi.fn(),
    });
    // A fresh store boots on the callback route, as a returning tab does.
    vi.resetModules();
    const fresh = await import("./remoteStore");
    fresh.initializeRemote();
    await vi.waitFor(() =>
      expect(fresh.getRemoteState().error).toEqual({ kind: "sent", text: "Denied" }),
    );
    expect(session.getItem("rein.remote.pending-login")).toBeNull();
  });
});
