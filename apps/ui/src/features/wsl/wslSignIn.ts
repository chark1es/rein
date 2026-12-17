/**
 * Passwordless account sign-in for WSL distributions (ADR-096, ADR-179).
 *
 * Reuses `createComputerSignIn` so every WSL distribution whose `reind` the
 * desktop reaches over loopback is signed in to the person's rein-connect
 * account without a code — exactly the way the desktop signs in its own daemon.
 * Each distro becomes its own computer on the account, reachable from the
 * phone and web app over the relay.
 *
 * Security binding: an ADR-096 device grant is ONLY started and approved when
 * the target `ReinClient` is still the active client for `wsl:<distro>`, its
 * authenticated `hello.journal_id` matches the trusted distro-side journal id
 * probed by the desktop shell via `wsl.exe`, and the desktop's signed-in
 * account session has not changed.
 */

import {
  computerSignInTarget,
  createComputerSignIn,
  type RunResult,
  signedInSessionKey,
} from "@/features/remote/computerSignIn";
import { loadRelayStatus } from "@/features/remote/RelayLinkRow";
import { RemoteFailure } from "@/features/remote/remoteError";
import {
  connectProviders,
  refreshMachines,
  remoteStore,
  shellKind,
} from "@/features/remote/remoteStore";
import { currentConnectClient, loadConnectClient } from "@/features/remote/session";
import type { ReinClient } from "@/lib/client/client";
import { clientFor, connectedMachines, onMachineReady } from "@/lib/store/appStore";
import { type MachineKey, wslDistroOf } from "@/lib/store/machines";
import { onWslStoreChange, trustedWslJournalId } from "./wslStore";

const DAEMON_REQUEST_TIMEOUT_MS = 25_000;

async function deviceGrantProvider(connectUrl: string): Promise<string | null> {
  const providers = await connectProviders(connectUrl);
  return providers.find((provider) => provider.device_grant)?.id ?? null;
}

/**
 * Verifies that `client` is still the live client for `key` (`wsl:<distro>`)
 * AND that its `hello.journal_id` matches the trusted distro-side journal id
 * probed by the desktop shell over `wsl.exe`.
 */
export function isVerifiedWslClient(key: MachineKey, client: ReinClient): boolean {
  const distro = wslDistroOf(key);
  if (!distro) return false;
  if (clientFor(key) !== client) return false;
  const trustedJournal = trustedWslJournalId(distro);
  if (!trustedJournal) return false;
  const helloJournal = client.cursor().journalId?.trim() ?? "";
  return helloJournal.length > 0 && helloJournal === trustedJournal;
}

/**
 * Signs one loopback WSL daemon in to the currently signed-in account using
 * the ADR-096 device-grant flow. Returns the `createComputerSignIn` outcome
 * (`"done" | "transient" | "stale"`) so callers can release transient attempts
 * for retry while refusing unverified or replaced endpoints.
 */
