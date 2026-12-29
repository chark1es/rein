import { afterEach, describe, expect, it, vi } from "vitest";

import { setLocalePreference } from "@/lib/i18n";

const signed = vi.hoisted(() => [] as { method: string; path: string }[]);

vi.mock("@/gen/transport-wasm/rein_transport_wasm", () => ({
  connect_proof: (
    _identity: string,
    method: string,
    path: string,
    timestamp: bigint,
    nonce: string,
  ) => {
    signed.push({ method, path });
    return JSON.stringify({ proof: "proof", timestamp: Number(timestamp), nonce });
  },
  identity_public: () => JSON.stringify({ proofPublicKey: "proof-key", noisePublic: "noise-key" }),
  pairing_sas: () => "0000 0000 0000",
}));

vi.mock("@/lib/client/secure", () => ({
  ensureDeviceIdentity: async () => "device-identity",
  RelayMintError: class RelayMintError extends Error {
    constructor(
      readonly reason: string,
      message?: string,
    ) {
      super(message ?? reason);
    }
  },
}));

// Lets a test hold a credential write inside the secret store.
const secretGate = vi.hoisted(() => ({ hold: null as Promise<void> | null, entered: 0 }));

vi.mock("@/lib/platform/secrets", async (original) => {
  const actual = await original<typeof import("@/lib/platform/secrets")>();
  return {
    ...actual,
    setSecret: async (key: string, value: string) => {
      if (secretGate.hold) {
        secretGate.entered += 1;
        await secretGate.hold;
      }
      return actual.setSecret(key, value);
    },
  };
});

vi.mock("@/lib/client/wasm", () => ({
  loadTransportWasm: async () => undefined,
}));

import { RelayMintError } from "@/lib/client/secure";
import {
  base64UrlToHex,
  ConnectClient,
  clearCredentials,
  listProviders,
  normalizeTokens,
  readCredentials,
  requestTimeoutSignal,
  writeCredentials,
} from "./connect";

import { remoteErrorText, toRemoteError } from "./remoteError";

afterEach(async () => {
  await setLocalePreference("en");
  vi.unstubAllGlobals();
  signed.length = 0;
});

describe("normalizeTokens", () => {
  it("narrows the wire i64 to a number", () => {
    expect(
      normalizeTokens({
        access_token: "a",
        refresh_token: "r",
        expires_in: 3_600n,
        token_type: "Bearer",
      }),
    ).toEqual({
      access_token: "a",
      refresh_token: "r",
      expires_in: 3_600,
      token_type: "Bearer",
    });
  });
});

describe("base64UrlToHex", () => {
  it("decodes unpadded base64url to lowercase hex", () => {
    // 32 bytes of 0xab, the daemon Noise key shape.
    const key = "q6urq6urq6urq6urq6urq6urq6urq6urq6urq6urq6s";
    expect(base64UrlToHex(key)).toBe("ab".repeat(32));
  });

  it("accepts url-safe characters and padding", () => {
    expect(base64UrlToHex("-_8")).toBe("fbff");
    expect(base64UrlToHex("-_8=")).toBe("fbff");
  });
});

