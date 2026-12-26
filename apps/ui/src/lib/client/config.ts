import { DEMO_SCENARIO, isDemoMode } from "@/features/demo/demoMode";
import { readActiveRemote } from "@/features/remote/active";
import { createRemoteTransportFactory } from "@/features/remote/remoteTransport";
import { createWslPrimaryClient } from "@/features/wsl/wslClient";
import { browserDaemon, DEFAULT_WS_URL } from "@/lib/platform/daemonLink";
import { hostedRefusesPairing, isHostedWeb } from "@/lib/platform/hosted";
import { localDaemonShell } from "@/lib/platform/localDaemonShell";
import { addressBarIsTrusted, peekSecret } from "@/lib/platform/secrets";
import { ReinClient } from "./client";
import { clientProto, ReinRequestError } from "./errors";
import { createVerifiedLocalClient } from "./localClient";
import type { MockComputer } from "./mockComputer";
import { createSecureTransportFactory, hasStoredSecurity } from "./secure";
import type { ClientOptions, Transport, TransportFactory } from "./types";

export { DEFAULT_WS_URL };

const TOKEN_KEY = "rein.token";
const PAIRING_URI_KEY = "rein.secure.pairing-uri";

export type BootConfig = {
  mock: boolean;
  scenario: string;
  token: string | null;
  daemonUrl: string | null;
  theme: "light" | "dark" | "system" | null;
  /** Use the Noise/multipath transport instead of plaintext `/ws`. */
  secure: boolean;
  /**
   * The stored direct pairing URI the client pairs with. Never the `?pair=`
   * the page was opened with: that is only offered (ADR-230), and stored
   * once the person says yes.
   */
  pairing: string | null;
  /** Optional relay standby endpoint from `?relay=`. */
  relay: string | null;
  /** A connect deployment to sign in against, from `?connect=`. */
  connectUrl: string | null;
  /** Whether a machine selected through connect is the active transport. */
  remote: boolean;
  /**
   * Whether this device's own way in (not a computer on the account) uses
   * Noise: a direct pairing waiting or pinned, or `?secure=1` (ADR-115).
   */
  localSecure: boolean;
  /**
   * Explicit WSL distribution selected by the desktop shell as this computer's
   * primary loopback daemon (`?wsl_primary=<distro>`, ADR-179).
   */
  wslPrimary?: string | null;
};

/**
 * The mock daemon (`?mock=1`) exists for `bun run dev`, tests and screenshots.
 * Both operands are build-time constants, so a production build folds this to
 * `false` unless it opts in with `VITE_REIN_MOCK=1`. The mock daemon itself
 * still ships, in its own chunk, for demo mode (ADR-069), which every build
 * allows.
 */
export const MOCK_ALLOWED = import.meta.env.DEV || import.meta.env.VITE_REIN_MOCK === "1";

