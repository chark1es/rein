import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const host = vi.hoisted(() => ({
  status: "offline" as "connecting" | "online" | "offline" | "error",
  restarts: 0,
  toasts: [] as { title?: string; description?: string }[],
  ready: new Set<(ready: { machineId: string | null; daemonMachineId: string | null }) => void>(),
}));

vi.mock("@/lib/store/appStore", () => ({
  clientFor: () => null,
  keepMachine: () => undefined,
  bringMachineToFront: () => false,
  focusMachine: () => false,
  releaseMachine: () => undefined,
  pushToast: (toast: { title?: string; description?: string }) => host.toasts.push(toast),
  restartConnection: () => {
    host.restarts += 1;
  },
  navigate: vi.fn(),
  onConnectionReady: (
    listener: (ready: { machineId: string | null; daemonMachineId: string | null }) => void,
  ) => {
    host.ready.add(listener);
    return () => host.ready.delete(listener);
  },
  getState: () => ({
    focus: null,
    elsewhere: {},
    connection: { status: host.status },
    ui: { route: { kind: "inbox" } },
  }),
}));

import type { ConnectDevice, MachineSummary, PairingInfo } from "@/gen";
import { setLocalePreference } from "@/lib/i18n";
import { letGoOfSecret, rememberSecret } from "@/lib/platform/secrets";
import { hereSince } from "@/lib/store/cache/instance";
import {
  clearActiveRemote,
  onActiveRemoteChange,
  pathsFor,
  readActiveRemote,
  writeActiveRemote,
} from "./active";
import { remoteErrorText } from "./remoteError";
import {
  activateMachine,
  confirmPairingSas,
  continuePairing,
  forgetMachine,
  getRemoteState,
  machineLink,
  pairByCode,
  pairMachine,
  pickMachine,
  refresh,
  refreshActiveAddresses,
  refreshMachines,
  rejectPairingSas,
  remoteStore,
  removeMachineFromAccount,
  setAsideCodeCheck,
} from "./remoteStore";
import { CREDENTIALS_SECRET } from "./secretStore";
import { setConnectClient } from "./session";
import { addVerified, clearVerified, forgetVerifiedForTests, verifiedMachines } from "./verified";

const MACHINE: MachineSummary = {
  id: "machine-1",
  name: "atlas",
  online: true,
  last_seen: null,
  daemon_device_id: "daemon-1",
  hosts: [],
  addresses: ["relay:http://relay.test"],
};

const PAIRING: PairingInfo = {
  id: "pairing-1",
  machine_id: MACHINE.id,
  state: "claimed",
  created_at: new Date(0).toISOString(),
  expires_at: new Date(60_000).toISOString(),
  claimed_by_device_id: "phone",
  scopes: ["view", "approve"],
};

const PHONE_SAS = "1234 5678 9012";

function keyB64(byte: number): string {
  return Buffer.alloc(32, byte).toString("base64url");
}

function qrLink(): string {
  return (
    `rein://pair?c=${encodeURIComponent("http://relay.test")}` +
    `&m=${MACHINE.id}&k=${keyB64(0xaa)}&e=${Math.floor(Date.now() / 1_000) + 60}` +
    `&p=view,approve`
  );
}

/** The daemon device rein-connect lists for machine-1, with its published key. */
function publishedDaemon(byte: number) {
  return {
    id: "daemon-1",
    kind: "daemon",
    machine_id: MACHINE.id,
    noise_static_public_key: keyB64(byte),
  };
}

function fakeClient(claimedDaemonKeyByte = 0xbb) {
  const client = {
    connectUrl: "http://relay.test",
    device: { id: "phone" },
    claimPairing: vi.fn(async () => ({
      pairing: PAIRING,
      machine: MACHINE,
      daemon_noise_public_key: keyB64(claimedDaemonKeyByte),
    })),
    claimPairingCode: vi.fn(async () => ({
      pairing: PAIRING,
      machine: MACHINE,
      daemon_noise_public_key: keyB64(claimedDaemonKeyByte),
    })),
    pairingSas: vi.fn(async () => PHONE_SAS),
    // The relay's account answer, with the key machine-1's daemon published.
    me: vi.fn(async () => ({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [{ id: "phone" }, publishedDaemon(claimedDaemonKeyByte)] as never[],
    })),
    machines: vi.fn(async () => [MACHINE]),
    linkedMachines: vi.fn(async () => ({ supported: true, machines: [MACHINE] })),
    listPairings: vi.fn(async () => [PAIRING]),
  };
  return client;
}

function signedIn() {
  remoteStore.setState({
    ...remoteStore.getState(),
    phase: "signed_in",
    connectUrl: "http://relay.test",
    user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
    machines: [MACHINE],
    linkedMachines: [],
    linkedSupported: null,
    lastSyncAt: null,
    device: { id: "phone" } as never,
    active: null,
    activeMachineId: null,
    sasConfirm: null,
    codeChecks: {},
    busy: null,
    error: null,
  });
}

/** A handshake completes with `machineId`, and the client reports it. */
function handshake(machineId: string | null, daemonMachineId: string | null = machineId): void {
  host.status = "online";
  for (const listener of [...host.ready]) listener({ machineId, daemonMachineId });
}

async function waitUntilOnline(confirmation: Promise<boolean>) {
  handshake(MACHINE.id);
  await vi.advanceTimersByTimeAsync(2_000);
  return confirmation;
}

beforeEach(() => {
  vi.useFakeTimers();
  host.status = "offline";
  host.restarts = 0;
  host.toasts = [];
  host.ready.clear();
  // The allowlist is durable: every test starts with it begun and empty.
  clearVerified();
  signedIn();
});

afterEach(() => {
  setConnectClient(null);
  vi.useRealTimers();
});

