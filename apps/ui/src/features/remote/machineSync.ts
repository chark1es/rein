/**
 * Which computers this device keeps connected (ADR-115).
 *
 * The desktop keeps its own daemon and every enabled computer on the account;
 * the phone and the web app every enabled computer on the account (and a
 * direct pairing, when there is one). A computer is left out when:
 *
 * - its main host is switched off for the account (ADR-057);
 * - it was removed on this device (`removedMachines.ts`);
 * - this device may not open a session to it: rein-connect does not link
 *   them, or neither the account vouches for its key (ADR-097) nor this
 *   device compared its code (`verified.ts`). Those still show in Settings →
 *   Hosts with the way in, as before;
 * - it is the desktop's own daemon, which is already connected directly.
 *
 * Until the account was read (every launch, and one without a network), the
 * computers it last kept stand in for the account's (`savedMachines.ts`).
 *
 * The desktop also keeps each computer it added over SSH (ADR-142), through
 * the forward its shell owns.
 *
 * The phone with nothing in front brings a computer to the front by itself:
 * the one it last used if it is still there, else one that is online. Nobody
 * has to pick "the only computer" any more.
 *
 * The rules are a pure function (`wantedAccountMachines`); `startMachineSync`
 * applies them whenever the account, the switches, the removals or the
 * desktop's own daemon change.
 */

import { createSshClient } from "@/features/ssh/sshClient";
import {
  onSshComputersChange,
  revokeRetiredSshKeys,
  sshComputers,
  startSshComputers,
} from "@/features/ssh/sshComputers";
import { createWslClient } from "@/features/wsl/wslClient";
import {
  connectableWslDistros,
  onWslComputersChange,
  startWslStore,
} from "@/features/wsl/wslStore";
import type { MachineSummary } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import {
  createLocalClient,
  createMachineClient,
  createMockComputerClient,
  readBootConfig,
} from "@/lib/client/config";
import { deviceRefused } from "@/lib/client/connectionStatus";
import { machineEnabled } from "@/lib/host-switch";
import { hasLocalDaemon } from "@/lib/platform/phoneStart";
import {
  type AppState,
  clientFor,
  connectedMachines,
  focusMachine,
  getState,
  keepMachine,
  onMachineReady,
  releaseMachine,
  store,
} from "@/lib/store/appStore";
import { noteKeptAccountMachines } from "@/lib/store/keptMachines";
import {
  LOCAL_MACHINE,
  type MachineKey,
  machineIdOf,
  machineKeyFor,
  sshIdOf,
  sshMachineKey,
  wslDistroOf,
  wslMachineKey,
} from "@/lib/store/machines";
import { readActiveRemote, rememberRemote, remoteDescriptor } from "./active";
import { machineTrusted, type TrustInput, trustWithdrawn } from "./machineReach";
import { remoteDescriptorFor, remoteStore, remoteUsesFixtures } from "./remoteStore";
import { onRemovedMachinesChange, removedMachines } from "./removedMachines";
import { type SavedMachinesOwner, savedMachines, saveMachines } from "./savedMachines";

/** What the rules read. */
export type WantedInput = TrustInput & {
  signedIn: boolean;
  machines: readonly MachineSummary[];
  removed: ReadonlySet<string>;
  /** The machine the desktop's own daemon is, when known. */
  ownMachineId: string | null;
  /**
   * Account machines the desktop already reaches through a computer it added
   * over SSH (that daemon's hello named the same machine): shown once, as
   * the SSH computer (ADR-142).
   */
  overSsh?: ReadonlySet<string>;
  /**
   * Account machines the desktop already reaches directly over WSL loopback
   * (ADR-179): the desktop keeps the fast direct path and skips dialing the
   * same machine a second time through the relay.
   */
  overWsl?: ReadonlySet<string>;
};

/** The account's computers this device keeps connected. */
export function wantedAccountMachines(input: WantedInput): MachineSummary[] {
  if (!input.signedIn) return [];
  return input.machines.filter((machine) => {
    if (!machineEnabled(machine)) return false;
    if (input.removed.has(machine.id)) return false;
    if (input.ownMachineId !== null && machine.id === input.ownMachineId) return false;
    if (input.overSsh?.has(machine.id)) return false;
    if (input.overWsl?.has(machine.id)) return false;
    return machineTrusted(input, machine);
  });
}