export async function signInWslDaemon(key: MachineKey, client: ReinClient): Promise<RunResult> {
  if (!isVerifiedWslClient(key, client)) return "stale";
  const initialSessionKey = signedInSessionKey(remoteStore.getState());
  if (!initialSessionKey) return "stale";

  const runner = createComputerSignIn({
    target: () => {
      if (!isVerifiedWslClient(key, client)) return null;
      if (signedInSessionKey(remoteStore.getState()) !== initialSessionKey) return null;
      return computerSignInTarget(remoteStore.getState(), client);
    },
    relayStatus: (c) => loadRelayStatus(c),
    supported: (c) => c.connectSignIn,
    provider: (connectUrl) => deviceGrantProvider(connectUrl),
    async start(c, request) {
      if (!isVerifiedWslClient(key, c)) {
        throw new RemoteFailure({ kind: "connectStatus", params: { status: 401 } });
      }
      const response = await c.request(
        { type: "start_connect_sign_in", ...request },
        { timeoutMs: DAEMON_REQUEST_TIMEOUT_MS },
      );
      if (
        response.sign_in.outcome === "started" &&
        (!isVerifiedWslClient(key, c) ||
          signedInSessionKey(remoteStore.getState()) !== initialSessionKey)
      ) {
        await c.request({ type: "cancel_connect_sign_in" }, { timeoutMs: 5_000 }).catch(() => {});
      }
      return response.sign_in;
    },
    async cancel(c) {
      await c.request({ type: "cancel_connect_sign_in" }, { timeoutMs: 5_000 });
    },
    async approve(target, grantId, userCode) {
      // Re-verify client identity, distro-side journal, and current session
      // right before approving the grant so a replaced endpoint or mismatched
      // hello can never obtain an ADR-096 approval.
      const currentSession = signedInSessionKey(remoteStore.getState());
      const verified =
        currentSession === initialSessionKey &&
        isVerifiedWslClient(key, target.client) &&
        computerSignInTarget(remoteStore.getState(), target.client)?.userId === target.userId;
      if (!verified) {
        await target.client
          .request({ type: "cancel_connect_sign_in" }, { timeoutMs: 5_000 })
          .catch(() => {});
        throw new RemoteFailure({ kind: "connectStatus", params: { status: 401 } });
      }
      const connect = currentConnectClient() ?? (await loadConnectClient());
      if (
        !connect ||
        connect.user.id !== target.userId ||
        connect.connectUrl.replace(/\/+$/, "") !== target.connectUrl.replace(/\/+$/, "")
      ) {
        await target.client
          .request({ type: "cancel_connect_sign_in" }, { timeoutMs: 5_000 })
          .catch(() => {});
        throw new RemoteFailure({ kind: "connectStatus", params: { status: 401 } });
      }
      const approved = await connect.approveDeviceGrant(grantId, userCode);
      return approved.device.machine_id ?? null;
    },
    onReachable() {
      void refreshMachines();
    },
    delay: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
    now: () => Date.now(),
  });
  return await runner.run({ auto: true });
}

let watching = false;
let stopWatchers: Array<() => void> = [];

/**
 * Watches connected `wsl:<distro>` clients and signs each one in to the
 * account automatically once both the desktop session (approved) and the
 * verified WSL loopback connection are ready.
 *
 * Enumerates already-ready WSL clients at startup, on every account session
 * transition (including signed-out -> signed-in and waiting -> approved), and
 * whenever a fresh WSL snapshot delivers a verified journal id.
 */
export function startWslAutoSignIn(): void {
  if (watching || shellKind() !== "desktop") return;
  watching = true;

  let sessionKey: string | null = signedInSessionKey(remoteStore.getState());
  let settled = new WeakSet<object>();
  const inFlight = new WeakSet<object>();

  const attempt = (key: MachineKey) => {
    if (wslDistroOf(key) === null) return;
    if (!sessionKey) return;
    const client = clientFor(key);
    if (!client || inFlight.has(client) || settled.has(client)) return;
    if (!isVerifiedWslClient(key, client)) return;
    // Wait while the desktop's own device is still waiting for approval.
    if (!computerSignInTarget(remoteStore.getState(), client)) return;

    const runSession = sessionKey;
    const runSettled = settled;
    inFlight.add(client);
    void signInWslDaemon(key, client)
      .then((result) => {
        inFlight.delete(client);
        // Only `"done"` settles this client for the current session;
        // `"transient"` and `"stale"` are released so a subsequent ready event,
        // snapshot update, or session change retries cleanly.
        if (result === "done" && sessionKey === runSession) {
          runSettled.add(client);
        }
      })
      .catch(() => {
        inFlight.delete(client);
      });
  };

  const sweepReady = () => {
    if (!sessionKey) return;
    for (const key of connectedMachines()) {
      if (wslDistroOf(key) !== null) attempt(key);
    }
  };

  stopWatchers = [
    onMachineReady((key) => {
      if (wslDistroOf(key) === null) return;
      attempt(key);
    }),
    remoteStore.subscribe(() => {
      const next = signedInSessionKey(remoteStore.getState());
      if (next === sessionKey) return;
      sessionKey = next;
      settled = new WeakSet();
      sweepReady();
    }),
    onWslStoreChange(() => {
      sweepReady();
    }),
  ];

  // Pick up WSL clients that were already ready before this watcher started
  // (e.g. installed from Welcome or before dynamic import resolved).
  sweepReady();
}

/** Test hook to stop and reset the WSL auto-sign-in watcher. */
export function resetWslAutoSignInForTests(): void {
  for (const stop of stopWatchers) stop();
  stopWatchers = [];
  watching = false;
}