describe("QR pairing", () => {
  it("shows the SAS derived from the QR's pinned key and does not activate", async () => {
    const client = fakeClient();
    setConnectClient(client as never);

    const paired = await pairMachine(qrLink());

    expect(paired).toBe(false);
    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().sasConfirm).toMatchObject({
      sas: PHONE_SAS,
      machineName: "atlas",
      method: "qr",
      waiting: false,
    });
    // The QR's key, not the key connect echoed back, is what was compared.
    expect(client.pairingSas).toHaveBeenCalledWith("aa".repeat(32));
  });

  it("waits for host approval and only then reports the pairing", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    expect(await pairMachine(qrLink())).toBe(false);

    const confirmation = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    expect(host.restarts).toBeGreaterThan(0);
    expect(getRemoteState().sasConfirm?.waiting).toBe(true);
    expect(getRemoteState().active).not.toBeNull();

    expect(await waitUntilOnline(confirmation)).toBe(true);
    expect(getRemoteState().sasConfirm).toBeNull();
    expect(host.toasts.at(-1)?.title).toContain("Paired with atlas");
  });

  it("completes immediately when the handshake lands without waiting for the 2s retry timer", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    expect(await pairMachine(qrLink())).toBe(false);

    const confirmation = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    handshake(MACHINE.id);
    // Zero timer advance needed: `waitForHostApproval` wakes directly on `onConnectionReady`.
    await vi.advanceTimersByTimeAsync(0);
    expect(await confirmation).toBe(true);
    expect(getRemoteState().sasConfirm).toBeNull();
  });

  it("does not report success when the host never approves", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    expect(await pairMachine(qrLink())).toBe(false);

    const confirmation = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(5 * 60_000 + 2_000);

    expect(await confirmation).toBe(false);
    expect(getRemoteState().sasConfirm).toMatchObject({ method: "qr", waiting: false });
    expect(getRemoteState().error).toEqual({ kind: "notApproved", params: { name: "atlas" } });
    expect(remoteErrorText(getRemoteState().error ?? { kind: "sent", text: "" })).toContain(
      "has not approved this device yet",
    );
    expect(host.toasts.some((toast) => toast.title?.includes("Paired with"))).toBe(false);
  });
});

describe("an account answer asked for before the claim (ADR-297)", () => {
  it.each(["refresh", "refreshMachines"] as const)(
    "never says the new computer is not linked (%s)",
    async (read) => {
      const client = fakeClient();
      setConnectClient(client as never);
      // The account is read while the person types the code of a computer it
      // does not know yet.
      remoteStore.setState({ ...remoteStore.getState(), machines: [], linkedSupported: true });
      const early = Promise.withResolvers<{ supported: boolean; machines: MachineSummary[] }>();
      client.machines.mockResolvedValueOnce([]);
      client.linkedMachines.mockReturnValueOnce(early.promise);
      const reading = read === "refresh" ? refresh() : refreshMachines();
      await vi.advanceTimersByTimeAsync(0);
      expect(await pairByCode("ABCD-EFGH")).toBe(false);

      const lost: string[] = [];
      const confirmation = confirmPairingSas();
      const stop = remoteStore.subscribe(() => {
        const state = getRemoteState();
        for (const list of ["machines", "linkedMachines"] as const) {
          if (!state[list].some((machine) => machine.id === MACHINE.id)) lost.push(list);
        }
      });
      try {
        // Approved; the read that follows is slow, and the early answer lands first.
        const after = Promise.withResolvers<{ supported: boolean; machines: MachineSummary[] }>();
        client.linkedMachines.mockReturnValueOnce(after.promise);
        handshake(MACHINE.id);
        await vi.advanceTimersByTimeAsync(2_000);
        early.resolve({ supported: true, machines: [] });
        expect(await reading).toBe(true);
        after.resolve({ supported: true, machines: [MACHINE] });
        expect(await confirmation).toBe(true);
      } finally {
        stop();
      }
      expect(lost).toEqual([]);
    },
  );
});

describe("the wait for the host's approval", () => {
  const OTHER: MachineSummary = {
    ...MACHINE,
    id: "machine-2",
    name: "borealis",
    daemon_device_id: "daemon-2",
  };

  it("is not completed by another machine the person picked meanwhile", async () => {
    const client = fakeClient();
    client.machines = vi.fn(async () => [MACHINE, OTHER]);
    client.linkedMachines = vi.fn(async () => ({ supported: true, machines: [MACHINE, OTHER] }));
    client.me = vi.fn(async () => ({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [
        { id: "phone" },
        {
          id: "daemon-2",
          kind: "daemon",
          machine_id: OTHER.id,
          noise_static_public_key: keyB64(0xcc),
        },
      ] as never,
    }));
    setConnectClient(client as never);
    remoteStore.setState({ ...remoteStore.getState(), machines: [MACHINE, OTHER] });
    // Paired with OTHER before: its code was compared on this device.
    addVerified("phone", OTHER.id, "cc".repeat(32));
    expect(await pairByCode("ABCD-EFGH")).toBe(false);

    const confirmation = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    expect(getRemoteState().sasConfirm?.waiting).toBe(true);
    // Back from the code check, then an already-linked machine is picked and
    // comes online at once.
    setAsideCodeCheck();
    expect(await pickMachine(OTHER.id)).toBe("connected");
    handshake(OTHER.id);
    await vi.advanceTimersByTimeAsync(2_000);

    expect(await confirmation).toBe(false);
    expect(host.toasts.some((toast) => toast.title?.includes("Paired with"))).toBe(false);
    expect(getRemoteState().sasConfirm).toBeNull();
    expect(getRemoteState().error).toBeNull();
    expect(getRemoteState().activeMachineId).toBe(OTHER.id);
  });

  it("needs a completed handshake, not only an online status", async () => {
    setConnectClient(fakeClient() as never);
    expect(await pairByCode("ABCD-EFGH")).toBe(false);

    const confirmation = confirmPairingSas();
    host.status = "online";
    await vi.advanceTimersByTimeAsync(5 * 60_000 + 2_000);

    expect(await confirmation).toBe(false);
    expect(getRemoteState().error).toEqual({ kind: "notApproved", params: { name: "atlas" } });
  });

  it("refuses a handshake whose daemon names a different machine", async () => {
    setConnectClient(fakeClient() as never);
    expect(await pairByCode("ABCD-EFGH")).toBe(false);

    const confirmation = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    handshake(MACHINE.id, OTHER.id);
    await vi.advanceTimersByTimeAsync(5 * 60_000 + 2_000);

    expect(await confirmation).toBe(false);
    expect(host.toasts.some((toast) => toast.title?.includes("Paired with"))).toBe(false);
  });
});