/**
 * Whether the computer in front should go: only when the account says so
 * (it left the account, was switched off, removed here, or its trust was
 * withdrawn), never because this device has not read its allowlist yet. A
 * computer the person picked was allowed when they picked it, and one shown
 * from the last launch when that was read.
 */
export function frontMachineGone(input: {
  machineId: string;
  signedIn: boolean;
  machinesRead: boolean;
  machines: readonly MachineSummary[];
  removed: ReadonlySet<string>;
  ownMachineId: string | null;
  localConnected: boolean;
  /** Whether the account's answer takes back the trust in it (`trustWithdrawn`). */
  distrusted?: (machine: MachineSummary) => boolean;
}): boolean {
  if (input.removed.has(input.machineId)) return true;
  // The desktop reached its own daemon through the account: the direct
  // connection already has it.
  if (input.localConnected && input.machineId === input.ownMachineId) return true;
  if (!input.signedIn || !input.machinesRead) return false;
  const machine = input.machines.find((candidate) => candidate.id === input.machineId);
  return !machine || !machineEnabled(machine) || input.distrusted?.(machine) === true;
}

const OWN_MACHINE_KEY = "rein.local.machine";
/** How long the desktop waits for its own daemon to name itself on a first start. */
const OWN_MACHINE_WAIT_MS = 4_000;

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

/** The machine the desktop's own daemon is: from its hello, else the last one seen. */
function ownMachineId(): string | null {
  const state = getState();
  const live =
    state.focus === LOCAL_MACHINE
      ? state.daemonMachineId
      : (state.elsewhere[LOCAL_MACHINE]?.daemonMachineId ?? null);
  if (live) {
    try {
      if (storage()?.getItem(OWN_MACHINE_KEY) !== live) storage()?.setItem(OWN_MACHINE_KEY, live);
    } catch {
      // Asked again at the next hello.
    }
    return live;
  }
  try {
    return storage()?.getItem(OWN_MACHINE_KEY) ?? null;
  } catch {
    return null;
  }
}

/** Whether this device has a way in of its own: the desktop's daemon, a direct pairing, a daemon URL. */
function hasOwnWayIn(): boolean {
  if (hasLocalDaemon()) return true;
  const config = readBootConfig();
  return config.localSecure || config.token !== null;
}

function clientFactory(machine: MachineSummary): () => ReinClient {
  // The dev mock account (`?mock=1&computers=1`) has no relay to dial.
  if (remoteUsesFixtures()) {
    return () =>
      createMockComputerClient({
        host: machine.name,
        machineId: machine.id,
        online: machine.online,
      });
  }
  return () => createMachineClient(machine.id);
}

/** The daemon key each SSH computer's client was made for. */
const sshDaemonKeys = new Map<MachineKey, string>();
/** The loopback wsUrl+token each direct WSL client was made for (ADR-179). */
const wslEndpoints = new Map<MachineKey, string>();

/**
 * The account machines this device also reaches directly over WSL loopback
 * (ADR-179), by the machine id each WSL daemon said hello as.
 */
export function machinesOverWsl(state: AppState = getState()): Map<string, MachineKey> {
  const ids = new Map<string, MachineKey>();
  for (const key of connectedMachines(state)) {
    if (wslDistroOf(key) === null) continue;
    const reported =
      key === state.focus ? state.daemonMachineId : state.elsewhere[key]?.daemonMachineId;
    if (reported && !ids.has(reported)) ids.set(reported, key);
  }
  return ids;
}

function wslMachineIds(): Set<string> {
  return new Set(machinesOverWsl().keys());
}

/**
 * The account machines each connected SSH computer's daemon says it is, from
 * its hello: a computer signed in to the account and added over SSH is
 * listed once, as the SSH computer.
 */
/**
 * The account machines this device also reaches over SSH (ADR-142), by the
 * machine id each SSH computer's daemon said hello as, with that SSH
 * computer's key. Such a machine is shown and connected once, as the SSH one.
 */
