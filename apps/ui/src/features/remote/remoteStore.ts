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
} from "@/features/notifications/devicePush";
import type {
  ConnectDevice,
  ConnectDeviceKind,
  ConnectUser,
  DeviceRegistration,
  MachineSummary,
  PairingInfo,
  PairScope,
  ProviderInfo,
} from "@/gen";
import { MOCK_ALLOWED, readBootConfig } from "@/lib/client/config";
import { rotateDeviceIdentity } from "@/lib/client/secure";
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
import { APP_REDIRECT, isAppProtocol } from "@/lib/legacy";
import { parsePairingUrl } from "@/lib/platform/pairingUrl";
import { takeConnectPair, takeOidcCallback } from "@/lib/platform/pending";
import {
  readSessionState,
  removeSessionState,
  writeSessionState,
} from "@/lib/platform/sessionState";
import { listenOnShell } from "@/lib/platform/tauri";
import {
  getState as getAppState,
  navigate,
  onConnectionReady,
  pushToast,
  restartConnection,
} from "@/lib/store/appStore";
import {
  type ActiveRemote,
  clearActiveRemote,
  onActiveRemoteChange,
  pathsFor,
  readActiveRemote,
  writeActiveRemote,
} from "./active";
import {
  base64UrlToHex,
  ConnectClient,
  clearCredentials,
  completeLogin,
  deviceRegistration,
  isDeviceRevoked,
  type LinkedMachines,
  listProviders,
  normalizeTokens,
  onDeviceRevoked,
  pollDeviceGrant,
  type RemoteCredentials,
  readCredentials,
  startDeviceGrant,
  startLogin,
  writeCredentials,
} from "./connect";
import { mockOffer, offerFromCreate, type PairingOffer } from "./pairingOffer";
import { DEFAULT_PAIR_SCOPES, isPairScope, orderedScopes } from "./pairingScopes";
import { type RemoteError, RemoteFailure, remoteErrorText, toRemoteError } from "./remoteError";
import {
  currentConnectClient,
  loadConnectClient,
  resetConnectSession,
  setConnectClient,
} from "./session";
import {
  noteMachineSwitch,
  noteMachines,
  noteReadSettled,
  onMachineRefused,
  resetSwitchGate,
} from "./switchGate";
import {
  clearUnverifiedClaims,
  clearVerifiedClaim,
  newClaimId,
  onUnverifiedChange,
  recordUnverifiedClaim,
  removeUnverifiedClaim,
  setClaimAside,
  type UnverifiedClaim,
  type UnverifiedClaims,
  unverifiedClaims,
  updateUnverifiedClaim,
} from "./unverified";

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
   * Computers claimed with this device whose code was not compared, by id
   * (`unverified.ts`). It outlives `sasConfirm`, the check on screen: picking
   * one of them never saves it (`pendingCodeCheckFor`).
   */
  unverified: UnverifiedClaims;
  /**
   * A rein-connect pairing link opened while signed out. It is kept so the
   * claim can go on once the person signs in (Add a computer offers it).
   */
  resumePairing: string | null;
  busy: RemoteBusy | null;
  /** A kind, worded by the component that shows it (`remoteErrorText`). */
  error: RemoteError | null;
  lastSyncAt: number | null;
};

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
export const DEFAULT_CONNECT_URL = "https://rein.spwnd.dev";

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
    machines: [],
    linkedMachines: [],
    linkedSupported: null,
    pairings: [],
    activeMachineId: active?.machineId ?? null,
    active,
    login: null,
    pairing: null,
    sasConfirm: null,
    unverified: unverifiedClaims(),
    resumePairing: null,
    busy: null,
    error: null,
    lastSyncAt: null,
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