describe("a newer code check", () => {
  const NEWER_SAS = "9999 8888 7777";

  /** Confirms code check A, then claims B while A waits for the host. */
  async function supersede() {
    const client = fakeClient();
    setConnectClient(client as never);
    expect(await pairByCode("ABCD-EFGH")).toBe(false);
    const older = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    expect(getRemoteState().sasConfirm?.waiting).toBe(true);

    // Back from the code check, then another code is typed.
    client.pairingSas.mockResolvedValueOnce(NEWER_SAS);
    expect(await pairByCode("WXYZ-WXYZ")).toBe(false);
    expect(getRemoteState().sasConfirm).toMatchObject({ sas: NEWER_SAS, waiting: false });
    // Wrapped: an async function returning the promise would wait for it.
    return { older };
  }

  it("is not cleared by the older check's approval, which ends without a word", async () => {
    const { older } = await supersede();
    handshake(MACHINE.id);
    await vi.advanceTimersByTimeAsync(2_000);

    expect(await older).toBe(false);
    expect(getRemoteState().sasConfirm).toMatchObject({ sas: NEWER_SAS, waiting: false });
    expect(host.toasts.some((toast) => toast.title?.includes("Paired with"))).toBe(false);
  });

  it("supersedes the older check when it starts: an approval meanwhile ends without a word", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    await pairByCode("ABCD-EFGH");
    const older = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    const { navigate } = await import("@/lib/store/appStore");
    vi.mocked(navigate).mockClear();
    // B's claim is held and then refused: it never produces a code.
    let refuseB: () => void = () => {};
    client.claimPairingCode = vi.fn(
      () =>
        new Promise<never>((_, reject) => {
          refuseB = () => reject(new Error("refused"));
        }),
    );
    const claimingB = pairByCode("WXYZ-WXYZ");

    handshake(MACHINE.id);
    await vi.advanceTimersByTimeAsync(2_000);

    expect(await older).toBe(false);
    expect(vi.mocked(navigate)).not.toHaveBeenCalled();
    expect(host.toasts.some((toast) => toast.title?.includes("Paired with"))).toBe(false);
    // The older check left the screen; nothing is left waiting forever.
    expect(getRemoteState().sasConfirm).toBeNull();
    refuseB();
    await claimingB;
    expect(getRemoteState().busy).toBeNull();
  });

  it("is not covered by an older claim that answers after it, which is still kept", async () => {
    const OTHER: MachineSummary = {
      ...MACHINE,
      id: "machine-2",
      name: "borealis",
      daemon_device_id: "daemon-2",
    };
    const client = fakeClient();
    let landA: () => void = () => {};
    client.claimPairingCode = vi
      .fn()
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            landA = () =>
              resolve({ pairing: PAIRING, machine: OTHER, daemon_noise_public_key: keyB64(0xdd) });
          }),
      )
      .mockImplementationOnce(async () => ({
        pairing: PAIRING,
        machine: MACHINE,
        daemon_noise_public_key: keyB64(0xbb),
      }));
    setConnectClient(client as never);

    const claimingA = pairByCode("AAAA-AAAA");
    client.pairingSas.mockResolvedValueOnce(NEWER_SAS);
    await pairByCode("BBBB-BBBB");
    landA();
    await claimingA;

    expect(getRemoteState().sasConfirm).toMatchObject({
      sas: NEWER_SAS,
      active: { machineId: MACHINE.id },
    });
    expect(getRemoteState().codeChecks[OTHER.id]).toBeDefined();
    expect(getRemoteState().busy).toBeNull();
  });

  it("is not replaced by the older check's timeout", async () => {
    const { older } = await supersede();
    await vi.advanceTimersByTimeAsync(5 * 60_000 + 2_000);

    expect(await older).toBe(false);
    expect(getRemoteState().sasConfirm).toMatchObject({ sas: NEWER_SAS, waiting: false });
    expect(getRemoteState().error).toBeNull();
  });
});

describe("the computer in use", () => {
  it("is one record: atlas, then a direct pairing chosen at boot, then atlas again", async () => {
    const client = fakeClient();
    client.me = vi.fn(async () => ({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [
        { id: "phone" },
        {
          id: "daemon-1",
          kind: "daemon",
          machine_id: MACHINE.id,
          noise_static_public_key: keyB64(0xaa),
        },
      ] as never,
    }));
    setConnectClient(client as never);
    remoteStore.setState({
      ...getRemoteState(),
      linkedMachines: [MACHINE],
      linkedSupported: true,
    });
    addVerified("phone", MACHINE.id, "aa".repeat(32));

    expect(await activateMachine(MACHINE.id)).toBe(true);
    expect(getRemoteState().activeMachineId).toBe(MACHINE.id);

    // A cold-start direct link: boot clears the machine in use, after this
    // store was made (the app imports it before the platform layer boots).
    clearActiveRemote();
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(getRemoteState().active).toBeNull();

    // So atlas can be picked again, without a restart.
    expect(await activateMachine(MACHINE.id)).toBe(true);
    expect(getRemoteState().activeMachineId).toBe(MACHINE.id);
    expect(getRemoteState().active?.machineId).toBe(MACHINE.id);
  });
});