describe("connect request deadlines", () => {
  it("aborts a request signal after its deadline", async () => {
    const signal = requestTimeoutSignal(5);
    expect(signal.aborted).toBe(false);
    await new Promise<void>((resolve) => {
      signal.addEventListener("abort", () => resolve(), { once: true });
    });
    expect(signal.aborted).toBe(true);
  });

  it("passes a deadline signal on every public request", async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
        expect(init?.signal).toBeInstanceOf(AbortSignal);
        return new Response("[]", {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      },
    );
    vi.stubGlobal("fetch", fetchMock);

    await expect(listProviders("http://relay.test")).resolves.toEqual([]);
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});

describe("signed request path", () => {
  function credentials() {
    return {
      connectUrl: "https://relay.test",
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      device: {
        id: "device-1",
        kind: "desktop" as const,
        name: "laptop",
        machine_id: null,
        proof_public_key: "proof-key",
        noise_static_public_key: null,
        platform: "linux",
        created_at: new Date(0).toISOString(),
        last_seen: null,
        revoked_at: null,
        scopes: [],
      },
      tokens: {
        access_token: "access",
        refresh_token: "refresh",
        expires_in: 3_600,
        token_type: "Bearer",
      },
      expires_at: Date.now() + 3_600_000,
    };
  }

  it("signs the pathname while the fetch keeps the query string", async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL): Promise<Response> =>
        new Response("[]", { status: 200, headers: { "content-type": "application/json" } }),
    );
    vi.stubGlobal("fetch", fetchMock);

    // The real client path is what the relay will verify: a proof over
    // `/v1/machines?linked=true` is rejected because the server only sees
    // `parts.uri.path()`.
    const client = new ConnectClient(credentials());
    await client.machines({ linked: true });

    expect(signed).toEqual([{ method: "GET", path: "/v1/machines" }]);
    expect(String(fetchMock.mock.calls[0]?.[0])).toBe("https://relay.test/v1/machines?linked=true");
  });

  it("still signs query-free endpoints unchanged", async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL): Promise<Response> =>
        new Response("[]", { status: 200, headers: { "content-type": "application/json" } }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const client = new ConnectClient(credentials());
    await client.machines();

    expect(signed).toEqual([{ method: "GET", path: "/v1/machines" }]);
  });

  it("accepts a linked list only when the relay says it filtered", async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL): Promise<Response> =>
        new Response(JSON.stringify([{ id: "machine-1" }]), {
          status: 200,
          headers: {
            "content-type": "application/json",
            "x-rein-machine-filter": "linked",
          },
        }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const client = new ConnectClient(credentials());
    const answer = await client.linkedMachines();

    expect(answer).toEqual({ supported: true, machines: [{ id: "machine-1" }] });
    expect(String(fetchMock.mock.calls[0]?.[0])).toBe("https://relay.test/v1/machines?linked=true");
  });

  it("removes the selected machine with its expected daemon, including a missing one", async () => {
    const receipt = { machine_id: "machine-1", revoked_device_ids: ["daemon-1", "app"] };
    const orphan = { machine_id: "machine-2", revoked_device_ids: [] };
    const previous = { machine_id: null, revoked_device_ids: ["old"] };
    const fetchMock = vi
      .fn(async (_input: RequestInfo | URL) => new Response(null, { status: 204 }))
      .mockResolvedValueOnce(Response.json(receipt))
      .mockResolvedValueOnce(Response.json(orphan))
      .mockResolvedValueOnce(Response.json(previous))
      .mockResolvedValueOnce(Response.json(receipt));
    vi.stubGlobal("fetch", fetchMock);
    const client = new ConnectClient(credentials());
    await expect(client.removeMachine("machine-1", "daemon-1")).resolves.toEqual(receipt);
    await expect(client.removeMachine("machine-2", null)).resolves.toEqual(orphan);
    await expect(client.revokePreviousInstallation("old")).resolves.toEqual(previous);
    await expect(client.revokeDevice("daemon-1")).resolves.toEqual(receipt);
    await expect(client.revokeDevice("older")).resolves.toBeUndefined();
    expect(signed).toEqual([
      { method: "DELETE", path: "/v1/machines/machine-1" },
      { method: "DELETE", path: "/v1/machines/machine-2" },
      { method: "DELETE", path: "/v1/devices/old/previous-installation" },
      { method: "DELETE", path: "/v1/devices/daemon-1" },
      { method: "DELETE", path: "/v1/devices/older" },
    ]);
    expect(fetchMock.mock.calls.map(([url]) => String(url))).toEqual([
      "https://relay.test/v1/machines/machine-1?daemon_device_id=daemon-1",
      "https://relay.test/v1/machines/machine-2",
      "https://relay.test/v1/devices/old/previous-installation",
      "https://relay.test/v1/devices/daemon-1?receipt=true",
      "https://relay.test/v1/devices/older?receipt=true",
    ]);
  });

  it("deletes the account with a signed DELETE /v1/me carrying the confirmation", async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, _init?: RequestInit): Promise<Response> =>
        new Response(null, { status: 204 }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const client = new ConnectClient(credentials());
    await client.deleteAccount();

    expect(signed).toEqual([{ method: "DELETE", path: "/v1/me" }]);
    const [url, init] = fetchMock.mock.calls[0] ?? [];
    expect(String(url)).toBe("https://relay.test/v1/me");
    expect(init?.method).toBe("DELETE");
    expect(JSON.parse(String(init?.body))).toEqual({ confirm: "DELETE" });
    expect((init?.headers as Record<string, string> | undefined)?.authorization).toBe(
      "Bearer access",
    );
  });

  it("hands back the relay's reason when the account is not deleted", async () => {
    vi.stubGlobal(
      "fetch",
      async () =>
        new Response(
          JSON.stringify({
            code: "confirmation_required",
            message: "the account was not deleted: the confirmation does not match",
            hint: null,
          }),
          { status: 400, headers: { "content-type": "application/json" } },
        ),
    );
    const client = new ConnectClient(credentials());
    const failure = await client.deleteAccount().catch((error: unknown) => error);
    expect(toRemoteError(failure)).toEqual({
      kind: "sent",
      text: "the account was not deleted: the confirmation does not match",
    });
  });

  it("treats a missing filter marker as an older relay", async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL): Promise<Response> =>
        new Response(JSON.stringify([{ id: "machine-1" }]), {
          status: 200,
          headers: { "content-type": "application/json" },
        }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const client = new ConnectClient(credentials());
    // The older relay ignored the query and returned the whole account; the
    // caller must not mistake that for this device's links.
    await expect(client.linkedMachines()).resolves.toEqual({ supported: false, machines: [] });
  });
});

