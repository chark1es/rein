// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Slice = {
  connection: { status: string; transport: string };
  hosts: Record<string, { name: string }>;
  localHostId: string | null;
  managedPolicy?: { organization: string; locked_settings: string[] };
};

/**
 * A desktop with a computer added over SSH in front, and `local` (this
 * device's own way in) kept in the background: whichever client the test
 * makes for it, a loopback daemon token or a pinned LAN pairing.
 */
const app = vi.hoisted(() => ({
  focus: "ssh:0123456789abcdef" as string | null,
  connected: ["ssh:0123456789abcdef", "local"] as string[],
  clients: new Map<string, unknown>(),
  slices: {} as Record<string, Slice>,
}));

vi.mock("@/lib/store/appStore", () => ({
  connectedMachines: () => app.connected,
  clientFor: (key: string) => app.clients.get(key) ?? null,
  getState: () => ({ focus: app.focus }),
  sliceFor: (key: string) => app.slices[key],
  useApp: (selector: (state: { focus: string | null }) => unknown) =>
    selector({ focus: app.focus }),
}));
vi.mock("./remoteStore", () => ({
  shellKind: () => "desktop",
  useRemote: (selector: (state: { active: object | null }) => unknown) =>
    selector({ active: null }),
}));

import type { ReinClient } from "@/lib/client/client";
import { type BootConfig, createLocalClient } from "@/lib/client/config";
import { ensureNamespaces } from "@/lib/i18n";
import { NetworkAccessSettings } from "./NetworkAccess";
import {
  cancelDirectPairing,
  createDirectPairing,
  loadDirectDevices,
  loadNetworkAccess,
  resetNetworkAccessStoreForTests,
  revokeDirectDevice,
  setNetworkAccess,
} from "./networkAccessStore";
import { ownDaemonClient, proveOwnDaemon, setOwnDaemonShellForTests } from "./ownDaemon";

await ensureNamespaces(["settings"]);

const SSH = "ssh:0123456789abcdef";
const OWN_JOURNAL = "jrn_own";

const boot: BootConfig = {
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
  localSecure: false,
};

/** This device's way in, answering hello with `journal`. */
function wayIn(config: Partial<BootConfig>, journal: string) {
  const client = createLocalClient({ ...boot, ...config });
  vi.spyOn(client, "cursor").mockReturnValue({ journalId: journal, seq: 0 });
  const request = vi.spyOn(client, "request");
  app.clients.set("local", client);
  return { client, request };
}

/** The SSH computer in front, which nothing here may reach. */
function sshInFront() {
  const request = vi.fn(async () => ({ type: "ack" }));
  app.clients.set(SSH, { request, cursor: () => ({ journalId: "jrn_ssh", seq: 0 }) });
  return request;
}

const online = (transport: string, host: string): Slice => ({
  connection: { status: "online", transport },
  hosts: { [`h_${host}`]: { name: host } },
  localHostId: `h_${host}`,
});

beforeEach(() => {
  app.focus = SSH;
  app.connected = [SSH, "local"];
  app.clients.clear();
  // The desktop's own host and the SSH computer in front have distinct names.
  app.slices = { local: online("direct", "atlas"), [SSH]: online("encrypted", "devbox") };
  resetNetworkAccessStoreForTests();
  setOwnDaemonShellForTests(async () => ({ journal_id: OWN_JOURNAL }));
});

afterEach(() => {
  cleanup();
  setOwnDaemonShellForTests(null);
});

/** Every "This computer" request, as Settings would send them. */
async function driveEveryControl(): Promise<void> {
  await loadNetworkAccess();
  await setNetworkAccess(true);
  await createDirectPairing(["view", "admin"]);
  await loadDirectDevices();
  await revokeDirectDevice("ab".repeat(32));
  await cancelDirectPairing();
}