describe("typed-code pairing", () => {
  it("shows the SAS from the claimed daemon key and does not activate", async () => {
    const client = fakeClient();
    setConnectClient(client as never);

    const paired = await pairByCode("ABCD-EFGH");

    expect(paired).toBe(false);
    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().sasConfirm).toMatchObject({
      sas: PHONE_SAS,
      machineName: "atlas",
      method: "code",
      waiting: false,
    });
    expect(client.pairingSas).toHaveBeenCalledWith("bb".repeat(32));
  });

  it("waits for host approval and only then reports the pairing", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    expect(await pairByCode("ABCD-EFGH")).toBe(false);

    const confirmation = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    expect(getRemoteState().sasConfirm?.waiting).toBe(true);

    expect(await waitUntilOnline(confirmation)).toBe(true);
    expect(getRemoteState().sasConfirm).toBeNull();
    expect(getRemoteState().active?.machineId).toBe(MACHINE.id);
  });
});

describe("account refresh", () => {
  it("keeps the account when linked presence cannot be fetched", async () => {
    const client = fakeClient();
    client.linkedMachines = vi.fn(async () => {
      throw new Error("the relay rejected the proof");
    });
    setConnectClient(client as never);

    await refresh();

    const state = getRemoteState();
    expect(state.phase).toBe("signed_in");
    expect(state.machines).toEqual([MACHINE]);
    expect(state.linkedMachines).toEqual([]);
    // A failed fetch says nothing about the relay: it must not read as an
    // older relay that ignored `?linked=true`.
    expect(state.linkedSupported).toBeNull();
    expect(state.error).toBeNull();
  });

  it("stays unknown while the first linked fetch is still pending", async () => {
    const client = fakeClient();
    client.linkedMachines = vi.fn(
      () => new Promise<never>(() => undefined),
    ) as unknown as typeof client.linkedMachines;
    setConnectClient(client as never);

    // The cached sign-in already says signed_in; the relay has not answered
    // about linked machines yet, so this must not read as an older relay.
    void refresh();
    await vi.advanceTimersByTimeAsync(0);

    const state = getRemoteState();
    expect(state.phase).toBe("signed_in");
    expect(state.linkedSupported).toBeNull();
  });

  it("does not treat an older relay's unfiltered list as this device's links", async () => {
    const client = fakeClient();
    // An older relay ignores `?linked=true`; the client sees no filter marker
    // and must not turn the whole account into presence rows.
    client.linkedMachines = vi.fn(async () => ({ supported: false, machines: [] }));
    setConnectClient(client as never);

    await refresh();

    const state = getRemoteState();
    expect(state.phase).toBe("signed_in");
    expect(state.machines).toEqual([MACHINE]);
    expect(state.linkedMachines).toEqual([]);
    expect(state.linkedSupported).toBe(false);
  });

  it("stores the linked machines the relay answered with", async () => {
    const client = fakeClient();
    setConnectClient(client as never);

    await refresh();

    expect(getRemoteState().linkedMachines).toEqual([MACHINE]);
    expect(getRemoteState().linkedSupported).toBe(true);
  });
});

describe("selecting a machine", () => {
  afterEach(() => setLocalePreference("system"));

  it("explains a missing host key in the active language, keeping the command", async () => {
    await setLocalePreference("ja");
    // The account lists the machine, but its daemon has not published a key.
    const client = fakeClient();
    client.me.mockResolvedValue({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [{ id: "phone" }] as never[],
    });
    setConnectClient(client as never);

    const selected = await activateMachine(MACHINE.id);

    expect(selected).toBe(false);
    const expected =
      "atlas はまだ接続用の鍵を公開していません。そのマシンで reind login をもう一度実行してください。";
    expect(getRemoteState().error).toEqual({ kind: "noNoiseKey", params: { name: "atlas" } });
    expect(remoteErrorText(getRemoteState().error ?? { kind: "sent", text: "" })).toBe(expected);
    expect(host.toasts.at(-1)).toEqual({
      variant: "error",
      title: "そのマシンを選択できませんでした。",
      description: expected,
    });
  });
});

describe("a machine this device is not paired with (ADR-083)", () => {
  const ORION: MachineSummary = {
    ...MACHINE,
    id: "machine-2",
    name: "orion",
    daemon_device_id: "d-orion",
  };

  it("is not saved as the machine in use: the relay would refuse the session", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    remoteStore.setState({
      ...getRemoteState(),
      machines: [MACHINE, ORION],
      linkedMachines: [MACHINE],
      linkedSupported: true,
    });

    expect(machineLink(getRemoteState(), ORION.id)).toBe("unlinked");
    const selected = await activateMachine(ORION.id);

    expect(selected).toBe(false);
    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(host.restarts).toBe(0);
    expect(client.me).not.toHaveBeenCalled();
    expect(host.toasts.at(-1)?.title).toBe("This device isn’t paired with orion yet.");
  });

  it("tells a linked machine from one it cannot judge, which the relay decides", async () => {
    setConnectClient(fakeClient() as never);
    remoteStore.setState({
      ...getRemoteState(),
      machines: [MACHINE, ORION],
      linkedMachines: [MACHINE],
      linkedSupported: true,
    });
    expect(machineLink(getRemoteState(), MACHINE.id)).toBe("linked");
    // An older relay answers without the linked filter; nothing is known.
    expect(machineLink({ linkedMachines: [], linkedSupported: false }, ORION.id)).toBe("unknown");
    expect(machineLink({ linkedMachines: [], linkedSupported: null }, ORION.id)).toBe("unknown");
  });
});

describe("a pairing link opened while signed out", () => {
  it("is kept and goes on to the claim once signed in", async () => {
    remoteStore.setState({ ...getRemoteState(), phase: "signed_out", user: null });
    const link = qrLink();

    await pairMachine(link);
    expect(getRemoteState().resumePairing).toBe(link);
    expect(getRemoteState().error).toEqual({ kind: "signInToScan" });

    signedIn();
    remoteStore.setState({ ...getRemoteState(), resumePairing: link });
    continuePairing();

    expect(getRemoteState().resumePairing).toBeNull();
    const { navigate } = await import("@/lib/store/appStore");
    expect(navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "pairing",
      path: "/pairing",
    });
    const { pendingPairing } = await import("./remoteStore");
    expect(pendingPairing()?.raw).toBe(link);
  });
});

