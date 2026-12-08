/**
 * Signing in on the desktop also signs in this computer (ADR-096).
 *
 * Signing the desktop app in registers only the app, a viewer. Other devices
 * reach this computer only once its daemon holds a rein-connect session of
 * its own. So once the app is signed in and attached to its own local
 * daemon, it asks that daemon to start a device grant (`start_connect_sign_in`)
 * and approves the grant with the app's own session
 * (`POST /v1/auth/device/approve`). The daemon saves the session as
 * `reind login` would, and its relay link comes up.
 *
 * It runs by itself once per app start, sign-in, or new connection to the
 * local daemon, and again only when the person presses the button. It never
 * moves a computer that is signed in to another account or relay without
 * being asked, and an older daemon or relay leaves the `reind login` hint.
 */

import { useSyncExternalStore } from "react";

import { isDemoMode } from "@/features/demo/demoMode";
import type {
  ConnectSignInConflict,
  ConnectSignInOutcome,
  RelayLinkStatus,
  RelaySignInError,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { readBootConfig } from "@/lib/client/config";
import { clientSource, ReinRequestError } from "@/lib/client/errors";
import { getClient, onClientChange, onConnectionReady } from "@/lib/store/appStore";
import { type ConnectError, setLocalComputerMachine } from "./connect";
import { ownWait } from "./deviceApprovalRules";
import { isUnsupported, loadRelayStatus, type RelayLinkSignIn } from "./RelayLinkRow";
import { RemoteFailure } from "./remoteError";
import {
  connectProviders,
  type RemoteState,
  refreshMachines,
  remoteStore,
  shellKind,
  useRemote,
} from "./remoteStore";
import { currentConnectClient, loadConnectClient } from "./session";

/** Why making this computer reachable did not finish. */
export type ComputerSignInFailure = RelaySignInError | "refused" | "timeout" | "noProvider";

export type ComputerSignInPhase =
  | { kind: "idle" }
  /** Starting the grant, approving it, or waiting for the link. */
  | { kind: "working" }
  /**
   * Signed in during this session; the link takes over from here.
   * `machineId` is this computer's entry, when the approval named it.
   */
  | { kind: "reachable"; machineId?: string }
  | { kind: "failed"; reason: ComputerSignInFailure }
  /** Signed in to another account or rein-connect; only a switch moves it. */
  | { kind: "elsewhere"; conflict: ConnectSignInConflict; connectUrl: string }
  /** An older daemon or relay: only `reind login` signs this computer in. */
  | { kind: "unsupported" };

/**
 * What a run came to: `transient` when the daemon could not be asked, `stale`
 * when the session or the daemon connection it began with went away first.
 */
export type RunResult = "done" | "transient" | "stale";

/**
 * What one attempt is bound to: the account and relay the app is signed in
 * to, and the connection to the local daemon it asks.
 */
export type SignInTarget = { connectUrl: string; userId: string; client: ReinClient };

export type ComputerSignInDeps = {
  /** The app's own sign-in, when this app is the desktop on its local daemon. */
  target(): SignInTarget | null;
  relayStatus(client: ReinClient): Promise<RelayLinkStatus | null>;
  /**
   * Whether the daemon offers the sign-in on this connection
   * (`hello.connect_sign_in`). Known once the daemon has answered a request.
   */
  supported(client: ReinClient): boolean;
  provider(connectUrl: string): Promise<string | null>;
  start(
    client: ReinClient,
    request: {
      connect_url: string;
      provider: string;
      expected_user_id: string;
      replace: boolean;
    },
  ): Promise<ConnectSignInOutcome>;
  cancel(client: ReinClient): Promise<void>;
  /**
   * Approves with the app's session; refuses when it is no longer
   * `target`'s. Answers the computer's machine id when the relay names it.
   */
  approve(target: SignInTarget, grantId: string, userCode: string): Promise<string | null>;
  /**
   * This computer just became reachable from this app's sign-in: the
   * account's computer list is out of date, and pairing a phone with this
   * computer needs its new entry.
   */
  onReachable(machineId: string | null): void;
  delay(ms: number): Promise<void>;
  now(): number;
};

/** How long to wait for the daemon to collect its session after approval. */
export const SIGN_IN_WAIT_MS = 90_000;

/** How often the wait asks the daemon. */
export const SIGN_IN_POLL_MS = 1_000;

/**
 * How long the start request may wait: the daemon asks rein-connect, which
 * asks the provider, under the daemon's own 20 s HTTP deadline.
 */
const DAEMON_REQUEST_TIMEOUT_MS = 25_000;

type Listener = () => void;

/** A runner and its state; one per app, made by {@link createComputerSignIn}. */
export type ComputerSignIn = {
  getPhase(): ComputerSignInPhase;
  subscribe(listener: Listener): () => void;
  /** Makes this computer reachable; `replace` moves it from another account or relay. */
  run(options?: { replace?: boolean; auto?: boolean }): Promise<RunResult>;
  /** Forgets the attempt in progress (a sign-out); it reports nothing more. */
  reset(): void;
};

/** The client's own refusal: the daemon does not offer the sign-in. */
function signInUnsupported(error: unknown): boolean {
  return (
    error instanceof ReinRequestError &&
    clientSource(error.proto)?.kind === "connectSignInUnsupported"
  );
}

function connectCode(error: unknown): { code: string | undefined; status: number | undefined } {
  const value = error as Partial<ConnectError> | null;
  return { code: value?.code, status: value?.status };
}

function sameTarget(a: SignInTarget | null, b: SignInTarget | null): boolean {
  return (
    a !== null &&
    b !== null &&
    a.userId === b.userId &&
    a.connectUrl === b.connectUrl &&
    a.client === b.client
  );
}

/** A run stopped because its session or connection went away. */
const STALE = Symbol("stale");

export function createComputerSignIn(deps: ComputerSignInDeps): ComputerSignIn {
  let phase: ComputerSignInPhase = { kind: "idle" };
  // Bumped by every new attempt and by a reset: an attempt whose epoch is
  // not the current one, or whose session or connection changed, is stale.
  // It reports nothing and never approves.
  let epoch = 0;
  let running: { target: SignInTarget | null; promise: Promise<RunResult> } | null = null;
  const listeners = new Set<Listener>();
  const set = (next: ComputerSignInPhase) => {
    phase = next;
    for (const listener of [...listeners]) listener();
  };

  const attempt = async (
    target: SignInTarget | null,
    mine: number,
    replace: boolean,
    auto: boolean,
  ): Promise<RunResult> => {
    const live = () => mine === epoch && sameTarget(deps.target(), target);
    /** Waits for `work`, then gives up if the attempt went stale meanwhile. */
    const settle = async <T>(work: Promise<T>): Promise<T> => {
      const value = await work;
      if (!live()) throw STALE;
      return value;
    };
    const report = (next: ComputerSignInPhase) => {
      if (live()) set(next);
    };

    const waitForLink = async (client: ReinClient): Promise<ComputerSignInPhase> => {
      const deadline = deps.now() + SIGN_IN_WAIT_MS;
      while (deps.now() < deadline) {
        await settle(deps.delay(SIGN_IN_POLL_MS));
        let status: RelayLinkStatus | null;
        try {
          status = await deps.relayStatus(client);
        } catch {
          if (!live()) throw STALE;
          // A daemon that restarts mid-way answers again shortly.
          continue;
        }
        if (!live()) throw STALE;
        if (!status) continue;
        if (status.sign_in?.state === "failed") {
          return { kind: "failed", reason: status.sign_in.error ?? "unreachable" };
        }
        if (status.state === "connected" || status.sign_in?.state === "signed_in") {
          return { kind: "reachable" };
        }
      }
      await deps.cancel(client).catch(() => undefined);
      return { kind: "failed", reason: "timeout" };
    };

    const run = async (): Promise<RunResult> => {
      if (!target) {
        report({ kind: "idle" });
        return "done";
      }
      const { client } = target;
      if (!auto) report({ kind: "working" });

      let status: RelayLinkStatus | null;
      try {
        status = await settle(deps.relayStatus(client));
      } catch (error) {
        if (error === STALE || !live()) return "stale";
        if (isUnsupported(error)) {
          report({ kind: "unsupported" });
          return "done";
        }
        if (auto) return "transient";
        report({ kind: "failed", reason: "unreachable" });
        return "done";
      }
      // A daemon without the secure transport never joins the relay.
      if (!status || status.state === "off") {
        report({ kind: "idle" });
        return "done";
      }
      const linked = status.state === "connected" || status.state === "connecting";
      if (!deps.supported(client)) {
        // An older daemon: it would answer the request on a frame the client
        // cannot match, so it is never asked. The row keeps its `reind login`
        // hint, and says nothing more about a computer that is already linked.
        report(linked ? { kind: "idle" } : { kind: "unsupported" });
        return "done";
      }

      let provider: string | null;
      try {
        provider = await settle(deps.provider(target.connectUrl));
      } catch (error) {
        if (error === STALE || !live()) return "stale";
        if (auto) return "transient";
        report({ kind: "failed", reason: "unreachable" });
        return "done";
      }
      if (!provider) {
        report(linked ? { kind: "idle" } : { kind: "failed", reason: "noProvider" });
        return "done";
      }

      let outcome: ConnectSignInOutcome;
      try {
        outcome = await settle(
          deps.start(client, {
            connect_url: target.connectUrl,
            provider,
            expected_user_id: target.userId,
            replace,
          }),
        );
      } catch (error) {
        if (error === STALE || !live()) return "stale";
        if (isUnsupported(error) || signInUnsupported(error)) {
          // A daemon that refused it after all: as above.
          report(linked ? { kind: "idle" } : { kind: "unsupported" });
          return "done";
        }
        if (auto) return "transient";
        report({ kind: "failed", reason: "unreachable" });
        return "done";
      }

      switch (outcome.outcome) {
        case "already_signed_in":
          report(auto ? { kind: "idle" } : { kind: "reachable" });
          return "done";
        case "signed_in_elsewhere":
          report({
            kind: "elsewhere",
            conflict: outcome.conflict,
            connectUrl: outcome.connect_url,
          });
          return "done";
        case "started":
          break;
      }

      report({ kind: "working" });
      let machineId: string | null = null;
      try {
        // The last check before the app's session vouches for the grant.
        if (!live()) throw STALE;
        machineId =
          (await settle(deps.approve(target, outcome.grant_id, outcome.user_code))) ?? null;
      } catch (error) {
        if (error === STALE || !live()) return "stale";
        await deps.cancel(client).catch(() => undefined);
        const { code, status: httpStatus } = connectCode(error);
        if (httpStatus === 404 && code !== "grant_not_found") {
          // A relay older than the approve endpoint.
          report({ kind: "unsupported" });
        } else if (code === "device_key_claimed") {
          // This computer's key belongs to another account on this relay.
          report({
            kind: "elsewhere",
            conflict: "different_account",
            connectUrl: target.connectUrl,
          });
        } else if (code === "device_revoked") {
          report({ kind: "failed", reason: "revoked" });
        } else if (code === "grant_expired") {
          report({ kind: "failed", reason: "expired" });
        } else if (code === undefined || httpStatus === undefined || httpStatus >= 500) {
          report({ kind: "failed", reason: "unreachable" });
        } else {
          report({ kind: "failed", reason: "refused" });
        }
        return "done";
      }
      let ended: ComputerSignInPhase;
      try {
        ended = await waitForLink(client);
      } catch (error) {
        if (error === STALE) return "stale";
        throw error;
      }
      if (ended.kind === "reachable") {
        report(machineId ? { kind: "reachable", machineId } : ended);
        deps.onReachable(machineId);
      } else {
        report(ended);
      }
      return "done";
    };
    return run();
  };

  return {
    getPhase: () => phase,
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    run({ replace = false, auto = false } = {}) {
      const target = deps.target();
      // A press while a run for the same session and connection is under
      // way joins it. Anything else is a new attempt, and the old one is
      // stale from here on.
      if (running && sameTarget(running.target, target)) return running.promise;
      epoch += 1;
      const mine = epoch;
      const current = {
        target,
        promise: attempt(target, mine, replace, auto).finally(() => {
          if (running === current) running = null;
        }),
      };
      running = current;
      return current.promise;
    },
    reset() {
      epoch += 1;
      running = null;
      set({ kind: "idle" });
    },
  };
}

// ---------------------------------------------------------------------------
// The app's runner
// ---------------------------------------------------------------------------

/** Whether this app talks to its own computer's daemon over loopback. */
export function attachedToLocalDaemon(): boolean {
  if (shellKind() !== "desktop" || isDemoMode()) return false;
  const config = readBootConfig();
  return !config.mock && !config.remote && !config.secure;
}

/** The sign-in provider for the computer: one that offers the device grant. */
async function deviceGrantProvider(connectUrl: string): Promise<string | null> {
  const providers = await connectProviders(connectUrl);
  return providers.find((provider) => provider.device_grant)?.id ?? null;
}

type SessionState = Pick<RemoteState, "phase" | "user" | "connectUrl" | "device" | "waiting">;

/**
 * Whether this app's own device still waits for another device's approval
 * (ADR-121). The relay refuses everything but `/v1/me` until then, the grant
 * approval included, so the computer's sign-in waits for it too.
 */
export function deviceWaiting(state: Pick<SessionState, "device" | "waiting">): boolean {
  return ownWait(state.waiting, state.device?.id ?? null) !== null;
}

/**
 * Who the app is signed in as, where, and whether its device is let in yet;
 * `null` when signed out. A change of any part is a new sign-in to the
 * watcher, so the approval of a waiting device starts the computer's
 * sign-in afresh.
 */
export function signedInSessionKey(state: SessionState): string | null {
  if (state.phase !== "signed_in" || !state.user) return null;
  const approval = deviceWaiting(state) ? "waiting" : "approved";
  return [state.user.id, state.connectUrl, state.device?.id ?? "", approval].join("\n");
}

/**
 * The session a computer sign-in is bound to, or `null` while signed out or
 * while this device waits for approval: the relay would refuse the grant.
 */
export function computerSignInTarget(state: SessionState, client: ReinClient): SignInTarget | null {
  if (state.phase !== "signed_in" || !state.user || deviceWaiting(state)) return null;
  return { connectUrl: state.connectUrl, userId: state.user.id, client };
}

export const computerSignIn = createComputerSignIn({
  target() {
    if (!attachedToLocalDaemon()) return null;
    return computerSignInTarget(remoteStore.getState(), getClient());
  },
  // Called through, so the import cycle with the row is only ever used at
  // run time.
  relayStatus: (client) => loadRelayStatus(client),
  supported: (client) => client.connectSignIn,
  provider: (connectUrl) => deviceGrantProvider(connectUrl),
  async start(client, request) {
    const response = await client.request(
      { type: "start_connect_sign_in", ...request },
      { timeoutMs: DAEMON_REQUEST_TIMEOUT_MS },
    );
    return response.sign_in;
  },
  async cancel(client) {
    await client.request({ type: "cancel_connect_sign_in" }, { timeoutMs: 5_000 });
  },
  async approve(target, grantId, userCode) {
    const client = currentConnectClient() ?? (await loadConnectClient());
    // Signed out, or signed in again as someone else, between the check and
    // the approval: as if the relay refused. Another account's session must
    // never vouch for this attempt's grant.
    if (
      !client ||
      client.user.id !== target.userId ||
      client.connectUrl.replace(/\/+$/, "") !== target.connectUrl.replace(/\/+$/, "")
    ) {
      throw new RemoteFailure({ kind: "connectStatus", params: { status: 401 } });
    }
    const approved = await client.approveDeviceGrant(grantId, userCode);
    return approved.device.machine_id ?? null;
  },
  onReachable() {
    // The new computer joins the account's list, so Settings → Hosts &
    // devices → Pair through relay can make a code for it right away.
    void refreshMachines();
  },
  delay: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  now: () => Date.now(),
});

export function useComputerSignIn(): ComputerSignInPhase {
  return useSyncExternalStore(
    computerSignIn.subscribe,
    computerSignIn.getPhase,
    computerSignIn.getPhase,
  );
}

/** Asks for a computer sign-in by hand: the button in the relay-link row. */
export function makeComputerReachable(replace = false): void {
  void computerSignIn.run({ replace });
}

/**
 * The relay-link row's controls, when this app is the signed-in desktop on
 * its local daemon; `null` everywhere else (a phone, a browser, a remote
 * machine), where the row only reports.
 */
export function useComputerSignInControls(): RelayLinkSignIn | null {
  const phase = useComputerSignIn();
  // A device still waiting for approval has nothing to sign the computer in
  // with yet; the row only reports until it is let in.
  const signedIn = useRemote(
    (state) => state.phase === "signed_in" && state.user !== null && !deviceWaiting(state),
  );
  if (!signedIn || !attachedToLocalDaemon()) return null;
  return {
    phase,
    onMakeReachable: () => makeComputerReachable(false),
    onSwitch: () => makeComputerReachable(true),
  };
}

let watching = false;

/** Starts the automatic sign-in on the desktop app; anywhere else it does nothing. */
export function startComputerSignIn(): void {
  if (watching || shellKind() !== "desktop" || isDemoMode()) return;
  watching = true;
  watchComputerSignIn();
  watchLocalComputerMachine();
}

/**
 * Tells the connect client which machine this computer's own daemon is
 * signed in as (its hello's `daemon_machine_id`, read from the daemon's own
 * stored session), so the app's next token refresh groups it with that
 * computer (ADR-100): a computer that signed in before ADR-100 shows once
 * without signing in again. Only while the app talks to its own daemon over
 * loopback; a remote computer is not the one the app runs on.
 */
export function watchLocalComputerMachine(
  hooks: {
    onReady: (listener: (ready: { daemonMachineId: string | null }) => void) => () => void;
    attached: () => boolean;
    report: (machineId: string | null) => void;
  } = {
    onReady: onConnectionReady,
    attached: attachedToLocalDaemon,
    report: setLocalComputerMachine,
  },
): () => void {
  return hooks.onReady(({ daemonMachineId }) => {
    hooks.report(hooks.attached() ? daemonMachineId : null);
  });
}

/**
 * Runs the automatic sign-in once per sign-in and per connection to the local
 * daemon. `runner` and the hooks are parameters so tests can drive it.
 */
export function watchComputerSignIn(
  runner: ComputerSignIn = computerSignIn,
  hooks: {
    subscribe: (listener: () => void) => () => void;
    /** Who the app is signed in as, and where; `null` when signed out. */
    signedInSession: () => string | null;
    onClientChange: (listener: (client: ReinClient) => void) => () => void;
    current: () => ReinClient;
  } = {
    subscribe: remoteStore.subscribe,
    signedInSession: () => signedInSessionKey(remoteStore.getState()),
    onClientChange,
    current: getClient,
  },
): () => void {
  // Connections already tried for the current sign-in. A new sign-in (as
  // another account, or on another relay) starts over with its own set; a
  // connection that could not be asked is tried again when it is next ready.
  let tried = new WeakSet<object>();
  let session: string | null = null;
  const kick = (client: ReinClient) => {
    if (!session || tried.has(client)) return;
    // The set of the sign-in this run belongs to: a run that ends after the
    // next sign-in never touches that one's record.
    const forThisSession = tried;
    forThisSession.add(client);
    void runner.run({ auto: true }).then((result) => {
      if (result === "transient") forThisSession.delete(client);
    });
  };
  const hooked = new WeakSet<object>();
  const hook = (client: ReinClient) => {
    if (hooked.has(client)) return;
    hooked.add(client);
    client.onReady(() => kick(client));
  };
  const stopStore = hooks.subscribe(() => {
    const next = hooks.signedInSession();
    if (next === session) return;
    session = next;
    tried = new WeakSet();
    if (!next) {
      runner.reset();
      return;
    }
    kick(hooks.current());
  });
  const stopClient = hooks.onClientChange(hook);
  const first = hooks.current();
  hook(first);
  session = hooks.signedInSession();
  if (session) kick(first);
  return () => {
    stopStore();
    stopClient();
  };
}
