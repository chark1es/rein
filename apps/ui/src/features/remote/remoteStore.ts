/**
 * Remote access state: the connect account, machines, devices and pairings.
 *
 * Transport selection is a Rust concern; this module decides *which* machine
 * and *which* account a person chose, persists the non-secret descriptor and
 * rebuilds the protocol client when that choice changes.
 */

import { useSyncExternalStore } from "react";
import {
  DEMO_CONNECT_URL,
  enterDemoMode,
  exitDemoMode,
  isDemoConnectUrl,
  isDemoMode,
  takeDemoReturnUrl,
} from "@/features/demo/demoMode";
import {
  deregisterDeviceAlertsOnSignOut,
  forgetDeviceAlertsOfDeletedAccount,
} from "@/features/notifications/pushRegistration";
import type {
  ConnectDevice,
  ConnectDeviceKind,
  ConnectMeResponse,
  ConnectUser,
  DeviceApproval,
  DeviceRegistration,
  MachineSummary,
  PairingInfo,
  PairScope,
  ProviderInfo,
} from "@/gen";
import { CREDENTIALS_CHANGED_EVENT, NETWORK_CHANGED_EVENT } from "@/lib/client/client";
import { createMachineClient, MOCK_ALLOWED, readBootConfig } from "@/lib/client/config";
import {
  onRelayMachineRenamed,
  onRelayPresence,
  type RelayPresence,
} from "@/lib/client/relayPresence";
import {
  forgetMachineSessions,
  machineSessionKeys,
  rotateDeviceIdentity,
} from "@/lib/client/secure";
import {
  hostEnabled,
  machineEnabled,
  machineSwitches,
  mainHost,
  publishHostListStale,
  publishHostSwitches,
  withHostEnabled,
} from "@/lib/host-switch";
import { i18n } from "@/lib/i18n";
import { APP_REDIRECT } from "@/lib/legacy";
import { haptic } from "@/lib/platform/haptic";
import {
  hostedKeepsOwnRelay,
  hostedRelayUrl,
  isHostedWeb,
  otherRelayApp,
} from "@/lib/platform/hosted";
import { noteHandOff } from "@/lib/platform/otaSafeApply";
import {
  type ConnectPairingPayload,
  connectPairingExpired,
  parseConnectPairing,
  parsePairingUrl,
} from "@/lib/platform/pairingUrl";
import { takeOidcCallback } from "@/lib/platform/pending";
import { letGoOfSecret, onSecretNotSaved, onSecretSaved } from "@/lib/platform/secrets";
import {
  readSessionState,
  removeSessionState,
  writeSessionState,
} from "@/lib/platform/sessionState";
import { reloadPage } from "@/lib/platform/staleChunks";
import { listenOnShell } from "@/lib/platform/tauri";
import { AUTH_CALLBACK_ROUTE, isAuthCallbackPath, safeReturnTo, withBase } from "@/lib/router";
import { clearSearchHistory } from "@/lib/searchHistory";
import { forgetSpareBytes } from "@/lib/spareBytes";
import {
  bringMachineToFront,
  clientFor,
  getState as getAppState,
  keepMachine,
  navigate,
  noteMachineRenamed,
  onConnectionReady,
  pushToast,
  releaseMachine,
  restartConnection,
} from "@/lib/store/appStore";
import {
  type AskedAccount,
  askedAccount,
  forgetRemovedMachines,
  forgetSavedTarget,
  forgetSavedThreads,
  isLeftOver,
  joinStoredAccount,
  leaveSavedThreads,
  setAccountArrival,
  signedOutElsewhere,
} from "@/lib/store/cache/instance";
import { onComputerNamed } from "@/lib/store/computerNamed";
import { setAccountKeys } from "@/lib/store/keptComputers";
import { LOCAL_MACHINE, machineIdOf as machineIdOfKey, machineKeyFor } from "@/lib/store/machines";
import { runAccountTeardowns } from "./accountTeardown";
import {
  type ActiveRemote,
  clearActiveRemote,
  forgetRemoteDescriptor,
  forgetRemoteDescriptors,
  onActiveRemoteChange,
  pathsFor,
  readActiveRemote,
  rememberRemote,
  remoteDescriptor,
  writeActiveRemote,
} from "./active";
import {
  base64UrlToHex,
  CONNECT_ERROR_NO_CODE,
  ConnectClient,
  type ConnectError,
  clearCredentials,
  completeLogin,
  deviceRegistration,
  isDeviceRevoked,
  isRefreshRefused,
  type LinkedMachines,
  listProviders,
  normalizeTokens,
  onDeviceRevoked,
  peekCredentials,
  pollDeviceGrant,
  type RemoteCredentials,
  type RemovalReceipt,
  readCredentialsFresh,
  startDeviceGrant,
  startLogin,
  writeCredentials,
} from "./connect";
import { computerOfRow, devicesOnMachine, removedWith } from "./deviceGroups";
import { browserDeviceName, deviceLabel } from "./deviceName";
import { connectionOf, keyForMachine, ownMachineIdOf } from "./machineStatus";
import { mockOffer, offerFromCreate, type PairingOffer } from "./pairingOffer";
import { DEFAULT_PAIR_SCOPES, orderedScopes } from "./pairingScopes";
import { type RemoteError, RemoteFailure, remoteErrorText, toRemoteError } from "./remoteError";
import {
  addMachineBack,
  clearRemovedMachines,
  removedMachines,
  removeMachineHere,
  rereadRemovedMachines,
} from "./removedMachines";
import { clearSavedMachines, forgetSavedMachine, savedMachineIds } from "./savedMachines";
import { CREDENTIALS_SECRET } from "./secretStore";
import {
  currentConnectClient,
  loadConnectClient,
  resetConnectSession,
  setConnectClient,
} from "./session";
import { clearTicketMachines, ticketMachineIds } from "./sessionTickets";
import {
  noteMachineSwitch,
  noteMachines,
  noteReadSettled,
  onMachineRefused,
  resetSwitchGate,
} from "./switchGate";
import {
  addVerified,
  clearVerified,
  forgetVerifiedMachine,
  isVerified,
  onVerifiedChange,
  seedVerified,
  type VerifiedMachines,
  verifiedMachines,
} from "./verified";

// A request that learns this device was revoked from elsewhere ends up here,
// whichever call made it. Only the current client counts: a request still in
// flight from a client that was already signed out has nothing left to end.
onDeviceRevoked((client) => {
  if (mockFixtures || client !== currentConnectClient()) return;
  void forgetRevokedDevice()
    .catch(() => undefined)
    .then(() => {
      // A mismatched pairing code revokes this device on purpose and explains
      // it in its own words; any other error gives way to this one.
      if (getRemoteState().error?.kind !== "codesDiffer") {
        patch({ error: { kind: "deviceRemoved" } });
      }
    });
});

export type RemotePhase = "loading" | "signed_out" | "signing_in" | "signed_in" | "error";

export type DeviceCodeLogin = {
  grantId: string;
  userCode: string;
  verificationUri: string;
  verificationUriComplete: string | null;
  expiresAt: number;
};

export type { PairingOffer } from "./pairingOffer";

/**
 * What the store is doing right now. The UI turns the kind into words in the
 * reader's language (`settings:connect.busy.*`).
 */
export type RemoteBusy =
  | {
      kind:
        | "openingSignIn"
        | "completingSignIn"
        | "requestingCode"
        | "waitingForApproval"
        | "claimingPairing"
        | "generatingCode";
    }
  | { kind: "connecting"; machineId: string; machineName: string };

export type RemoteState = {
  phase: RemotePhase;
  connectUrl: string;
  user: ConnectUser | null;
  device: ConnectDevice | null;
  devices: ConnectDevice[];
  /** Devices of the account waiting for approval, this one included (ADR-121). */
  waiting: DeviceApproval[];
  /** The account asks for new devices to be approved (ADR-121). */
  requireDeviceApproval: boolean;
  /** The account's "Sync skills and MCP servers" switch (ADR-135). */
  librarySync: boolean;
  /**
   * Whether the relay has that switch: it says so in `/v1/me`. `null` until
   * it was asked; a relay from before the switch always syncs and cannot
   * store a change, so the switch is offered only when this is true.
   */
  librarySyncSupported: boolean | null;
  machines: MachineSummary[];
  /** The machines this device is linked to (or runs), for presence rows. */
  linkedMachines: MachineSummary[];
  /**
   * Whether the relay honoured `?linked=true`.
   *
   * Tri-state: `null` until a successful linked answer arrives, `false` only
   * when a successful answer lacks the marker. An older relay answers with
   * every machine on the account and no marker; `linkedMachines` is then empty
   * so nothing pretends to be a link. A failed fetch leaves this untouched, so
   * a first failure stays `null` rather than accusing the relay.
   */
  linkedSupported: boolean | null;
  pairings: PairingInfo[];
  activeMachineId: string | null;
  active: ActiveRemote | null;
  login: DeviceCodeLogin | null;
  pairing: PairingOffer | null;
  /** A typed-code pairing awaiting the person's check of the code on the host. */
  sasConfirm: SasConfirm | null;
  /**
   * The code checks this page load showed and nobody finished, by computer:
   * what reopening one needs after Back or "Not now" (`returnToCodeCheck`).
   * Only a resume aid: what blocks a computer is its absence from `verified`.
   */
  codeChecks: Readonly<Record<string, CodeCheckRecord>>;
  /**
   * The computers whose code this device compared (`verified.ts`), or null
   * while that allowlist was never begun on this device. A pick saves or
   * dials only a computer in it.
   */
  verified: VerifiedMachines | null;
  /**
   * A rein-connect pairing link opened while signed out. It is kept so the
   * claim can go on once the person signs in (Add a computer offers it).
   */
  resumePairing: string | null;
  busy: RemoteBusy | null;
  /** A kind, worded by the component that shows it (`remoteErrorText`). */
  error: RemoteError | null;
  lastSyncAt: number | null;
  /**
   * Whether the last machine read reached rein-connect: `false` when it got
   * no answer (network or a 5xx), `null` before the first read. The
   * connection banner uses it to tell "can't reach rein-connect" from
   * "can't reach the computer" (ADR-092).
   */
  relayReachable: boolean | null;
};

/**
 * How far this device's clock may have been ahead of rein-connect's: words carry the
 * time of the one, and the row in the account that of the other.
 */
const CLOCK_AHEAD_MS = 60 * 60_000;

/**
 * This device's row in the account of now; undefined without one. As the app starts,
 * threads can open before the account is read: the saved session says already whose it
 * will be.
 */
function rowNow(): ConnectDevice | null | undefined {
  const { phase, device } = getRemoteState();
  return phase === "signed_in"
    ? device
    : phase === "loading"
      ? peekCredentials()?.device
      : undefined;
}

/** See `hereSince`: this device's row in the account dates from its sign-in. */
setAccountArrival(
  () => {
    const row = rowNow();
    if (row !== undefined) {
      const came = Date.parse(row?.created_at ?? "");
      return Number.isNaN(came) ? null : came + CLOCK_AHEAD_MS;
    }
    // Computers were checked for an account that is gone, whoever's it was: also when a
    // sign-in is on its way or failed, and when a revoked device emptied the record.
    return getRemoteState().verified !== null ? Date.now() : null;
  },
  () => rowNow()?.id ?? null,
);

/**
 * What the phone shows after claiming a pairing and before it trusts the
 * daemon key connect handed over. The string is derived in Rust (wasm) from
 * this device's key and that daemon key; the host shows its own derivation.
 */
export type SasConfirm = {
  sas: string;
  machineName: string;
  active: ActiveRemote;
  /** Which claim produced the key: a scanned QR or a typed code. */
  method: "qr" | "code";
  /**
   * The person confirmed the code and this device is pinned, but the host has
   * not admitted it yet. The page stays here until the transport comes online.
   */
  waiting: boolean;
  /**
   * Which code check this is: the attempt of the claim (or reopening) that
   * made it. Every claim takes a new attempt the moment it starts, before it
   * awaits anything (`beginAttempt`), so a check is superseded as soon as a
   * newer claim begins, not when that claim finishes. Its wait for the host
   * and the steps after the approval end without a word once it is.
   */
  attempt: number;
};

/** A code check that was shown, kept so it can be opened again. */
export type CodeCheckRecord = {
  active: ActiveRemote;
  method: "qr" | "code";
  sas: string;
  /** The device that claimed; the code is only valid for its key. */
  deviceId: string | null;
  /** "Not now": Add a computer stops offering it. */
  setAside: boolean;
};

/** The newest attempt; the check whose attempt this is may still act. */
let codeCheckAttempts = 0;

/**
 * Starts an attempt. Called synchronously at the start of every claim (QR,
 * code, link) and of every reopened check, before any await, so an older
 * check stops counting from that moment.
 */
function beginAttempt(): number {
  codeCheckAttempts += 1;
  return codeCheckAttempts;
}

/** Whether `attempt` is still the newest one. */
function isLatestAttempt(attempt: number): boolean {
  return codeCheckAttempts === attempt;
}

/** A new code check, not yet confirmed, belonging to `attempt`. */
function newCodeCheck(check: Omit<SasConfirm, "waiting" | "attempt">, attempt: number): SasConfirm {
  return { ...check, waiting: false, attempt };
}

const PENDING_LOGIN_KEY = "rein.remote.pending-login";
/** The hosted web app (ADR-098) signs in to the relay that served it. */
export const DEFAULT_CONNECT_URL = hostedRelayUrl() ?? "https://rein.spwnd.dev";

/** Which app shell is hosting this page; mobile has no local daemon. */
export function shellKind(): "desktop" | "mobile" | "web" {
  if (typeof window === "undefined") return "web";
  const tauri = (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  if (!tauri) return "web";
  return /Android|iPhone|iPad|iPod/i.test(window.navigator.userAgent) ? "mobile" : "desktop";
}

function tauriInvoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  const internals = (
    window as unknown as {
      __TAURI_INTERNALS__?: {
        invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
      };
    }
  ).__TAURI_INTERNALS__;
  if (!internals) throw new RemoteFailure({ kind: "noSignInWindow" });
  return internals.invoke<T>(command, args);
}

/** The relay URL from before a demo that just ended, read once per start. */
const demoReturnUrl = takeDemoReturnUrl();

function initialConnectUrl(): string {
  if (isDemoMode()) return DEMO_CONNECT_URL;
  // The hosted app signs in only to the relay that served it (ADR-098).
  const hosted = hostedRelayUrl();
  if (hosted !== null) return hosted;
  const url =
    readBootConfig().connectUrl ??
    demoReturnUrl ??
    readActiveRemote()?.connectUrl ??
    DEFAULT_CONNECT_URL;
  // The demo URL is a switch, never a relay: the sign-in form must not probe
  // it before `initializeRemote` turns a `?connect=` link into the demo.
  return isDemoConnectUrl(url) ? DEFAULT_CONNECT_URL : url;
}

function createInitialState(): RemoteState {
  const active = readActiveRemote();
  return {
    phase: "loading",
    connectUrl: initialConnectUrl(),
    user: null,
    device: null,
    devices: [],
    waiting: [],
    requireDeviceApproval: false,
    librarySync: true,
    librarySyncSupported: null,
    machines: [],
    linkedMachines: [],
    linkedSupported: null,
    pairings: [],
    activeMachineId: active?.machineId ?? null,
    active,
    login: null,
    pairing: null,
    sasConfirm: null,
    codeChecks: {},
    verified: verifiedMachines(),
    resumePairing: null,
    busy: null,
    error: null,
    lastSyncAt: null,
    relayReachable: null,
  };
}

type Store = {
  getState: () => RemoteState;
  setState: (next: RemoteState) => void;
  subscribe: (listener: () => void) => () => void;
};

