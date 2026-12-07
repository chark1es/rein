// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MachineSummary } from "@/gen";

/**
 * The hosted web app's demo switch never stands in for account boot
 * (ADR-098): a signed-in person who opens `?connect=demo.example.com` on a
 * relay without `/demo/` stays signed in, with their computers, and hears
 * why once.
 */

const ATLAS: MachineSummary = {
  id: "machine-1",
  name: "atlas",
  online: true,
  last_seen: null,
  daemon_device_id: "daemon-1",
  hosts: [],
  addresses: ["relay:http://localhost:3000"],
};

const USER = { id: "user-1", email: "dev@example.com", display_name: "Dev", avatar_url: null };

const DEVICE = {
  id: "web-1",
  kind: "web",
  name: "rein web",
  machine_id: null,
  proof_public_key: "proof",
  noise_static_public_key: null,
  platform: "web",
  created_at: new Date(0).toISOString(),
  last_seen: null,
  revoked_at: null,
  scopes: [],
};

const toasts = vi.hoisted(() => [] as string[]);
const relay = vi.hoisted(() => ({ machines: 0 }));

vi.mock("@/lib/toast", async (original) => ({
  ...(await original<typeof import("@/lib/toast")>()),
  pushToast: (input: { title: string }) => {
    toasts.push(input.title);
    return 0;
  },
}));

vi.mock("@/features/remote/connect", async (original) => {
  const actual = await original<typeof import("@/features/remote/connect")>();
  class FakeConnectClient {
    readonly connectUrl: string;
    readonly device = DEVICE;
    constructor(credentials: { connectUrl: string }) {
      this.connectUrl = credentials.connectUrl;
    }
    me = async () => ({ user: USER, devices: [DEVICE] });
    machines = async () => {
      relay.machines += 1;
      return [ATLAS];
    };
    linkedMachines = async () => ({ supported: true, machines: [ATLAS] });
    listPairings = async () => [];
  }
  return {
    ...actual,
    ConnectClient: FakeConnectClient,
    readCredentials: async () => ({
      connectUrl: window.location.origin,
      user: USER,
      device: DEVICE,
      tokens: { access_token: "access", refresh_token: "refresh", expires_in: 3600 },
      expires_at: Date.now() + 3_600_000,
    }),
  };
});

beforeEach(() => {
  vi.resetModules();
  vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
  toasts.length = 0;
  relay.machines = 0;
  localStorage.clear();
});

afterEach(() => {
  window.history.replaceState({}, "", "/");
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
});

describe("a signed-in hosted tab opened with ?connect=demo.example.com", () => {
  it("loads the account and its computers when the relay has no /demo/", async () => {
    window.history.replaceState({}, "", "/app/?connect=demo.example.com");
    const probes: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        probes.push(`${init?.method ?? "GET"} ${new URL(String(input)).pathname}`);
        return new Response(null, { status: 404 });
      }),
    );

    const remote = await import("@/features/remote/remoteStore");
    remote.initializeRemote();
    await vi.waitFor(() => {
      expect(remote.getRemoteState().phase).toBe("signed_in");
      expect(remote.getRemoteState().machines.map((machine) => machine.id)).toEqual([ATLAS.id]);
      expect(toasts).toEqual(["This relay doesn't host the demo."]);
    });

    const state = remote.getRemoteState();
    expect(state.user).toEqual(USER);
    expect(state.linkedMachines.map((machine) => machine.id)).toEqual([ATLAS.id]);
    expect(relay.machines).toBeGreaterThan(0);
    // It asked about the demo once and stayed in the app.
    expect(probes.filter((probe) => probe.includes("/demo/"))).toEqual(["HEAD /demo/index.html"]);
    expect(window.location.pathname).toBe("/app/");
    expect(localStorage.getItem("rein.demo")).toBeNull();
  });

  it("still sends the page to the demo when the relay has one, without waiting on the account", async () => {
    window.history.replaceState({}, "", "/app/?connect=demo.example.com");
    const demo = await import("./demoMode");
    const sandbox = vi
      .spyOn(demo.demoNavigation, "openSandbox")
      .mockImplementation(() => undefined);
    const remote = await import("@/features/remote/remoteStore");

    remote.initializeRemote();
    expect(sandbox).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(remote.getRemoteState().phase).toBe("signed_in"));
  });
});