export function machinesOverSsh(state: AppState = getState()): Map<string, MachineKey> {
  const ids = new Map<string, MachineKey>();
  for (const key of connectedMachines(state)) {
    if (sshIdOf(key) === null) continue;
    const reported =
      key === state.focus ? state.daemonMachineId : state.elsewhere[key]?.daemonMachineId;
    if (reported && !ids.has(reported)) ids.set(reported, key);
  }
  return ids;
}

/**
 * The account's machines without the ones listed over SSH: `overSsh` is
 * their ids joined by commas, as a store selector can compare them.
 */
export function withoutSshTwins<T extends { id: string }>(machines: T[], overSsh: string): T[] {
  if (overSsh === "") return machines;
  const ids = new Set(overSsh.split(","));
  return machines.filter((machine) => !ids.has(machine.id));
}

function sshMachineIds(): Set<string> {
  return new Set(machinesOverSsh().keys());
}

let waitedForOwn = false;
let ownTimer: ReturnType<typeof setTimeout> | null = null;

/** Applies the rules once. */
export function syncMachines(): void {
  const app = getState();
  const remote = remoteStore.getState();
  const removed = removedMachines();
  const fixtures = remoteUsesFixtures();
  // The demo and the plain dev mock are one daemon with every host: there is
  // nothing else to connect to.
  if (fixtures && !mockComputersOn()) return;
  const local = hasOwnWayIn();

  if (local && app.focus !== LOCAL_MACHINE)
    keepMachine(LOCAL_MACHINE, { name: "" }, createLocalClient);

  // The computers the desktop added over SSH (ADR-142): each one the shell
  // lists is kept, through its forward; one removed here goes.
  const ssh = new Set<MachineKey>();
  for (const computer of sshComputers()) {
    const key = sshMachineKey(computer.id);
    ssh.add(key);
    // Paired again with a daemon that has a new key: a new session.
    const known = sshDaemonKeys.get(key);
    if (known !== undefined && known !== computer.daemon_key) releaseMachine(key);
    sshDaemonKeys.set(key, computer.daemon_key);
    keepMachine(key, { name: computer.label }, () => createSshClient(computer.id));
  }
  for (const key of [...sshDaemonKeys.keys()]) if (!ssh.has(key)) sshDaemonKeys.delete(key);
  for (const key of connectedMachines(getState())) {
    if (sshIdOf(key) !== null && !ssh.has(key)) releaseMachine(key);
  }

  // Installed WSL distributions on Windows (ADR-179): each running non-primary
  // distro gets a direct loopback connection on its own port.
  const wsl = new Set<MachineKey>();
  for (const distro of connectableWslDistros()) {
    const key = wslMachineKey(distro.name);
    wsl.add(key);
    const sig = `${distro.wsUrl}\n${distro.token}`;
    const known = wslEndpoints.get(key);
    if (known !== undefined && known !== sig) releaseMachine(key);
    wslEndpoints.set(key, sig);
    keepMachine(key, { name: distro.name }, () => createWslClient(distro.wsUrl, distro.token));
  }
  for (const key of [...wslEndpoints.keys()]) if (!wsl.has(key)) wslEndpoints.delete(key);
  for (const key of connectedMachines(getState())) {
    if (wslDistroOf(key) !== null && !wsl.has(key)) releaseMachine(key);
  }

  // The desktop's own daemon is on the account too. Until it names itself on
  // a first start, the account's machines wait a moment, so it is never
  // reached twice. Once its hello already answered with `daemonMachineId: null`
  // (it is not signed in to Connect), do not stall account computers for 4 s
  // (ADR-178).
  const own = ownMachineId();
  const localAnswered =
    app.focus === LOCAL_MACHINE
      ? app.connection?.status === "online"
      : app.elsewhere?.[LOCAL_MACHINE]?.connection?.status === "online";
  if (local && own === null && hasLocalDaemon() && !waitedForOwn && !localAnswered) {
    ownTimer ??= setTimeout(() => {
      waitedForOwn = true;
      syncMachines();
    }, OWN_MACHINE_WAIT_MS);
    return;
  }
  if (ownTimer !== null && (own !== null || localAnswered)) {
    clearTimeout(ownTimer);
    ownTimer = null;
  }

  const signedIn = remote.user !== null;
  // A list with no devices beside it names no daemon keys (a refresh of the
  // machines alone, after a start without a network): nothing is decided yet.
  const accountRead =
    remote.lastSyncAt !== null && !(remote.machines.length > 0 && remote.devices?.length === 0);
  const overSsh = sshMachineIds();
  const overWsl = wslMachineIds();
  const trust: TrustInput = {
    deviceId: remote.device?.id ?? null,
    verified: remote.verified,
    link: (machineId) =>
      remote.linkedSupported !== true
        ? "unknown"
        : remote.linkedMachines.some((machine) => machine.id === machineId)
          ? "linked"
          : "unlinked",
    keyOf: (machineId) => remoteDescriptorFor(machineId)?.daemonNoiseKey ?? null,
    fixtures,
  };
  const wanted = wantedAccountMachines({
    ...trust,
    signedIn,
    machines: remote.machines,
    removed,
    ownMachineId: own,
    overSsh,
    overWsl,
  });
  const owner: SavedMachinesOwner | null =
    !fixtures && remote.user && remote.device
      ? { userId: remote.user.id, deviceId: remote.device.id, connectUrl: remote.connectUrl }
      : null;

  // What a tapped alert may still wait for (ADR-221): known only once the
  // account's machines and links were read. The own daemon and SSH/WSL twins
  // are reached another way, so they count as kept.
  noteKeptAccountMachines(
    signedIn && remote.lastSyncAt !== null && remote.linkedSupported !== null
      ? new Set([
          ...wanted.map((machine) => machine.id),
          ...(own === null ? [] : [own]),
          ...overSsh,
          ...overWsl,
        ])
      : null,
  );

  for (const machine of wanted) {
    const key = machineKeyFor(machine.id);
    const descriptor = fixtures ? null : remoteDescriptorFor(machine.id);
    if (descriptor) {
      const known = remoteDescriptor(machine.id);
      // A new daemon key (the computer signed in again) needs a new session.
      if (known && known.daemonNoiseKey !== descriptor.daemonNoiseKey && app.focus !== key) {
        releaseMachine(key);
      }
      rememberRemote(descriptor);
    }
    keepMachine(key, { name: machine.name }, clientFactory(machine));
  }

  const wantedKeys = new Set(wanted.map((machine) => machineKeyFor(machine.id)));
  if (owner && accountRead) {
    saveMachines(
      owner,
      wanted.flatMap((machine) => {
        const descriptor = remoteDescriptorFor(machine.id);
        // One that refused this device is not dialed again before the account is read.
        const key = machineKeyFor(machine.id);
        const now = getState();
        if (deviceRefused((key === now.focus ? now : now.elsewhere[key])?.connection)) return [];
        return descriptor ? [{ descriptor, accountTrusted: machine.account_trusted === true }] : [];
      }),
    );
  } else if (owner) {
    for (const { descriptor } of savedMachines(owner, { removed, verified: remote.verified })) {
      const { machineId } = descriptor;
      const key = machineKeyFor(machineId);
      if (wantedKeys.has(key) || machineId === own) continue;
      if (overSsh.has(machineId) || overWsl.has(machineId)) continue;
      wantedKeys.add(key);
      if (remoteDescriptor(machineId) === null) rememberRemote(descriptor);
      keepMachine(key, { name: descriptor.machineName }, () => createMachineClient(machineId));
    }
  }
  for (const key of connectedMachines(getState())) {
    const machineId = machineIdOf(key);
    if (machineId === null || wantedKeys.has(key)) continue;
    if (key === getState().focus) {
      // The computer in front is also connected over SSH (ADR-142): that
      // connection, which already said hello, comes to the front, and the
      // account's goes, so the computer is never connected twice.
      const twin = machinesOverSsh().get(machineId) ?? machinesOverWsl().get(machineId);
      if (twin !== undefined && focusMachine(twin)) {
        releaseMachine(key);
        continue;
      }
      const gone = frontMachineGone({
        machineId,
        signedIn,
        machinesRead: accountRead,
        machines: remote.machines,
        removed,
        ownMachineId: own,
        localConnected: connectedMachines(getState()).includes(LOCAL_MACHINE),
        // A code check on its way is what makes the trust.
        distrusted: (machine) =>
          remote.sasConfirm?.active.machineId !== machine.id && trustWithdrawn(trust, machine),
      });
      if (gone) releaseMachine(key);
      continue;
    }
    releaseMachine(key);
  }

  // Nothing in front (a phone that never picked one): the computer used last,
  // else one that answers, else the first.
  const now = getState();
  if (now.focus === null) {
    const keys = connectedMachines(now);
    const last = readActiveRemote()?.machineId;
    const pick =
      keys.find((key) => last !== undefined && machineIdOf(key) === last) ??
      keys.find((key) => now.elsewhere[key]?.connection.status === "online") ??
      keys[0];
    if (pick) focusMachine(pick);
  }
}