describe("a device whose allowlist was never begun (ADR-083)", () => {
  const ORION: MachineSummary = {
    ...MACHINE,
    id: "machine-2",
    name: "orion",
    daemon_device_id: "d-orion",
  };

  beforeEach(() => {
    // As on a device that ran a version before the allowlist.
    forgetVerifiedForTests();
    remoteStore.setState({
      ...getRemoteState(),
      machines: [MACHINE, ORION],
      linkedMachines: [],
      linkedSupported: null,
    });
  });

  it("saves nothing when the allowlist cannot begin: the relay did not answer", async () => {
    const client = fakeClient();
    client.linkedMachines.mockRejectedValue(new Error("proof failed"));
    setConnectClient(client as never);

    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("unconfirmed");
    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(getRemoteState().busy).toBeNull();
    expect(host.restarts).toBe(0);
    expect(host.toasts).toEqual([]);
    expect(verifiedMachines()).toBeNull();

    // Callers without their own way into pairing are told.
    expect(await activateMachine(MACHINE.id)).toBe(false);
    expect(host.toasts.at(-1)?.title).toBe("Couldn't check that this device is paired with atlas.");
  });

  it("begins it with the linked computers when picking, and uses one of them", async () => {
    const client = fakeClient();
    setConnectClient(client as never);

    expect(await pickMachine(MACHINE.id)).toBe("connected");
    expect(verifiedMachines()).toEqual({
      deviceId: "phone",
      machines: { [MACHINE.id]: "bb".repeat(32) },
    });
  });

  it("begins it on an old relay that cannot filter with the computer in use only", async () => {
    const client = fakeClient();
    client.linkedMachines.mockResolvedValue({ supported: false, machines: [MACHINE, ORION] });
    client.me.mockResolvedValue({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [
        { id: "phone" },
        publishedDaemon(0xbb),
        { id: "d-orion", kind: "daemon", machine_id: ORION.id, noise_static_public_key: keyB64(1) },
      ] as never[],
    });
    setConnectClient(client as never);

    expect(await pickMachine(ORION.id, { quiet: true })).toBe("unpaired");
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(host.restarts).toBe(0);
    expect(verifiedMachines()).toEqual({ deviceId: "phone", machines: {} });
  });
});

describe("the code check", () => {
  it.each(["qr", "code"])("discards a late %s claim after account removal", async (method) => {
    const client = fakeClient();
    const response = Promise.withResolvers<string>();
    client.pairingSas.mockReturnValueOnce(response.promise);
    setConnectClient({
      ...client,
      removeMachine: async () => ({
        machine_id: MACHINE.id,
        revoked_device_ids: [MACHINE.daemon_device_id],
      }),
    } as never);
    const claim = method === "qr" ? pairMachine(qrLink()) : pairByCode("ABCD-EFGH");
    await vi.advanceTimersByTimeAsync(0);
    expect(client.pairingSas).toHaveBeenCalledOnce();
    expect(await removeMachineFromAccount(MACHINE)).toBe(true);
    response.resolve(PHONE_SAS);
    await claim;
    expect(getRemoteState()).toMatchObject({ busy: null, sasConfirm: null, machines: [] });
    expect(getRemoteState().codeChecks).toEqual({});
    expect(await confirmPairingSas()).toBe(false);
    expect(getRemoteState().activeMachineId).toBeNull();
  });

  it("is opened by the claim, once, for a typed code too", async () => {
    setConnectClient(fakeClient() as never);
    const { navigate } = await import("@/lib/store/appStore");
    vi.mocked(navigate).mockClear();

    await pairByCode("ABCD-EFGH");

    expect(vi.mocked(navigate).mock.calls).toEqual([
      [{ kind: "placeholder", surface: "pairing", path: "/pairing" }],
    ]);
  });

  it("can be set aside before it is confirmed, with nothing saved or revoked", async () => {
    const client = fakeClient() as ReturnType<typeof fakeClient> & { revokeDevice: () => void };
    client.revokeDevice = vi.fn();
    setConnectClient(client as never);
    await pairByCode("ABCD-EFGH");
    expect(getRemoteState().sasConfirm).not.toBeNull();

    setAsideCodeCheck();

    expect(getRemoteState().sasConfirm).toBeNull();
    expect(getRemoteState().active).toBeNull();
    expect(client.revokeDevice).not.toHaveBeenCalled();
    expect(getRemoteState().user).not.toBeNull();
  });

  it("is kept once confirmed: the host's approval is still on its way", async () => {
    setConnectClient(fakeClient() as never);
    await pairByCode("ABCD-EFGH");
    const confirming = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    expect(getRemoteState().sasConfirm?.waiting).toBe(true);

    setAsideCodeCheck();
    expect(getRemoteState().sasConfirm?.waiting).toBe(true);

    await waitUntilOnline(confirming);
  });
});

describe("a machine with an unfinished code check", () => {
  const CHECK_ROUTE = { kind: "placeholder", surface: "pairing", path: "/pairing" };

  it("goes back to its code check when picked, though the relay already lists the link", async () => {
    setConnectClient(fakeClient() as never);
    await pairByCode("ABCD-EFGH");
    // Back from the code check, then a refresh: the claim's link is listed.
    remoteStore.setState({
      ...getRemoteState(),
      linkedMachines: [MACHINE],
      linkedSupported: true,
    });
    const { navigate } = await import("@/lib/store/appStore");
    vi.mocked(navigate).mockClear();

    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("codeCheck");
    expect(await activateMachine(MACHINE.id)).toBe(false);

    expect(getRemoteState().activeMachineId).toBeNull();
    expect(getRemoteState().active).toBeNull();
    expect(host.restarts).toBe(0);
    expect(vi.mocked(navigate).mock.calls).toEqual([[CHECK_ROUTE], [CHECK_ROUTE]]);
  });

  it("goes back to the check a claim opened while the pick was on its way", async () => {
    // Paired before; a new claim with it opens a check while the pick waits.
    addVerified("phone", MACHINE.id, "bb".repeat(32));
    const client = fakeClient();
    let answerMe: () => void = () => {};
    const me = client.me;
    client.me = vi.fn(
      () =>
        new Promise<Awaited<ReturnType<typeof me>>>((resolve) => {
          answerMe = () => void me().then(resolve);
        }),
    );
    setConnectClient(client as never);

    const picking = pickMachine(MACHINE.id, { quiet: true });
    await vi.advanceTimersByTimeAsync(0);
    await pairByCode("ABCD-EFGH");
    answerMe();

    expect(await picking).toBe("codeCheck");
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(getRemoteState().busy).toBeNull();
  });
});