export function readBootConfig(): BootConfig {
  if (typeof window === "undefined") {
    return {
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
      wslPrimary: null,
    };
  }

  const params = new URLSearchParams(window.location.search);
  const queryTheme = params.get("theme");
  if (isDemoMode()) {
    // Demo mode (ADR-069) ignores every saved daemon, pairing and machine.
    return {
      mock: false,
      scenario: DEMO_SCENARIO,
      token: null,
      daemonUrl: null,
      theme:
        queryTheme === "light" || queryTheme === "dark" || queryTheme === "system"
          ? queryTheme
          : null,
      secure: false,
      pairing: null,
      relay: null,
      connectUrl: null,
      remote: false,
      localSecure: false,
      wslPrimary: null,
    };
  }
  // Only a pairing in the store is selected, which the person put there with
  // a yes on Add a computer. A `?pair=` is never read straight from the
  // address bar: any web page can link here with one for its own computer,
  // so boot only offers it (ADR-230). The hosted web app (ADR-098) has no
  // plaintext local-daemon mode either: it never takes a `?token=` or
  // `?daemon=`, nor the token another page saved. Any other browser tab
  // never takes them from the address bar either: anything can link there,
  // so they are only offered, and the daemon is the one the person said yes
  // to (ADR-230). Only the desktop and phone shells, which write their own
  // boot URL (ADR-220), read them from it.
  const hosted = isHostedWeb();
  const shellAddress = !hosted && addressBarIsTrusted();
  const stored = peekSecret(PAIRING_URI_KEY);
  const pairing = stored !== null && !hostedRefusesPairing(stored) ? stored : null;
  const active = readActiveRemote();
  const { token, daemonUrl } = localDaemon(params, hosted, shellAddress);
  const wslPrimaryRaw = shellAddress ? params.get("wsl_primary")?.trim() || null : null;
  // An explicit shell-provided WSL-only primary over loopback wins over a
  // previously saved direct pairing while keeping that pairing intact in the
  // secret store so switching back restores it (ADR-179).
  const wslPrimary =
    wslPrimaryRaw && token && daemonUrl && isLoopbackWsUrl(daemonUrl) ? wslPrimaryRaw : null;
  const localSecure =
    wslPrimary !== null
      ? false
      : Boolean(pairing) || params.get("secure") === "1" || hasStoredSecurity();
  return {
    mock: MOCK_ALLOWED && params.get("mock") === "1",
    scenario: params.get("scenario") ?? "default",
    // In a shell, `preparePlatform()` moves the boot URL's `?token=` into
    // the platform secret store and strips it before this runs; the query
    // fallback covers a shell whose store could not be written.
    token,
    daemonUrl,
    theme:
      queryTheme === "light" || queryTheme === "dark" || queryTheme === "system"
        ? queryTheme
        : null,
    // A pairing link or a previously pinned daemon selects Noise. A plain
    // daemon address stays on its WebSocket for backwards compatibility.
    secure: localSecure || active !== null,
    pairing,
    relay: params.get("relay"),
    connectUrl: params.get("connect"),
    remote: active !== null,
    localSecure,
    wslPrimary,
  };
}

/**
 * The plaintext daemon this page dials and its token: none in the hosted web
 * app (ADR-098); the shell's own boot URL in the desktop and phone shells
 * (ADR-220); in any other browser tab the daemon the person said yes to, or
 * the default, never the address bar (ADR-230). A null `daemonUrl` means
 * the default.
 */
function localDaemon(
  params: URLSearchParams,
  hosted: boolean,
  shellAddress: boolean,
): { token: string | null; daemonUrl: string | null } {
  if (hosted) return { token: null, daemonUrl: null };
  if (shellAddress) {
    return {
      token: peekSecret(TOKEN_KEY) ?? params.get("token"),
      daemonUrl: readDaemonUrl(params.get("daemon")),
    };
  }
  const browser = browserDaemon();
  return { token: browser.token, daemonUrl: browser.saved ? browser.daemon : null };
}

/**
 * Resolves a `?daemon=` override.
 *
 * Only absolute `ws://` and `wss://` URLs are accepted so a malformed query
 * cannot silently point the app at a different scheme.
 */
function readDaemonUrl(value: string | null): string | null {
  if (!value) return null;
  try {
    const url = new URL(value);
    if (url.protocol === "ws:" || url.protocol === "wss:") return url.toString();
  } catch {
    // Fall through to the default daemon URL.
  }
  return null;
}

/**
 * The mock daemon, loaded when the first connection starts.
 *
 * A dynamic import keeps the sample data out of the main bundle; it ships in
 * every build because demo mode (ADR-069) runs it in release apps. The chunk
 * is part of the app's own assets, so loading it is not a network request on
 * the phone or desktop apps.
 */
/** The dev mock daemon as the computer it stands for with `?computers=1`. */
const MOCK_LOCAL_COMPUTER: MockComputer = { host: "atlas", machineId: "mock-machine-atlas" };