/** The dev mock account connects its computers only with `?computers=1`. */
function mockComputersOn(): boolean {
  if (typeof window === "undefined") return false;
  return new URLSearchParams(window.location.search).get("computers") === "1";
}

let started = false;
let scheduled = false;

function schedule(): void {
  if (scheduled) return;
  scheduled = true;
  queueMicrotask(() => {
    scheduled = false;
    syncMachines();
  });
}

/**
 * Follows the account, the switches, the removals and the desktop's own
 * daemon, and keeps the connected computers to the rules. Starts once.
 */
export function startMachineSync(): void {
  if (started) return;
  started = true;
  let lastRemote = remoteStore.getState();
  remoteStore.subscribe(() => {
    const next = remoteStore.getState();
    if (
      next.user === lastRemote.user &&
      next.machines === lastRemote.machines &&
      next.devices === lastRemote.devices &&
      next.verified === lastRemote.verified &&
      next.linkedMachines === lastRemote.linkedMachines &&
      next.device === lastRemote.device
    ) {
      return;
    }
    lastRemote = next;
    schedule();
  });
  // The desktop's own daemon naming itself, or a computer coming or going.
  // Checked by identity first: a streamed token changes neither.
  let lastFocus: MachineKey | null = null;
  let lastElsewhere: object | null = null;
  let lastOwn: string | null = null;
  let lastLocalAnswered = false;
  let lastKeys = "";
  let lastOverSsh = "";
  let lastOverWsl = "";
  store.subscribe(() => {
    const state = getState();
    const own =
      state.focus === LOCAL_MACHINE
        ? state.daemonMachineId
        : (state.elsewhere[LOCAL_MACHINE]?.daemonMachineId ?? null);
    const localAnswered =
      state.focus === LOCAL_MACHINE
        ? state.connection?.status === "online"
        : state.elsewhere?.[LOCAL_MACHINE]?.connection?.status === "online";
    if (
      state.focus === lastFocus &&
      state.elsewhere === lastElsewhere &&
      own === lastOwn &&
      localAnswered === lastLocalAnswered
    ) {
      return;
    }
    const keys = Object.keys(state.elsewhere).join(",");
    // An SSH or WSL computer's hello naming its account machine (ADR-142, ADR-179).
    const overSsh = [...sshMachineIds()].sort().join(",");
    const overWsl = [...wslMachineIds()].sort().join(",");
    const changed =
      state.focus !== lastFocus ||
      own !== lastOwn ||
      localAnswered !== lastLocalAnswered ||
      keys !== lastKeys ||
      overSsh !== lastOverSsh ||
      overWsl !== lastOverWsl;
    lastFocus = state.focus;
    lastElsewhere = state.elsewhere;
    lastOwn = own;
    lastLocalAnswered = localAnswered;
    lastKeys = keys;
    lastOverSsh = overSsh;
    lastOverWsl = overWsl;
    // Only a background computer's threads moved: nothing to decide.
    if (changed) schedule();
  });
  onRemovedMachinesChange(schedule);
  onSshComputersChange(schedule);
  onWslComputersChange(schedule);
  // A key Pair again replaced is revoked over the session of the key that
  // replaced it, on the first connect where that works (ADR-142).
  onMachineReady((key) => {
    const id = sshIdOf(key);
    const client = id === null ? null : clientFor(key);
    if (id !== null && client) void revokeRetiredSshKeys(id, client).catch(() => undefined);
  });
  startSshComputers();
  startWslStore();
  schedule();
}

/** Test hook. */
export function resetMachineSyncForTests(): void {
  waitedForOwn = false;
  if (ownTimer !== null) clearTimeout(ownTimer);
  ownTimer = null;
}