describe("an approved code check's last steps", () => {
  const NEWER_SAS = "9999 8888 7777";

  /** Confirms a check, has the host approve it, and holds the refresh after it. */
  async function approvedWithSlowRefresh() {
    const client = fakeClient();
    setConnectClient(client as never);
    await pairByCode("ABCD-EFGH");
    let answerMe: () => void = () => {};
    client.me = vi.fn(
      () =>
        new Promise<Awaited<ReturnType<ReturnType<typeof fakeClient>["me"]>>>((resolve) => {
          answerMe = () =>
            resolve({
              user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
              devices: [{ id: "phone" }] as never[],
            });
        }),
    );
    const confirming = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    handshake(MACHINE.id);
    await vi.advanceTimersByTimeAsync(2_000);
    // Approved: the check is cleared and the refresh is on its way.
    expect(getRemoteState().sasConfirm).toBeNull();
    expect(client.me).toHaveBeenCalled();
    const { navigate } = await import("@/lib/store/appStore");
    vi.mocked(navigate).mockClear();
    return { client, confirming, answerMe: () => answerMe(), navigate: vi.mocked(navigate) };
  }

  it("end silently when a newer code check starts during the refresh", async () => {
    const { client, confirming, answerMe, navigate } = await approvedWithSlowRefresh();
    client.pairingSas.mockResolvedValueOnce(NEWER_SAS);
    await pairByCode("WXYZ-WXYZ");
    navigate.mockClear();
    answerMe();

    expect(await confirming).toBe(false);
    expect(navigate).not.toHaveBeenCalled();
    expect(host.toasts.some((toast) => toast.title?.includes("Paired with"))).toBe(false);
    expect(getRemoteState().sasConfirm).toMatchObject({ sas: NEWER_SAS, waiting: false });
  });

  it("end silently when the computer in use changes during the refresh", async () => {
    const { confirming, answerMe, navigate } = await approvedWithSlowRefresh();
    forgetMachine();
    answerMe();

    expect(await confirming).toBe(false);
    expect(navigate).not.toHaveBeenCalled();
    expect(host.toasts.some((toast) => toast.title?.includes("Paired with"))).toBe(false);
  });

  it("end silently when a newer claim starts during the refresh, though its answer is still on the way", async () => {
    const { client, confirming, answerMe, navigate } = await approvedWithSlowRefresh();
    // B's claim is held: it has no code when A's refresh finishes.
    let landB: () => void = () => {};
    client.claimPairingCode = vi.fn(
      () =>
        new Promise<Awaited<ReturnType<ReturnType<typeof fakeClient>["claimPairingCode"]>>>(
          (resolve) => {
            landB = () =>
              resolve({
                pairing: PAIRING,
                machine: MACHINE,
                daemon_noise_public_key: keyB64(0xcc),
              });
          },
        ),
    );
    const claimingB = pairByCode("WXYZ-WXYZ");
    answerMe();

    expect(await confirming).toBe(false);
    expect(navigate).not.toHaveBeenCalled();
    expect(host.toasts.some((toast) => toast.title?.includes("Paired with"))).toBe(false);

    client.pairingSas.mockResolvedValueOnce(NEWER_SAS);
    landB();
    await claimingB;
    expect(getRemoteState().sasConfirm).toMatchObject({ sas: NEWER_SAS, waiting: false });
  });

  it("report the pairing and go home when nothing changed", async () => {
    const { confirming, answerMe, navigate } = await approvedWithSlowRefresh();
    answerMe();

    expect(await confirming).toBe(true);
    expect(navigate.mock.calls).toEqual([[{ kind: "inbox" }, { root: true }]]);
    expect(host.toasts.at(-1)?.title).toContain("Paired with atlas");
  });
});