function lazyMockTransport(scenario: string, attempt: number, computer?: MockComputer): Transport {
  let inner: Transport | null = null;
  let closed = false;
  return {
    kind: "mock",
    connect(handlers) {
      void import("./mock").then(
        ({ createMockTransport }) => {
          if (closed) return;
          inner = createMockTransport(scenario, attempt, computer);
          inner.connect(handlers);
        },
        () => {
          if (closed) return;
          handlers.onError({ kind: "noAnswer" });
          handlers.onClose({ code: 1006, reason: "", wasClean: false });
        },
      );
    },
    send(data) {
      if (!inner) throw new ReinRequestError(clientProto("internal", "socketClosed"));
      inner.send(data);
    },
    close() {
      closed = true;
      inner?.close();
    },
  };
}

export function createClientFromEnv(): ReinClient {
  const config = readBootConfig();
  // Demo mode wins over every saved pairing or machine: nothing in it may
  // reach a daemon or a relay.
  if (!isDemoMode() && config.remote) {
    const active = readActiveRemote();
    if (active) {
      if (MOCK_ALLOWED && config.mock) {
        return mockComputersOn()
          ? createMockComputerClient({
              host: active.machineName,
              machineId: active.machineId,
              online: active.online,
            })
          : createLocalClient(config);
      }
      return createMachineClient(active.machineId);
    }
  }
  return createLocalClient(config);
}

/**
 * The dev mock account keeps its computers connected separately only with
 * `?computers=1` (ADR-115): its daemon then stands for atlas alone, and orion
 * and buildbox are computers of their own. Without it the mock is one daemon
 * with every host, as the visual tests expect.
 */
function mockComputersOn(): boolean {
  if (typeof window === "undefined") return false;
  return new URLSearchParams(window.location.search).get("computers") === "1";
}

/**
 * Dev only: one mock computer of the dev account (`?mock=1&computers=1`),
 * answering for `host` alone; an offline one never answers.
 */
export function createMockComputerClient(computer: MockComputer & { online: boolean }): ReinClient {
  return new ReinClient({
    url: DEFAULT_WS_URL,
    token: "mock",
    transportLabel: "mock",
    transportFactory: (context) =>
      computer.online
        ? lazyMockTransport(
            // The page's scenario, so a scenario that spans computers
            // (`groups`) seeds every one of them.
            new URLSearchParams(window.location.search).get("scenario") ?? "default",
            context.attempt,
            computer,
          )
        : unreachableTransport(),
    requestTimeoutMs: 10_000,
    reconnect: { baseMs: 300, maxMs: 4_000, jitter: 0.2, maxAttempts: 2 },
  });
}

/** A computer that is asleep: the dial fails, as a real one's would. */
function unreachableTransport(): Transport {
  let timer: ReturnType<typeof setTimeout> | null = null;
  return {
    kind: "mock",
    connect(handlers) {
      timer = setTimeout(() => {
        timer = null;
        handlers.onError({ kind: "noAnswer" });
        handlers.onClose({ code: 1006, reason: "", wasClean: false });
      }, 400);
    },
    send() {
      throw new ReinRequestError(clientProto("internal", "socketClosed"));
    },
    close() {
      if (timer) clearTimeout(timer);
    },
  };
}

/**
 * A client for one computer on the account (ADR-115), dialed directly, over
 * Tailscale or through the relay. Its transport reads that machine's
 * descriptor on every dial, whichever computer is in use.
 */
export function createMachineClient(machineId: string): ReinClient {
  const config = readBootConfig();
  return new ReinClient({
    url: config.daemonUrl ?? DEFAULT_WS_URL,
    token: null,
    transportLabel: "encrypted",
    transportFactory: createRemoteTransportFactory(machineId),
    requestTimeoutMs: 10_000,
    reconnect: { baseMs: 400, maxMs: 8_000, jitter: 0.2, maxAttempts: 10 },
  });
}

/**
 * The client for this device's own way in, whatever computer on the account
 * is in use: the desktop's local daemon, a direct pairing, or a daemon URL
 * and token (ADR-115). The desktop keeps it connected beside the account's
 * other computers.
 */
