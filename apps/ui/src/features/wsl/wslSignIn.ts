/**
 * Passwordless account sign-in for WSL distributions (ADR-096, ADR-164).
 *
 * Reuses `createComputerSignIn` so every WSL distribution whose `reind` the
 * desktop reaches over loopback is signed in to the person's rein-connect
 * account without a code — exactly the way the desktop signs in its own daemon.
 * Each distro becomes its own computer on the account, reachable from the
 * phone and web app over the relay.
 */

import {
  computerSignInTarget,
  createComputerSignIn,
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
import { clientFor, onMachineReady } from "@/lib/store/appStore";
import { wslDistroOf } from "@/lib/store/machines";

const DAEMON_REQUEST_TIMEOUT_MS = 25_000;

async function deviceGrantProvider(connectUrl: string): Promise<string | null> {
  const providers = await connectProviders(connectUrl);
  return providers.find((provider) => provider.device_grant)?.id ?? null;
}

/**
 * Signs one loopback WSL daemon in to the currently signed-in account using
 * the ADR-096 device-grant flow. No-op when signed out or already signed in.
 */
export async function signInWslDaemon(client: ReinClient): Promise<void> {
  const runner = createComputerSignIn({
    target: () => computerSignInTarget(remoteStore.getState(), client),
    relayStatus: (c) => loadRelayStatus(c),
    supported: (c) => c.connectSignIn,
    provider: (connectUrl) => deviceGrantProvider(connectUrl),
    async start(c, request) {
      const response = await c.request(
        { type: "start_connect_sign_in", ...request },
        { timeoutMs: DAEMON_REQUEST_TIMEOUT_MS },
      );
      return response.sign_in;
    },
    async cancel(c) {
      await c.request({ type: "cancel_connect_sign_in" }, { timeoutMs: 5_000 });
    },
    async approve(target, grantId, userCode) {
      const connect = currentConnectClient() ?? (await loadConnectClient());
      if (
        !connect ||
        connect.user.id !== target.userId ||
        connect.connectUrl.replace(/\/+$/, "") !== target.connectUrl.replace(/\/+$/, "")
      ) {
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
  await runner.run({ auto: true });
}

let watching = false;

/**
 * Watches connected `wsl:<distro>` clients and signs each one in to the
 * account automatically once both the desktop session and the WSL loopback
 * connection are ready.
 */
export function startWslAutoSignIn(): void {
  if (watching || shellKind() !== "desktop") return;
  watching = true;

  let sessionKey: string | null = signedInSessionKey(remoteStore.getState());
  let tried = new WeakSet<object>();

  const maybeSignIn = (client: ReinClient | null) => {
    if (!client || !sessionKey || tried.has(client)) return;
    const forSession = tried;
    forSession.add(client);
    void signInWslDaemon(client).catch(() => {
      forSession.delete(client);
    });
  };

  onMachineReady((key) => {
    if (wslDistroOf(key) === null) return;
    maybeSignIn(clientFor(key));
  });

  remoteStore.subscribe(() => {
    const next = signedInSessionKey(remoteStore.getState());
    if (next === sessionKey) return;
    sessionKey = next;
    tried = new WeakSet();
  });
}