describe("This computer is the desktop's own daemon, proven (ADR-142)", () => {
  it("sends nothing to a pinned LAN pairing labelled local, with SSH in front, and hides", async () => {
    // A direct pairing is this device's way in, and its daemon even names
    // the desktop's own journal: it is still not reached over loopback.
    const lan = wayIn(
      { localSecure: true, secure: true, pairing: "rein://pair?e=192.168.1.20%3A47810" },
      OWN_JOURNAL,
    );
    app.slices.local = online("encrypted", "lan-box");
    const front = sshInFront();
    await proveOwnDaemon();

    expect(ownDaemonClient()).toBeNull();
    await driveEveryControl();
    expect(lan.request).not.toHaveBeenCalled();
    expect(front).not.toHaveBeenCalled();

    const { container } = render(<NetworkAccessSettings />);
    expect(container.innerHTML).toBe("");
  });

  it("sends nothing to a loopback daemon whose journal is not the desktop's own", async () => {
    // Another daemon on this computer's loopback: a WSL one, or a forward.
    const other = wayIn({ token: "t", daemonUrl: "ws://127.0.0.1:47801/ws" }, "jrn_other");
    await proveOwnDaemon();
    expect(ownDaemonClient()).toBeNull();
    await driveEveryControl();
    expect(other.request).not.toHaveBeenCalled();
  });

  it("sends nothing while the desktop shell cannot say which daemon it runs", async () => {
    setOwnDaemonShellForTests(async () => ({ journal_id: null }));
    const own = wayIn({ token: "t" }, OWN_JOURNAL);
    await proveOwnDaemon();
    expect(ownDaemonClient()).toBeNull();
    await driveEveryControl();
    expect(own.request).not.toHaveBeenCalled();
  });

  it("comes back after the daemon's data folder was reset, without a restart", async () => {
    // The desktop shell's cache: kept once read, read again only for an id
    // the page met that it does not hold.
    let onDisk = OWN_JOURNAL;
    let cached: string | null = null;
    setOwnDaemonShellForTests(async (seen) => {
      if (cached === null || (seen !== undefined && seen !== cached)) cached = onDisk;
      return { journal_id: cached };
    });
    const own = wayIn({ token: "t" }, OWN_JOURNAL);
    await proveOwnDaemon();
    expect(ownDaemonClient()).toBe(own.client as ReinClient);

    // Reset: the same daemon reconnects with a new journal.
    onDisk = "jrn_reset";
    vi.spyOn(own.client, "cursor").mockReturnValue({ journalId: "jrn_reset", seq: 0 });
    expect(ownDaemonClient()).toBeNull();
    await proveOwnDaemon();
    expect(ownDaemonClient()).toBe(own.client as ReinClient);
  });

  it("counts the dev mock's own daemon, which reaches no computer, without asking the shell", async () => {
    setOwnDaemonShellForTests(async () => ({ journal_id: null }));
    const mock = wayIn({ mock: true }, "jrn_mock");
    expect(ownDaemonClient()).toBe(mock.client as ReinClient);
  });

  it("disables network access when this computer's administrator locks it", async () => {
    app.slices.local = {
      ...online("direct", "atlas"),
      managedPolicy: { organization: "Acme", locked_settings: ["network.access"] },
    };
    const own = wayIn({ token: "t" }, OWN_JOURNAL);
    own.request.mockImplementation(async (body) =>
      body.type === "get_network_access"
        ? {
            type: "network_access",
            enabled: false,
            listening: false,
            port: 47810,
            addresses: [],
            error: null,
          }
        : { type: "direct_devices", devices: [] },
    );
    await proveOwnDaemon();
    render(<NetworkAccessSettings />);
    await screen.findByText("Managed by Acme");
    await waitFor(() => expect(own.request).toHaveBeenCalledWith({ type: "get_network_access" }));
    expect(screen.getByRole("switch")).toHaveProperty("disabled", true);
    expect(screen.queryByText("Turn on network access first.")).toBeNull();
  });

  it("reaches the proven own daemon behind the SSH computer, and names its own host", async () => {
    const own = wayIn({ token: "t" }, OWN_JOURNAL);
    const front = sshInFront();
    own.request.mockImplementation(async (body) => {
      switch (body.type) {
        case "get_network_access":
          return {
            type: "network_access",
            enabled: true,
            listening: true,
            port: 47810,
            addresses: ["192.168.1.20:47810"],
            error: null,
          };
        case "list_direct_devices":
          return { type: "direct_devices", devices: [] };
        case "create_direct_pairing":
          return {
            type: "direct_pairing_offer",
            uri: "rein://pair?e=192.168.1.20%3A47810&d=ab&p=cd",
            expires_at: Math.floor(Date.now() / 1_000) + 600,
            addresses: ["192.168.1.20:47810"],
            scopes: body.scopes,
          };
        default:
          return { type: "ack" };
      }
    });
    await proveOwnDaemon();
    expect(ownDaemonClient()).toBe(own.client as ReinClient);

    render(<NetworkAccessSettings />);
    const pair = await screen.findByRole("button", { name: /Pair on this network/ });
    await waitFor(() => expect(pair).not.toHaveProperty("disabled", true));
    await act(async () => {
      fireEvent.click(pair);
    });
    // The QR and its admin warning name the desktop's own host.
    await screen.findByLabelText("Direct pairing QR code for atlas");
    await act(async () => {
      fireEvent.click(screen.getByText("Manage hosts and devices"));
    });
    await screen.findByText(/on atlas\./);
    expect(document.body.textContent).not.toContain("devbox");
    expect(front).not.toHaveBeenCalled();
    expect(own.request).toHaveBeenCalledWith({ type: "get_network_access" });
  });
});