describe("minting a relay URL", () => {
  // Built at runtime: credential-shaped fixtures never appear as literals.
  const token = (name: string) => ["tok", name, "fixture"].join("-");

  function credentials(expiresInMs: number) {
    return {
      connectUrl: "https://relay.test",
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      device: {
        id: "device-1",
        kind: "desktop" as const,
        name: "laptop",
        machine_id: null,
        proof_public_key: "proof-key",
        noise_static_public_key: null,
        platform: "linux",
        created_at: new Date(0).toISOString(),
        last_seen: null,
        revoked_at: null,
        scopes: [],
      },
      tokens: {
        access_token: token("old-access"),
        refresh_token: token("refresh"),
        expires_in: 600,
        token_type: "Bearer",
      },
      expires_at: Date.now() + expiresInMs,
    };
  }

  const refreshed = () =>
    new Response(
      JSON.stringify({
        access_token: token("new-access"),
        refresh_token: token("new-refresh"),
        expires_in: 600,
        token_type: "Bearer",
      }),
      { status: 200, headers: { "content-type": "application/json" } },
    );

  it("signs with the stored token while it is comfortably valid, without a network call", async () => {
    const fetchMock = vi.fn(async () => refreshed());
    vi.stubGlobal("fetch", fetchMock);
    const url = new URL(await new ConnectClient(credentials(5 * 60_000)).mintRelayUrl("mac-1"));
    expect(fetchMock).not.toHaveBeenCalled();
    expect(url.protocol).toBe("wss:");
    expect(url.searchParams.get("access_token")).toBe(token("old-access"));
    expect(url.searchParams.get("machine_id")).toBe("mac-1");
  });

  it("refreshes a token that expired, or expires within a minute, before minting", async () => {
    for (const expiresIn of [-60_000, 30_000]) {
      const fetchMock = vi.fn(async (_input: RequestInfo | URL) => refreshed());
      vi.stubGlobal("fetch", fetchMock);
      const url = new URL(await new ConnectClient(credentials(expiresIn)).mintRelayUrl("mac-1"));
      expect(String(fetchMock.mock.calls[0]?.[0])).toBe("https://relay.test/v1/auth/refresh");
      expect(url.searchParams.get("access_token")).toBe(token("new-access"));
    }
  });

  it("says signed out when rein-connect refuses the refresh", async () => {
    vi.stubGlobal(
      "fetch",
      async () =>
        new Response(JSON.stringify({ code: "invalid_grant", message: "expired", hint: null }), {
          status: 401,
          headers: { "content-type": "application/json" },
        }),
    );
    const failure = await new ConnectClient(credentials(-60_000))
      .mintRelayUrl("mac-1")
      .catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(RelayMintError);
    expect((failure as RelayMintError).reason).toBe("signed_out");
  });

  it("says network, not signed out, when a refresh fails for any other reason", async () => {
    for (const [status, code] of [
      [502, "bad_gateway"],
      [503, "unavailable"],
      [429, "rate_limited"],
      [401, "token_expired"],
    ] as const) {
      vi.stubGlobal(
        "fetch",
        async () =>
          new Response(JSON.stringify({ code, message: "nope", hint: null }), {
            status,
            headers: { "content-type": "application/json" },
          }),
      );
      const failure = await new ConnectClient(credentials(-60_000))
        .mintRelayUrl("mac-1")
        .catch((error: unknown) => error);
      expect((failure as RelayMintError).reason, `${status} ${code}`).toBe("network");
    }
  });

  it("says signed out for an invalid token too", async () => {
    vi.stubGlobal(
      "fetch",
      async () =>
        new Response(JSON.stringify({ code: "invalid_token", message: "bad", hint: null }), {
          status: 401,
          headers: { "content-type": "application/json" },
        }),
    );
    const failure = await new ConnectClient(credentials(-60_000))
      .mintRelayUrl("mac-1")
      .catch((error: unknown) => error);
    expect((failure as RelayMintError).reason).toBe("signed_out");
  });

  it("says network when rein-connect cannot be reached and the token is spent", async () => {
    vi.stubGlobal("fetch", async () => {
      throw new TypeError("Failed to fetch");
    });
    const failure = await new ConnectClient(credentials(-60_000))
      .mintRelayUrl("mac-1")
      .catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(RelayMintError);
    expect((failure as RelayMintError).reason).toBe("network");
  });

  it("still tries a token inside its stored safety margin when the refresh cannot be reached", async () => {
    vi.stubGlobal("fetch", async () => {
      throw new TypeError("Failed to fetch");
    });
    // `expires_at` is stored 30 s early, so 10 s past it the token is live.
    const url = new URL(await new ConnectClient(credentials(-10_000)).mintRelayUrl("mac-1"));
    expect(url.searchParams.get("access_token")).toBe(token("old-access"));
  });
});

