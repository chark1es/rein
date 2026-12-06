import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const host = vi.hoisted(() => ({
  status: "offline" as "connecting" | "online" | "offline" | "error",
  restarts: 0,
  toasts: [] as { title?: string; description?: string }[],
  ready: new Set<(ready: { machineId: string | null; daemonMachineId: string | null }) => void>(),
}));

vi.mock("@/lib/store/appStore", () => ({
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
  getState: () => ({ connection: { status: host.status }, ui: { route: { kind: "inbox" } } }),
}));

import type { MachineSummary, PairingInfo } from "@/gen";
import { setLocalePreference } from "@/lib/i18n";
import { clearActiveRemote } from "./active";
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
  rejectPairingSas,
  remoteStore,
  setAsideCodeCheck,
} from "./remoteStore";
import { setConnectClient } from "./session";
import { clearUnverifiedClaims } from "./unverified";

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
    me: vi.fn(async () => ({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [{ id: "phone" }],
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
    unverified: {},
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
  // Unverified claims are durable: every test starts with none recorded.
  clearUnverifiedClaims();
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

describe("the wait for the host's approval", () => {
  const OTHER: MachineSummary = { ...MACHINE, id: "machine-2", name: "borealis" };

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

  it("is not covered by an older claim that answers after it, which is still recorded", async () => {
    const OTHER: MachineSummary = { ...MACHINE, id: "machine-2", name: "borealis" };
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
    expect(getRemoteState().unverified[OTHER.id]).toBeDefined();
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
    setConnectClient(fakeClient() as never);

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
  const ORION: MachineSummary = { ...MACHINE, id: "machine-2", name: "orion" };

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

describe("a machine whose link this device does not know yet (ADR-083)", () => {
  const ORION: MachineSummary = { ...MACHINE, id: "machine-2", name: "orion" };

  function unknownLinks() {
    remoteStore.setState({
      ...getRemoteState(),
      machines: [MACHINE, ORION],
      linkedMachines: [],
      linkedSupported: null,
    });
  }

  it("is not saved when the link cannot be checked", async () => {
    const client = fakeClient();
    client.linkedMachines.mockRejectedValue(new Error("proof failed"));
    setConnectClient(client as never);
    unknownLinks();

    expect(await pickMachine(ORION.id, { quiet: true })).toBe("unconfirmed");
    // Asked again before deciding, and nothing saved on the guess.
    expect(client.linkedMachines).toHaveBeenCalledOnce();
    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().activeMachineId).toBeNull();
    expect(getRemoteState().busy).toBeNull();
    expect(host.restarts).toBe(0);
    expect(client.me).not.toHaveBeenCalled();
    expect(host.toasts).toEqual([]);

    // Callers without their own way into pairing are told.
    expect(await activateMachine(ORION.id)).toBe(false);
    expect(host.toasts.at(-1)?.title).toBe("Couldn't check that this device is paired with orion.");
  });

  it("asks again, and sends a machine the relay says is not linked into pairing", async () => {
    const client = fakeClient();
    client.linkedMachines.mockResolvedValue({ supported: true, machines: [MACHINE] });
    setConnectClient(client as never);
    unknownLinks();

    expect(await pickMachine(ORION.id, { quiet: true })).toBe("unpaired");
    expect(getRemoteState().active).toBeNull();
    expect(host.restarts).toBe(0);
    // The fresh answer is kept, so the row now says so too.
    expect(machineLink(getRemoteState(), ORION.id)).toBe("unlinked");
  });

  it("leaves it to an old relay that cannot filter, as before", async () => {
    const client = fakeClient();
    client.linkedMachines.mockResolvedValue({ supported: false, machines: [MACHINE, ORION] });
    client.me.mockResolvedValue({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [
        { id: "phone" },
        { id: "d-orion", kind: "daemon", machine_id: ORION.id, noise_static_public_key: keyB64(1) },
      ] as never,
    });
    setConnectClient(client as never);
    unknownLinks();

    expect(await pickMachine(ORION.id)).toBe("connected");
    expect(getRemoteState().activeMachineId).toBe(ORION.id);
    expect(host.restarts).toBe(1);
  });
});

describe("the code check", () => {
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

  it("is not saved by a pick whose link check was in flight when the claim began", async () => {
    const client = fakeClient();
    let answer: (linked: { supported: boolean; machines: MachineSummary[] }) => void = () => {};
    client.linkedMachines = vi.fn(
      () =>
        new Promise<{ supported: boolean; machines: MachineSummary[] }>((resolve) => {
          answer = resolve;
        }),
    );
    setConnectClient(client as never);

    const picking = pickMachine(MACHINE.id, { quiet: true });
    await vi.advanceTimersByTimeAsync(0);
    await pairByCode("ABCD-EFGH");
    answer({ supported: true, machines: [MACHINE] });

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
              devices: [{ id: "phone" }],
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
    expect(navigate.mock.calls).toEqual([[{ kind: "inbox" }]]);
    expect(host.toasts.at(-1)?.title).toContain("Paired with atlas");
  });
});

describe("a claim whose code was never compared", () => {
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

  it("blocks its computer after Not now: a published daemon key, then a pick, reopens the check", async () => {
    const client = fakeClient();
    setConnectClient(client as never);
    // A QR carries the daemon key the host published.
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
    expect(getRemoteState().unverified[MACHINE.id]?.setAside).toBe(false);
  });

  it("blocks its computer after Not now from every caller, for a typed code too", async () => {
    setConnectClient(fakeClient() as never);
    await pairByCode("ABCD-EFGH");
    relayListsTheLink();
    setAsideCodeCheck();

    expect(await activateMachine(MACHINE.id)).toBe(false);
    expect(await pickMachine(MACHINE.id)).toBe("codeCheck");
    expect(getRemoteState().active).toBeNull();
    expect(host.restarts).toBe(0);
  });

  it("is kept by Not now, and Add a computer stops offering it", async () => {
    setConnectClient(fakeClient() as never);
    await pairByCode("ABCD-EFGH");
    expect(getRemoteState().unverified[MACHINE.id]).toMatchObject({
      sas: PHONE_SAS,
      deviceId: "phone",
      setAside: false,
    });

    setAsideCodeCheck();

    expect(getRemoteState().unverified[MACHINE.id]).toMatchObject({ setAside: true });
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

  it("is recorded when the claim lands, so a pick waiting on the relay cannot slip past it", async () => {
    const client = fakeClient();
    let land: () => void = () => {};
    client.claimPairingCode = vi.fn(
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
    setConnectClient(client as never);
    relayListsTheLink();

    const claiming = pairByCode("ABCD-EFGH");
    const picking = pickMachine(MACHINE.id, { quiet: true });
    await vi.advanceTimersByTimeAsync(0);
    land();

    expect(await picking).toBe("codeCheck");
    await claiming;
    expect(getRemoteState().active).toBeNull();
    expect(getRemoteState().busy).toBeNull();
  });

  it("saves nothing when a claim stays on its way too long: it may be with that computer", async () => {
    const client = fakeClient();
    let land: () => void = () => {};
    client.claimPairingCode = vi.fn(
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
    setConnectClient(client as never);
    relayListsTheLink();

    const claiming = pairByCode("ABCD-EFGH");
    const picking = pickMachine(MACHINE.id, { quiet: true });
    await vi.advanceTimersByTimeAsync(15_000);

    expect(await picking).toBe("unconfirmed");
    expect(getRemoteState().active).toBeNull();
    land();
    await claiming;
  });

  it("is recorded before a QR claim is sent: an answer lost on the way keeps it, a refusal does not", async () => {
    const lost = fakeClient();
    lost.claimPairing = vi.fn(async () => {
      throw new TypeError("network");
    });
    setConnectClient(lost as never);
    await pairMachine(qrLink());
    expect(getRemoteState().unverified[MACHINE.id]).toMatchObject({ sas: null });
    relayListsTheLink();
    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("pairAgain");

    clearUnverifiedClaims();
    const refused = fakeClient();
    refused.claimPairing = vi.fn(async () => {
      throw Object.assign(new Error("gone"), { code: "pairing_used", hint: null, status: 410 });
    });
    setConnectClient(refused as never);
    await pairMachine(qrLink());
    expect(getRemoteState().unverified[MACHINE.id]).toBeUndefined();
  });

  it("ends when the code is compared: They match, then the computer can be picked", async () => {
    const client = fakeClient();
    client.me = vi.fn(async () => ({
      user: { id: "user-1", email: null, display_name: "Dev", avatar_url: null },
      devices: [
        { id: "phone" },
        {
          id: "daemon-1",
          kind: "daemon",
          machine_id: MACHINE.id,
          noise_static_public_key: keyB64(0xbb),
        },
      ] as never,
    }));
    setConnectClient(client as never);
    await pairByCode("ABCD-EFGH");
    const confirming = confirmPairingSas();
    expect(getRemoteState().unverified[MACHINE.id]).toBeUndefined();
    await waitUntilOnline(confirming);

    forgetMachine();
    relayListsTheLink();
    expect(await pickMachine(MACHINE.id, { quiet: true })).toBe("connected");
  });

  it("stays after a mismatch whose revoke failed: connect still links this device", async () => {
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

    expect(getRemoteState().unverified[MACHINE.id]).toBeDefined();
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
