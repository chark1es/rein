/**
 * The rein-connect session survives the app closing and opening (ADR-100).
 *
 * A desktop that rotated its refresh token all day reopened signed out: its
 * saved session never reached the keychain. These run the real connect
 * client and the real secret store over a fake keychain, then start a fresh
 * store over the same keychain, as a restart does.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  connect_proof: (_identity: string, _method: string, _path: string, timestamp: bigint) =>
    JSON.stringify({ proof: "proof", timestamp: Number(timestamp), nonce: "nonce" }),
  identity_public: () => JSON.stringify({ proofPublicKey: "proof-key", noisePublic: "noise-key" }),
  pairing_sas: () => "0000 0000 0000",
}));

vi.mock("@/lib/client/secure", () => ({
  ensureDeviceIdentity: async () => "device-identity",
  RelayMintError: class RelayMintError extends Error {},
}));

vi.mock("@/lib/client/wasm", () => ({ loadTransportWasm: async () => undefined }));

import {
  onSecretNotSaved,
  resetSecretStoreForTests,
  SecretUnreadableError,
  setSaveRetryForTests,
} from "@/lib/platform/secrets";
import {
  ConnectClient,
  type RemoteCredentials,
  readCredentials,
  setLocalComputerMachine,
  writeCredentials,
} from "./connect";
import { resetDeviceLabelForTests } from "./deviceName";

const token = (...parts: string[]) => parts.join("-");

function credentials(refresh: string, expiresAt: number): RemoteCredentials {
  return {
    connectUrl: "https://relay.test",
    user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
    device: {
      id: "device-1",
      kind: "desktop",
      name: "rein · Edge",
      machine_id: null,
      proof_public_key: "proof-key",
      noise_static_public_key: null,
      platform: "windows",
      created_at: new Date(0).toISOString(),
      last_seen: null,
      revoked_at: null,
      scopes: [],
    },
    tokens: {
      access_token: token("access", refresh),
      refresh_token: token("refresh", refresh),
      expires_in: 600,
      token_type: "Bearer",
    },
    expires_at: expiresAt,
  };
}

/** What happened, in order: keychain writes and relay requests. */
type Event =
  | { kind: "keychain_set"; account: string; value: string }
  | { kind: "fetch"; url: string };

const WEBVIEW2_UA = "Mozilla/5.0 (Windows NT 10.0) AppleWebKit Chrome/131 Edg/131";

/**
 * A desktop shell over an OS keychain that outlives the page (`keychain`),
 * and that can be told to fail reads of some entries.
 */
function stubDesktop(
  keychain: Map<string, string>,
  events: Event[],
  failReads = new Set<string>(),
  refuseWrites = { on: false },
) {
  const invoke = async (command: string, args: Record<string, string> = {}) => {
    const id = `${args.service}/${args.account}`;
    if (command === "device_info") return { name: "STUDIO-PC", platform: "windows" };
    if (command === "keychain_get") {
      if (failReads.has(args.account ?? "")) throw new Error("the keychain is busy");
      return keychain.get(id) ?? null;
    }
    if (command === "keychain_set") {
      if (refuseWrites.on) throw new Error("the keychain refused the write");
      events.push({ kind: "keychain_set", account: args.account ?? "", value: args.secret ?? "" });
      keychain.set(id, args.secret ?? "");
      return null;
    }
    if (command === "keychain_delete") {
      keychain.delete(id);
      return null;
    }
    throw new Error(`unexpected ${command}`);
  };
  // A Windows desktop runs on WebView2, whose user agent says Edge.
  vi.stubGlobal("window", {
    __TAURI_INTERNALS__: { invoke },
    navigator: { userAgent: WEBVIEW2_UA },
    location: { href: "tauri://localhost/" },
    history: { replaceState: () => undefined },
  });
  vi.stubGlobal("navigator", { userAgent: WEBVIEW2_UA });
}

function relay(events: Event[], bodies: unknown[] = []) {
  return vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    events.push({ kind: "fetch", url });
    if (url.endsWith("/v1/auth/refresh")) {
      bodies.push(JSON.parse(String(init?.body)));
      return new Response(
        JSON.stringify({
          access_token: token("access", "rotated"),
          refresh_token: token("refresh", "rotated"),
          expires_in: 600,
          token_type: "Bearer",
        }),
        { status: 200 },
      );
    }
    return new Response(JSON.stringify({ user: { id: "user-1" }, devices: [] }), { status: 200 });
  });
}