// The unverified claims have one record too (`unverified.ts`); every write
// lands here at once, so a pick in flight sees a claim the moment it exists.
onUnverifiedChange((unverified) => {
  const state = remoteStore.getState();
  if (state.unverified === unverified) return;
  remoteStore.setState({ ...state, unverified });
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
  remoteStore.setState({ ...remoteStore.getState(), ...next });
}

function describe(error: unknown): RemoteError {
  return toRemoteError(error);
}

function defaultDeviceName(): string {
  const platform = shellKind();
  const ua = typeof navigator === "undefined" ? "" : navigator.userAgent;
  const browser = /Firefox\//.test(ua)
    ? "Firefox"
    : /Edg\//.test(ua)
      ? "Edge"
      : /Chrome\//.test(ua)
        ? "Chrome"
        : /Safari\//.test(ua)
          ? "Safari"
          : platform === "desktop"
            ? "Desktop"
            : "Browser";
  return `rein · ${browser}`;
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
export function initializeRemote(): void {
  if (booted) return;
  booted = true;

  const config = readBootConfig();
  if (isDemoMode()) {
    // Demo mode (ADR-069): a signed-in sample account with one computer, all
    // on this device. No credentials are read and no relay is asked.
    mockFixtures = true;
    const ua = typeof navigator === "undefined" ? "" : navigator.userAgent;
    const device: ConnectDevice = {
      ...mockDevice("demo-this-device", defaultDeviceName(), deviceKind()),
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
      devices: [mockDevice("demo-daemon", "atlas", "daemon"), device],
      machines: mockMachines("empty"),
      linkedMachines: mockMachines("empty"),
      linkedSupported: true,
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
        mockDevice("mock-daemon", "atlas", "daemon"),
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
    patch({ phase: "signed_out" });
    enterDemoMode(null);
    return;
  }

  // The OIDC provider redirects to /auth/callback with a code; finish it before
  // any other boot work so a reload lands back on the thread route.
  void finishRedirectCallback();

  void (async () => {
    try {
      const credentials = await readCredentials();
      if (!credentials) {
        // No account, no switches to wait for.
        noteReadSettled();
        patch({ phase: "signed_out", connectUrl: initialConnectUrl() });
        return;
      }
      setConnectClient(new ConnectClient(credentials));
      patch({
        phase: "signed_in",
        connectUrl: credentials.connectUrl,
        user: credentials.user,
        device: credentials.device,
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

  if (typeof window !== "undefined") {
    window.addEventListener("rein-connect-pair", (event) => {
      const detail = (event as CustomEvent<unknown>).detail;
      if (typeof detail === "string") void pairMachine(detail);
    });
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
  if (window.location.pathname !== "/auth/callback") return;
  const params = new URLSearchParams(window.location.search);
  const returnTo = await finishCallback(params);
  try {
    if (returnTo && returnTo !== "/auth/callback") {
      // Reloading is deliberate: the app booted on the callback route and its
      // router already read that path. A fresh load returns to the route the
      // person left, with the new credentials already in the secret store.
      window.location.replace(returnTo);
      return;
    }
    window.history.replaceState({}, "", "/");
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

/** Replays a cold-start deep link that arrived before React mounted. */
async function consumePendingDeepLinks(): Promise<void> {
  const pair = takeConnectPair();
  const oidc = takeOidcCallback();
  if (oidc) await finishCallback(new URLSearchParams(oidc), { deepLink: true });
  if (pair) await pairMachine(pair);
}

/** Connect machines whose resume tickets were issued to the current key. */
function knownMachineIds(): string[] {
  const state = remoteStore.getState();
  const ids = new Set([...state.machines, ...state.linkedMachines].map((machine) => machine.id));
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
    // Read before sign-out forgets the active machine.
    const machineIds = knownMachineIds();
    // Connect dropped every link this device held with its registration, so
    // no claim of it is left to compare.
    clearUnverifiedClaims();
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
  try {
    const [me, machines, linked, pairings] = await Promise.all([
      client.me(),
      client.machines(),
      // This device's links decide which machines can appear in presence
      // rows; the full list feeds the machine picker. Presence is an extra: a
      // proof or relay failure here must not throw away the account refresh.
      client.linkedMachines().catch(() => null as LinkedMachines | null),
      client.listPairings().catch(() => [] as PairingInfo[]),
    ]);
    // The session ended while these were in flight (a revocation noticed by
    // one of them, or a sign-out). Writing this answer now would put a
    // signed-out store back to signed in with no credentials behind it.
    if (currentConnectClient() !== client) return false;
    const device =
      me.devices.find((candidate) => candidate.id === client.device.id) ?? client.device;
    const fresh = machineReadIsFresh(read);
    if (fresh) noteMachines(machines);
    patch({
      phase: "signed_in",
      user: me.user,
      device,
      devices: me.devices,
      ...(fresh ? machinesPatch(machines, linked) : {}),
      pairings,
      activeMachineId: remoteStore.getState().activeMachineId,
      lastSyncAt: Date.now(),
      error: null,
    });
    if (fresh) leaveSwitchedOffMachine();
    return true;
  } catch (error) {
    // Same as above: a session that already ended has no error to show.
    if (currentConnectClient() !== client) return false;
    patch({ error: describe(error) });
    return false;
  }
}

// ---------------------------------------------------------------------------
// Host switches (ADR-057)
// ---------------------------------------------------------------------------

/** How often the machine list is re-read while the page is in view. */
const MACHINE_SYNC_MS = 30_000;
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
let switchChanges = 0;

type MachineRead = { seq: number; switchChanges: number };

function startMachineRead(): MachineRead {
  machineReadsStarted += 1;
  return { seq: machineReadsStarted, switchChanges };
}

function machineReadIsFresh(read: MachineRead): boolean {
  if (read.seq < machineReadApplied || read.switchChanges !== switchChanges) return false;
  machineReadApplied = read.seq;
  return true;
}

/** The machine fields of a fresh read, with this device's pending switches kept. */
function machinesPatch(
  machines: MachineSummary[],
  linked: LinkedMachines | null,
): Partial<RemoteState> {
  return {
    machines: withPendingSwitches(machines),
    // A failed presence request keeps the last known answer rather than
    // claiming the relay dropped its filter.
    ...(linked === null
      ? {}
      : {
          linkedMachines: withPendingSwitches(linked.machines),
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
 * from another device. This is the same clean disconnect as Disconnect, and it
 * also keeps a saved choice from reconnecting to it on the next start.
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
    forgetMachine();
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
    // A newer read or a switch flipped here since this one started already
    // says more; this answer would only take it back.
    if (!machineReadIsFresh(read)) return true;
    noteMachines(machines);
    patch({ ...machinesPatch(machines, linked), lastSyncAt: Date.now() });
    leaveSwitchedOffMachine();
    return true;
  } catch {
    // A failed background read keeps the last answer; Settings shows errors.
    return false;
  }
}

let machineSyncStarted = false;
let lastMachineSync = 0;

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
    void refreshMachines();
  };
  const timer = setInterval(tick, MACHINE_SYNC_MS);
  // A shell without the page events (a test harness) still gets the timer.
  if (typeof window.addEventListener === "function") {
    window.addEventListener("focus", tick);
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
        enabled ? "settings:hosts.switch.enableFailed" : "settings:hosts.switch.disableFailed",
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
  return `${window.location.origin}/auth/callback`;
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
  const register = () => deviceRegistration(deviceKind(), defaultDeviceName());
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
  // A browser sign-in left open is over; its tab must not sign in later.
  clearPendingLogin();
  patch({ phase: "signing_in", busy: { kind: "requestingCode" }, error: null });
  try {
    const start = await startWithUsableKey((device) =>
      startDeviceGrant(state.connectUrl, provider, device),
    );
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
    patch({ phase: "error", busy: null, error: describe(error) });
    return null;
  }
}

async function pollLogin(login: DeviceCodeLogin, intervalSecs: number): Promise<void> {
  let interval = Math.max(1, intervalSecs);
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
      patch({ phase: "error", busy: null, error: describe(error) });
      return;
    }
    if (!current()) return;
    switch (result.status) {
      case "approved":
        if (result.tokens && result.user && result.device) {
          await establish(connectUrl, result.tokens, result.user, result.device);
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

/** Forgets the connect session and the active machine, and returns to local. */
function endLocalSession(): void {
  resetConnectSession();
  clearActiveRemote();
  resetSwitchGate();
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
    pushToast({ variant: "success", title: i18n.t("settings:account.delete.done") });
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
  pushToast({ variant: "success", title: i18n.t("settings:account.delete.done") });
  return { ok: true };
}

// ---------------------------------------------------------------------------
// Machines
// ---------------------------------------------------------------------------

function daemonKeyFor(machine: MachineSummary, devices: ConnectDevice[]): string {
  const daemon = devices.find(
    (device) => device.kind === "daemon" && device.machine_id === machine.id,
  );
  const key = daemon?.noise_static_public_key;
  if (!key) {
    throw new RemoteFailure({ kind: "noNoiseKey", params: { name: machine.name } });
  }
  return base64UrlToHex(key);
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
 * Whether this device may open a session to a machine on its account.
 *
 * The account lists every machine, but rein-connect only opens a session to a
 * machine this device is linked to (`machine_forbidden`, "this device is not
 * paired with the machine"); the daemon's allowlist refuses an unknown key
 * over the LAN or Tailscale too. A link comes from a claimed pairing (QR or
 * code) that the host confirmed. `unknown` when the relay's linked list has
 * not been read, or the relay is too old to filter: the relay decides then.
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
 * - `unpaired`: rein-connect says this device is not linked to it, so the
 *   relay would refuse the session; the way in is a pairing made on it.
 * - `unconfirmed`: the link could not be checked (the request failed twice,
 *   or a claim stayed on its way too long), so nothing was saved; the person
 *   can retry, or pair to be sure.
 * - `codeCheck`: a claim with it was never compared, so the pick went back to
 *   its code check (`returnToCodeCheck`) instead.
 * - `pairAgain`: a claim with it was never compared and its code cannot be
 *   shown again here, so nothing was saved; the way in is a new pairing.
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
 * Why picking a machine goes to its code check instead of using it, or null.
 *
 * - `shown`: the code check on screen (or the one waiting for the host's
 *   approval) is this machine's.
 * - `resumable`: a claim with it was never compared (`unverified.ts`), and
 *   this device can open its code check again.
 * - `stale`: a claim with it was never compared, but its code cannot be shown
 *   again here (another device key or relay, or no code was derived): the
 *   code must be compared first, which takes a new pairing.
 *
 * Claiming already links this device on the relay, so the linked list is no
 * proof the code was compared: while this is not null, picking the machine
 * never makes it the one in use. The Add screen's rows and its "Finish
 * pairing with" note read the same answer.
 */
export type PendingCodeCheck =
  | { kind: "shown"; check: SasConfirm }
  | { kind: "resumable"; claim: UnverifiedClaim }
  | { kind: "stale"; claim: UnverifiedClaim };

export function pendingCodeCheckFor(
  state: Pick<RemoteState, "sasConfirm" | "unverified" | "device" | "connectUrl">,
  machineId: string,
): PendingCodeCheck | null {
  const shown = state.sasConfirm;
  if (shown && shown.active.machineId === machineId) return { kind: "shown", check: shown };
  const claim = state.unverified[machineId];
  if (!claim) return null;
  return claimResumable(state, claim) ? { kind: "resumable", claim } : { kind: "stale", claim };
}

/**
 * Whether a recorded claim's code check can be shown again: its code was
 * derived, for this device's key, on the relay this device is signed in to.
 */
function claimResumable(
  state: Pick<RemoteState, "device" | "connectUrl">,
  claim: UnverifiedClaim,
): boolean {
  return (
    claim.sas !== null &&
    claim.deviceId !== null &&
    state.device?.id === claim.deviceId &&
    sameConnectUrl(claim.active.connectUrl, state.connectUrl)
  );
}

function sameConnectUrl(a: string, b: string): boolean {
  return a.replace(/\/+$/, "") === b.replace(/\/+$/, "");
}

/** The code check a recorded claim had, under a new attempt. */
function checkFromClaim(claim: UnverifiedClaim, attempt: number): SasConfirm {
  return newCodeCheck(
    {
      sas: claim.sas ?? "",
      machineName: claim.active.machineName,
      active: claim.active,
      method: claim.method,
    },
    attempt,
  );
}

/**
 * Sends a pick of `machineId` back to its code check when it has one that
 * was never compared: the one on screen, or the recorded claim's, reopened.
 * `pairAgain` when the claim's code cannot be shown again; null when there is
 * nothing to compare. Nothing here saves or dials the machine.
 */
export function returnToCodeCheck(machineId: string): "codeCheck" | "pairAgain" | null {
  const pending = pendingCodeCheckFor(remoteStore.getState(), machineId);
  if (!pending) return null;
  if (pending.kind === "stale") return "pairAgain";
  if (pending.kind === "resumable") {
    // A check reopened is a new attempt: an older one still waiting ends.
    patch({ sasConfirm: checkFromClaim(pending.claim, beginAttempt()) });
    setClaimAside(machineId, false);
  }
  openCodeCheck();
  return "codeCheck";
}

/**
 * Claims whose request is on its way. A claim links this device on the relay
 * before the response says which machine it was; a pick waits for them to
 * settle (and record what they claimed) before it decides.
 */
const claimsInFlight = new Set<Promise<unknown>>();

function trackClaim<T>(claim: Promise<T>): Promise<T> {
  const settled = claim.then(
    () => undefined,
    () => undefined,
  );
  claimsInFlight.add(settled);
  void settled.then(() => claimsInFlight.delete(settled));
  return claim;
}

const CLAIM_WAIT_MS = 15_000;

/**
 * Waits for every claim on its way to settle; false when one is still on its
 * way after `CLAIM_WAIT_MS`. A pick then saves nothing: the claim may be with
 * the very machine picked.
 */
async function claimsSettled(): Promise<boolean> {
  if (claimsInFlight.size === 0) return true;
  const deadline = Date.now() + CLAIM_WAIT_MS;
  while (claimsInFlight.size > 0) {
    const left = deadline - Date.now();
    if (left <= 0) return false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([
      Promise.all([...claimsInFlight]),
      new Promise((resolve) => {
        timer = setTimeout(resolve, left);
      }),
    ]);
    clearTimeout(timer);
  }
  return true;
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

/** What a pick that went back to its code check comes to, with its toast. */
function pickBackToCheck(
  machineId: string,
  quiet: boolean,
): Extract<MachinePick, "codeCheck" | "pairAgain"> | null {
  const back = returnToCodeCheck(machineId);
  if (back === "pairAgain" && !quiet) {
    const claim = remoteStore.getState().unverified[machineId];
    compareFirstToast(claim?.active.machineName ?? machineId);
  }
  return back;
}

/**
 * Whether this device is linked to a machine, asking rein-connect again when
 * the last answer is missing. A machine is never saved on a guess: until the
 * relay has said, the answer is `unknown`, and an old relay that cannot
 * filter (`supported: false`) leaves the decision to the relay.
 */
async function confirmLink(
  client: ConnectClient,
  machineId: string,
): Promise<"linked" | "unlinked" | "unknown" | "unsupported"> {
  const known = machineLink(remoteStore.getState(), machineId);
  if (known !== "unknown") return known;
  const linked = await client.linkedMachines().catch(() => null as LinkedMachines | null);
  if (linked === null) return "unknown";
  if (currentConnectClient() === client) {
    patch({
      linkedMachines: withPendingSwitches(linked.machines),
      linkedSupported: linked.supported,
    });
  }
  if (!linked.supported) return "unsupported";
  return linked.machines.some((machine) => machine.id === machineId) ? "linked" : "unlinked";
}

/**
 * Picks a machine discovered through `/v1/machines`: checks this device may
 * open a session to it, saves it as the machine in use, and dials it.
 *
 * `quiet` leaves the not-paired and not-confirmed outcomes to the caller,
 * which shows its own way into pairing (Add a computer); every other caller
 * gets a toast that names the way.
 */
export async function pickMachine(
  machineId: string,
  { quiet = false }: { quiet?: boolean } = {},
): Promise<MachinePick> {
  // Every way of picking a machine comes through here, so a code that was
  // never compared with it always wins over an ordinary selection.
  const back = pickBackToCheck(machineId, quiet);
  if (back) return back;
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
    // The mock relay has no linked list to ask again: what it said stands.
    const link = known ? machineLink(remoteStore.getState(), machineId) : "linked";
    if (known && link === "unlinked") {
      if (!quiet) notPairedToast(known.name);
      return "unpaired";
    }
    if (link === "unknown" || !(await claimsSettled())) return "unconfirmed";
    const late = pickBackToCheck(machineId, quiet);
    if (late) return late;
    patch({ activeMachineId: machineId });
    return "connected";
  }
  const client = await loadConnectClient();
  const machine = remoteStore.getState().machines.find((candidate) => candidate.id === machineId);
  if (!client || !machine) {
    pushToast({ variant: "error", title: i18n.t("sidebar:hosts.toasts.machineGone") });
    return "failed";
  }
  patch({ busy: { kind: "connecting", machineId, machineName: machine.name } });
  const link = await confirmLink(client, machineId);
  if (link === "unlinked" || link === "unknown") {
    // Saving it would only end in the relay refusing the session, or in a
    // guess; the way in is a pairing made on that machine.
    patch({ busy: null });
    if (!quiet) {
      if (link === "unlinked") notPairedToast(machine.name);
      else {
        pushToast({
          variant: "error",
          title: i18n.t("sidebar:hosts.toasts.machineLinkUnknown", { name: machine.name }),
          description: i18n.t("sidebar:hosts.toasts.machineNotPairedHow", {
            command: "reind pair",
          }),
        });
      }
    }
    return link === "unlinked" ? "unpaired" : "unconfirmed";
  }
  try {
    const me = await client.me();
    // A claim on its way may be with this machine: it is recorded the moment
    // its answer arrives, so wait for that, then ask again. Nothing awaits
    // between this answer and the save below.
    if (!(await claimsSettled())) {
      patch({ busy: null });
      if (!quiet) {
        pushToast({
          variant: "error",
          title: i18n.t("sidebar:hosts.toasts.machineLinkUnknown", { name: machine.name }),
        });
      }
      return "unconfirmed";
    }
    const late = pickBackToCheck(machineId, quiet);
    if (late) {
      patch({ busy: null });
      return late;
    }
    const active = activeFor(client.connectUrl, machine, me.devices);
    writeActiveRemote(active);
    patch({ active, activeMachineId: machineId, busy: null, error: null });
    restartConnection();
    return "connected";
  } catch (error) {
    patch({ busy: null, error: describe(error) });
    pushToast({
      variant: "error",
      title: i18n.t("sidebar:hosts.toasts.selectFailed"),
      description: remoteErrorText(describe(error)),
    });
    return "failed";
  }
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
 * use. A machine with an unfinished code check opens that check instead and
 * resolves false.
 */
export async function activateMachine(machineId: string): Promise<boolean> {
  return (await pickMachine(machineId)) === "connected";
}

/** Stops using the remote machine and returns to whatever local session exists. */
export function forgetMachine(): void {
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
 * was pinned or saved before "They match". The claim stays recorded
 * (`unverified.ts`): the relay already links this device, so its computer
 * still cannot be picked without comparing the code; Add a computer just
 * stops offering it. A check already waiting for the host's approval is
 * kept: its computer is saved and dialing.
 *
 * `machineId` sets aside a recorded claim that is not on screen.
 */
export function setAsideCodeCheck(machineId?: string): void {
  const pending = remoteStore.getState().sasConfirm;
  const target = machineId ?? pending?.active.machineId;
  if (pending && pending.active.machineId === target) {
    if (pending.waiting) return;
    patch({ sasConfirm: null });
  }
  if (target) setClaimAside(target, true);
}

export type ConnectPairingPayload = {
  connectUrl: string;
  machineId: string;
  daemonNoiseKey: string;
  expiresAt: number;
  /** What the host says it will grant. Display only; connect enforces. */
  scopes: PairScope[];
  raw: string;
};

let pendingPairingRaw: string | null = null;

/** The pairing link this device scanned, for the pairing screen to confirm. */
export function pendingPairing(): { raw: string; payload: ConnectPairingPayload } | null {
  if (!pendingPairingRaw) return null;
  const payload = parseConnectPairing(pendingPairingRaw);
  return payload ? { raw: pendingPairingRaw, payload } : null;
}

/** A daemon's X25519 Noise key: 32 bytes, 64 hex digits. */
const NOISE_KEY_HEX = /^[0-9a-f]{64}$/;

/** The daemon key in a pairing QR, or null when it is not a whole key. */
function pairingNoiseKey(key: string): string | null {
  try {
    const hex = base64UrlToHex(key);
    return NOISE_KEY_HEX.test(hex) ? hex : null;
  } catch {
    return null;
  }
}

/**
 * Parses `rein://pair?c=...&m=...&k=...&s=...&e=...`, the one decoder for a
 * rein-connect pairing link. A link it returns null for is never claimed: a
 * truncated daemon key would only produce a code that cannot match.
 */
export function parseConnectPairing(raw: string): ConnectPairingPayload | null {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (!isAppProtocol(url.protocol) || url.hostname !== "pair") return null;
  const connectUrl = url.searchParams.get("c");
  const machineId = url.searchParams.get("m");
  const key = url.searchParams.get("k");
  const expires = Number(url.searchParams.get("e") ?? "0");
  if (!connectUrl || !machineId || !key || !/^https?:\/\//i.test(connectUrl)) return null;
  const daemonNoiseKey = pairingNoiseKey(key);
  if (!daemonNoiseKey) return null;
  return {
    connectUrl,
    machineId,
    daemonNoiseKey,
    expiresAt: expires * 1_000,
    scopes: orderedScopes((url.searchParams.get("p") ?? "").split(",").filter(isPairScope)),
    raw,
  };
}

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
  if (payload.expiresAt > 0 && payload.expiresAt < Date.now()) {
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
    claimed({ active, method: "qr", sas: "1234 5678 9012", attempt, claimId: newClaimId() });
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
  const done = claimBusy();
  // The QR names its machine and key, so the claim is recorded before it is
  // sent: an answer lost on the way back must not leave a link nobody knows
  // of. A refusal from connect removes it again.
  const claimId = newClaimId();
  const deviceId = client.device.id;
  recordUnverifiedClaim({
    active: {
      connectUrl: client.connectUrl,
      machineId: payload.machineId,
      machineName:
        remoteStore.getState().machines.find((machine) => machine.id === payload.machineId)?.name ??
        payload.machineId,
      daemonNoiseKey: payload.daemonNoiseKey,
      addresses: [],
      online: true,
      relay: true,
    },
    method: "qr",
    sas: null,
    deviceId,
    claimId,
    setAside: false,
  });
  try {
    const answer = await trackClaim(
      client.claimPairing(raw, defaultDeviceName()).then((claim) => {
        const machine = claim.machine;
        // The daemon's key in the QR is authoritative for the first handshake.
        updateUnverifiedClaim(claimId, (recorded) => ({
          ...recorded,
          active: {
            ...recorded.active,
            machineName: machine.name,
            addresses: machine.addresses,
            online: machine.online,
          },
        }));
        return claim;
      }),
    ).catch((error: unknown) => {
      // Connect answered and refused: nothing was linked.
      if (refusedByConnect(error)) removeUnverifiedClaim(claimId);
      throw error;
    });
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
    // The relay only announced this device to the host; the host keeps it
    // pending until a person compares the code. Derive it from the key the QR
    // pinned, not from anything connect could have substituted.
    const sas = await client.pairingSas(payload.daemonNoiseKey);
    claimed({ active, method: "qr", sas, attempt, claimId, deviceId });
    return false;
  } catch (error) {
    if (!isLatestAttempt(attempt)) return false;
    patch({ error: describe(error) });
    pushToast({
      variant: "error",
      title: i18n.t("pairing:errors.claimFailed"),
      description: remoteErrorText(describe(error)),
    });
    return false;
  } finally {
    done();
  }
}

let claimsBusy = 0;

/**
 * Shows the claim's spinner until every claim begun has ended, so a claim
 * that a newer one superseded neither leaves it spinning nor stops the newer
 * one's. Returns the end of this claim.
 */
function claimBusy(): () => void {
  claimsBusy += 1;
  patch({ busy: { kind: "claimingPairing" }, error: null });
  let ended = false;
  return () => {
    if (ended) return;
    ended = true;
    claimsBusy -= 1;
    if (claimsBusy === 0 && remoteStore.getState().busy?.kind === "claimingPairing") {
      patch({ busy: null });
    }
  };
}

/** Whether connect answered a request and refused it (so it did nothing). */
function refusedByConnect(error: unknown): boolean {
  const status = (error as { status?: unknown } | null)?.status;
  return typeof status === "number" && status >= 400 && status < 500;
}

/**
 * A claim produced its code. The claim is recorded with it whatever happens
 * next; the code check opens only while the claim's attempt is the newest,
 * so a claim that a newer one superseded never covers that one's check.
 */
function claimed({
  active,
  method,
  sas,
  attempt,
  claimId,
  deviceId = remoteStore.getState().device?.id ?? null,
}: {
  active: ActiveRemote;
  method: "qr" | "code";
  sas: string;
  attempt: number;
  claimId: string;
  deviceId?: string | null;
}): void {
  // The mock relay links nothing, and the demo must leave nothing behind
  // that would outlive it (ADR-069).
  if (!mockFixtures) {
    recordUnverifiedClaim({ active, method, sas, deviceId, claimId, setAside: false });
  }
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
    patch({ pairing: offerFromCreate(created, ttlMs), busy: null });
    if (previous) void client.revokePairing(previous.id).catch(() => undefined);
  } catch (error) {
    patch({ busy: null, error: describe(error) });
    pushToast({
      variant: "error",
      title: i18n.t("settings:devices.toasts.pairingFailed"),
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
    claimed({ active, method: "code", sas: "1234 5678 9012", attempt, claimId: newClaimId() });
    return false;
  }
  const client = await loadConnectClient();
  if (!client) {
    patch({ error: { kind: "signInToType" } });
    return false;
  }
  const done = claimBusy();
  const claimId = newClaimId();
  const deviceId = client.device.id;
  try {
    // A typed code names no machine, so the claim is recorded the moment its
    // answer does; a pick in flight waits for that (`claimsSettled`).
    const answer = await trackClaim(
      client.claimPairingCode(code, defaultDeviceName()).then((claim) => {
        // A key that does not decode still leaves a link: it is recorded
        // without one, so its machine stays blocked until it is paired again.
        let recordedKey = "";
        try {
          recordedKey = base64UrlToHex(claim.daemon_noise_public_key);
        } catch {
          // Recorded without a key or code; the claim fails below.
        }
        recordUnverifiedClaim({
          active: {
            connectUrl: client.connectUrl,
            machineId: claim.machine.id,
            machineName: claim.machine.name,
            daemonNoiseKey: recordedKey,
            addresses: claim.machine.addresses,
            online: claim.machine.online,
            relay: true,
          },
          method: "code",
          sas: null,
          deviceId,
          claimId,
          setAside: false,
        });
        return claim;
      }),
    );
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
    const sas = await client.pairingSas(daemonNoiseKey);
    claimed({ active, method: "code", sas, attempt, claimId, deviceId });
    return false;
  } catch (error) {
    if (!isLatestAttempt(attempt)) return false;
    patch({ error: describe(error) });
    return false;
  } finally {
    done();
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
 * "They match" is the code compared: the claim's record (`unverified.ts`) is
 * cleared here, for this daemon key, and its computer may be picked again.
 */
export async function confirmPairingSas(): Promise<boolean> {
  const pending = remoteStore.getState().sasConfirm;
  if (!pending || pending.waiting) return false;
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
  clearVerifiedClaim(pending.active.machineId, pending.active.daemonNoiseKey);
  if (mockFixtures) {
    writeActiveRemote(pending.active);
    patch({
      active: pending.active,
      activeMachineId: pending.active.machineId,
      sasConfirm: null,
    });
    pushToast({
      variant: "success",
      title: i18n.t("pairing:toasts.paired", { name: pending.machineName }),
    });
    navigate({ kind: "inbox" });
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
  pushToast({
    variant: "success",
    title: i18n.t("pairing:toasts.paired", { name: pending.machineName }),
  });
  navigate({ kind: "inbox" });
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
  const stop = onConnectionReady((ready) => {
    if (!stillChosen() || ready.machineId !== machineId) return;
    // The daemon names its own machine when it knows it; it must agree.
    if (ready.daemonMachineId !== null && ready.daemonMachineId !== machineId) return;
    reached = true;
  });
  try {
    restartConnection();
    const deadline = Date.now() + HOST_APPROVAL_TIMEOUT_MS;
    while (Date.now() < deadline) {
      if (!stillChosen()) return "abandoned";
      if (reached) return "approved";
      if (getAppState().connection.status === "offline") restartConnection();
      await new Promise((resolve) => setTimeout(resolve, HOST_APPROVAL_RETRY_MS));
    }
    return stillChosen() && reached ? "approved" : stillChosen() ? "timedOut" : "abandoned";
  } finally {
    stop();
  }
}

/**
 * The codes differ, so something between this device and the host changed a
 * key. Nothing was pinned. Revoke this device's registration so the pairing
 * cannot be used, and sign out.
 *
 * Revoked, the device's claims go with it (`forgetRevokedDevice`). When the
 * revoke fails, the claim stays recorded: connect still links this device,
 * so its computer must not become pickable by being rejected.
 */
export async function rejectPairingSas(): Promise<void> {
  if (mockFixtures) {
    // A real mismatch revokes this device, and every claim with it.
    clearUnverifiedClaims();
    patch({ sasConfirm: null, error: { kind: "codesDiffer" } });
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

/** Renames a device optimistically and rolls back on failure. */
export async function renameDevice(id: string, name: string): Promise<boolean> {
  const trimmed = name.trim();
  if (!trimmed) return false;
  const before = getRemoteState().devices;
  patch({
    devices: before.map((device) => (device.id === id ? { ...device, name: trimmed } : device)),
  });
  if (mockFixtures) return true;
  const client = await loadConnectClient();
  if (!client) return false;
  try {
    const updated = await client.renameDevice(id, trimmed);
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
    patch({ devices: before, error: describe(error) });
    pushToast({
      variant: "error",
      title: i18n.t("settings:devices.toasts.renameFailed"),
      description: remoteErrorText(describe(error)),
    });
    return false;
  }
}

/** Revokes a device optimistically; rollback restores it to the table. */
export async function revokeDevice(id: string): Promise<boolean> {
  const before = getRemoteState().devices;
  patch({ devices: before.filter((device) => device.id !== id) });
  if (mockFixtures) return true;
  const client = await loadConnectClient();
  if (!client) return false;
  try {
    await client.revokeDevice(id);
    const revokedSelf = getRemoteState().device?.id === id;
    pushToast({ variant: "success", title: i18n.t("settings:devices.toasts.revoked") });
    if (revokedSelf) {
      // These credentials are the device that was just revoked. Keeping them
      // would only produce endless 401s, so drop them and return to a local
      // session; the relay already ended the live session. The key goes too:
      // connect refuses it for good, so signing in again needs a new one.
      await forgetRevokedDevice();
    }
    return true;
  } catch (error) {
    patch({ devices: before, error: describe(error) });
    pushToast({
      variant: "error",
      title: i18n.t("settings:devices.toasts.revokeFailed"),
      description: remoteErrorText(describe(error)),
    });
    return false;
  }
}

export { pathsFor };