export function createLocalClient(config: BootConfig = readBootConfig()): ReinClient {
  if (isDemoMode()) {
    const client = new ReinClient({
      url: DEFAULT_WS_URL,
      token: "mock",
      transportLabel: "mock",
      transportFactory: (context) => lazyMockTransport(DEMO_SCENARIO, context.attempt),
      requestTimeoutMs: 10_000,
      reconnect: { baseMs: 300, maxMs: 4_000, jitter: 0.2, maxAttempts: 8 },
    });
    mockConnectors.add(client);
    return client;
  }

  if (MOCK_ALLOWED && config.mock) {
    const computer = mockComputersOn() ? MOCK_LOCAL_COMPUTER : undefined;
    const transportFactory: TransportFactory = (context) =>
      lazyMockTransport(config.scenario, context.attempt, computer);
    const options: ClientOptions = {
      url: config.daemonUrl ?? DEFAULT_WS_URL,
      token: "mock",
      transportLabel: "mock",
      transportFactory,
      requestTimeoutMs: 10_000,
      // The visual regression scenarios need a deterministic stop: `offline`
      // drops the socket and gives up, `error` reconnects once and fails the
      // reload so the partial-failure banner is rendered.
      reconnect:
        config.scenario === "offline"
          ? { baseMs: 100, maxMs: 100, jitter: 0, maxAttempts: 0 }
          : config.scenario === "error"
            ? { baseMs: 120, maxMs: 120, jitter: 0, maxAttempts: 8 }
            : { baseMs: 300, maxMs: 4_000, jitter: 0.2, maxAttempts: 8 },
    };
    const client = new ReinClient(options);
    mockConnectors.add(client);
    return client;
  }

  if (config.localSecure) {
    return new ReinClient({
      url: config.daemonUrl ?? DEFAULT_WS_URL,
      token: null,
      transportLabel: "encrypted",
      transportFactory: createSecureTransportFactory({
        pairing: config.pairing,
        relay: config.relay,
      }),
      requestTimeoutMs: 10_000,
      reconnect: { baseMs: 400, maxMs: 8_000, jitter: 0.2, maxAttempts: 10 },
    });
  }

  const url = config.daemonUrl ?? DEFAULT_WS_URL;
  // In the desktop app the shell names the address and token for each
  // connection: what the page booted with may be another user's by now
  // (ADR-261).
  const shell = isLoopbackWsUrl(url) ? localDaemonShell() : null;
  const client =
    config.wslPrimary && config.token && isLoopbackWsUrl(url)
      ? createWslPrimaryClient(config.wslPrimary, url, config.token)
      : shell
        ? createVerifiedLocalClient(shell, url)
        : new ReinClient({ url, token: config.token, transportLabel: "direct" });
  // The desktop's own daemon is reached this way only: its token, over
  // loopback (ADR-142). The mark is half of the proof `ownDaemonClient`
  // needs; the other half is the hello's journal id.
  if (config.token && isLoopbackWsUrl(url)) loopbackConnectors.add(client);
  return client;
}

/** Clients `createLocalClient` made for a daemon token over loopback. */
const loopbackConnectors = new WeakSet<ReinClient>();

/** Clients `createLocalClient` made on the mock daemon (demo mode, `?mock=1`). */
const mockConnectors = new WeakSet<ReinClient>();

/**
 * Whether `client` is the local connector's mock daemon: demo mode or the
 * dev mock, which reaches no computer at all, so its "This computer" is
 * the demo's own by construction (ADR-142).
 */
export function isMockConnector(client: ReinClient): boolean {
  return mockConnectors.has(client);
}

/**
 * Whether `client` is the local connector's: a daemon token sent over a
 * loopback WebSocket, never a pairing, a relay or another computer's
 * address. Only such a client can be this desktop's own daemon (ADR-142).
 */
export function isLoopbackConnector(client: ReinClient): boolean {
  return loopbackConnectors.has(client);
}

/** Whether `url` is a `ws://` address on this computer's loopback. */
export function isLoopbackWsUrl(url: string): boolean {
  try {
    const parsed = new URL(url);
    if (parsed.protocol !== "ws:") return false;
    const host = parsed.hostname.replace(/^\[|\]$/g, "");
    return host === "localhost" || host === "::1" || /^127(\.\d{1,3}){3}$/.test(host);
  } catch {
    return false;
  }
}