beforeEach(() => {
  resetSecretStoreForTests();
  resetDeviceLabelForTests();
  setLocalComputerMachine(null);
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("the desktop's rein-connect session across a restart", () => {
  it("is saved before the rotated token is used, and is there after a restart", async () => {
    const keychain = new Map<string, string>();
    const events: Event[] = [];
    stubDesktop(keychain, events);
    await writeCredentials(credentials("first", 0));
    const bodies: unknown[] = [];
    vi.stubGlobal("fetch", relay(events, bodies));

    // The access token expired: the next request refreshes first.
    await new ConnectClient(credentials("first", 0)).me();

    // The refresh names this computer by its host name, not "Edge".
    expect(bodies[0]).toEqual({
      refresh_token: token("refresh", "first"),
      device_name: "STUDIO-PC",
      platform: "windows",
    });
    // The rotation reached the keychain before anything used the new token.
    const saved = events.findIndex(
      (event) =>
        event.kind === "keychain_set" &&
        event.account === "rein.remote.credentials" &&
        event.value.includes(token("refresh", "rotated")),
    );
    const used = events.findIndex(
      (event) => event.kind === "fetch" && event.url.endsWith("/v1/me"),
    );
    expect(saved).toBeGreaterThanOrEqual(0);
    expect(saved).toBeLessThan(used);

    // Quit and reopen: a fresh store over the same keychain.
    resetSecretStoreForTests();
    const reopened = await readCredentials();
    expect(reopened?.tokens.refresh_token).toBe(token("refresh", "rotated"));
  });

  it("is not read as signed out while the keychain can't answer", async () => {
    const keychain = new Map<string, string>();
    const events: Event[] = [];
    stubDesktop(keychain, events);
    await writeCredentials(credentials("kept", Date.now() + 600_000));
    resetSecretStoreForTests();

    // The keychain fails every read of the session at this start.
    const failing = new Set(["rein.remote.credentials"]);
    stubDesktop(keychain, events, failing);
    vi.useFakeTimers();
    const read = readCredentials().catch((error: unknown) => error);
    await vi.runAllTimersAsync();
    expect(await read).toBeInstanceOf(SecretUnreadableError);
    // Nothing was written over it in the meantime.
    expect(events.filter((event) => event.kind === "keychain_set")).toHaveLength(1);

    // Once the keychain answers, the session is there as it was.
    failing.clear();
    const later = readCredentials();
    await vi.runAllTimersAsync();
    expect((await later)?.tokens.refresh_token).toBe(token("refresh", "kept"));
  });
});

describe("a rotation the keychain refuses to save", () => {
  it("is tried again, then said out loud; a restart finds the session before it", async () => {
    const keychain = new Map<string, string>();
    const events: Event[] = [];
    const refuse = { on: false };
    stubDesktop(keychain, events, new Set(), refuse);
    await writeCredentials(credentials("first", 0));
    setSaveRetryForTests([0, 0]);
    const notSaved: string[] = [];
    onSecretNotSaved((key) => notSaved.push(key));
    vi.stubGlobal("fetch", relay(events));

    // The keychain refuses every save of the rotated session.
    refuse.on = true;
    await new ConnectClient(credentials("first", 0)).me();
    await vi.waitFor(() => expect(notSaved).toEqual(["rein.remote.credentials"]));

    // This is the behaviour the warning is about: the app restarts with the
    // session from before the rotation, whose refresh token rein-connect
    // already retired, so it will have to sign in again.
    resetSecretStoreForTests();
    refuse.on = false;
    expect((await readCredentials())?.tokens.refresh_token).toBe(token("refresh", "first"));
  });
});

describe("a desktop app and the computer it runs on", () => {
  it("reports the machine its own daemon is signed in as on refresh", async () => {
    const keychain = new Map<string, string>();
    const events: Event[] = [];
    stubDesktop(keychain, events);
    const bodies: unknown[] = [];
    vi.stubGlobal("fetch", relay(events, bodies));
    setLocalComputerMachine("machine-1");

    await new ConnectClient(credentials("first", 0)).me();
    expect(bodies[0]).toMatchObject({ host_machine_id: "machine-1" });

    // A phone runs on no computer of the account.
    const phone = credentials("phone", 0);
    phone.device = { ...phone.device, kind: "mobile" };
    await new ConnectClient(phone).me();
    expect(bodies[1]).not.toHaveProperty("host_machine_id");
  });
});

describe("the web app's session across tabs", () => {
  /** Web Locks with one queue per name, as the browser runs them. */
  function stubBrowser() {
    const queues = new Map<string, Promise<unknown>>();
    const locks = {
      request: (name: string, task: () => Promise<unknown>) => {
        const run = (queues.get(name) ?? Promise.resolve()).then(task);
        queues.set(
          name,
          run.catch(() => undefined),
        );
        return run;
      },
    };
    const ua =
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131 Safari/537.36";
    vi.stubGlobal("window", {
      location: { href: "https://relay.test/app/" },
      history: { replaceState: () => undefined },
    });
    vi.stubGlobal("navigator", { userAgent: ua, locks });
  }

  it("takes the token another tab rotated instead of rotating it again", async () => {
    stubBrowser();
    const stale = credentials("first", 0);
    await writeCredentials(stale);
    const events: Event[] = [];
    const bodies: unknown[] = [];
    const fetchMock = relay(events, bodies);
    vi.stubGlobal("fetch", fetchMock);

    // Two tabs loaded the same session; the first one rotates it.
    const first = new ConnectClient(stale);
    const second = new ConnectClient(credentials("first", 0));
    await first.me();
    expect(bodies).toEqual([
      {
        refresh_token: token("refresh", "first"),
        device_name: "Chrome on Windows",
        platform: "windows",
      },
    ]);

    // The second tab's token is expired too. Presenting the rotated-away
    // token again would revoke the whole session (ADR-011); it takes the
    // saved one instead and asks for no refresh of its own.
    await second.me();
    expect(bodies).toHaveLength(1);
    const lastMe = fetchMock.mock.calls.at(-1) as unknown as [string, RequestInit];
    expect(String(lastMe[0])).toBe("https://relay.test/v1/me");
    expect((lastMe[1].headers as Record<string, string>).authorization).toBe(
      `Bearer ${token("access", "rotated")}`,
    );
  });
});