describe("a computer whose code this device never compared", () => {
  const CHECK_ROUTE = { kind: "placeholder", surface: "pairing", path: "/pairing" };

  /** The relay lists the claim's link, as it does the moment a claim lands. */
  function relayListsTheLink() {
    remoteStore.setState({
      ...getRemoteState(),
      linkedMachines: [MACHINE],
      linkedSupported: true,
    });
  }

  async function navigateMock() {
    const { navigate } = await import("@/lib/store/appStore");
    vi.mocked(navigate).mockClear();
    return vi.mocked(navigate);
  }

  /** A claim whose request never answers, so its link is all that is left. */
  function heldClaim() {
    let land: () => void = () => {};
    const claim = vi.fn(
      () =>
        new Promise<Awaited<ReturnType<ReturnType<typeof fakeClient>["claimPairingCode"]>>>(
          (resolve) => {
            land = () =>
              resolve({
                pairing: PAIRING,
                machine: MACHINE,
                daemon_noise_public_key: keyB64(0xbb),
              });
          },
        ),
    );
    return { claim, land: () => land() };
  }

  it("is not used after Not now, though the relay publishes its key: a pick reopens the check", async () => {
    const client = fakeClient(0xaa);
    setConnectClient(client as never);
    // A QR carries the daemon key the host published, which the account
    // answer lists too: nothing but the allowlist stands in the way.
    await pairMachine(qrLink());
    relayListsTheLink();
    setAsideCodeCheck();
    expect(getRemoteState().sasConfirm).toBeNull();
    const navigate = await navigateMock();

    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("codeCheck");

    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(host.restarts).toBe(0);
    expect(getRemoteState().sasConfirm).toMatchObject({
      sas: PHONE_SAS,
      method: "qr",
      waiting: false,
      active: { machineId: MACHINE.id, daemonNoiseKey: "aa".repeat(32) },
    });
    expect(navigate.mock.calls).toEqual([[CHECK_ROUTE]]);
    expect(getRemoteState().codeChecks[MACHINE.id]?.setAside).toBe(false);

    // With no check kept to reopen, the allowlist alone blocks it.
    setAsideCodeCheck();
    remoteStore.setState({ ...getRemoteState(), codeChecks: {} });
    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("pairAgain");
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(host.restarts).toBe(0);
  });

  it("is not used after Not now from every caller, for a typed code too", async () => {
    setConnectClient(fakeClient() as never);
    await pairByCode("ABCD-EFGH");
    relayListsTheLink();
    setAsideCodeCheck();

    expect(await activateMachine(MACHINE.id)).toBe(false);
    expect(await pickMachine(MACHINE.id)).toBe("codeCheck");
    expect(getRemoteState().active).toBeNull();
    expect(host.restarts).toBe(0);
  });

  it("is kept by Not now for this page load, and Add a computer stops offering it", async () => {
    setConnectClient(fakeClient() as never);
    await pairByCode("ABCD-EFGH");
    expect(getRemoteState().codeChecks[MACHINE.id]).toMatchObject({
      sas: PHONE_SAS,
      deviceId: "phone",
      setAside: false,
    });

    setAsideCodeCheck();

    expect(getRemoteState().codeChecks[MACHINE.id]).toMatchObject({ setAside: true });
  });

  it("says to pair again, saving nothing, when its code cannot be shown again", async () => {
    setConnectClient(fakeClient() as never);
    await pairByCode("ABCD-EFGH");
    setAsideCodeCheck();
    relayListsTheLink();
    // Another device key since the claim: its code would not be this one's.
    remoteStore.setState({ ...getRemoteState(), device: { id: "phone-2" } as never });
    const navigate = await navigateMock();

    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("pairAgain");
    expect(await pickMachine(MACHINE.id)).toBe("pairAgain");

    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().sasConfirm).toBeNull();
    expect(host.restarts).toBe(0);
    expect(navigate).not.toHaveBeenCalled();
    expect(host.toasts.at(-1)?.title).toBe("Compare the code with atlas first");
  });

  it("is not used by a QR retry after Not now that the relay refuses, nor one whose answer is lost", async () => {
    const client = fakeClient(0xaa);
    setConnectClient(client as never);
    await pairMachine(qrLink());
    relayListsTheLink();
    setAsideCodeCheck();

    // The same single-use QR again: the relay refuses it.
    client.claimPairing.mockRejectedValueOnce(
      Object.assign(new Error("gone"), { code: "pairing_used", hint: null, status: 410 }),
    );
    await pairMachine(qrLink());
    // And once more, with the answer lost on the way back.
    client.claimPairing.mockRejectedValueOnce(new TypeError("network"));
    await pairMachine(qrLink());

    // The first check is still there to compare.
    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("codeCheck");
    expect(getRemoteState().sasConfirm).toMatchObject({ sas: PHONE_SAS, waiting: false });
    setAsideCodeCheck();
    remoteStore.setState({ ...getRemoteState(), codeChecks: {} });
    expect(await activateMachine(MACHINE.id)).toBe(false);
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(host.restarts).toBe(0);
  });

  it("is not used while a typed claim is on its way, nor after its answer is lost", async () => {
    const client = fakeClient();
    const { claim, land } = heldClaim();
    client.claimPairingCode = claim;
    setConnectClient(client as never);
    relayListsTheLink();

    const claiming = pairByCode("ABCD-EFGH");
    // No waiting on the claim: the computer is simply not on the list.
    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("pairAgain");
    expect(getRemoteState().activeMachineId).toBeNull();
    land();
    await claiming;

    // An answer lost on the way back leaves nothing to reopen, and nothing allowed.
    const lost = fakeClient();
    lost.claimPairingCode = vi.fn(async () => {
      throw new TypeError("network");
    });
    setConnectClient(lost as never);
    remoteStore.setState({ ...getRemoteState(), sasConfirm: null, codeChecks: {} });
    await pairByCode("ABCD-EFGH");
    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("pairAgain");
    expect(getRemoteState().active).toBeNull();
    expect(host.restarts).toBe(0);
  });

  it("is allowed once the code is compared: They match, then the computer can be picked", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    await pairByCode("ABCD-EFGH");
    const confirming = confirmPairingSas();
    expect(verifiedMachines()).toEqual({
      deviceId: "phone",
      machines: { [MACHINE.id]: "bb".repeat(32) },
    });
    await waitUntilOnline(confirming);

    forgetMachine();
    relayListsTheLink();
    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("connected");
  });

  it("is not allowed for another daemon key: the host's key changed since the code was compared", async () => {
    addVerified("phone", MACHINE.id, "cc".repeat(32));
    setConnectClient(fakeClient(0xbb) as never);
    relayListsTheLink();

    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("pairAgain");
    expect(getRemoteState().activeMachineId).toBeNull();
  });

  it("is never allowed by a mismatch, even when the revoke fails and connect still links it", async () => {
    const client = fakeClient() as ReturnType<typeof fakeClient> & {
      revokeDevice: () => Promise<void>;
      revokeSession: () => Promise<void>;
    };
    client.revokeDevice = vi.fn(async () => {
      throw new TypeError("network");
    });
    client.revokeSession = vi.fn(async () => undefined);
    setConnectClient(client as never);
    await pairByCode("ABCD-EFGH");
    // Signing out asks the shell to stop phone alerts; there is none here.
    vi.stubGlobal("window", {
      location: { origin: "https://app.test", pathname: "/", search: "", hash: "" },
      history: { replaceState: vi.fn() },
      addEventListener: vi.fn(),
    });

    try {
      await rejectPairingSas();
    } finally {
      vi.unstubAllGlobals();
    }

    expect(verifiedMachines()?.machines[MACHINE.id]).toBeUndefined();
  });
});