describe("connect errors", () => {
  it("keeps a bare HTTP status as a kind the active language words", async () => {
    vi.stubGlobal("fetch", async () => new Response("bad gateway", { status: 502 }));
    const failure = await listProviders("http://relay.test").catch((error: unknown) => error);
    const remote = toRemoteError(failure);
    expect(remote).toEqual({ kind: "connectStatus", params: { status: 502 } });
    expect(remoteErrorText(remote)).toBe("rein-connect answered 502.");
    await setLocalePreference("ja");
    expect(remoteErrorText(remote)).toBe("rein-connect が 502 を返しました。");
  });

  it("shows the relay's own message as sent", async () => {
    vi.stubGlobal(
      "fetch",
      async () =>
        new Response(JSON.stringify({ code: "rate_limited", message: "Slow down.", hint: null }), {
          status: 429,
          headers: { "content-type": "application/json" },
        }),
    );
    const failure = await listProviders("http://relay.test").catch((error: unknown) => error);
    expect(toRemoteError(failure)).toEqual({ kind: "sent", text: "Slow down." });
  });
});

describe("a session that ends while it is still writing", () => {
  function credentialsFor(name: string, expiresAt: number) {
    return {
      connectUrl: "https://relay.test",
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      device: { id: name } as never,
      tokens: {
        access_token: [name, "access"].join("-"),
        refresh_token: [name, "refresh"].join("-"),
        expires_in: 3_600,
        token_type: "Bearer",
      },
      expires_at: expiresAt,
    };
  }

  /** A client whose next request refreshes, held until `release()`. */
  async function refreshingClient() {
    // Already expired, so the next request refreshes first.
    const credentials = credentialsFor("old", 0);
    await writeCredentials(credentials);
    const client = new ConnectClient(credentials);
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).endsWith("/v1/auth/refresh")) {
          await gate;
          return new Response(
            JSON.stringify({
              access_token: ["late", "access"].join("-"),
              refresh_token: ["late", "refresh"].join("-"),
              expires_in: 3_600,
              token_type: "Bearer",
            }),
            { status: 200 },
          );
        }
        return new Response(JSON.stringify({ user: { id: "user-1" }, devices: [] }), {
          status: 200,
        });
      }),
    );
    return { client, release, request: client.me().catch(() => undefined) };
  }

  it("does not write cleared credentials back after sign-out", async () => {
    const { client, release, request } = await refreshingClient();
    // Sign-out (here, one forced by a revocation) lands while the refresh is
    // still waiting for its answer.
    client.close();
    await clearCredentials();
    release();
    await request;

    expect(await readCredentials()).toBeNull();
  });

  it("leaves a newer sign-in's credentials alone", async () => {
    const { client, release, request } = await refreshingClient();
    client.close();
    await clearCredentials();
    await writeCredentials(credentialsFor("new", Date.now() + 3_600_000));
    release();
    await request;

    expect((await readCredentials())?.tokens.refresh_token).toBe(["new", "refresh"].join("-"));
  });

  it("clears a write that is still inside the store when sign-out comes", async () => {
    const credentials = credentialsFor("old", Date.now() + 3_600_000);
    await writeCredentials(credentials);
    const client = new ConnectClient(credentials);
    let release: () => void = () => undefined;
    secretGate.entered = 0;
    secretGate.hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    try {
      const write = client.updateAccount(credentials.user, { id: "renamed" } as never);
      // The write has passed the closed check and is blocked in the store.
      await vi.waitFor(() => expect(secretGate.entered).toBe(1));
      client.close();
      const clear = clearCredentials();
      secretGate.hold = null;
      release();
      await Promise.all([write, clear]);
    } finally {
      secretGate.hold = null;
      release();
    }

    expect(await readCredentials()).toBeNull();
  });

  it("skips an account update after sign-out", async () => {
    const credentials = credentialsFor("old", Date.now() + 3_600_000);
    const client = new ConnectClient(credentials);
    client.close();
    await clearCredentials();

    await client.updateAccount(credentials.user, { id: "renamed" } as never);

    expect(await readCredentials()).toBeNull();
  });
});