function createStore(initial: RemoteState): Store {
  let state = initial;
  const listeners = new Set<() => void>();
  return {
    getState: () => state,
    setState: (next) => {
      state = next;
      for (const listener of listeners) listener();
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

export const remoteStore = createStore(createInitialState());

// The machine in use has one record (`active.ts`). This store was made from
// it when the app loaded, which is before the platform layer boots, and boot
// may still change it (a cold-start direct link puts its pairing in place of
// the machine). Every write after that, from boot or a hand-off, lands here
// too, so no screen keeps a machine the transport no longer dials.
onActiveRemoteChange((active) => {
  const state = remoteStore.getState();
  const activeMachineId = active?.machineId ?? null;
  if (state.active === active && state.activeMachineId === activeMachineId) return;
  remoteStore.setState({ ...state, active, activeMachineId });
});

// A rotated sign-in the secure storage refused to save, after its retries,
// is gone at the next start, and the app will be signed out then (ADR-100).
// Said where the account is shown, and once as a toast.
onSecretNotSaved((key) => {
  if (key === CREDENTIALS_SECRET) noteSignInNotSaved();
});
onSecretSaved((key) => {
  if (key === CREDENTIALS_SECRET) noteSignInSaved();
});

/** Errors that end or replace the session: a save warning never hides them. */
const SESSION_ENDING_ERRORS = new Set<RemoteError["kind"]>([
  "sessionEnded",
  "deviceRemoved",
  "revokedDuringSignIn",
]);

/** A later save of the sign-in landed: its warning goes (ADR-100). */
export function noteSignInSaved(): void {
  if (remoteStore.getState().error?.kind === "signInNotSaved") patch({ error: null });
}

/**
 * What a successful account read leaves in `error`: nothing, except the
 * warning that the sign-in could not be saved, which holds until a save
 * lands, whatever the relay says.
 */
function errorAfterRead(): RemoteError | null {
  const error = remoteStore.getState().error;
  return error?.kind === "signInNotSaved" ? error : null;
}

/** Says that this device's sign-in could not be saved (ADR-100). */
export function noteSignInNotSaved(): void {
  const state = remoteStore.getState();
  if (state.phase !== "signed_in" || state.error?.kind === "signInNotSaved") return;
  if (state.error && SESSION_ENDING_ERRORS.has(state.error.kind)) return;
  patch({ error: { kind: "signInNotSaved" } });
  pushToast({
    variant: "error",
    title: remoteErrorText({ kind: "signInNotSaved" }),
  });
}

// The allowlist has one record too (`verified.ts`); every write lands here.
onVerifiedChange((verified) => {
  const state = remoteStore.getState();
  if (state.verified === verified) return;
  remoteStore.setState({ ...state, verified });
});

// Connect's switches reach the daemon's host list as soon as the machine list
// changes here: this device's own toggle, or a re-read after one made
// elsewhere. The pickers follow before the daemon has caught up (ADR-057).
let publishedMachines: MachineSummary[] | null = null;
remoteStore.subscribe(() => {
  const { machines } = remoteStore.getState();
  if (machines === publishedMachines) return;
  publishedMachines = machines;
  publishHostSwitches(
    Object.fromEntries(machines.map((machine) => [machine.id, machineSwitches(machine)])),
  );
});

export function useRemote<T>(selector: (state: RemoteState) => T): T {
  return useSyncExternalStore(
    remoteStore.subscribe,
    () => selector(remoteStore.getState()),
    () => selector(remoteStore.getState()),
  );
}

export function getRemoteState(): RemoteState {
  return remoteStore.getState();
}

function patch(next: Partial<RemoteState>): void {
  const previous = remoteStore.getState();
  remoteStore.setState({ ...previous, ...next });
  // A poll can recover a missed push too. Use only the rows accepted after
  // applying newer pushes, so a late read cannot undo a wake. A client
  // can have seen repeated refusals while its row still says online.
  if (next.machines && next.lastSyncAt !== undefined) {
    for (const machine of next.machines) {
      if (
        machine.online ||
        previous.machines.find((row) => row.id === machine.id)?.online !== false
      ) {
        notePresence(machine.id, machine.online);
      }
    }
  }
}

function notePresence(machineId: string, online: boolean): void {
  const client = clientFor(machineKeyFor(machineId));
  if (online) client?.wakeForPresence();
  else client?.noteRelayOffline();
}

function describe(error: unknown): RemoteError {
  return toRemoteError(error);
}

/** This device's name on rein-connect (ADR-100, `deviceName.ts`). */
async function thisDeviceName(): Promise<string> {
  return (await deviceLabel()).name;
}

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

let booted = false;
let mockFixtures = false;

const MOCK_MACHINE_ID = "mock-machine-atlas";
/** The relay the mock account says it is on; demo mode names the demo URL. */
function mockConnectUrl(): string {
  return isDemoMode() ? DEMO_CONNECT_URL : DEFAULT_CONNECT_URL;
}

function mockMachine(
  id: string,
  name: string,
  online: boolean,
  hosts: MachineSummary["hosts"],
  addresses: string[],
): MachineSummary {
  return {
    id,
    name,
    online,
    last_seen: new Date(Date.now() - (online ? 1_000 : 3 * 60 * 60_000)).toISOString(),
    daemon_device_id: `mock-daemon-${id}`,
    hosts,
    addresses,
  };
}

function mockMachines(scenario = "default"): MachineSummary[] {
  const all = [
    mockMachine(
      MOCK_MACHINE_ID,
      "atlas",
      true,
      [
        { id: "mock-host-atlas", name: "atlas", kind: "host", distro: null, enabled: true },
        {
          id: "mock-host-wsl",
          name: "Ubuntu-24.04",
          kind: "wsl",
          distro: "Ubuntu-24.04",
          enabled: true,
        },
      ],
      ["192.168.1.24:47800", `relay:${mockConnectUrl()}`],
    ),
    mockMachine(
      "mock-machine-orion",
      "orion",
      true,
      [{ id: "mock-host-orion", name: "orion", kind: "host", distro: null, enabled: true }],
      [`relay:${mockConnectUrl()}`],
    ),
    mockMachine(
      "mock-machine-buildbox",
      "buildbox",
      false,
      [{ id: "mock-host-buildbox", name: "buildbox", kind: "host", distro: null, enabled: true }],
      [],
    ),
  ];
  // A fresh install knows one machine; the others come with use.
  return scenario === "empty"
    ? all.slice(0, 1).map((machine) => ({ ...machine, hosts: machine.hosts.slice(0, 1) }))
    : all;
}

/**
 * Which mock account the dev build shows, for screenshots of the phone's Add a
 * computer screen: `?account=signed-out`, `one` (a single computer) or `three`,
 * none of them in use. Without the parameter, the usual mock account.
 */
function mockAccount(): "signed-out" | "one" | "three" | null {
  if (typeof window === "undefined") return null;
  const value = new URLSearchParams(window.location.search).get("account");
  return value === "signed-out" || value === "one" || value === "three" ? value : null;
}

/**
 * The relay's sign-in providers. The dev mock account answers with one
 * provider and asks no relay; everything else asks the relay.
 */
export function connectProviders(connectUrl: string): Promise<ProviderInfo[]> {
  if (mockFixtures) {
    return Promise.resolve([
      {
        id: "mock",
        display_name: "OrbitID",
        issuer: "https://id.example.com",
        device_grant: true,
        redirect_uris: [],
      },
    ]);
  }
  return listProviders(connectUrl);
}

function mockDevice(id: string, name: string, kind: ConnectDevice["kind"]): ConnectDevice {
  return {
    id,
    kind,
    name,
    machine_id: kind === "daemon" ? MOCK_MACHINE_ID : null,
    proof_public_key: "mock",
    noise_static_public_key: kind === "daemon" ? "mock-noise" : null,
    platform: "linux",
    created_at: new Date().toISOString(),
    last_seen: new Date().toISOString(),
    revoked_at: null,
    scopes: kind === "mobile" ? ["view", "approve"] : [],
  };
}

/**
 * Loads saved credentials and starts the connect session.
 *
 * Safe to call twice (React StrictMode runs effects twice); only the first call
 * performs work.
 */
let namesFollowed = false;

/**
 * A computer renamed from any device (ADR-141), pushed by rein-connect or said
 * by the computer itself over its own connection, renames it in the machine
 * lists at once.
 */
function followComputerNames(): void {
  if (namesFollowed) return;
  namesFollowed = true;
  onRelayMachineRenamed(({ machineId, name }) => {
    applyComputerName(machineId, name);
    noteMachineRenamed(keyForMachine(getAppState(), machineId), name);
  });
  onComputerNamed((key, name) => {
    const machineId = key === LOCAL_MACHINE ? ownMachineIdOf(getAppState()) : machineIdOfKey(key);
    if (machineId) applyComputerName(machineId, name);
  });
}

export function initializeRemote(): void {
  if (booted) return;
  booted = true;
  // Names follow every rename in every mode, the demo and mock ones too.
  followComputerNames();

  const config = readBootConfig();
  if (isDemoMode()) {
    // Demo mode (ADR-069): a signed-in sample account with one computer, all
    // on this device. No credentials are read and no relay is asked.
    mockFixtures = true;
    const ua = typeof navigator === "undefined" ? "" : navigator.userAgent;
    const device: ConnectDevice = {
      ...mockDevice(
        "demo-this-device",
        browserDeviceName(ua, typeof navigator === "undefined" ? 0 : navigator.maxTouchPoints),
        deviceKind(),
      ),
      // Signed in to the account and paired with nothing narrower.
      scopes: [],
      platform: /iPhone|iPad|iPod/.test(ua) ? "ios" : /Android/.test(ua) ? "android" : "web",
    };
    remoteStore.setState({
      ...remoteStore.getState(),
      phase: "signed_in",
      connectUrl: DEMO_CONNECT_URL,
      user: {
        id: "demo-user",
        email: "demo@example.com",
        display_name: "Demo reviewer",
        avatar_url: null,
      },
      device,
      devices: [mockDevice(`mock-daemon-${MOCK_MACHINE_ID}`, "atlas", "daemon"), device],
      machines: mockMachines("empty"),
      linkedMachines: mockMachines("empty"),
      linkedSupported: true,
      librarySyncSupported: true,
      pairings: [],
      activeMachineId: MOCK_MACHINE_ID,
      lastSyncAt: Date.now(),
    });
    noteMachines(remoteStore.getState().machines);
    noteReadSettled();
    return;
  }
  if (MOCK_ALLOWED && config.mock) {
    mockFixtures = true;
    const account = mockAccount();
    if (account === "signed-out") {
      patch({ phase: "signed_out", connectUrl: mockConnectUrl() });
      return;
    }
    const user: ConnectUser = {
      id: "mock-user",
      email: "dev@example.com",
      display_name: "Dev",
      avatar_url: null,
    };
    remoteStore.setState({
      ...remoteStore.getState(),
      phase: "signed_in",
      connectUrl: mockConnectUrl(),
      user,
      device: mockDevice("mock-web", "rein web", "web"),
      devices: [
        // Its computer's current daemon (`daemon_device_id`), as on a real account.
        mockDevice(`mock-daemon-${MOCK_MACHINE_ID}`, "atlas", "daemon"),
        mockDevice("mock-web", "rein web", "web"),
        mockDevice("mock-phone", "iPhone 16 Pro", "mobile"),
      ],
      machines: mockMachines(account === "one" ? "empty" : config.scenario),
      // The three-computer account has one this phone was never paired with,
      // so the Add a computer screen shows how that reads.
      linkedMachines: mockMachines(account === "one" ? "empty" : config.scenario).filter(
        (machine) => account !== "three" || machine.id !== "mock-machine-orion",
      ),
      linkedSupported: true,
      librarySyncSupported: true,
      pairings: [],
      // A phone picking its first computer has none in use yet.
      activeMachineId: account === null ? (readActiveRemote()?.machineId ?? MOCK_MACHINE_ID) : null,
      lastSyncAt: Date.now(),
    });
    noteMachines(remoteStore.getState().machines);
    // Mock mode mirrors a phone that just opened a pairing link, so the
    // confirmation screen (scopes, expiry, claim) is reachable in a browser.
    pendingPairingRaw = `rein://pair?c=${mockConnectUrl()}&m=mock-machine-orion&k=bW9jay1ub2lzZS1rZXktZm9yLWRlbW8tcGFpcmluZyE&p=view,approve&e=${Math.floor(
      (Date.now() + 10 * 60_000) / 1_000,
    )}`;
    return;
  }
  // A `?connect=demo.example.com` link is the demo switch too; never probe it.
  if (isDemoConnectUrl(config.connectUrl)) {
    if (!isHostedWeb()) {
      patch({ phase: "signed_out" });
      enterDemoMode(null);
      return;
    }
    // The hosted app (ADR-098) sends the page to the relay's sandboxed
    // `/demo/` once the relay says it has one, and the account boots below
    // meanwhile: a relay without `/demo/` leaves the person signed in, with
    // a toast. Boot is already marked done, so nothing here may return early.
    enterDemoMode(null);
  } else {
    // A `?connect=` link to another relay, in the hosted app: that relay's own
    // web app is the one that can sign in there (ADR-098). Anything that is
    // not an http(s) relay is ignored. Boot is already marked done, so nothing
    // here may stop the account from loading.
    try {
      const elsewhere = otherRelayApp(config.connectUrl);
      if (elsewhere !== null) sayOtherRelayApp(elsewhere);
    } catch {
      // A link the app can't read changes nothing.
    }
  }

  // The OIDC provider redirects to /auth/callback with a code; finish it before
  // any other boot work so a reload lands back on the thread route.
  void finishRedirectCallback();

  void (async () => {
    try {
      const client = await loadSavedClient();
      if (client !== currentConnectClient()) return;
      if (!client) {
        // No account, no switches to wait for.
        noteReadSettled();
        patch({ phase: "signed_out", connectUrl: initialConnectUrl() });
        return;
      }
      patch({
        phase: "signed_in",
        connectUrl: client.connectUrl,
        user: client.user,
        device: client.device,
        error: null,
      });
      await refresh();
    } catch (error) {
      patch({ phase: "error", error: describe(error) });
    } finally {
      // Whatever happened, a saved machine waits no longer: it is dialed on
      // the switches just read, or on the last ones this device saw.
      noteReadSettled();
      await consumePendingDeepLinks();
    }
  })();
  startMachineSync();
  if (!presenceSubscribed) {
    presenceSubscribed = true;
    onRelayPresence(applyRelayPresence);
    announceSignIns();
  }

  if (typeof window !== "undefined") {
    window.addEventListener("rein-oidc-callback", (event) => {
      const detail = (event as CustomEvent<unknown>).detail;
      if (detail && typeof detail === "object") {
        void finishCallback(new URLSearchParams(detail as Record<string, string>), {
          deepLink: true,
        });
      }
    });
    if (shellKind() === "desktop") {
      listenOnShell<unknown>(DESKTOP_DEEP_LINK, finishDeepLinks).catch(() => undefined);
    }
  }
}

/** Waits between start-up reads of a secret store that did not answer. */
const SAVED_ACCOUNT_RETRY_MS = [1_000, 3_000, 8_000] as const;

/**
 * Share the first credential read and any token refresh with the relay dial.
 * Replacing its client mid-dial can make the first attempt look signed out.
 * Retry a secret store that is still starting (ADR-100). An unreadable
 * session must never be mistaken for a sign-out.
 */
async function loadSavedClient(): Promise<ConnectClient | null> {
  for (let attempt = 0; ; attempt += 1) {
    try {
      return await loadConnectClient();
    } catch (error) {
      const wait = SAVED_ACCOUNT_RETRY_MS[attempt];
      if (wait === undefined) throw error;
      await delay(wait);
    }
  }
}

/** The event the desktop shell emits with the `rein://` URLs the OS opened. */
const DESKTOP_DEEP_LINK = "rein://deep-link";

/** Finishes a sign-in from a desktop deep link (`rein://callback?code=&state=`). */
function finishDeepLinks(urls: unknown): void {
  if (!Array.isArray(urls)) return;
  for (const raw of urls) {
    if (typeof raw !== "string") continue;
    try {
      const target = parsePairingUrl(raw);
      // Every sign-in link goes through: a stale one is ignored there and
      // must not hide the current one after it.
      if (target?.kind === "oidc") {
        void finishCallback(new URLSearchParams(target.detail), { deepLink: true });
      }
    } catch {
      // Not a sign-in link; other desktop links are not handled here.
    }
  }
}

async function finishRedirectCallback(): Promise<void> {
  if (typeof window === "undefined") return;
  if (!isAuthCallbackPath(window.location.pathname)) return;
  const params = new URLSearchParams(window.location.search);
  const finished = await finishCallback(params);
  try {
    if (finished !== null) {
      // Reloading is deliberate, the base root included: the app booted on
      // the callback route and its router already read that path. A fresh
      // load returns to the route the person left (only somewhere inside
      // this build's base, ADR-098), with the new credentials already in the
      // secret store.
      window.location.replace(safeReturnTo(finished));
      return;
    }
    // A failed or foreign callback keeps its error on screen, so it stays on
    // this page, and the router reads the base root it now shows.
    window.history.replaceState({}, "", withBase("/"));
    window.dispatchEvent(new Event("popstate"));
  } catch {
    // A webview that refuses history edits still has a working app.
  }
}

type PendingLogin = {
  provider: string;
  state: string;
  redirectUri: string;
  connectUrl: string;
  /** Where to return after the provider redirects back (path plus query). */
  returnTo: string;
};

function readPendingLogin(): PendingLogin | null {
  const raw = readSessionState(PENDING_LOGIN_KEY);
  if (!raw) return null;
  try {
    return JSON.parse(raw) as PendingLogin;
  } catch {
    return null;
  }
}

function writePendingLogin(pending: PendingLogin): void {
  // OIDC state and the return path are short-lived and non-secret; the code
  // itself never reaches storage, and tokens go to the platform secret store.
  writeSessionState(PENDING_LOGIN_KEY, JSON.stringify(pending));
}

/** Forgets the pending login, or only the one for `state` when given. */
function clearPendingLogin(state?: string): void {
  if (state !== undefined && readPendingLogin()?.state !== state) return;
  removeSessionState(PENDING_LOGIN_KEY);
}

/**
 * Replays a cold-start sign-in link that arrived before React mounted. A
 * pairing link is not replayed: it waits on Add a computer for the person's
 * yes (ADR-230).
 */
async function consumePendingDeepLinks(): Promise<void> {
  const oidc = takeOidcCallback();
  if (oidc) await finishCallback(new URLSearchParams(oidc), { deepLink: true });
}

/**
 * Connect machines whose resume tickets were issued to the current key, also
 * before the account was read: the ones this device keeps a ticket for, the
 * ones dialed from the last launch's record, and the ones removed here since.
 */
function knownMachineIds(): string[] {
  const state = remoteStore.getState();
  const ids = new Set([...state.machines, ...state.linkedMachines].map((machine) => machine.id));
  for (const id of [...ticketMachineIds(), ...savedMachineIds(), ...removedMachines()]) {
    ids.add(id);
  }
  const active = readActiveRemote();
  if (active) ids.add(active.machineId);
  return [...ids];
}

/**
 * Replaces this device's key after connect revoked it, and says whether a new
 * key was made.
 *
 * "Made" means this session holds it: the secret store keeps it in memory even
 * when the keychain write fails, so a sign-in right away uses it. If it never
 * reached the keychain, the next launch's sign-in start is refused for the old
 * key and replaces it again, unseen. A failure here (no key at all) is not
 * fatal for the same reason; callers only use the answer to avoid claiming a
 * new key that does not exist.
 */
async function replaceDeviceKey(machineIds = knownMachineIds()): Promise<boolean> {
  return rotateDeviceIdentity(machineIds).then(
    () => true,
    () => false,
  );
}

/**
 * The message for a revocation that landed mid sign-in. It promises a new key
 * only when one was stored; otherwise the plain "sign in again" holds, since
 * the next start replaces the key.
 */
function revokedDuringSignIn(replaced: boolean): RemoteError {
  return replaced ? { kind: "revokedDuringSignIn" } : { kind: "deviceRemoved" };
}

let forgetting: Promise<void> | null = null;

/**
 * Signs out and replaces the key once connect revoked this device.
 *
 * Several paths can notice the same revocation at once (the person's own
 * action and a request failing next to it), so they share one run.
 */
function forgetRevokedDevice(): Promise<void> {
  forgetting ??= (async () => {
    // Another tab signed out before: the key and the codes compared with it are
    // the next account's by now. If the key is refused, its own sign-in says so.
    if (signedOutElsewhere()) {
      await signOut();
      return;
    }
    // Read before sign-out forgets the active machine.
    const machineIds = knownMachineIds();
    // Connect dropped every link this device held with its registration; a
    // new registration compares its codes again.
    clearVerified();
    // Rotate before signing out: once the store says signed out the person
    // can start a sign-in, and that must already use the new key.
    await replaceDeviceKey(machineIds);
    await signOut();
  })().finally(() => {
    forgetting = null;
  });
  return forgetting;
}

/**
 * The `state` of the last callback taken up. Each sign-in has its own state,
 * so a second delivery of the same callback (a replayed or reopened deep link)
 * is dropped instead of spending the flow twice.
 */
let claimedState: string | null = null;

/**
 * Completes a sign-in callback.
 *
 * Returns the path to return to on success (used by the full-page redirect
 * flow); deep-link callers ignore it because their view never navigated away.
 *
 * A `rein://callback` deep link acts only on the sign-in waiting for its
 * state: the OS can hand the app a link from any old browser tab, and that
 * must never cancel, overwrite or replace what the app is doing now.
 */
async function finishCallback(
  params: URLSearchParams,
  { deepLink = false }: { deepLink?: boolean } = {},
): Promise<string | null> {
  const state = params.get("state");
  const pending = readPendingLogin();
  // A callback for another attempt (a stale browser tab, or a deep link with
  // no state) leaves the current attempt alone, as does a second delivery. A
  // browser tab has only its own attempt, so a stateless error there is its.
  if (pending && pending.state !== state && (deepLink || state !== null)) return null;
  if (deepLink && !pending) return null;
  if (state !== null && state === claimedState) return null;
  if (!pending) {
    // Nothing is waiting: an attempt is still starting, or the person is
    // already signed in. A stale tab cannot overwrite either.
    const now = remoteStore.getState();
    if (now.busy?.kind === "openingSignIn" || now.phase === "signed_in") return null;
  }
  const error = params.get("error");
  if (error) {
    if (state !== null) claimedState = state;
    patch({
      phase: "error",
      busy: null,
      error: { kind: "sent", text: params.get("error_description") ?? error },
    });
    clearPendingLogin(state ?? undefined);
    return null;
  }
  const code = params.get("code");
  if (!code || !state || !pending) {
    patch({ phase: "error", busy: null, error: { kind: "callbackState" } });
    return null;
  }
  // Claimed only once the callback is usable, so a truncated delivery never
  // blocks the real one for the same state.
  claimedState = state;
  patch({ phase: "signing_in", busy: { kind: "completingSignIn" } });
  try {
    const result = await completeLogin(
      pending.connectUrl,
      pending.provider,
      state,
      code,
      pending.redirectUri,
    );
    // This sign-in was given up while the code was exchanged.
    if (readPendingLogin()?.state !== state) return null;
    await establish(pending.connectUrl, result.tokens, result.user, result.device);
    clearPendingLogin(state);
    // The redirect loads the page again; the link leaves this one as it is.
    if (deepLink && isLeftOver()) reloadPage();
    return pending.returnTo;
  } catch (failure) {
    // A sign-in that was given up reports nothing and replaces no key.
    if (readPendingLogin()?.state !== state) return null;
    if (isDeviceRevoked(failure)) {
      // Revoked after the sign-in started, so the start could not catch it.
      // The flow is spent; replace the key now so the next attempt works.
      clearPendingLogin(state);
      const replaced = await replaceDeviceKey();
      patch({ phase: "signed_out", error: revokedDuringSignIn(replaced) });
      return null;
    }
    patch({ phase: "error", error: describe(failure) });
    return null;
  } finally {
    // Only this completion's own busy state is cleared; a sign-in given up
    // part way returns the form to signed out rather than leaving it locked.
    const now = remoteStore.getState();
    if (now.busy?.kind === "completingSignIn") {
      patch({
        busy: null,
        ...(now.phase === "signing_in" ? { phase: "signed_out" as const } : {}),
      });
    }
  }
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/**
 * What this device stores is this sign-in's from here on. Another tab may be
 * signed in to another account, or have signed that out since this one was
 * loaded: its account ends here as a sign-out ends it, so that tab leaves alone
 * what is stored from now on.
 */
async function takeStorage({ user, connectUrl }: RemoteCredentials): Promise<void> {
  let stored: RemoteCredentials | null = null;
  try {
    stored = await readCredentialsFresh();
  } catch {
    // A store that cannot say so is about to be written all the same.
  }
  joinStoredAccount();
  rereadRemovedMachines();
  if (stored && (stored.user.id !== user.id || !sameConnectUrl(stored.connectUrl, connectUrl))) {
    forgetAccountHere();
  }
}

async function establish(
  connectUrl: string,
  tokens: {
    access_token: string;
    refresh_token: string;
    expires_in: number | bigint;
    token_type: string;
  },
  user: ConnectUser,
  device: ConnectDevice,
): Promise<void> {
  const credentials: RemoteCredentials = {
    connectUrl,
    user,
    device,
    tokens: normalizeTokens(tokens),
    expires_at: Date.now() + Math.max(0, Number(tokens.expires_in) - 30) * 1_000,
  };
  await takeStorage(credentials);
  await writeCredentials(credentials);
  setConnectClient(new ConnectClient(credentials));
  remoteStore.setState({
    ...remoteStore.getState(),
    phase: "signed_in",
    connectUrl,
    user,
    device,
    login: null,
    error: null,
  });
  await refresh();
}

/**
 * Reloads the account, machine list, devices and pairings from the relay. Resolves whether
 * that worked; signed out there is nothing to reload, which is not a failure.
 */
export async function refresh(): Promise<boolean> {
  if (mockFixtures) return true;
  const client = await loadConnectClient();
  if (!client) {
    noteReadSettled();
    patch({ phase: "signed_out" });
    return true;
  }
  const read = startMachineRead();
  // A switch write that starts or ends while this refresh is out makes its
  // answer about the switch older than what is on screen; checked when the
  // answer is put on screen, not when it arrives.
  const syncSession = librarySyncSessionOf(client);
  const syncRead = syncSession.generation;
  try {
    // Settings alone shows them: nothing else waits for this read.
    const pairingsRead = client.listPairings().catch(() => [] as PairingInfo[]);
    const mePromise = client.me();
    const rest = Promise.all([
      client.machines(),
      // This device's links decide which machines can appear in presence
      // rows; the full list feeds the machine picker. Presence is an extra: a
      // proof or relay failure here must not throw away the account refresh.
      client.linkedMachines().catch(() => null as LinkedMachines | null),
    ]);
    // `/v1/me` may fail first (a revoked device), or say this device waits for
    // approval; either way `rest` is never awaited, and its own refusal must
    // not surface as an unhandled rejection. Awaiting it below still throws.
    rest.catch(() => undefined);
    const me = await mePromise;
    // The session ended while these were in flight (a revocation noticed by
    // one of them, or a sign-out). Writing this answer now would put a
    // signed-out store back to signed in with no credentials behind it.
    if (currentConnectClient() !== client) return false;
    if (read.seq <= lastClaimRead) return againAfterClaim(refresh);
    if (read.seq <= lastRemovalRead) return true;
    const device =
      me.devices.find((candidate) => candidate.id === client.device.id) ?? client.device;
    const waiting = me.waiting ?? [];
    const requireDeviceApproval = me.require_device_approval === true;
    const librarySync = () => librarySyncFromMe(syncSession, me, syncRead);
    if (waiting.some((entry) => entry.device_id === client.device.id)) {
      // This device waits for approval (ADR-121): the relay refuses
      // everything but `/v1/me` until another device lets it in.
      noteReadSettled();
      patch({
        phase: "signed_in",
        user: me.user,
        device,
        devices: withPushedDeviceNames(me.devices, read.namePushes, getRemoteState().machines),
        waiting,
        requireDeviceApproval,
        ...librarySync(),
        lastSyncAt: Date.now(),
        error: null,
      });
      return true;
    }
    const [machines, linked] = await rest;
    if (currentConnectClient() !== client) return false;
    if (read.seq <= lastClaimRead) return againAfterClaim(refresh);
    if (read.seq <= lastRemovalRead) return true;
    const fresh = machineReadIsFresh(read);
    if (fresh) {
      noteMachines(machines);
      forgetGoneMachines(machines, linked, read.account);
      refreshActiveAddresses(machines);
      followTrustedKey(client, machines, me.devices);
    }
    patch({
      phase: "signed_in",
      user: me.user,
      device,
      devices: withPushedDeviceNames(me.devices, read.namePushes, machines),
      waiting,
      requireDeviceApproval,
      ...librarySync(),
      ...(fresh ? machinesPatch(machines, linked, read) : {}),
      activeMachineId: remoteStore.getState().activeMachineId,
      lastSyncAt: Date.now(),
      error: errorAfterRead(),
      ...reachabilityFrom(read, true),
    });
    if (fresh) leaveSwitchedOffMachine();
    // A device that never began its allowlist begins it now (`verified.ts`).
    void ensureVerifiedBegun(client).catch(() => undefined);
    const pairings = await pairingsRead;
    if (currentConnectClient() !== client) return false;
    if (read.seq > lastRemovalRead) patch({ pairings });
    return true;
  } catch (error) {
    // Same as above: a session that already ended has no error to show.
    if (currentConnectClient() !== client) return false;
    if (isRefreshRefused(error)) {
      // rein-connect refused the refresh token for good: this session is
      // over, and only a new sign-in helps. Anything else (no network, a
      // 5xx) keeps it, so a start without a network stays signed in. The phone's
      // alerts are the ended account's, as at a sign-out.
      deregisterDeviceAlertsOnSignOut();
      endLocalSession();
      await clearCredentials();
      patch({ error: { kind: "sessionEnded" } });
      return false;
    }
    patch({ error: describe(error), ...reachabilityFrom(read, relayAnswered(error)) });
    return false;
  }
}

// ---------------------------------------------------------------------------
// Host switches (ADR-057)
// ---------------------------------------------------------------------------

/**
 * How often the machine list is re-read while the page is in view. Presence
 * changes arrive as relay pushes (ADR-092), and the connection banner asks
 * for a fresh read while the link is down, so this is only the fallback.
 */
const MACHINE_SYNC_MS = 60_000;
/** A focus or visibility change re-reads it too, but not more often than this. */
const MACHINE_SYNC_MIN_GAP_MS = 5_000;

/**
 * Switches this device flipped that Connect has not answered yet. A machine
 * list read in the meantime is from before the change, so it is shown with
 * these applied rather than briefly flipping the switch back.
 */
const pendingSwitches = new Map<string, boolean>();

/**
 * Machine reads can overlap (the timer, a focus, a toggle's own refresh), and
 * an older one can answer last. Each read is numbered when it starts and
 * remembers how many switch changes this device had made by then. Its machine
 * list is used only when no newer read has been applied and no switch changed
 * here since it started, so a late answer never puts back an older state.
 */
let machineReadsStarted = 0;
let machineReadApplied = 0;
// A full refresh also carries devices and pairings. Discard the whole answer
// if it predates a confirmed removal, even if its machine list is ignored.
let lastRemovalRead = 0;
// The same for one asked for before a pairing was claimed: it does not know
// that computer is linked, so it is read again instead (ADR-297).
let lastClaimRead = 0;
/** Computers claimed since the start, as the claim answered them. */
const claimedMachines = new Map<string, MachineSummary>();
let switchChanges = 0;

/**
 * Asks again for an answer a claim outdated. Whoever waited for the first one
 * is not kept waiting for this: it is the newer pairing's, and an older code
 * check that ends here must not hang on it.
 */
function againAfterClaim(read: () => Promise<boolean>): boolean {
  void read();
  return true;
}

function noteClaim(machine: MachineSummary): void {
  lastClaimRead = machineReadsStarted;
  claimedMachines.set(machine.id, machine);
}

/**
 * Presence pushes, numbered as they arrive (ADR-092). A machine read that
 * started before a push answers with presence from before it, so the push
 * is laid back over that read's rows instead of being undone by it.
 */
let presencePushes = 0;
const pushedPresence = new Map<string, { seq: number; presence: RelayPresence }>();

/**
 * Names computers said or rein-connect pushed (ADR-141), numbered like
 * presence pushes: a machine read that started before one answers with the
 * old name, so the new one is laid back over that read's rows.
 */
let namePushes = 0;
const pushedNames = new Map<string, { seq: number; name: string }>();

type MachineRead = {
  seq: number;
  switchChanges: number;
  presencePushes: number;
  namePushes: number;
  /** Whose computers it asks for, by what this device keeps for them. */
  account: AskedAccount | null;
};

function startMachineRead(): MachineRead {
  machineReadsStarted += 1;
  const account = askedAccount();
  return { seq: machineReadsStarted, switchChanges, presencePushes, namePushes, account };
}

/**
 * The newest evidence of whether rein-connect answers (ADR-092): the read it
 * came from, or every read started so far for a presence push. A read that
 * started earlier and finishes later never overwrites it, so a slow account
 * refresh can't say "reachable" over a newer read that found it unreachable.
 */
let reachabilityApplied = 0;

function reachabilityFrom(read: MachineRead, reachable: boolean): { relayReachable?: boolean } {
  if (read.seq <= reachabilityApplied) return {};
  reachabilityApplied = read.seq;
  return { relayReachable: reachable };
}

/** A machine row with a presence push applied: online state and both "last seen" fields. */
function withPresence(machine: MachineSummary, presence: RelayPresence): MachineSummary {
  const lastSeen =
    presence.lastSeenAt !== null ? new Date(presence.lastSeenAt).toISOString() : null;
  return {
    ...machine,
    online: presence.online,
    last_seen: lastSeen ?? machine.last_seen,
    // The newer relay's field (ADR-089) is what diagnosis reads first, so a
    // push must move it too or an older read's value would win.
    ...(lastSeen !== null ? { last_seen_at: lastSeen } : {}),
  };
}

/** Rows from a read, with the pushes that arrived after it started laid over them. */
function withPushedPresence(machines: MachineSummary[], since: number): MachineSummary[] {
  if (presencePushes === since) return machines;
  return machines.map((machine) => {
    const pushed = pushedPresence.get(machine.id);
    return pushed && pushed.seq > since ? withPresence(machine, pushed.presence) : machine;
  });
}

/**
 * A push during a read wins. A later read can still return the old name
 * while the daemon sends its copy to rein-connect (ADR-141). Use the
 * connected computer's name until it goes offline, when the relay can take
 * a new name on its behalf. A relay rename push updates that live name too.
 */
function nameForRead(machineId: string, since: number): string | undefined {
  const pushed = pushedNames.get(machineId);
  if (pushed && pushed.seq > since) return pushed.name;
  const app = getAppState();
  const key = keyForMachine(app, machineId);
  if (connectionOf(app, key)?.status !== "online") return undefined;
  const info = app.machines[key];
  return info?.renameable && info.named ? info.name : undefined;
}

function withPushedNames(machines: MachineSummary[], since: number): MachineSummary[] {
  return machines.map((machine) => {
    const name = nameForRead(machine.id, since);
    return name && name !== machine.name ? { ...machine, name } : machine;
  });
}

/** Only the computer's current daemon shares its name under Settings → Devices. */
function withPushedDeviceNames(
  devices: ConnectDevice[],
  since: number,
  machines: readonly MachineSummary[],
): ConnectDevice[] {
  return devices.map((device) => {
    const machineId = computerOfRow(device, machines);
    const name = machineId && nameForRead(machineId, since);
    return name && name !== device.name ? { ...device, name } : device;
  });
}

/**
 * Shows a computer's new name in every list of the account's machines
 * (ADR-141): the hosts menu, Settings → Hosts, its daemon's row under
 * Settings → Devices and the saved machine this device connects to. A read
 * already on its way can't take it back.
 */
export function applyComputerName(machineId: string, name: string): void {
  if (!name) return;
  namePushes += 1;
  pushedNames.set(machineId, { seq: namePushes, name });
  const state = getRemoteState();
  const apply = (machine: MachineSummary): MachineSummary =>
    machine.id === machineId && machine.name !== name ? { ...machine, name } : machine;
  const machines = state.machines.map(apply);
  const linkedMachines = state.linkedMachines.map(apply);
  // Only the computer's current daemon carries its name; an old install's
  // row with the same machine id keeps its own.
  const owners = [...state.machines, ...state.linkedMachines];
  const devices = state.devices.map((device) =>
    computerOfRow(device, owners) === machineId && device.name !== name
      ? { ...device, name }
      : device,
  );
  const changed =
    machines.some((machine, index) => machine !== state.machines[index]) ||
    linkedMachines.some((machine, index) => machine !== state.linkedMachines[index]) ||
    devices.some((device, index) => device !== state.devices[index]);
  const saved = ownActiveRemote();
  if (saved?.machineId === machineId && saved.machineName !== name) {
    writeActiveRemote({ ...saved, machineName: name });
  }
  const active =
    state.active?.machineId === machineId && state.active.machineName !== name
      ? { ...state.active, machineName: name }
      : state.active;
  if (changed || active !== state.active) patch({ machines, linkedMachines, devices, active });
}

function machineReadIsFresh(read: MachineRead): boolean {
  if (
    read.seq <= lastRemovalRead ||
    read.seq < machineReadApplied ||
    read.switchChanges !== switchChanges
  )
    return false;
  machineReadApplied = read.seq;
  return true;
}

/**
 * A computer that left the account takes its saved threads with it
 * (ADR-094). Only a complete answer prunes: without the linked list a
 * machine this device reaches through a link could look removed.
 */
function forgetGoneMachines(
  machines: MachineSummary[],
  linked: LinkedMachines | null,
  asked: AskedAccount | null,
): void {
  if (linked === null || !linked.supported) return;
  forgetRemovedMachines(
    [...machines, ...linked.machines].map((machine) => machine.id),
    asked,
  );
}

/**
 * The machine fields of a fresh read, with this device's pending switches
 * kept and any presence pushed since the read started laid over it.
 */
function machinesPatch(
  machines: MachineSummary[],
  linked: LinkedMachines | null,
  read: MachineRead,
): Partial<RemoteState> {
  return {
    machines: withPendingSwitches(
      withPushedNames(withPushedPresence(machines, read.presencePushes), read.namePushes),
    ),
    // A failed presence request keeps the last known answer rather than
    // claiming the relay dropped its filter.
    ...(linked === null
      ? {}
      : {
          linkedMachines: withPendingSwitches(
            withPushedNames(
              withPushedPresence(linked.machines, read.presencePushes),
              read.namePushes,
            ),
          ),
          linkedSupported: linked.supported,
        }),
  };
}

function withPendingSwitches(machines: MachineSummary[]): MachineSummary[] {
  if (pendingSwitches.size === 0) return machines;
  return machines.map((machine) =>
    machine.hosts.reduce(
      (next, host) =>
        pendingSwitches.has(host.id)
          ? withHostEnabled(next, host.id, pendingSwitches.get(host.id) ?? true)
          : next,
      machine,
    ),
  );
}

function patchHostSwitch(machineId: string, hostId: string, enabled: boolean): void {
  switchChanges += 1;
  const state = getRemoteState();
  const apply = (machine: MachineSummary) =>
    machine.id === machineId ? withHostEnabled(machine, hostId, enabled) : machine;
  patch({ machines: state.machines.map(apply), linkedMachines: state.linkedMachines.map(apply) });
}

/**
 * Leaves the active machine when its main host is switched off, from here or
 * from another device. It only disconnects, which also keeps a saved choice
 * from reconnecting to it on the next start; nothing is forgotten.
 *
 * Only a switch Connect confirmed counts. While this device's own change to
 * the main host is still in flight the session stays, so a refused change
 * that rolls back never cost the connection.
 */
function leaveSwitchedOffMachine(): void {
  const { activeMachineId, machines } = getRemoteState();
  if (activeMachineId === null) return;
  const machine = machines.find((candidate) => candidate.id === activeMachineId);
  if (!machine || machineEnabled(machine)) return;
  const main = mainHost(machine);
  if (main && pendingSwitches.has(main.id)) return;
  leaveMachine(machine.id, machine.name);
}

/** Disconnects from `machineId` because it is switched off, and says so. */
function leaveMachine(machineId: string, name: string): void {
  if (getRemoteState().activeMachineId !== machineId) return;
  if (mockFixtures) {
    patch({ activeMachineId: null });
  } else {
    // Off is not removed: this tab lets go of it, and everything kept of it
    // stays, for when it is switched on again.
    releaseMachine(machineKeyFor(machineId));
    if (readActiveRemote()?.machineId === machineId) clearActiveRemote();
    if (getRemoteState().activeMachineId === machineId) {
      patch({ active: null, activeMachineId: null });
    }
  }
  pushToast({
    variant: "info",
    title: i18n.t("sidebar:hosts.toasts.switchedOff", { name }),
  });
}

// The transport refused to dial the saved machine because it is switched
// off, read from Connect or from the last answer this device saw.
onMachineRefused((machineId) => {
  const { machines, active } = getRemoteState();
  const name =
    machines.find((machine) => machine.id === machineId)?.name ??
    (active?.machineId === machineId ? active.machineName : null) ??
    readActiveRemote()?.machineName ??
    machineId;
  leaveMachine(machineId, name);
});

/**
 * Re-reads the machine list, so a host switched on or off from another device
 * shows up here without a reload. Resolves whether that worked.
 */
export async function refreshMachines(): Promise<boolean> {
  if (mockFixtures) return true;
  const client = await loadConnectClient();
  if (!client) return false;
  const read = startMachineRead();
  try {
    const [machines, linked] = await Promise.all([
      client.machines(),
      client.linkedMachines().catch(() => null as LinkedMachines | null),
    ]);
    if (currentConnectClient() !== client) return false;
    if (read.seq <= lastClaimRead) return againAfterClaim(refreshMachines);
    // A newer read or a switch flipped here since this one started already
    // says more; this answer would only take it back.
    if (!machineReadIsFresh(read)) return true;
    noteMachines(machines);
    forgetGoneMachines(machines, linked, read.account);
    refreshActiveAddresses(machines);
    patch({
      ...machinesPatch(machines, linked, read),
      lastSyncAt: Date.now(),
      ...reachabilityFrom(read, true),
    });
    leaveSwitchedOffMachine();
    return true;
  } catch (error) {
    // A failed background read keeps the last answer; Settings shows errors.
    // It still says whether rein-connect answered at all.
    if (currentConnectClient() === client) {
      patch(reachabilityFrom(read, relayAnswered(error)));
    }
    return false;
  }
}

/**
 * Whether a failed rein-connect request still got an answer: a 4xx is
 * rein-connect refusing (it is up); no status or a 5xx is not reaching it.
 */
function relayAnswered(error: unknown): boolean {
  const status = (error as { status?: number } | null)?.status;
  return status !== undefined && status < 500;
}

/**
 * Applies a presence push from rein-connect to the machine rows at once,
 * instead of waiting for the next machine read (ADR-092). The newer relay
 * also says when it last saw the daemon; that is kept for "offline since".
 */
export function applyRelayPresence(presence: RelayPresence): void {
  const state = getRemoteState();
  const known =
    state.machines.find((machine) => machine.id === presence.machineId) ??
    state.linkedMachines.find((machine) => machine.id === presence.machineId);
  if (!known) return;
  presencePushes += 1;
  pushedPresence.set(presence.machineId, { seq: presencePushes, presence });
  // Newer than every read started so far: none of them may undo it.
  reachabilityApplied = machineReadsStarted;
  const apply = (machine: MachineSummary): MachineSummary =>
    machine.id === presence.machineId ? withPresence(machine, presence) : machine;
  patch({
    machines: state.machines.map(apply),
    linkedMachines: state.linkedMachines.map(apply),
    // A push came over the relay socket, so rein-connect is reachable.
    relayReachable: true,
  });
  if (presence.online || known.online) notePresence(presence.machineId, presence.online);
}

/**
 * Tells the connection client when this device signs in to rein-connect, so
 * a client that stopped for a sign-out dials again without a reload
 * (ADR-092). A DOM event keeps the client free of store imports.
 */
export function announceSignIns(): void {
  if (typeof window === "undefined" || typeof window.dispatchEvent !== "function") return;
  let phase = getRemoteState().phase;
  remoteStore.subscribe(() => {
    const next = getRemoteState().phase;
    if (next === phase) return;
    const was = phase;
    phase = next;
    if (next === "signed_in" && was !== "signed_in") {
      window.dispatchEvent(new Event(CREDENTIALS_CHANGED_EVENT));
    }
  });
}

/**
 * Re-reads presence soon, but not more often than every 5 s: the connection
 * banner asks while the link is down, so "offline" and "can't reach
 * rein-connect" are current rather than a minute old.
 */
export function refreshPresenceSoon(): void {
  if (mockFixtures || getRemoteState().user === null) return;
  const now = Date.now();
  if (now - lastMachineSync < MACHINE_SYNC_MIN_GAP_MS) return;
  lastMachineSync = now;
  readMachinesAgain();
}

/**
 * Reads the machine list again, or the whole account when it was never read:
 * after a start without a network the devices, which name each computer's
 * daemon key, are missing too (ADR-297).
 */
function readMachinesAgain(): void {
  if (getRemoteState().lastSyncAt === null) void refresh();
  else void refreshMachines();
}

/**
 * The record of the machine in use, while it names this tab's. All tabs share it,
 * and writing it makes its machine this tab's: another tab's is that tab's to keep,
 * also when this one uses none, as on this device's own computer.
 */
function ownActiveRemote(): ActiveRemote | null {
  const active = readActiveRemote();
  return active?.machineId === getRemoteState().activeMachineId ? active : null;
}

/**
 * Keeps the addresses of the machine in use current. The transport reads them
 * again on every re-dial (ADR-091), so a daemon that moved to a new address
 * is reached without a reconnect. Only the addresses change here: the rest of
 * the record (key, name, presence) has its own writers.
 */
export function refreshActiveAddresses(machines: readonly MachineSummary[]): void {
  const active = ownActiveRemote();
  if (!active) return;
  const machine = machines.find((candidate) => candidate.id === active.machineId);
  if (!machine) return;
  const next = machine.addresses;
  if (
    next.length === active.addresses.length &&
    next.every((address, index) => address === active.addresses[index])
  ) {
    return;
  }
  writeActiveRemote({ ...active, addresses: [...next] });
}

/**
 * Follows a new daemon key for the computer in use when the account vouches
 * for it (ADR-097). A computer that signed in again (a reinstall, a new key)
 * publishes a new key through rein-connect; with account trust that is the
 * key to use, so the pin moves to it and the connection restarts. A computer
 * reached any other way keeps its pinned key: a change there still needs a
 * new pairing.
 */
function followTrustedKey(
  client: ConnectClient,
  machines: readonly MachineSummary[],
  devices: ConnectDevice[],
): void {
  if (mockFixtures) return;
  const active = ownActiveRemote();
  if (!active || !sameConnectUrl(active.connectUrl, client.connectUrl)) return;
  const machine = machines.find((candidate) => candidate.id === active.machineId);
  if (machine?.account_trusted !== true) return;
  const key = publishedKey(devices, machine);
  if (!key || key === active.daemonNoiseKey) return;
  const next = { ...active, daemonNoiseKey: key };
  addVerified(client.device.id, active.machineId, key);
  writeActiveRemote(next);
  patch({ active: next });
  restartConnection();
}

let machineSyncStarted = false;
let lastMachineSync = 0;
/** Relay presence pushes are applied once, however often the store starts. */
let presenceSubscribed = false;

/** Keeps the machine list current while the page is open and in view. */
function startMachineSync(): void {
  if (machineSyncStarted || typeof window === "undefined") return;
  machineSyncStarted = true;
  const tick = () => {
    if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
    if (getRemoteState().user === null) return;
    const now = Date.now();
    if (now - lastMachineSync < MACHINE_SYNC_MIN_GAP_MS) return;
    lastMachineSync = now;
    readMachinesAgain();
  };
  const timer = setInterval(tick, MACHINE_SYNC_MS);
  // A shell without the page events (a test harness) still gets the timer.
  if (typeof window.addEventListener === "function") {
    window.addEventListener("focus", tick);
    // The network is back: a list that could not be read is read now.
    window.addEventListener("online", tick);
    window.addEventListener(NETWORK_CHANGED_EVENT, tick);
    window.addEventListener("pagehide", () => clearInterval(timer), { once: true });
  }
  if (typeof document !== "undefined") document.addEventListener("visibilitychange", tick);
}

/**
 * Switches one host on or off for the whole account (ADR-057).
 *
 * The switch moves at once and moves back, with a toast, when Connect refuses.
 * Switching off the main host of the machine this device is connected to
 * disconnects from it once Connect has saved the change; the caller asks first.
 */
export async function setHostEnabled(
  machineId: string,
  hostId: string,
  enabled: boolean,
): Promise<boolean> {
  const machine = getRemoteState().machines.find((candidate) => candidate.id === machineId);
  const host = machine?.hosts.find((candidate) => candidate.id === hostId);
  if (!machine || !host) return false;
  const before = hostEnabled(host);
  pendingSwitches.set(hostId, enabled);
  patchHostSwitch(machineId, hostId, enabled);
  if (mockFixtures) {
    pendingSwitches.delete(hostId);
    if (mainHost(machine)?.id === hostId) noteMachineSwitch(machineId, enabled);
    leaveSwitchedOffMachine();
    return true;
  }
  const failed = (error: unknown) => {
    pendingSwitches.delete(hostId);
    patchHostSwitch(machineId, hostId, before);
    pushToast({
      variant: "error",
      title: i18n.t(
        enabled ? "shell:remoteToasts.hostEnableFailed" : "shell:remoteToasts.hostDisableFailed",
        { name: host.name },
      ),
      ...(error === null ? {} : { description: remoteErrorText(describe(error)) }),
    });
    return false;
  };
  const client = await loadConnectClient();
  if (!client) return failed(null);
  try {
    const saved = await client.setHostEnabled(machineId, hostId, enabled);
    pendingSwitches.delete(hostId);
    // Connect's answer is the switch now; a read that started earlier is
    // dropped rather than allowed to undo it.
    patchHostSwitch(machineId, hostId, hostEnabled(saved));
    if (mainHost(machine)?.id === hostId) noteMachineSwitch(machineId, hostEnabled(saved));
    leaveSwitchedOffMachine();
    // The daemon re-reads Connect and pushes its new list; ask now as well,
    // in case this connection missed that push.
    publishHostListStale();
    return true;
  } catch (error) {
    return failed(error);
  }
}

/** Saves the account credentials and keeps the account menu honest. */
async function persistAccount(user: ConnectUser, device: ConnectDevice): Promise<void> {
  const client = await loadConnectClient();
  if (!client) return;
  // Through the client, so a sign-out in the meantime skips the write.
  await client.updateAccount(user, device);
}

// ---------------------------------------------------------------------------
// Sign-in
// ---------------------------------------------------------------------------

function redirectUriForShell(): string {
  // The desktop and phone apps always return through their registered scheme.
  if (shellKind() !== "web") return APP_REDIRECT;
  return `${window.location.origin}${withBase(AUTH_CALLBACK_ROUTE)}`;
}

function deviceKind(): ConnectDeviceKind {
  const shell = shellKind();
  return shell === "web" ? "web" : shell === "mobile" ? "mobile" : "desktop";
}

/**
 * Runs a sign-in start with this device's registration.
 *
 * Connect refuses a revoked key at start. That happens when this device was
 * revoked while it was signed out, or before this build replaced keys on
 * revocation. The answer is the same either way: a new key and one more try,
 * which the person never sees.
 */
async function startWithUsableKey<T>(
  start: (device: DeviceRegistration) => Promise<T>,
): Promise<T> {
  const register = async () => {
    const label = await deviceLabel();
    return deviceRegistration(deviceKind(), label.name, label.platform);
  };
  try {
    return await start(await register());
  } catch (error) {
    if (!isDeviceRevoked(error)) throw error;
    await rotateDeviceIdentity(knownMachineIds());
    return start(await register());
  }
}

/** Counts sign-in starts, so an older one never resets a newer one's form. */
let signInAttempt = 0;

/**
 * Starts an OIDC sign-in.
 *
 * Browsers navigate to the provider and come back through `/auth/callback`.
 * The desktop and phone apps open the system browser instead; the provider
 * redirects to `rein://callback`, which the OS hands back to the app.
 */
export async function signIn(provider: string): Promise<void> {
  const state = remoteStore.getState();
  const shell = shellKind();
  const attempt = ++signInAttempt;
  // The earlier attempt is over: its callback must not complete while this
  // one is starting, and then clear this one's state.
  clearPendingLogin();
  patch({ phase: "signing_in", busy: { kind: "openingSignIn" }, error: null });
  try {
    const redirectUri = redirectUriForShell();
    const start = await startWithUsableKey((device) =>
      startLogin(state.connectUrl, provider, redirectUri, device),
    );
    // The relay changed (or another attempt began) while this one started.
    if (attempt !== signInAttempt) return;
    // Only a web page is opened, never another scheme the relay names.
    if (!/^https?:\/\//i.test(start.authorize_url)) {
      throw new RemoteFailure({ kind: "noSignInWindow" });
    }
    writePendingLogin({
      provider,
      state: start.state,
      redirectUri,
      connectUrl: state.connectUrl,
      returnTo:
        typeof window === "undefined"
          ? "/"
          : `${window.location.pathname}${window.location.search}`,
    });

    if (shell !== "web") {
      // Open the provider in the system browser so this webview keeps the app.
      // The `rein://callback` deep link finishes the sign-in; until it lands
      // the form stays usable, so an abandoned browser tab never locks it.
      try {
        // The return from the browser must not switch interfaces (`otaSafeApply.ts`).
        noteHandOff();
        await tauriInvoke("plugin:opener|open_url", { url: start.authorize_url });
        // Unless the callback already landed or a newer attempt took over.
        const now = remoteStore.getState();
        const opening = now.phase === "signing_in" && now.busy?.kind === "openingSignIn";
        if (attempt === signInAttempt && opening) {
          patch({ phase: "signed_out", busy: null });
        }
        return;
      } catch (error) {
        // Navigating the desktop view away would unload the app that the
        // deep link returns to; report the failure and keep the form.
        if (shell === "desktop") throw error;
        // The phone falls back to an in-webview navigation; the link still lands.
        if (attempt !== signInAttempt) return;
      }
    }

    window.location.assign(start.authorize_url);
  } catch (error) {
    if (attempt === signInAttempt) patch({ phase: "error", busy: null, error: describe(error) });
  }
}

/**
 * Starts a device-authorization grant and polls until approved.
 *
 * This is the headless flow: it also gives the e2e suite a way to sign in
 * without a browser round trip.
 */
export async function signInWithDeviceCode(provider: string): Promise<DeviceCodeLogin | null> {
  const state = remoteStore.getState();
  const attempt = ++signInAttempt;
  // A browser sign-in left open is over; its tab must not sign in later.
  clearPendingLogin();
  patch({ phase: "signing_in", busy: { kind: "requestingCode" }, error: null });
  try {
    const start = await startWithUsableKey((device) =>
      startDeviceGrant(state.connectUrl, provider, device),
    );
    if (attempt !== signInAttempt) return null;
    const login: DeviceCodeLogin = {
      grantId: start.grant_id,
      userCode: start.user_code,
      verificationUri: start.verification_uri,
      verificationUriComplete: start.verification_uri_complete,
      expiresAt: Date.now() + Number(start.expires_in) * 1_000,
    };
    patch({ login, busy: { kind: "waitingForApproval" } });
    void pollLogin(login, Number(start.interval));
    return login;
  } catch (error) {
    if (attempt === signInAttempt) {
      patch({ phase: "error", login: null, busy: null, error: describe(error) });
    }
    return null;
  }
}

const MAX_CONSECUTIVE_POLL_ERRORS = 4;

function isTransientPollError(error: unknown): boolean {
  if (isDeviceRevoked(error)) return false;
  const status = (error as { status?: unknown } | null)?.status;
  if (typeof status === "number") {
    return status === 408 || status === 429 || status >= 500;
  }
  // Network drops, aborts and timeouts carry no HTTP status.
  return true;
}

async function pollLogin(login: DeviceCodeLogin, intervalSecs: number): Promise<void> {
  const baseInterval = Math.max(1, intervalSecs);
  let interval = baseInterval;
  let consecutiveErrors = 0;
  const connectUrl = remoteStore.getState().connectUrl;
  // Cancel, a new code or a sign-out replaces `login`; this grant then stops,
  // so a late approval of a cancelled code cannot sign this device in.
  const current = () => remoteStore.getState().login?.grantId === login.grantId;
  while (Date.now() < login.expiresAt) {
    await delay(interval * 1_000);
    if (!current()) return;
    let result: Awaited<ReturnType<typeof pollDeviceGrant>>;
    try {
      result = await pollDeviceGrant(connectUrl, login.grantId);
      consecutiveErrors = 0;
    } catch (error) {
      if (!current()) return;
      if (isDeviceRevoked(error)) {
        // Revoked while the code waited for approval; see `finishCallback`.
        const replaced = await replaceDeviceKey();
        // Rotation can take a while (wasm load, a keychain prompt); a cancel
        // or a new code in the meantime owns the state now.
        if (!current()) return;
        patch({
          phase: "signed_out",
          login: null,
          busy: null,
          error: revokedDuringSignIn(replaced),
        });
        return;
      }
      if (isTransientPollError(error) && consecutiveErrors + 1 < MAX_CONSECUTIVE_POLL_ERRORS) {
        consecutiveErrors += 1;
        interval = Math.min(interval * 2, 10);
        continue;
      }
      // Clear `login` too so the UI leaves the device-code panel instead of
      // stranding the person on a dead code whose poll loop already exited.
      patch({ phase: "error", login: null, busy: null, error: describe(error) });
      return;
    }
    if (!current()) return;
    switch (result.status) {
      case "approved":
        if (result.tokens && result.user && result.device) {
          await establish(connectUrl, result.tokens, result.user, result.device);
          // Another tab ended the session this page was loaded for. It starts anew with
          // what is stored, as after a sign-in that leaves the page.
          if (isLeftOver()) reloadPage();
        }
        return;
      case "denied":
        patch({
          phase: "signed_out",
          login: null,
          busy: null,
          error: { kind: "signInDenied" },
        });
        return;
      case "expired":
        patch({
          phase: "signed_out",
          login: null,
          busy: null,
          error: { kind: "signInExpired" },
        });
        return;
      case "slow_down":
        interval = Math.max(1, Number(result.retry_after ?? interval + 1));
        break;
      default:
        break;
    }
  }
  if (!current()) return;
  patch({
    phase: "signed_out",
    login: null,
    busy: null,
    error: { kind: "signInExpired" },
  });
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Sign-in steps during which the relay is fixed: they belong to that relay. */
const RELAY_LOCKED: ReadonlySet<RemoteBusy["kind"]> = new Set([
  "openingSignIn",
  "completingSignIn",
  "requestingCode",
]);

/** Targets a different connect deployment before sign-in. */
export function setConnectUrl(url: string): void {
  const now = remoteStore.getState();
  // `demo.example.com` is the demo switch (ADR-069), never a relay to ask.
  if (isDemoConnectUrl(url)) {
    if (now.busy && RELAY_LOCKED.has(now.busy.kind)) return;
    if (!isDemoMode()) enterDemoMode(now.connectUrl);
    return;
  }
  const trimmed = url.replace(/\/+$/, "");
  const next = trimmed || DEFAULT_CONNECT_URL;
  // The hosted app has no relay chooser and signs in only to its own.
  if (hostedKeepsOwnRelay(next)) return;
  // The same relay again (Enter in an unchanged field) changes nothing, and a
  // sign-in that is starting or finishing keeps the relay it started on.
  if (next === now.connectUrl) return;
  if (now.busy && RELAY_LOCKED.has(now.busy.kind)) return;
  if (!now.user) {
    // A browser sign-in started on the old relay is over: its callback must
    // not sign in there, and its start must not touch this relay's form.
    signInAttempt += 1;
    clearPendingLogin();
  }
  patch({
    connectUrl: next,
    phase: now.user ? now.phase : "signed_out",
    busy: !now.user && now.busy?.kind === "openingSignIn" ? null : now.busy,
    error: null,
  });
}

/** Abandons a pending device-authorization grant. */
export function cancelLogin(): void {
  signInAttempt += 1;
  patch({ login: null, busy: null, phase: "signed_out" });
}

const SIGN_OUT_REVOKE_TIMEOUT_MS = 3_000;

/** Signs out, forgets the active machine and returns to a local session. */
export async function signOut(): Promise<void> {
  // Signing out of the demo account leaves the demo (ADR-069).
  if (isDemoMode()) {
    exitDemoMode();
    return;
  }
  // Local cleanup happens first and synchronously: a relay that hangs must
  // never keep the person signed in or stuck on a spinning button.
  const client = currentConnectClient();
  // Stop phone alerts before the tokens that authorise the removal are gone.
  deregisterDeviceAlertsOnSignOut();
  endLocalSession();
  if (client) {
    // Best effort: revoke the session on the relay with a short deadline, but
    // never await it. Rejections are irrelevant since the local session is gone.
    void client.revokeSession(SIGN_OUT_REVOKE_TIMEOUT_MS).catch(() => undefined);
  }
  await clearCredentials();
}

export { onAccountTeardown } from "./accountTeardown";

/**
 * Forgets what this device keeps of the account: what this tab holds in memory
 * and what is stored. Once another tab signed the device out, what is stored
 * belongs to whoever signed in since, and only the memory goes (ADR-321). The
 * steps that do not name both ask `signedOutElsewhere` themselves.
 */
function forgetAccountHere(): void {
  const machineIds = knownMachineIds();
  // Asked once, before the first step: forgetting the threads names a sign-out of this tab's own.
  const isStoredHere = !signedOutElsewhere();
  if (isStoredHere) {
    // Saved threads belong to the account: none stay readable after leaving it,
    // whether by signing out or by deleting the account (ADR-094).
    void forgetSavedThreads();
    // Drafts keep their references, but forget the file bytes.
    forgetSpareBytes();
    forgetMachineSessions(machineIds);
  } else {
    leaveSavedThreads();
    // The trays in memory alone.
    forgetSpareBytes(null);
    for (const key of machineIds.flatMap(machineSessionKeys)) letGoOfSecret(key);
  }
  // What was searched for names threads of this account (ADR-321).
  clearSearchHistory();
  clearTicketMachines();
  clearActiveRemote();
  // Every computer of the account goes with it (ADR-115); removals were this
  // account's choice on this device.
  clearRemovedMachines();
  clearSavedMachines();
  resetSwitchGate();
}

/**
 * Forgets the connect session, the active machine and every machine's resume
 * tickets (the app's own and the side sessions'), and returns to local.
 */
function endLocalSession(): void {
  // Side sessions and their queued work go first, whether or not a page
  // shows them: none may outlive the account's credentials.
  runAccountTeardowns();
  forgetAccountHere();
  claimedMachines.clear();
  resetConnectSession();
  forgetRemoteDescriptors();
  remoteStore.setState({
    ...createInitialState(),
    phase: "signed_out",
    connectUrl: remoteStore.getState().connectUrl,
  });
  restartConnection();
}

/** What deleting the account came to: done, or why it was not. */
export type AccountDeletion = { ok: true } | { ok: false; error: RemoteError };

/**
 * Deletes the signed-in account on Connect, then signs out here (ADR-068).
 *
 * Nothing local changes until Connect confirms: a failure leaves the person
 * signed in with the reason, so they can try again. After it, the session is
 * already gone on Connect, so there is nothing to revoke and no push row to
 * remove; this device's key stays, because Connect no longer knows it.
 */
export async function deleteAccount(): Promise<AccountDeletion> {
  // The demo account (ADR-069) has nothing on a relay to delete: the flow
  // confirms as a real deletion does and leaves the demo, which drops every
  // trace of it, so a reviewer can see the whole path.
  if (isDemoMode()) {
    pushToast({ variant: "success", title: i18n.t("shell:remoteToasts.accountDeleted") });
    exitDemoMode();
    return { ok: true };
  }
  if (!mockFixtures) {
    const client = await loadConnectClient();
    if (!client) return { ok: false, error: { kind: "deleteSignedOut" } };
    try {
      await client.deleteAccount();
    } catch (error) {
      return { ok: false, error: toRemoteError(error) };
    }
  }
  forgetDeviceAlertsOfDeletedAccount();
  endLocalSession();
  await clearCredentials();
  pushToast({ variant: "success", title: i18n.t("shell:remoteToasts.accountDeleted") });
  return { ok: true };
}

// ---------------------------------------------------------------------------
// Machines
// ---------------------------------------------------------------------------

function daemonKeyFor(machine: MachineSummary, devices: ConnectDevice[]): string {
  const key = publishedKey(devices, machine);
  if (!key) {
    throw new RemoteFailure({ kind: "noNoiseKey", params: { name: machine.name } });
  }
  return key;
}

/** Builds and persists the descriptor for one machine. */
function activeFor(
  connectUrl: string,
  machine: MachineSummary,
  devices: ConnectDevice[],
): ActiveRemote {
  return {
    connectUrl,
    machineId: machine.id,
    machineName: machine.name,
    daemonNoiseKey: daemonKeyFor(machine, devices),
    addresses: machine.addresses,
    online: machine.online,
    relay: true,
  };
}

/**
 * The transport descriptor for another machine on the account, for a
 * short-lived session beside the one in use (updating it, ADR-095). `null`
 * when it is not listed or its daemon key is unknown. Nothing is saved.
 */
export function remoteDescriptorFor(machineId: string): ActiveRemote | null {
  const state = remoteStore.getState();
  const machine = state.machines.find((candidate) => candidate.id === machineId);
  if (!machine) return null;
  try {
    return activeFor(state.connectUrl, machine, state.devices);
  } catch {
    return null;
  }
}

/** Whether this page shows the mock or demo account (no real machines). */
export function remoteUsesFixtures(): boolean {
  return mockFixtures;
}

/**
 * Whether this device may open a session to a machine on its account.
 *
 * The account lists every machine, but rein-connect only opens a session to a
 * machine this device is linked to (`machine_forbidden`, "this device is not
 * paired with the machine"); the daemon's allowlist refuses an unknown key
 * over the LAN or Tailscale too. A link comes from a claimed pairing (QR or
 * code), made the moment it is claimed, so it is no proof the code was
 * compared: only the allowlist is (`machineVerified`). `unknown` when the
 * relay's linked list has not been read, or the relay is too old to filter.
 */
export function machineLink(
  state: Pick<RemoteState, "linkedMachines" | "linkedSupported">,
  machineId: string,
): "linked" | "unlinked" | "unknown" {
  if (state.linkedSupported !== true) return "unknown";
  return state.linkedMachines.some((machine) => machine.id === machineId) ? "linked" : "unlinked";
}

/**
 * What picking a machine came to.
 *
 * - `connected`: it is the machine in use now, and the client is dialing it.
 * - `unpaired`: this device is not paired with it (rein-connect lists no link,
 *   or does not say), so nothing was saved; the way in is a pairing made on it.
 * - `unconfirmed`: this device's allowlist could not be begun (the relay did
 *   not answer), so nothing was saved; the person can retry, or pair.
 * - `codeCheck`: a code check with it is still open, so the pick went back
 *   to that check (`returnToCodeCheck`) instead.
 * - `pairAgain`: this device is linked to it but never compared its code
 *   (or not for the key it publishes now), so nothing was saved; the way in
 *   is a new pairing.
 * - `failed`: anything else (switched off, gone, a failed save); a toast says
 *   which.
 */
export type MachinePick =
  | "connected"
  | "unpaired"
  | "unconfirmed"
  | "codeCheck"
  | "pairAgain"
  | "failed";

/**
 * The code check a pick of `machineId` goes back to, or null.
 *
 * - `shown`: the code check on screen (or the one waiting for the host's
 *   approval) is this machine's.
 * - `resumable`: this page load showed a code check with it that nobody
 *   finished (Back, "Not now"), for this device's key on this relay.
 *
 * While this is not null, picking the machine reopens the check. When it is
 * null, the allowlist (`verified.ts`) alone decides: a computer whose code
 * was never compared is blocked whether or not anything was kept here.
 */
export type PendingCodeCheck =
  | { kind: "shown"; check: SasConfirm }
  | { kind: "resumable"; record: CodeCheckRecord };

export function pendingCodeCheckFor(
  state: Pick<RemoteState, "sasConfirm" | "codeChecks" | "device" | "connectUrl">,
  machineId: string,
): PendingCodeCheck | null {
  const shown = state.sasConfirm;
  if (shown && shown.active.machineId === machineId) return { kind: "shown", check: shown };
  const record = state.codeChecks[machineId];
  if (!record || !recordResumable(state, record)) return null;
  return { kind: "resumable", record };
}

/** Whether a kept check's code is still this device's, on this relay. */
function recordResumable(
  state: Pick<RemoteState, "device" | "connectUrl">,
  record: CodeCheckRecord,
): boolean {
  return (
    record.deviceId !== null &&
    state.device?.id === record.deviceId &&
    sameConnectUrl(record.active.connectUrl, state.connectUrl)
  );
}

function sameConnectUrl(a: string, b: string): boolean {
  return a.replace(/\/+$/, "") === b.replace(/\/+$/, "");
}

/**
 * Whether the allowlist lets this device use `machineId`, as far as the
 * screens can tell: `unknown` while it was never begun (the pick begins it).
 * The pick also checks the daemon key; this only reads the id.
 */
export function machineVerified(
  state: Pick<RemoteState, "verified" | "device">,
  machineId: string,
): "yes" | "no" | "unknown" {
  if (state.verified === null) return "unknown";
  const device = state.device?.id;
  if (!device || state.verified.deviceId !== device) return "no";
  return machineId in state.verified.machines ? "yes" : "no";
}

/**
 * Sends a pick of `machineId` back to its open code check, if it has one:
 * the one on screen or one this page load kept. A check reopened is a new
 * attempt, so a newer claim that began since (and maybe failed) no longer
 * outranks it, and its "They match" counts. Nothing here saves or dials.
 */
export function returnToCodeCheck(machineId: string): "codeCheck" | null {
  const state = remoteStore.getState();
  const pending = pendingCodeCheckFor(state, machineId);
  if (!pending) return null;
  if (pending.kind === "resumable") {
    const { record } = pending;
    patch({
      sasConfirm: newCodeCheck(
        {
          sas: record.sas,
          machineName: record.active.machineName,
          active: record.active,
          method: record.method,
        },
        beginAttempt(),
      ),
      codeChecks: { ...state.codeChecks, [machineId]: { ...record, setAside: false } },
    });
  } else if (!pending.check.waiting) {
    patch({ sasConfirm: { ...pending.check, attempt: beginAttempt() } });
  }
  openCodeCheck();
  return "codeCheck";
}

/** Says a machine's code has to be compared first, and how (a new pairing). */
function compareFirstToast(name: string): void {
  pushToast({
    variant: "error",
    title: i18n.t("sidebar:hosts.toasts.compareCodeFirst", { name }),
    description: i18n.t("sidebar:hosts.toasts.compareCodeFirstHow", {
      name,
      command: "reind pair",
    }),
  });
}

/** The daemon key rein-connect publishes for a machine, or null. */
function publishedKey(devices: ConnectDevice[], machine: MachineSummary): string | null {
  // Reinstalls keep the machine ID, and /me can still list the old daemon first.
  const key = devices.find(
    (device) =>
      device.kind === "daemon" &&
      device.machine_id === machine.id &&
      device.id === machine.daemon_device_id &&
      !device.revoked_at,
  )?.noise_static_public_key;
  if (!key) return null;
  try {
    return base64UrlToHex(key);
  } catch {
    return null;
  }
}

// Whose daemon has which key, for telling one computer from two (ADR-323). An entry
// that never had a daemon is no computer yet.
setAccountKeys(() => {
  const { phase, lastSyncAt, machines, linkedMachines, devices } = remoteStore.getState();
  if (phase !== "signed_in" || lastSyncAt === null) return null;
  return new Map(
    [...machines, ...linkedMachines]
      .filter((machine) => machine.daemon_device_id !== null)
      .map((machine) => {
        const key = publishedKey(devices, machine) ?? remoteDescriptor(machine.id)?.daemonNoiseKey;
        return [`machine:${machine.id}`, key?.toLowerCase() ?? null];
      }),
  );
});

/** The one read that begins the allowlist, shared by everyone waiting on it. */
let beginning: Promise<void> | null = null;

/**
 * Begins this device's allowlist if it never was (`verified.ts`). Rejects,
 * leaving it unbegun, when the relay does not answer or the session ends
 * meanwhile; nothing may be claimed or picked then.
 *
 * On a device that ran an older version, the computers it is already linked
 * to were paired under the old flows, so they are seeded. Every claim waits
 * for this before it sends anything (`pairMachine`, `pairByCode`), so the
 * linked list read here was asked for before any claim of this version
 * existed and cannot carry one. A relay too old to filter its list seeds
 * only the computer in use. The demo begins nothing.
 */
function ensureVerifiedBegun(client: ConnectClient): Promise<void> {
  if (mockFixtures || verifiedMachines() !== null) return Promise.resolve();
  beginning ??= (async function seed(): Promise<void> {
    const read = startMachineRead();
    const [linked, me] = await Promise.all([client.linkedMachines(), client.me()]);
    if (verifiedMachines() !== null) return;
    if (currentConnectClient() !== client) throw new RemoteFailure({ kind: "deviceRemoved" });
    // A removal can finish before this first read. Never seed the deleted key.
    if (read.seq <= lastRemovalRead) return seed();
    const machines: Record<string, string> = {};
    if (linked.supported) {
      for (const machine of linked.machines) {
        const key = publishedKey(me.devices, machine);
        if (key) machines[machine.id] = key;
      }
    }
    const active = readActiveRemote();
    if (active && sameConnectUrl(active.connectUrl, client.connectUrl)) {
      machines[active.machineId] = active.daemonNoiseKey;
    }
    seedVerified(client.device.id, machines);
  })().finally(() => {
    beginning = null;
  });
  return beginning;
}

/**
 * Picks a machine discovered through `/v1/machines` and, only when this
 * device compared its code for the daemon key rein-connect publishes now
 * (`verified.ts`), saves it as the machine in use and dials it.
 *
 * `quiet` leaves the not-paired, not-confirmed and pair-again outcomes to the
 * caller, which shows its own way into pairing (Add a computer); every other
 * caller gets a toast that names the way.
 */
export async function pickMachine(
  machineId: string,
  { quiet = false }: { quiet?: boolean } = {},
): Promise<MachinePick> {
  // Every way of picking a machine comes through here, so an open code check
  // with it always wins over an ordinary selection.
  if (returnToCodeCheck(machineId)) return "codeCheck";
  const known = remoteStore.getState().machines.find((candidate) => candidate.id === machineId);
  if (known && !machineEnabled(known)) {
    // Connect refuses the session too; saying so here names the way back.
    pushToast({
      variant: "error",
      title: i18n.t("sidebar:hosts.toasts.machineOff", { name: known.name }),
    });
    return "failed";
  }
  if (mockFixtures) {
    // The mock relay has no allowlist to keep: its linked list stands.
    const link = known ? machineLink(remoteStore.getState(), machineId) : "linked";
    if (known && link === "unlinked") {
      if (!quiet) notPairedToast(known.name);
      return "unpaired";
    }
    if (link === "unknown") return "unconfirmed";
    // Picked again after it was removed here: it comes back (ADR-115).
    addMachineBack(machineId);
    bringMachineToFront(machineKeyFor(machineId));
    if (inFront(machineId)) patch({ activeMachineId: machineId });
    return "connected";
  }
  // Already connected (in front or kept in the background): it comes to the
  // front as it is, at once. Its connection already passed every check
  // below, so nothing is asked of rein-connect again (ADR-134).
  const kept = keptMachine(machineId);
  if (kept) {
    addMachineBack(machineId);
    if (!bringMachineToFront(machineKeyFor(machineId))) return "failed";
    // While a thread or draft holds the front, the chosen computer waits;
    // the record of the one in use follows when it comes (`writeFrontRecord`).
    patch(
      inFront(machineId)
        ? { active: kept, activeMachineId: machineId, busy: null, error: null }
        : { busy: null, error: null },
    );
    return "connected";
  }
  const client = await loadConnectClient();
  const machine = remoteStore.getState().machines.find((candidate) => candidate.id === machineId);
  if (!client || !machine) {
    pushToast({ variant: "error", title: i18n.t("sidebar:hosts.toasts.machineGone") });
    return "failed";
  }
  if (machineLink(remoteStore.getState(), machineId) === "unlinked") {
    // The relay would refuse the session; the way in is a pairing made on it.
    if (!quiet) notPairedToast(machine.name);
    return "unpaired";
  }
  const busy: RemoteBusy = { kind: "connecting", machineId, machineName: machine.name };
  patch({ busy });
  // A removal cancels this pick even if a new installation takes the same ID.
  const resumePick = (): MachineSummary | "failed" | "codeCheck" => {
    const state = getRemoteState();
    // A pairing started while this waited takes precedence over the pick.
    if (currentConnectClient() === client && returnToCodeCheck(machineId)) {
      if (state.busy === busy) patch({ busy: null });
      return "codeCheck";
    }
    if (state.busy !== busy) return "failed";
    const latest = state.machines.find((candidate) => candidate.id === machineId);
    if (
      currentConnectClient() !== client ||
      !latest ||
      latest.daemon_device_id !== machine.daemon_device_id ||
      latest.account_trusted !== machine.account_trusted ||
      !machineEnabled(latest) ||
      machineLink(state, machineId) === "unlinked"
    ) {
      patch({ busy: null });
      return "failed";
    }
    return latest;
  };
  // A computer this device reaches through its account needs no code
  // comparison: rein-connect vouches for its key (ADR-097).
  const trusted = machine.account_trusted === true;
  const begun = await ensureVerifiedBegun(client).then(
    () => true,
    () => false,
  );
  const ready = resumePick();
  if (typeof ready === "string") return ready;
  if (!begun && !trusted) {
    patch({ busy: null });
    if (!quiet) {
      pushToast({
        variant: "error",
        title: i18n.t("sidebar:hosts.toasts.machineLinkUnknown", { name: machine.name }),
        description: i18n.t("sidebar:hosts.toasts.machineNotPairedHow", { command: "reind pair" }),
      });
    }
    return "unconfirmed";
  }
  try {
    const me = await client.me();
    const latest = resumePick();
    if (typeof latest === "string") return latest;
    const active = activeFor(client.connectUrl, latest, me.devices);
    if (trusted) {
      // The key rein-connect publishes is pinned for this computer; a later
      // change of key, through the account, is followed (`followTrustedKey`).
      if (begun) addVerified(client.device.id, machineId, active.daemonNoiseKey);
    } else if (
      !isVerified(verifiedMachines(), client.device.id, machineId, active.daemonNoiseKey)
    ) {
      // Linked or not (the relay may not have said), this device never
      // compared its code: the way in is a new pairing either way.
      patch({ busy: null });
      const linked = machineLink(remoteStore.getState(), machineId) === "linked";
      if (!quiet) {
        if (linked) compareFirstToast(machine.name);
        else notPairedToast(machine.name);
      }
      return linked ? "pairAgain" : "unpaired";
    }
    // Picked again after it was removed here: it comes back (ADR-115).
    addMachineBack(machineId);
    rememberRemote(active);
    // Already connected in the background: it comes to the front as it is,
    // with no new handshake. Otherwise it is connected now and brought there.
    const key = machineKeyFor(machineId);
    keepMachine(key, { name: latest.name }, () => createMachineClient(machineId));
    const brought = bringMachineToFront(key);
    if (!brought) {
      writeActiveRemote(active);
      restartConnection();
    }
    patch(
      !brought || inFront(machineId)
        ? { active, activeMachineId: machineId, busy: null, error: null }
        : { busy: null, error: null },
    );
    return "connected";
  } catch (error) {
    if (currentConnectClient() !== client || getRemoteState().busy !== busy) return "failed";
    patch({ busy: null, error: describe(error) });
    pushToast({
      variant: "error",
      title: i18n.t("sidebar:hosts.toasts.selectFailed"),
      description: remoteErrorText(describe(error)),
    });
    return "failed";
  }
}

/** Whether rein-connect machine `machineId` is the computer in front now. */
function inFront(machineId: string): boolean {
  return getAppState().focus === machineKeyFor(machineId);
}

/**
 * The way in of a computer this device keeps connected now, or null when it
 * is not connected (or nothing says how it is reached).
 */
function keptMachine(machineId: string): ActiveRemote | null {
  const key = machineKeyFor(machineId);
  const app = getAppState();
  if (app.focus !== key && !(key in app.elsewhere)) return null;
  return remoteDescriptorFor(machineId) ?? remoteDescriptor(machineId);
}

function notPairedToast(name: string): void {
  pushToast({
    variant: "error",
    title: i18n.t("sidebar:hosts.toasts.machineNotPaired", { name }),
    description: i18n.t("sidebar:hosts.toasts.machineNotPairedHow", { command: "reind pair" }),
  });
}

/**
 * Connects to a machine discovered through `/v1/machines`; true once it is in
 * use. A machine with an open code check opens that check instead, and one
 * whose code this device never compared is not used; both resolve false.
 */
export async function activateMachine(machineId: string): Promise<boolean> {
  return (await pickMachine(machineId)) === "connected";
}

/**
 * Whether this window is left over from a session that ended in another one. What is
 * stored of a computer is the next session's then, and would stay: the person is asked
 * to load the window again, and nothing is changed (ADR-321).
 */
function asksForReload(): boolean {
  if (!isLeftOver()) return false;
  pushToast({
    variant: "info",
    title: i18n.t("shell:leftOver.title"),
    description: i18n.t("shell:leftOver.description"),
    action: { label: i18n.t("common:crash.reload"), onClick: () => reloadPage() },
  });
  return true;
}

/**
 * Removes the computer in front from this device (ADR-115): it is no longer
 * connected here, its saved threads go (ADR-094), and another connected
 * computer comes to the front. It stays on the account and on every other
 * device; Settings → Hosts offers to add it back.
 */
export function forgetMachine(
  /** The one the person was shown: another tab may use another one. */
  machineId = getRemoteState().activeMachineId ?? readActiveRemote()?.machineId,
): void {
  if (!machineId) {
    clearActiveRemote();
    patch({ active: null, activeMachineId: null });
    restartConnection();
    return;
  }
  removeMachine(machineId);
}

/**
 * Removes one computer from this device (ADR-115), whether it is in front or
 * in the background. Its saved threads go with it (ADR-094).
 */
export function removeMachine(machineId: string): void {
  if (asksForReload()) return;
  forgetSavedMachine(machineId);
  removeMachineHere(machineId);
  void forgetSavedTarget(`machine:${machineId}`);
  releaseMachine(machineKeyFor(machineId));
  if (readActiveRemote()?.machineId === machineId) clearActiveRemote();
  const state = remoteStore.getState();
  if (state.activeMachineId === machineId) patch({ active: null, activeMachineId: null });
}

/**
 * Starts again on this device's own way in, which just changed (a direct
 * pairing or a daemon URL was set up): it comes to the front on a fresh
 * connection. The account's computers stay connected (ADR-115).
 */
export function restartOnOwnWayIn(): void {
  clearActiveRemote();
  patch({ active: null, activeMachineId: null });
  restartConnection();
}

/** Brings this device's own daemon to the front (the desktop's "Use this computer"). */
export function bringThisComputerToFront(): void {
  if (bringMachineToFront(LOCAL_MACHINE)) return;
  clearActiveRemote();
  patch({ active: null, activeMachineId: null });
  restartConnection();
}

// ---------------------------------------------------------------------------
// Pairing
// ---------------------------------------------------------------------------

/** The code check, where a claimed pairing is compared and confirmed. */
const CODE_CHECK_ROUTE = { kind: "placeholder", surface: "pairing", path: "/pairing" } as const;

/**
 * Opens the code check once, when a claim has produced a code to compare.
 *
 * This is the only way into it: the claim navigates, the screens do not
 * redirect on their own when a code is pending. So Back from the code check
 * stays where it lands (the pending code waits, and Add a computer offers to
 * go back to it) instead of being pushed forward again.
 */
export function openCodeCheck(): void {
  const route = getAppState().ui.route;
  if (route.kind === "placeholder" && route.surface === "pairing") return;
  navigate(CODE_CHECK_ROUTE);
}

/**
 * Sets aside a code check that has not been confirmed ("Not now"). Nothing
 * was pinned, saved or allowed before "They match", so its computer stays
 * out of the allowlist (`verified.ts`) and cannot be used; the check is kept
 * for this page load so a pick can reopen it, but Add a computer stops
 * offering it. A check already waiting for the host's approval is kept: its
 * computer is saved and dialing.
 *
 * `machineId` sets aside a kept check that is not on screen.
 */
export function setAsideCodeCheck(machineId?: string): void {
  const { sasConfirm: pending, codeChecks } = remoteStore.getState();
  const target = machineId ?? pending?.active.machineId;
  if (pending && pending.active.machineId === target) {
    if (pending.waiting) return;
    patch({ sasConfirm: null });
  }
  const record = target ? codeChecks[target] : undefined;
  if (target && record && !record.setAside) {
    patch({ codeChecks: { ...codeChecks, [target]: { ...record, setAside: true } } });
  }
}

// The one decoder for a rein-connect pairing link lives beside the other link
// shapes, so the phone's start can check a link without loading this store.
export { type ConnectPairingPayload, parseConnectPairing };

let pendingPairingRaw: string | null = null;

/** The pairing link this device scanned, for the pairing screen to confirm. */
export function pendingPairing(): { raw: string; payload: ConnectPairingPayload } | null {
  if (!pendingPairingRaw) return null;
  const payload = parseConnectPairing(pendingPairingRaw);
  return payload ? { raw: pendingPairingRaw, payload } : null;
}

/**
 * Says that a link for another relay belongs in that relay's own web app
 * (ADR-098). A toast, so it shows once on whatever screen the person is on,
 * signed in or out, and nothing that refreshes the account clears it. It
 * names the address but offers no button: a crafted link must not get the
 * app to send the person to another site.
 */
function sayOtherRelayApp(url: string): void {
  pushToast({
    variant: "info",
    title: i18n.t("shell:pairingErrors.otherRelayApp", { url }),
    ttlMs: OTHER_RELAY_NOTICE_MS,
  });
}

/** Long enough to read the address. */
const OTHER_RELAY_NOTICE_MS = 20_000;

/**
 * Claims a pairing QR and connects to its machine.
 *
 * If the QR points at a different connect deployment the account is not signed
 * in against, the payload is kept and the connect URL is switched so the sign-in
 * screen targets the right relay.
 */
export async function pairMachine(raw: string): Promise<boolean> {
  const payload = parseConnectPairing(raw);
  if (!payload) {
    patch({ error: { kind: "notPairingLink" } });
    return false;
  }
  pendingPairingRaw = raw;
  if (connectPairingExpired(payload)) {
    patch({ error: { kind: "pairingExpired" } });
    return false;
  }
  // A link naming the demo relay is the demo switch, not a relay to sign in to.
  if (!mockFixtures && isDemoConnectUrl(payload.connectUrl)) {
    pendingPairingRaw = null;
    enterDemoMode(remoteStore.getState().connectUrl);
    return false;
  }
  if (mockFixtures) {
    const attempt = beginAttempt();
    const active: ActiveRemote = {
      connectUrl: payload.connectUrl,
      machineId: payload.machineId,
      machineName: payload.machineId,
      daemonNoiseKey: payload.daemonNoiseKey,
      addresses: [],
      online: true,
      relay: true,
    };
    claimed({ active, method: "qr", sas: "1234 5678 9012", attempt });
    return false;
  }

  // The hosted app pairs only through the relay that served it (ADR-098).
  const elsewhere = otherRelayApp(payload.connectUrl);
  if (elsewhere !== null) {
    pendingPairingRaw = null;
    sayOtherRelayApp(elsewhere);
    return false;
  }
  if (hostedKeepsOwnRelay(payload.connectUrl)) {
    pendingPairingRaw = null;
    // Pasted or opened, never scanned: the hosted app has no scanner.
    patch({ error: { kind: "notPairingLinkOrCode" } });
    return false;
  }
  const state = remoteStore.getState();
  if (!state.user) {
    patch({
      connectUrl: payload.connectUrl,
      phase: "signed_out",
      error: { kind: "signInToScan" },
      resumePairing: raw,
    });
    return false;
  }
  if (state.resumePairing !== null) patch({ resumePairing: null });
  if (payload.connectUrl.replace(/\/+$/, "") !== state.connectUrl.replace(/\/+$/, "")) {
    patch({
      error: { kind: "otherConnect", params: { url: payload.connectUrl } },
    });
    return false;
  }

  // The claim starts here: any older code check stops counting now, not
  // when this one produces its code.
  const attempt = beginAttempt();
  const client = await loadConnectClient();
  if (!client) return false;
  const claim = claimBusy(client);
  try {
    // Nothing is claimed before the allowlist is begun (`ensureVerifiedBegun`):
    // its seed must never see a link this claim made.
    await ensureVerifiedBegun(client);
    const answer = await client.claimPairing(raw, await thisDeviceName());
    noteClaim(answer.machine);
    const machine = answer.machine;
    const active: ActiveRemote = {
      connectUrl: client.connectUrl,
      machineId: machine.id,
      machineName: machine.name,
      daemonNoiseKey: payload.daemonNoiseKey,
      addresses: machine.addresses,
      online: machine.online,
      relay: true,
    };
    // A claim is never vouched for (ADR-097), even for a computer of this
    // account: the host shows its half of the code, so both screens compare.
    // The relay only announced this device to the host; the host keeps it
    // pending until a person compares the code. Derive it from the key the QR
    // pinned, not from anything connect could have substituted.
    const sas = await client.pairingSas(payload.daemonNoiseKey);
    if (!claim.accepts(machine.id)) return false;
    claimed({ active, method: "qr", sas, attempt, deviceId: client.device.id });
    return false;
  } catch (error) {
    if (!isLatestAttempt(attempt)) return false;
    patch({ error: describe(error) });
    pushToast({
      variant: "error",
      title: i18n.t("shell:pairingErrors.claimFailed"),
      description: remoteErrorText(describe(error)),
    });
    return false;
  } finally {
    claim.done();
  }
}

// A typed claim learns its machine ID only from the answer. Remember removals
// for the lifetime of each request so unrelated claims can still finish.
const pendingClaims = new Set<Set<string>>();

function claimBusy(client: ConnectClient) {
  const removed = new Set<string>();
  pendingClaims.add(removed);
  patch({ busy: { kind: "claimingPairing" }, error: null });
  return {
    accepts: (machineId: string) => currentConnectClient() === client && !removed.has(machineId),
    done() {
      pendingClaims.delete(removed);
      if (pendingClaims.size === 0 && getRemoteState().busy?.kind === "claimingPairing") {
        patch({ busy: null });
      }
    },
  };
}

/**
 * A claim produced its code. The check is kept for this page load whatever
 * happens next, so a pick can reopen it; it opens now only while the claim's
 * attempt is the newest, so a claim that a newer one superseded never covers
 * that one's check. Nothing is allowed until "They match".
 */
function claimed({
  active,
  method,
  sas,
  attempt,
  deviceId = remoteStore.getState().device?.id ?? null,
}: {
  active: ActiveRemote;
  method: "qr" | "code";
  sas: string;
  attempt: number;
  deviceId?: string | null;
}): void {
  const { codeChecks } = remoteStore.getState();
  patch({
    codeChecks: {
      ...codeChecks,
      [active.machineId]: { active, method, sas, deviceId, setAside: false },
    },
  });
  if (!isLatestAttempt(attempt)) return;
  patch({
    sasConfirm: newCodeCheck({ sas, machineName: active.machineName, active, method }, attempt),
  });
  openCodeCheck();
}

/**
 * Creates a QR and short code for pairing a new device with a machine.
 *
 * `scopes` is what the paired device will hold. Replacing a live pairing
 * revokes the old one first, so changing a checkbox never leaves a second
 * working code behind.
 */
export async function createPairing(
  machineId: string,
  scopes: readonly PairScope[] = DEFAULT_PAIR_SCOPES,
  ttlMs = 5 * 60_000,
): Promise<void> {
  if (mockFixtures) {
    patch({ pairing: mockOffer(machineId, mockConnectUrl(), scopes, ttlMs) });
    return;
  }
  const client = await loadConnectClient();
  if (!client) return;
  const previous = getRemoteState().pairing;
  patch({ busy: { kind: "generatingCode" } });
  try {
    const created = await client.createPairing(machineId, orderedScopes(scopes));
    if (currentConnectClient() !== client) return;
    if (!getRemoteState().machines.some((machine) => machine.id === machineId)) {
      patch({ busy: null });
      return;
    }
    patch({ pairing: offerFromCreate(created, ttlMs), busy: null });
    if (previous) void client.revokePairing(previous.id).catch(() => undefined);
  } catch (error) {
    patch({ busy: null, error: describe(error) });
    pushToast({
      variant: "error",
      title: i18n.t("shell:remoteToasts.pairingFailed"),
      description: remoteErrorText(describe(error)),
    });
  }
}

/**
 * Claims a pairing by the 8-character code typed from the host.
 *
 * A typed code carries no daemon key, so connect supplies it and a malicious
 * relay could substitute its own. The claim therefore stops at a short
 * authentication string: nothing is pinned or connected until the person
 * confirms it matches the host's screen (`confirmPairingSas`). Resolves true
 * only when the pairing is complete, which for a typed code is never the case
 * here; the claim opens the code check (`openCodeCheck`).
 */
export async function pairByCode(code: string): Promise<boolean> {
  // The claim starts here: any older code check stops counting now, not
  // when this one produces its code.
  const attempt = beginAttempt();
  if (mockFixtures) {
    const machines = remoteStore.getState().machines;
    const machine = machines[0] ?? mockMachines()[0];
    if (!machine) return false;
    const active: ActiveRemote = {
      connectUrl: mockConnectUrl(),
      machineId: machine.id,
      machineName: machine.name,
      daemonNoiseKey: "00".repeat(32),
      addresses: machine.addresses,
      online: machine.online,
      relay: true,
    };
    claimed({ active, method: "code", sas: "1234 5678 9012", attempt });
    return false;
  }
  const client = await loadConnectClient();
  if (!client) {
    patch({ error: { kind: "signInToType" } });
    return false;
  }
  const claim = claimBusy(client);
  try {
    // Nothing is claimed before the allowlist is begun (`ensureVerifiedBegun`):
    // its seed must never see a link this claim made.
    await ensureVerifiedBegun(client);
    const answer = await client.claimPairingCode(code, await thisDeviceName());
    noteClaim(answer.machine);
    const machine = answer.machine;
    const daemonNoiseKey = base64UrlToHex(answer.daemon_noise_public_key);
    const active: ActiveRemote = {
      connectUrl: client.connectUrl,
      machineId: machine.id,
      machineName: machine.name,
      daemonNoiseKey,
      addresses: machine.addresses,
      online: machine.online,
      relay: true,
    };
    // A claim is never vouched for (ADR-097): the code is compared.
    const sas = await client.pairingSas(daemonNoiseKey);
    if (!claim.accepts(machine.id)) return false;
    claimed({ active, method: "code", sas, attempt, deviceId: client.device.id });
    return false;
  } catch (error) {
    if (!isLatestAttempt(attempt)) return false;
    patch({ error: describe(error) });
    return false;
  } finally {
    claim.done();
  }
}

/**
 * The person confirmed the code matches: pin the daemon key and connect.
 *
 * The host still has to admit this device. We wait here, showing the pending
 * state, until a handshake with this machine completes; a timeout leaves the
 * screen in place with an explanation and a retry, so nothing is reported as
 * paired before the host actually approved it. Another machine coming online
 * meanwhile (the person went Back and picked one) is not this approval: the
 * wait ends without a word, and the code check with it.
 *
 * The wait belongs to this code check's attempt. Its success, timeout and
 * withdrawal only touch the state while that attempt is still the one shown:
 * a newer check (Back, then another claim) is never cleared, replaced or
 * reported as paired by an older one, which ends without a word.
 *
 * Once approved, the check is cleared and the rest of the success (the
 * refresh, the toast, the way home) belongs to that same attempt and that
 * computer: `stillCurrent()` is asked right before every side effect after an
 * await, and a newer check or another computer in use ends it silently.
 *
 * A newer claim supersedes this attempt the moment it starts
 * (`beginAttempt`), before its request has an answer: from then on this
 * check only takes itself off the screen and ends without a word, whatever
 * the host said.
 *
 * "They match" counts only for the newest attempt: a check that a newer
 * claim superseded ends here quietly, before anything is saved (a pick
 * reopens it under a fresh attempt). For the newest one it is the code
 * compared, so its computer goes on the allowlist (`verified.ts`) for the
 * daemon key the code was derived from, before anything else is saved.
 */
export async function confirmPairingSas(): Promise<boolean> {
  const pending = remoteStore.getState().sasConfirm;
  if (!pending || pending.waiting) return false;
  if (!isLatestAttempt(pending.attempt)) {
    patch({ sasConfirm: null });
    return false;
  }
  // This check is the one on screen.
  const isShown = () => remoteStore.getState().sasConfirm?.attempt === pending.attempt;
  let approved = false;
  const stillCurrent = () => {
    const state = remoteStore.getState();
    // No newer claim started, and this check is still shown (or, once
    // approved, cleared by this attempt and not replaced).
    const ours =
      isLatestAttempt(pending.attempt) &&
      (approved ? state.sasConfirm === null : state.sasConfirm?.attempt === pending.attempt);
    return ours && state.activeMachineId === pending.active.machineId;
  };
  const { device, codeChecks, machines, linkedMachines } = remoteStore.getState();
  // The claim linked this device on the relay; the lists here may be from before it.
  const claimedId = pending.active.machineId;
  const linked =
    machines.find((machine) => machine.id === claimedId) ?? claimedMachines.get(claimedId);
  if (linked) {
    const withIt = (list: MachineSummary[]) =>
      list.some((machine) => machine.id === claimedId) ? list : [...list, linked];
    patch({ machines: withIt(machines), linkedMachines: withIt(linkedMachines) });
  }
  // The demo must leave nothing behind that would outlive it (ADR-069).
  if (!mockFixtures && device) {
    addVerified(device.id, pending.active.machineId, pending.active.daemonNoiseKey);
  }
  const { [pending.active.machineId]: _finished, ...openChecks } = codeChecks;
  patch({ codeChecks: openChecks });
  if (mockFixtures) {
    writeActiveRemote(pending.active);
    patch({
      active: pending.active,
      activeMachineId: pending.active.machineId,
      sasConfirm: null,
    });
    pushToast({
      variant: "success",
      title: i18n.t("shell:remoteToasts.paired", { name: pending.machineName }),
    });
    navigate({ kind: "inbox" }, { root: true });
    return true;
  }
  writeActiveRemote(pending.active);
  const waiting = { ...pending, waiting: true };
  patch({
    active: pending.active,
    activeMachineId: pending.active.machineId,
    sasConfirm: waiting,
    error: null,
  });
  const outcome = await waitForHostApproval(pending.active.machineId, isShown);
  // A newer code check replaced this one: it is the person's now.
  if (!isShown()) return false;
  if (!isLatestAttempt(pending.attempt)) {
    // A newer claim began and has no code yet: this check is over, quietly.
    patch({ sasConfirm: null });
    return false;
  }
  if (outcome === "abandoned") {
    patch({ sasConfirm: null });
    return false;
  }
  if (outcome === "timedOut") {
    haptic("error");
    patch({
      sasConfirm: { ...pending, waiting: false },
      error: { kind: "notApproved", params: { name: pending.machineName } },
    });
    return false;
  }
  if (!stillCurrent()) return false;
  approved = true;
  patch({ sasConfirm: null });
  await refresh();
  if (!stillCurrent()) return false;
  haptic("success");
  pushToast({
    variant: "success",
    title: i18n.t("shell:remoteToasts.paired", { name: pending.machineName }),
  });
  // Back does not return to a check that is over.
  navigate({ kind: "inbox" }, { root: true });
  return true;
}

const HOST_APPROVAL_TIMEOUT_MS = 5 * 60_000;
const HOST_APPROVAL_RETRY_MS = 2_000;

type ApprovalOutcome = "approved" | "timedOut" | "abandoned";

/**
 * Waits for the host's admission to show up as a completed handshake with
 * `machineId`: the transport pins that machine's key, so no other machine
 * can complete it. A status of online is not enough, since it may belong to
 * a connection the person chose afterwards. The wait is abandoned as soon as
 * a different machine (or none) is in use, or its code check is no longer
 * the current one (`isCurrent`).
 *
 * A reconnect that fails because the device is still pending is normal here:
 * restart it on the next attempt instead of giving up.
 */
async function waitForHostApproval(
  machineId: string,
  isCurrent: () => boolean,
): Promise<ApprovalOutcome> {
  const stillChosen = () => isCurrent() && remoteStore.getState().activeMachineId === machineId;
  let reached = false;
  let wake: (() => void) | null = null;
  const nudge = () => {
    const fn = wake;
    wake = null;
    fn?.();
  };
  const stopReady = onConnectionReady((ready) => {
    if (!stillChosen() || ready.machineId !== machineId) return;
    // The daemon names its own machine when it knows it; it must agree.
    if (ready.daemonMachineId !== null && ready.daemonMachineId !== machineId) return;
    reached = true;
    nudge();
  });
  const stopStore = remoteStore.subscribe(() => {
    if (!stillChosen()) nudge();
  });
  try {
    restartConnection();
    const deadline = Date.now() + HOST_APPROVAL_TIMEOUT_MS;
    while (Date.now() < deadline) {
      if (!stillChosen()) return "abandoned";
      if (reached) return "approved";
      if (getAppState().connection.status === "offline") restartConnection();
      const remaining = deadline - Date.now();
      if (remaining <= 0) break;
      await new Promise<void>((resolve) => {
        const timer = setTimeout(
          () => {
            wake = null;
            resolve();
          },
          Math.min(HOST_APPROVAL_RETRY_MS, remaining),
        );
        wake = () => {
          clearTimeout(timer);
          resolve();
        };
      });
    }
    return stillChosen() && reached ? "approved" : stillChosen() ? "timedOut" : "abandoned";
  } finally {
    wake = null;
    stopReady();
    stopStore();
  }
}

/**
 * The codes differ, so something between this device and the host changed a
 * key. Nothing was pinned. Revoke this device's registration so the pairing
 * cannot be used, and sign out.
 *
 * The computer never reaches the allowlist (`verified.ts`), so it stays
 * blocked even when the revoke fails and connect still links this device.
 */
export async function rejectPairingSas(): Promise<void> {
  if (mockFixtures) {
    // A real mismatch revokes this device, and every check with it.
    patch({ sasConfirm: null, codeChecks: {}, error: { kind: "codesDiffer" } });
    return;
  }
  const client = await loadConnectClient();
  patch({ sasConfirm: null });
  let revoked = false;
  try {
    if (client) {
      await client.revokeDevice(client.device.id);
      revoked = true;
    }
  } catch (error) {
    // Signing out below still removes the local credentials.
    revoked = isDeviceRevoked(error);
  }
  if (revoked) {
    // The key was this device's registration, and connect never accepts a
    // revoked key again; the next sign-in needs a new one.
    await forgetRevokedDevice();
  } else {
    // Connect still knows this key as a live device, so keep it: the next
    // sign-in reuses that registration instead of leaving it behind.
    await signOut();
  }
  patch({
    error: { kind: "codesDiffer" },
  });
}

/**
 * Goes on with the pairing link opened before sign-in: the claim screen
 * (`/pairing`) shows its computer and permissions, then the code check.
 */
export function continuePairing(): void {
  const raw = remoteStore.getState().resumePairing;
  if (!raw) return;
  pendingPairingRaw = raw;
  patch({ resumePairing: null, error: null });
  navigate(CODE_CHECK_ROUTE);
}

/** Drops the pairing link opened before sign-in. */
export function dropResumePairing(): void {
  if (pendingPairingRaw === remoteStore.getState().resumePairing) pendingPairingRaw = null;
  patch({ resumePairing: null });
}

export function dismissPairing(): void {
  patch({ pairing: null });
}

export async function revokePairing(id: string): Promise<void> {
  if (mockFixtures) {
    patch({ pairing: null });
    return;
  }
  const client = await loadConnectClient();
  if (!client) return;
  try {
    await client.revokePairing(id);
    patch({ pairing: null, pairings: getRemoteState().pairings.filter((row) => row.id !== id) });
  } catch (error) {
    patch({ error: describe(error) });
  }
}

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

/**
 * Renames a computer through rein-connect (ADR-141), for one this device
 * can't reach: the computer takes the name when it next connects. `null`
 * gives it its host name. Resolves the name it has now; throws what
 * rein-connect answered.
 */
export async function renameMachineOnRelay(
  machineId: string,
  name: string | null,
): Promise<string> {
  let renamed: string;
  if (mockFixtures) {
    const machine = getRemoteState().machines.find((candidate) => candidate.id === machineId);
    renamed = name ?? (machine ? (mainHost(machine)?.name ?? machine.name) : machineId);
  } else {
    const client = await loadConnectClient();
    if (!client) {
      throw new RemoteFailure({ kind: "sent", text: i18n.t("shell:remoteErrors.renameSignedOut") });
    }
    renamed = (await client.renameMachine(machineId, name)).name;
  }
  applyComputerName(machineId, renamed);
  noteMachineRenamed(keyForMachine(getAppState(), machineId), renamed);
  return renamed;
}

/** Renames a device optimistically and rolls back on failure. */
export async function renameDevice(id: string, name: string): Promise<boolean> {
  const trimmed = name.trim();
  if (!trimmed) return false;
  const client = mockFixtures ? null : await loadConnectClient();
  if (!mockFixtures && !client) return false;
  const before = getRemoteState().devices.find((device) => device.id === id);
  if (!before) return false;
  const pending = { ...before, name: trimmed };
  patch({
    devices: getRemoteState().devices.map((device) => (device === before ? pending : device)),
  });
  if (!client) return true;
  try {
    const updated = await client.renameDevice(id, trimmed);
    if (currentConnectClient() !== client) return false;
    patch({
      devices: getRemoteState().devices.map((device) => (device.id === id ? updated : device)),
      device: getRemoteState().device?.id === id ? updated : getRemoteState().device,
    });
    await persistAccount(
      getRemoteState().user ?? client.user,
      getRemoteState().device ?? client.device,
    );
    return true;
  } catch (error) {
    if (currentConnectClient() !== client) return false;
    const remote = deviceActionError(error);
    patch({
      devices: getRemoteState().devices.map((device) => (device === pending ? before : device)),
      error: remote,
    });
    pushToast({
      variant: "error",
      title: i18n.t("shell:remoteToasts.renameFailed"),
      description: remoteErrorText(remote),
    });
    return false;
  }
}

/**
 * Why renaming or removing an account device failed. Since ADR-100 any app
 * signed in to the account may; a relay from before then still asks for a
 * pairing scope and its hint says to pair again, which a signed-in person
 * can't act on, so that answer gets words of its own.
 */
function deviceActionError(error: unknown): RemoteError {
  if ((error as { code?: string } | null)?.code === "scope_required") {
    return { kind: "removeDeviceRefused" };
  }
  return describe(error);
}

/** Only the relay knows which computer and apps belonged to the device
 * when it committed the removal. A reinstall can change that while we wait. */
async function applyRemoval(receipt: RemovalReceipt): Promise<void> {
  lastRemovalRead = machineReadsStarted;
  const state = getRemoteState();
  const removed = new Set(receipt.revoked_device_ids);
  const machineId = receipt.machine_id;
  if (machineId) {
    claimedMachines.delete(machineId);
    for (const claim of pendingClaims) claim.add(machineId);
    if (pendingPairing()?.payload.machineId === machineId) pendingPairingRaw = null;
  }
  if (!mockFixtures && state.device && removed.has(state.device.id)) {
    // The relay also revoked this app. Replace its key before signing out.
    await forgetRevokedDevice();
    return;
  }
  const devices = state.devices.filter((device) => !removed.has(device.id));
  const waiting = state.waiting.filter((entry) => !removed.has(entry.device_id));
  if (!machineId) {
    patch({ devices, waiting });
    return;
  }
  // Drop both lists before releasing the connection so sync cannot redial it.
  const machines = state.machines.filter((machine) => machine.id !== machineId);
  const { [machineId]: _removed, ...codeChecks } = state.codeChecks;
  patch({
    machines,
    devices,
    waiting,
    linkedMachines: state.linkedMachines.filter((machine) => machine.id !== machineId),
    pairings: state.pairings.filter((pairing) => pairing.machine_id !== machineId),
    ...(state.busy?.kind === "connecting" && state.busy.machineId === machineId
      ? { busy: null }
      : {}),
    ...(state.pairing?.machineId === machineId ? { pairing: null } : {}),
    codeChecks,
    ...(state.sasConfirm?.active.machineId === machineId ? { sasConfirm: null } : {}),
    ...(state.activeMachineId === machineId ? { active: null, activeMachineId: null } : {}),
  });
  noteMachines(machines);
  releaseMachine(machineKeyFor(machineId));
  forgetRemoteDescriptor(machineId);
  forgetSavedMachine(machineId);
  forgetMachineSessions([machineId]);
  forgetVerifiedMachine(machineId);
  void forgetSavedTarget(`machine:${machineId}`);
  addMachineBack(machineId);
  publishHostListStale();
}

/** The host map can also remove a computer with no live device row. */
export function removeMachineFromAccount(machine: MachineSummary): Promise<boolean> {
  return removeFromAccount(machine);
}

/** Account devices are managed with the app's session (ADR-100). Direct
 * pairings are managed on their computer instead (revokeDirectDevice). */
export function revokeDevice(
  id: string,
  scope: "device" | "previous-installation" = "device",
): Promise<boolean> {
  return removeFromAccount(id, scope === "previous-installation");
}

async function removeFromAccount(
  target: MachineSummary | string,
  previousInstall = false,
): Promise<boolean> {
  const { devices, machines } = getRemoteState();
  if (mockFixtures) {
    const machine =
      typeof target === "string"
        ? machines.find((entry) => entry.daemon_device_id === target)
        : target;
    if (previousInstall && machine) return false;
    const removed =
      typeof target === "string"
        ? removedWith(devices, target, machines)
        : devicesOnMachine(devices, target.id, target.daemon_device_id);
    await applyRemoval({ machine_id: machine?.id ?? null, revoked_device_ids: [...removed] });
    return true;
  }

  // Wait for confirmation. Rolling back a snapshot of all the devices would
  // resurrect a computer removed by another request while this one was out.
  let receipt: RemovalReceipt | undefined;
  let client: ConnectClient | null = null;
  try {
    client = await loadConnectClient();
    if (!client) throw new RemoteFailure({ kind: "sessionEnded" });
    if (typeof target !== "string") {
      receipt = await client.removeMachine(target.id, target.daemon_device_id);
    } else if (previousInstall) {
      receipt = await client.revokePreviousInstallation(target);
    } else {
      receipt = await client.revokeDevice(target);
    }
    if (currentConnectClient() !== client) return false;
  } catch (error) {
    if (client && currentConnectClient() !== client) return false;
    const failure = error as ConnectError;
    const oldRelay =
      (typeof target !== "string" || previousInstall) &&
      failure?.code === CONNECT_ERROR_NO_CODE &&
      (failure.status === 404 || failure.status === 405);
    pushToast({
      variant: "error",
      title:
        typeof target === "string"
          ? i18n.t("shell:remoteToasts.revokeFailed")
          : i18n.t("shell:remoteToasts.removeMachineFailed", { name: target.name }),
      description: oldRelay
        ? i18n.t("shell:remoteErrors.removeMachineUnsupported")
        : remoteErrorText(deviceActionError(error)),
    });
    return false;
  }
  pushToast({
    variant: "success",
    title:
      typeof target === "string"
        ? i18n.t("shell:remoteToasts.revoked")
        : i18n.t("shell:remoteToasts.machineRemoved", { name: target.name }),
  });
  if (receipt) {
    await applyRemoval(receipt);
  } else if (typeof target === "string") {
    // A 204 from an older relay confirms the credential only. Re-read the
    // account rather than discarding a replacement computer's saved data.
    await applyRemoval({ machine_id: null, revoked_device_ids: [target] });
    if (
      currentConnectClient() === client &&
      devices.some((device) => device.id === target && device.kind === "daemon")
    ) {
      await refresh();
    }
  }
  return true;
}

/** Lets a device waiting for approval in (ADR-121). */
export async function approveWaitingDevice(id: string): Promise<boolean> {
  if (mockFixtures) return true;
  const client = await loadConnectClient();
  if (!client) return false;
  try {
    await client.approveWaitingDevice(id);
    patch({ waiting: getRemoteState().waiting.filter((entry) => entry.device_id !== id) });
    pushToast({ variant: "success", title: i18n.t("shell:remoteToasts.approved") });
    void refresh();
    return true;
  } catch (error) {
    pushToast({
      variant: "error",
      title: i18n.t("shell:remoteToasts.approveFailed"),
      description: remoteErrorText(deviceActionError(error)),
    });
    void refresh();
    return false;
  }
}

/**
 * The switch's writes and reads for one signed-in session (one connect
 * client). Writes queued in a session go only to that session's account: a
 * new sign-in starts a new session, and what the old one still had queued is
 * dropped, never sent to whoever is signed in now.
 */
type LibrarySyncSession = {
  client: ConnectClient | null;
  /** Writes, sent one at a time, in order. */
  queue: Promise<unknown>;
  /** Writes queued or out. */
  pending: number;
  /**
   * Moves whenever a write starts or ends. A refresh that began before the
   * latest move is older than what is on screen, so its value is not applied
   * (it could undo a write that landed while it was out).
   */
  generation: number;
  /** What rein-connect last said it has, shown again when a write fails. */
  confirmed: boolean | null;
  /**
   * The newest switch revision rein-connect answered with: an answer with an
   * older one (two refreshes out at once) is not applied.
   */
  revision: number | null;
};

function newLibrarySyncSession(client: ConnectClient | null): LibrarySyncSession {
  return {
    client,
    queue: Promise.resolve(),
    pending: 0,
    generation: 0,
    confirmed: null,
    revision: null,
  };
}

let librarySyncSession = newLibrarySyncSession(null);

/** The switch session of `client`; a client signed in since starts afresh. */
function librarySyncSessionOf(client: ConnectClient | null): LibrarySyncSession {
  if (librarySyncSession.client !== client) librarySyncSession = newLibrarySyncSession(client);
  return librarySyncSession;
}

/** Whether `session` is still the one signed in. */
function librarySyncLive(session: LibrarySyncSession): boolean {
  return librarySyncSession === session && currentConnectClient() === session.client;
}

/** Notes a revision rein-connect answered with; false when it is older than one seen. */
function librarySyncRevisionIsNew(session: LibrarySyncSession, revision: unknown): boolean {
  if (typeof revision !== "number") return true;
  if (session.revision !== null && revision < session.revision) return false;
  session.revision = revision;
  return true;
}

/**
 * The switch as `/v1/me` reports it, for a refresh that began at generation
 * `read`, worked out at the moment it is put on screen. Absent, the relay
 * predates the switch: it always syncs and offers no switch. Present, it is
 * what rein-connect has, and it is shown, unless a write is waiting, one
 * started or ended since the read began, or rein-connect already answered
 * with a newer revision: then what is on screen is newer.
 */
function librarySyncFromMe(
  session: LibrarySyncSession,
  me: ConnectMeResponse,
  read: number,
): Pick<RemoteState, "librarySyncSupported"> & Partial<Pick<RemoteState, "librarySync">> {
  const value = me.library_sync;
  if (typeof value !== "boolean") {
    if (session.pending > 0) return { librarySyncSupported: false };
    session.confirmed = null;
    return { librarySyncSupported: false, librarySync: true };
  }
  if (session.pending > 0 || read !== session.generation) {
    return { librarySyncSupported: true };
  }
  if (!librarySyncRevisionIsNew(session, me.library_sync_revision)) {
    return { librarySyncSupported: true };
  }
  session.confirmed = value;
  return { librarySyncSupported: true, librarySync: value };
}

/**
 * The account's "Sync skills and MCP servers" (ADR-135). Every machine
 * follows it: rein-connect tells each one, and off stops their sync.
 *
 * Offered only where the relay has the switch. Quick flips are written one
 * after another in the order they were made, so the last one the person
 * made is the one rein-connect keeps. A write counts only when rein-connect
 * answers with what it stored; once the last write in line is done, the
 * switch shows that (or, after a failure, what it last confirmed). Writes
 * belong to the session they were made in: after a sign-out or another
 * sign-in, what is still queued is dropped.
 */
export function setLibrarySync(on: boolean): Promise<boolean> {
  if (getRemoteState().librarySyncSupported !== true) return Promise.resolve(false);
  const session = librarySyncSessionOf(currentConnectClient());
  if (session.pending === 0 && session.confirmed === null) {
    session.confirmed = getRemoteState().librarySync;
  }
  session.pending += 1;
  session.generation += 1;
  patch({ librarySync: on });
  const write = session.queue
    .then(() => writeLibrarySync(session, on))
    .finally(() => {
      session.pending -= 1;
      session.generation += 1;
    });
  session.queue = write.catch(() => undefined);
  return write;
}

async function writeLibrarySync(session: LibrarySyncSession, on: boolean): Promise<boolean> {
  if (mockFixtures) return true;
  // Signed out, or into another account, since this was queued.
  const client = session.client;
  if (!client || !librarySyncLive(session)) return false;
  let failure: unknown = null;
  try {
    const stored = await client.setLibrarySync(on);
    if (!librarySyncLive(session)) return false;
    if (typeof stored?.library_sync !== "boolean") {
      // Not a relay with the switch: nothing was stored.
      throw new Error(i18n.t("shell:remoteErrors.librarySyncNotConfirmed"));
    }
    librarySyncRevisionIsNew(session, stored.revision);
    session.confirmed = stored.library_sync;
    if (session.pending === 1) patch({ librarySync: stored.library_sync });
    return stored.library_sync === on;
  } catch (error) {
    failure = error;
  }
  if (!librarySyncLive(session)) return false;
  if (session.pending === 1 && session.confirmed !== null) {
    patch({ librarySync: session.confirmed });
  }
  pushToast({
    variant: "error",
    title: i18n.t("shell:remoteToasts.settingFailed"),
    description: remoteErrorText(deviceActionError(failure)),
  });
  return false;
}

/** The account's "require approval for new devices" (ADR-121). */
export async function setRequireDeviceApproval(on: boolean): Promise<boolean> {
  const before = getRemoteState().requireDeviceApproval;
  patch({ requireDeviceApproval: on });
  if (mockFixtures) return true;
  const client = await loadConnectClient();
  if (!client) {
    patch({ requireDeviceApproval: before });
    return false;
  }
  try {
    await client.setRequireDeviceApproval(on);
    return true;
  } catch (error) {
    patch({ requireDeviceApproval: before });
    pushToast({
      variant: "error",
      title: i18n.t("shell:remoteToasts.settingFailed"),
      description: remoteErrorText(deviceActionError(error)),
    });
    return false;
  }
}

export { pathsFor };