describe("a code check reopened after a newer claim failed", () => {
  it("is a fresh attempt: They match counts, and the computer goes on the allowlist", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    await pairByCode("ABCD-EFGH");
    // Back from the check (it stays shown), then a second claim that fails.
    client.claimPairingCode.mockRejectedValueOnce(new TypeError("network"));
    await pairByCode("WXYZ-WXYZ");
    expect(getRemoteState().sasConfirm).toMatchObject({ sas: PHONE_SAS, waiting: false });

    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("codeCheck");
    const confirming = confirmPairingSas();
    await vi.advanceTimersByTimeAsync(0);
    expect(getRemoteState().sasConfirm?.waiting).toBe(true);

    expect(await waitUntilOnline(confirming)).toBe(true);
    expect(verifiedMachines()?.machines[MACHINE.id]).toBe("bb".repeat(32));
    expect(getRemoteState().activeMachineId).toBe(MACHINE.id);
  });

  it("is not confirmed before it is reopened: the superseded attempt saves nothing", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    await pairByCode("ABCD-EFGH");
    client.claimPairingCode.mockRejectedValueOnce(new TypeError("network"));
    await pairByCode("WXYZ-WXYZ");

    expect(await confirmPairingSas()).toBe(false);

    expect(getRemoteState().sasConfirm).toBeNull();
    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(verifiedMachines()?.machines[MACHINE.id]).toBeUndefined();
    expect(host.restarts).toBe(0);
    // Still there to reopen, under a fresh attempt.
    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("codeCheck");
  });
});

describe("a pairing link that does not decode", () => {
  it("is never claimed: a truncated daemon key could only give a code that cannot match", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    const truncated = qrLink().replace(/k=[^&]+/, `k=${keyB64(0xaa).slice(0, 20)}`);

    expect(await pairMachine(truncated)).toBe(false);
    expect(client.claimPairing).not.toHaveBeenCalled();
    expect(getRemoteState().error).toEqual({ kind: "notPairingLink" });
    const { pendingPairing } = await import("./remoteStore");
    expect(pendingPairing()?.raw).not.toBe(truncated);
  });
});

describe("the machine in use after a machine-list refresh", () => {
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

  it("takes the newly advertised addresses, so the next re-dial dials them", () => {
    vi.stubGlobal("window", { localStorage: memoryStorage() });
    try {
      writeActiveRemote({
        connectUrl: "https://connect.example",
        machineId: "mac_1",
        machineName: "atlas",
        daemonNoiseKey: "ab".repeat(32),
        addresses: ["192.168.1.20:47810", "relay:https://connect.example"],
        online: true,
        relay: true,
      });
      const writes: unknown[] = [];
      const stop = onActiveRemoteChange((active) => writes.push(active));
      const listed = (addresses: string[]) =>
        [
          { id: "mac_2", addresses: ["10.0.0.9:47810"] },
          { id: "mac_1", addresses },
        ] as unknown as MachineSummary[];

      // Unchanged addresses write nothing.
      refreshActiveAddresses(listed(["192.168.1.20:47810", "relay:https://connect.example"]));
      expect(writes).toHaveLength(0);

      refreshActiveAddresses(listed(["192.168.1.77:47810", "relay:https://connect.example"]));
      stop();
      expect(writes).toHaveLength(1);
      const active = readActiveRemote();
      expect(active?.addresses).toEqual(["192.168.1.77:47810", "relay:https://connect.example"]);
      expect(active?.daemonNoiseKey).toBe("ab".repeat(32));
      expect(pathsFor(active as NonNullable<typeof active>)[0]?.endpoint).toBe(
        "ws://192.168.1.77:47810/secure",
      );
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("since when the account is here, for words an older build kept", () => {
  it("is when this device came to it, and now where an account left without a note", () => {
    const before = remoteStore.getState();
    const created = "2026-05-04T10:00:00Z";
    const device = { ...(before.device ?? {}), id: "phone", created_at: created } as ConnectDevice;
    try {
      remoteStore.setState({ ...before, phase: "signed_in", device });
      // rein-connect's time; this device's clock can have been ahead of it.
      const here = hereSince() ?? 0;
      expect(here - Date.parse(created)).toBe(60 * 60_000);
      const out = { ...before, phase: "signed_out" as const, device: null };
      remoteStore.setState({ ...out, verified: null });
      expect(hereSince()).toBeNull();
      remoteStore.setState({ ...out, verified: { deviceId: "phone", machines: {} } });
      expect(hereSince()).toBeGreaterThan(Date.parse(created));
      // A sign-in that fails says nothing of who was here, nor does an emptied record.
      for (const phase of ["signing_in", "error", "signed_out"] as const) {
        remoteStore.setState({ ...out, phase, verified: { deviceId: null, machines: {} } });
        expect(hereSince()).toBeGreaterThan(Date.parse(created));
      }
    } finally {
      remoteStore.setState(before);
    }
  });

  it("is known from the saved session while the account is still being read", () => {
    const before = remoteStore.getState();
    const created = "2026-05-04T10:00:00Z";
    const loading = { ...before, phase: "loading" as const, device: null };
    try {
      remoteStore.setState({ ...loading, verified: null });
      expect(hereSince()).toBeNull();
      // No session is saved, and this device checked computers for an account that left.
      remoteStore.setState({ ...loading, verified: { deviceId: "phone", machines: {} } });
      expect(hereSince()).toBeGreaterThan(Date.parse(created));
      rememberSecret(
        CREDENTIALS_SECRET,
        JSON.stringify({
          connectUrl: "https://connect.example",
          device: { id: "phone", created_at: created },
          tokens: { access_token: "a", refresh_token: "r", expires_in: 60, token_type: "Bearer" },
          expires_at: 0,
        }),
      );
      expect(hereSince()).toBe(Date.parse(created) + 60 * 60_000);
    } finally {
      letGoOfSecret(CREDENTIALS_SECRET);
      remoteStore.setState(before);
    }
  });
});
