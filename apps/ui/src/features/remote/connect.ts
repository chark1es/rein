/**
 * rein-connect client.
 *
 * Every call that authenticates does so with an Ed25519 DPoP proof produced by
 * the Rust wasm module: TypeScript moves opaque strings and never sees a
 * signing key. Session tokens live in the platform secret store, not in
 * `localStorage` (ADR-010, ADR-011).
 */

import { isDemoMode } from "@/features/demo/demoMode";
import type {
  AccountDeleteRequest,
  AccountSettingsRequest,
  ConnectDevice,
  ConnectDeviceKind,
  ConnectErrorBody,
  ConnectMeResponse,
  ConnectPushStatus,
  ConnectUser,
  DeviceGrantApproveRequest,
  DeviceGrantApproveResponse,
  DeviceGrantLookupRequest,
  DeviceGrantLookupResponse,
  DeviceGrantPollResponse,
  DeviceGrantStartResponse,
  DeviceRegistration,
  LibrarySyncRequest,
  LibrarySyncResponse,
  LoginCompleteResponse,
  LoginStartResponse,
  MachineHost,
  MachineRenamed,
  MachineRenameRequest,
  MachineSummary,
  PairingClaimResponse,
  PairingCreateResponse,
  PairingInfo,
  PairScope,
  ProviderInfo,
} from "@/gen";
import {
  connect_proof,
  identity_public,
  pairing_sas,
} from "@/gen/transport-wasm/rein_transport_wasm";
import { ensureDeviceIdentity, RelayMintError } from "@/lib/client/secure";
import { loadTransportWasm } from "@/lib/client/wasm";
import { MACHINES_FILTER_HEADERS, machinesFilter, PROOF_HEADERS } from "@/lib/legacy";
import { base64UrlToHex } from "@/lib/platform/pairingUrl";
import { signedOutElsewhere } from "@/lib/store/cache/instance";

import { type DeviceLabel, deviceLabel, platformFromUserAgent } from "./deviceName";
import { RemoteFailure } from "./remoteError";
import {
  deleteSecret,
  getSecretStrict,
  letGoOfSecret,
  peekSecret,
  readSecretFresh,
  setSecret,
} from "./secretStore";

const CREDENTIALS_KEY = "credentials";

/**
 * Upper bound on one relay request. The relay is optional infrastructure; a
 * hung connect deployment must not leave a sign-in or settings page spinning
 * forever. Long-lived flows (device-code polling) make one bounded request per
 * poll and keep their own loop semantics.
 */
export const CONNECT_REQUEST_TIMEOUT_MS = 8_000;

/**
 * The word Connect needs in `DELETE /v1/me` before it deletes an account, and
 * the word the person types to confirm. It is the same in every language
 * (`ACCOUNT_DELETE_CONFIRMATION` in rein-protocol, ADR-068).
 */
export const ACCOUNT_DELETE_CONFIRMATION = "DELETE";

/** A signal that aborts one relay request after `ms`. */
export function requestTimeoutSignal(ms = CONNECT_REQUEST_TIMEOUT_MS): AbortSignal {
  if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") {
    return AbortSignal.timeout(ms);
  }
  // Older webviews (and some test runtimes) lack AbortSignal.timeout.
  const controller = new AbortController();
  setTimeout(() => controller.abort(), ms);
  return controller.signal;
}

/**
 * The response header a relay adds when it served `?linked=true` by filtering
 * (a 1.x relay names it `x-h4rn-machine-filter`; both are read).
 *
 * Its absence means an older relay answered with the whole account, so the
 * caller must not treat that list as this device's linked machines.
 */
export const MACHINES_FILTER_HEADER = MACHINES_FILTER_HEADERS[0];

/** A linked-machine answer that says whether the relay honoured the filter. */
export type LinkedMachines = {
  /** False for an older relay that ignores `?linked=true`. */
  supported: boolean;
  machines: MachineSummary[];
};

/** Connect's `expires_in` is an i64 on the wire, a number in JSON. */
export type SessionTokens = {
  access_token: string;
  refresh_token: string;
  expires_in: number;
  token_type: string;
};

export type RemoteCredentials = {
  connectUrl: string;
  user: ConnectUser;
  device: ConnectDevice;
  tokens: SessionTokens;
  /** Epoch milliseconds; computed when tokens are stored. */
  expires_at: number;
};

/** What Connect actually removed under the account lock. */
export type RemovalReceipt = { machine_id: string | null; revoked_device_ids: string[] };

export type ConnectError = Error & { code: string; hint: string | null; status?: number };

/**
 * The code a {@link ConnectError} carries when the relay's answer had none
 * of its own: a bare HTTP status, such as an older relay's 404 for a route it
 * doesn't have.
 */
export const CONNECT_ERROR_NO_CODE = "connect_error";

function errorFromBody(status: number, body: ConnectErrorBody | null): ConnectError {
  // The relay's own message is shown as sent; a bare status is the client's
  // words, kept as a kind so a language switch relabels it.
  const error = (
    body?.message
      ? new Error(body.message)
      : new RemoteFailure({ kind: "connectStatus", params: { status } })
  ) as ConnectError;
  error.code = body?.code ?? CONNECT_ERROR_NO_CODE;
  error.hint = body?.hint ?? null;
  error.status = status;
  return error;
}

/**
 * Connect's code for a device whose key was revoked: 403 at sign-in start or
 * completion, 401 on an authenticated request or a refresh. The key will never
 * be accepted again, so the only way back is a new one.
 */
export const DEVICE_REVOKED = "device_revoked";

export function isDeviceRevoked(error: unknown): boolean {
  return (error as Partial<ConnectError> | null)?.code === DEVICE_REVOKED;
}

/** Refresh the access token this long before it expires when minting. */
const RELAY_TOKEN_REFRESH_MARGIN_MS = 60_000;

/** `expires_at` is stored this much before the token's real expiry. */
const TOKEN_EXPIRY_SLACK_MS = 30_000;

/**
 * Codes with which rein-connect refuses a refresh for good: the refresh token
 * is expired, rotated away or revoked. Only these mean "signed out"; any other
 * failure (a 5xx, a proxy's 502, a rate limit, no answer) is transient.
 */
const SESSION_REFUSAL_CODES = new Set(["invalid_grant", "invalid_token"]);

/**
 * Whether rein-connect refused this session's refresh token for good
 * (`invalid_grant`: expired, rotated away or revoked). Only this, or a
 * revoked device, means signed out; a network error, a 5xx or a rate limit
 * leaves the session as it is (ADR-100).
 */
export function isRefreshRefused(error: unknown): boolean {
  return (error as Partial<ConnectError> | null)?.code === "invalid_grant";
}

/** Whether rein-connect refused the session itself, as opposed to failing. */
function isSessionRefusal(error: unknown): boolean {
  const code = (error as Partial<ConnectError> | null)?.code;
  return code !== undefined && SESSION_REFUSAL_CODES.has(code);
}

function errorText(error: unknown): string | undefined {
  return error instanceof Error ? error.message : undefined;
}

let deviceRevokedHandler: ((client: ConnectClient) => void) | null = null;

/**
 * Who to tell when an authenticated request learns this device was revoked
 * from elsewhere. The remote store signs out and replaces the key; keeping it
 * here means no call site has to recognise the error itself.
 */
export function onDeviceRevoked(handler: ((client: ConnectClient) => void) | null): void {
  deviceRevokedHandler = handler;
}

async function readError(response: Response): Promise<ConnectError> {
  try {
    const body = (await response.json()) as ConnectErrorBody;
    return errorFromBody(response.status, body);
  } catch {
    return errorFromBody(response.status, null);
  }
}

function join(base: string, path: string): string {
  return `${base.replace(/\/+$/, "")}${path}`;
}

export function normalizeTokens(tokens: {
  access_token: string;
  refresh_token: string;
  expires_in: number | bigint;
  token_type: string;
}): SessionTokens {
  return {
    access_token: tokens.access_token,
    refresh_token: tokens.refresh_token,
    expires_in: Number(tokens.expires_in),
    token_type: tokens.token_type,
  };
}

// Base64url to hex lives with the link decoders that need it too.
export { base64UrlToHex };

/** Public identity of this device, as connect wants it registered. */
export async function deviceRegistration(
  kind: ConnectDeviceKind,
  name: string,
  platform: string = platformLabel(),
): Promise<DeviceRegistration> {
  await loadTransportWasm();
  const identity = await ensureDeviceIdentity();
  const publicIdentity = JSON.parse(identity_public(identity)) as {
    proofPublicKey: string;
    noisePublic: string;
  };
  return {
    name,
    kind,
    proof_public_key: publicIdentity.proofPublicKey,
    noise_static_public_key: publicIdentity.noisePublic,
    platform,
    machine_name: kind === "daemon" ? name : null,
  };
}

/** The platform the user agent names; the shells report theirs (`deviceName.ts`). */
export function platformLabel(): string {
  if (typeof navigator === "undefined") return "web";
  return platformFromUserAgent(navigator.userAgent, navigator.maxTouchPoints ?? 0);
}

async function randomNonce(): Promise<string> {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return btoa(String.fromCharCode(...bytes))
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
}

/**
 * Every read, write and clear of the stored credentials runs in order.
 *
 * A client decides whether to write inside this queue (see
 * `ConnectClient.saveCredentials`), and sign-out closes the client before it
 * queues its clear. So a late write either lands before that clear and is
 * cleared with it, or sees the client closed and is skipped; it can never land
 * after the clear, nor over a newer sign-in's credentials.
 *
 * The cost: a secret-store call that never settles (a keychain prompt left
 * open) holds up every later credential read and write for this page load.
 * The store's own calls already turn failures into results, so only a true
 * hang does this, and then nothing else could use the keychain either.
 */
let credentialsQueue: Promise<unknown> = Promise.resolve();

function withCredentialsLock<T>(task: () => Promise<T>): Promise<T> {
  const result = credentialsQueue.then(task);
  credentialsQueue = result.catch(() => undefined);
  return result;
}

function parseCredentials(raw: string | null): RemoteCredentials | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as RemoteCredentials;
    if (!parsed.connectUrl || !parsed.tokens?.access_token) return null;
    return parsed;
  } catch {
    return null;
  }
}

/**
 * Reads the persisted credentials, if this device is signed in.
 *
 * Rejects when the secret store could not answer (ADR-100): that is not
 * "signed out", and the caller must not act as if it were.
 *
 * Another tab's sign-out signed this one out too, until it is loaded again or
 * somebody signs in here: a session stored since is not this tab's.
 */
export function readCredentials(): Promise<RemoteCredentials | null> {
  return withCredentialsLock(async () =>
    signedOutElsewhere() ? null : parseCredentials(await getSecretStrict(CREDENTIALS_KEY)),
  );
}

/** What {@link readCredentials} will find, as far as this page has it by now: for an answer that cannot wait. */
export function peekCredentials(): RemoteCredentials | null {
  return signedOutElsewhere() ? null : parseCredentials(peekSecret(CREDENTIALS_KEY));
}

/**
 * Runs `task` while no other tab or window of this browser refreshes the
 * same session (the Web Locks API). Several tabs of the web app share one
 * stored session; without this, two could rotate one refresh token, and
 * rein-connect revokes the whole session when a rotated token comes back
 * after its grace (ADR-011). The desktop and phone run one page.
 */
function withRefreshLock<T>(task: () => Promise<T>): Promise<T> {
  const locks = typeof navigator === "undefined" ? undefined : navigator.locks;
  if (typeof locks?.request !== "function") return task();
  return locks.request("rein.connect.refresh", task) as Promise<T>;
}

/** The session another tab saved, read past this page's cache. */
export function readCredentialsFresh(): Promise<RemoteCredentials | null> {
  return withCredentialsLock(async () => parseCredentials(await readSecretFresh(CREDENTIALS_KEY)));
}

export function writeCredentials(credentials: RemoteCredentials): Promise<void> {
  return withCredentialsLock(() => setSecret(CREDENTIALS_KEY, JSON.stringify(credentials)));
}

/** Ends the stored session; only this page's copy of it once another tab signed out. */
export function clearCredentials(): Promise<void> {
  return withCredentialsLock(async () => {
    if (signedOutElsewhere()) letGoOfSecret(CREDENTIALS_KEY);
    else await deleteSecret(CREDENTIALS_KEY);
  });
}

/**
 * Whether other pages of this build may hold the same session: the browser,
 * where every tab of the app shares one stored session. The desktop and
 * phone run one page each.
 */
function shareSessionAcrossPages(): boolean {
  if (typeof window === "undefined") return false;
  return !(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
}

/**
 * The machine this desktop app's own local daemon is signed in as, or null
 * (`watchLocalComputerMachine`). Reported on refresh (ADR-100).
 */
let localComputerMachine: string | null = null;

/** Sets the machine the app's own local daemon is signed in as. */
export function setLocalComputerMachine(machineId: string | null): void {
  localComputerMachine = machineId;
}

/** This device's name for a refresh, or nothing when it can't be had. */
async function deviceLabelForRefresh(): Promise<DeviceLabel | null> {
  try {
    return await deviceLabel();
  } catch {
    return null;
  }
}

/** Demo mode (ADR-069) never reaches a relay, whatever asks. */
function refuseInDemo(): void {
  if (isDemoMode()) throw new RemoteFailure({ kind: "demoMode" });
}

async function publicJson<T>(
  baseUrl: string,
  path: string,
  init: { method?: string; body?: unknown } = {},
): Promise<T> {
  refuseInDemo();
  const response = await fetch(join(baseUrl, path), {
    method: init.method ?? "GET",
    headers: { "content-type": "application/json" },
    ...(init.body === undefined ? {} : { body: JSON.stringify(init.body) }),
    signal: requestTimeoutSignal(),
  });
  if (!response.ok) throw await readError(response);
  if (response.status === 204) return undefined as T;
  return (await response.json()) as T;
}

// ---------------------------------------------------------------------------
// Unauthenticated auth endpoints
// ---------------------------------------------------------------------------

export function listProviders(connectUrl: string): Promise<ProviderInfo[]> {
  return publicJson<ProviderInfo[]>(connectUrl, "/v1/auth/providers");
}

export async function startLogin(
  connectUrl: string,
  provider: string,
  redirectUri: string,
  device: DeviceRegistration,
): Promise<LoginStartResponse> {
  return publicJson<LoginStartResponse>(connectUrl, `/v1/auth/${provider}/start`, {
    method: "POST",
    body: { redirect_uri: redirectUri, device },
  });
}

export async function completeLogin(
  connectUrl: string,
  provider: string,
  state: string,
  code: string,
  redirectUri: string,
): Promise<LoginCompleteResponse> {
  return publicJson<LoginCompleteResponse>(connectUrl, `/v1/auth/${provider}/complete`, {
    method: "POST",
    body: { state, code, redirect_uri: redirectUri },
  });
}

export async function startDeviceGrant(
  connectUrl: string,
  provider: string,
  device: DeviceRegistration,
): Promise<DeviceGrantStartResponse> {
  return publicJson<DeviceGrantStartResponse>(connectUrl, "/v1/auth/device/start", {
    method: "POST",
    body: { provider, device },
  });
}

export function pollDeviceGrant(
  connectUrl: string,
  grantId: string,
): Promise<DeviceGrantPollResponse> {
  return publicJson<DeviceGrantPollResponse>(connectUrl, "/v1/auth/device/poll", {
    method: "POST",
    body: { grant_id: grantId },
  });
}

// ---------------------------------------------------------------------------
// Authenticated client
// ---------------------------------------------------------------------------

export class ConnectClient {
  private credentials: RemoteCredentials;
  private refreshing: Promise<void> | null = null;
  private revokedReported = false;
  private closed = false;

  constructor(credentials: RemoteCredentials) {
    this.credentials = credentials;
  }

  get connectUrl(): string {
    return this.credentials.connectUrl;
  }

  get user(): ConnectUser {
    return this.credentials.user;
  }

  get device(): ConnectDevice {
    return this.credentials.device;
  }

  get tokens(): SessionTokens {
    return this.credentials.tokens;
  }

  /**
   * Ends this client's session: sign-out (including one forced by a
   * revocation) calls it so a refresh still in flight cannot write these
   * credentials back after they were cleared.
   */
  close(): void {
    this.closed = true;
  }

  /**
   * Stores this session's credentials unless the session has ended. The check
   * runs inside the credential queue, which is what makes it safe against a
   * sign-out (see `withCredentialsLock`). After one in another tab, the stored
   * session is not this client's to replace.
   */
  private saveCredentials(): Promise<void> {
    const credentials = this.credentials;
    return withCredentialsLock(async () => {
      if (this.closed || signedOutElsewhere()) return;
      await setSecret(CREDENTIALS_KEY, JSON.stringify(credentials));
    });
  }

  /** Persists the current credentials after a refresh or rotation. */
  private persist(): Promise<void> {
    this.credentials = {
      ...this.credentials,
      tokens: this.credentials.tokens,
      expires_at: Date.now() + Math.max(0, Number(this.credentials.tokens.expires_in) - 30) * 1_000,
    };
    return this.saveCredentials();
  }

  /** Updates the stored account and device, e.g. after a rename. */
  updateAccount(user: ConnectUser, device: ConnectDevice): Promise<void> {
    this.credentials = { ...this.credentials, user, device };
    return this.saveCredentials();
  }

  private async proof(
    method: string,
    path: string,
  ): Promise<{
    proof: string;
    timestamp: string;
    nonce: string;
  }> {
    await loadTransportWasm();
    const identity = await ensureDeviceIdentity();
    const timestamp = Math.floor(Date.now() / 1_000);
    const nonce = await randomNonce();
    const result = JSON.parse(connect_proof(identity, method, path, BigInt(timestamp), nonce)) as {
      proof: string;
      timestamp: number;
      nonce: string;
    };
    return {
      proof: result.proof,
      timestamp: String(result.timestamp),
      nonce: result.nonce,
    };
  }

  private async refresh(): Promise<void> {
    if (this.refreshing) return this.refreshing;
    this.refreshing = withRefreshLock(async () => {
      // Another tab may have rotated the token while this one waited for the
      // lock, or since it loaded. Its saved session is the live one; a token
      // it still has time on needs no refresh of its own. One saved after a
      // sign-out is another sign-in's, and not this client's to use or to end.
      if (shareSessionAcrossPages() && !signedOutElsewhere()) {
        const saved = await readCredentialsFresh();
        if (
          !this.closed &&
          saved !== null &&
          saved.connectUrl === this.connectUrl &&
          saved.device.id === this.credentials.device.id &&
          saved.tokens.refresh_token !== this.credentials.tokens.refresh_token
        ) {
          this.credentials = {
            ...this.credentials,
            tokens: saved.tokens,
            expires_at: saved.expires_at,
          };
          if (Date.now() < saved.expires_at) return;
        }
      }
      const label = await deviceLabelForRefresh();
      const tokens = normalizeTokens(
        await publicJson<{
          access_token: string;
          refresh_token: string;
          expires_in: number | bigint;
          token_type: string;
        }>(this.connectUrl, "/v1/auth/refresh", {
          method: "POST",
          body: {
            refresh_token: this.credentials.tokens.refresh_token,
            // The relay takes the name unless a person renamed the device,
            // so devices named before ADR-100 get a real name (ADR-100).
            ...(label ? { device_name: label.name, platform: label.platform } : {}),
            // The computer this desktop app runs on, as its own daemon says,
            // so the two show as one computer (ADR-100).
            ...(localComputerMachine && this.credentials.device.kind === "desktop"
              ? { host_machine_id: localComputerMachine }
              : {}),
          },
        }),
      );
      this.credentials = { ...this.credentials, tokens };
      // Saved before anything uses the new token: rein-connect already
      // retired the old one, and a quit now must not leave it on disk.
      await this.persist();
    });
    try {
      await this.refreshing;
    } finally {
      this.refreshing = null;
    }
  }

  private async authorized(
    method: string,
    path: string,
    body?: unknown,
    retried = false,
  ): Promise<Response> {
    refuseInDemo();
    if (Date.now() >= this.credentials.expires_at) {
      try {
        await this.refresh();
      } catch (error) {
        if (isDeviceRevoked(error)) throw this.revoked(error);
        // The access token may still be valid; let the request decide.
      }
    }
    // The relay verifies the proof over `parts.uri.path()`, which never
    // includes the query string. A path such as `/v1/machines?linked=true`
    // must still be fetched with its query, but signed without it.
    const proof = await this.proof(method, path.split("?")[0] ?? path);
    const response = await fetch(join(this.connectUrl, path), {
      method,
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${this.credentials.tokens.access_token}`,
        [PROOF_HEADERS.proof]: proof.proof,
        [PROOF_HEADERS.timestamp]: proof.timestamp,
        [PROOF_HEADERS.nonce]: proof.nonce,
      },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      signal: requestTimeoutSignal(),
    });
    if (response.status === 401) {
      const error = await readError(response);
      // A revoked device has nothing to refresh: its refresh token is revoked
      // with it, and a retry would only repeat the 401.
      if (isDeviceRevoked(error)) throw this.revoked(error);
      if (retried) throw error;
      try {
        await this.refresh();
      } catch (refreshError) {
        throw isDeviceRevoked(refreshError) ? this.revoked(refreshError) : refreshError;
      }
      return this.authorized(method, path, body, true);
    }
    if (!response.ok) throw await readError(response);
    return response;
  }

  /** Reports a revocation once per client and hands the error back to throw. */
  private revoked(error: unknown): unknown {
    if (!this.revokedReported) {
      this.revokedReported = true;
      deviceRevokedHandler?.(this);
    }
    return error;
  }

  private async authorizedJson<T>(method: string, path: string, body?: unknown): Promise<T> {
    const response = await this.authorized(method, path, body);
    if (response.status === 204) return undefined as T;
    return (await response.json()) as T;
  }

  me(): Promise<ConnectMeResponse> {
    return this.authorizedJson<ConnectMeResponse>("GET", "/v1/me");
  }

  /**
   * Deletes this account on Connect, with every device, machine link, alert
   * registration, usage row and synced skill it holds (ADR-068). The caller
   * signs out locally afterwards; the credentials stop working at once.
   */
  async deleteAccount(): Promise<void> {
    const body: AccountDeleteRequest = { confirm: ACCOUNT_DELETE_CONFIRMATION };
    await this.authorized("DELETE", "/v1/me", body);
  }

  async machines(options: { linked?: boolean } = {}): Promise<MachineSummary[]> {
    const query = options.linked ? "?linked=true" : "";
    return this.authorizedJson<MachineSummary[]>("GET", `/v1/machines${query}`);
  }

  /**
   * The machines this device is linked to, and whether the relay filtered.
   *
   * An older relay ignores `?linked=true` and answers with every machine on
   * the account. Its response has no filter marker, so the caller can fall
   * back instead of treating the whole account as this device's links (which
   * would announce other people's hosts going offline here).
   */
  async linkedMachines(): Promise<LinkedMachines> {
    const response = await this.authorized("GET", "/v1/machines?linked=true");
    if (machinesFilter(response.headers) !== "linked") {
      return { supported: false, machines: [] };
    }
    return {
      supported: true,
      machines: (await response.json()) as MachineSummary[],
    };
  }

  /** Switches one host of a machine on or off for the whole account (ADR-057). */
  async setHostEnabled(machineId: string, hostId: string, enabled: boolean): Promise<MachineHost> {
    return this.authorizedJson<MachineHost>(
      "PUT",
      `/v1/machines/${encodeURIComponent(machineId)}/hosts/${encodeURIComponent(hostId)}/enabled`,
      { enabled },
    );
  }

  /**
   * Approves this computer's own sign-in with this desktop's session
   * (ADR-096): the local daemon started a device grant, and this signed-in
   * desktop vouches for it, so no second browser trip is needed. A relay
   * older than this endpoint answers 404.
   */
  async approveDeviceGrant(grantId: string, userCode: string): Promise<DeviceGrantApproveResponse> {
    const body: DeviceGrantApproveRequest = { grant_id: grantId, user_code: userCode };
    return this.authorizedJson<DeviceGrantApproveResponse>("POST", "/v1/auth/device/approve", body);
  }

  /**
   * Names the computer waiting with the code `reind up` printed (ADR-121).
   * A relay older than this endpoint answers 404, like an unknown code.
   */
  async lookupDeviceGrant(userCode: string): Promise<DeviceGrantLookupResponse> {
    const body: DeviceGrantLookupRequest = { user_code: userCode };
    return this.authorizedJson<DeviceGrantLookupResponse>("POST", "/v1/auth/device/lookup", body);
  }

  /** Approves a headless computer by its code, from any app of the account (ADR-121). */
  async approveDeviceGrantByCode(userCode: string): Promise<DeviceGrantApproveResponse> {
    const body: DeviceGrantApproveRequest = { user_code: userCode };
    return this.authorizedJson<DeviceGrantApproveResponse>("POST", "/v1/auth/device/approve", body);
  }

  /** Lets a device waiting for approval in (ADR-121). */
  async approveWaitingDevice(id: string): Promise<void> {
    await this.authorized("POST", `/v1/devices/${encodeURIComponent(id)}/approve`);
  }

  /** Turns the account's "require approval for new devices" on or off (ADR-121). */
  async setRequireDeviceApproval(on: boolean): Promise<void> {
    const body: AccountSettingsRequest = { require_device_approval: on };
    await this.authorized("PUT", "/v1/account/settings", body);
  }

  /**
   * Turns the account's "Sync skills and MCP servers" on or off (ADR-135),
   * on its own endpoint: no other account setting rides along, so a stale
   * view of one can never be written back. Resolves what rein-connect
   * stored; a relay without the switch has no such answer.
   */
  async setLibrarySync(on: boolean): Promise<LibrarySyncResponse | undefined> {
    const body: LibrarySyncRequest = { library_sync: on };
    return this.authorizedJson<LibrarySyncResponse | undefined>("PUT", "/v1/me/library-sync", body);
  }

  /**
   * The account's "Sync memory and instructions" switch (ADR-249): only an
   * app a person signed in to may turn it; every computer hears it.
   */
  async vaultSwitch(): Promise<{ vault_sync: boolean; revision: number }> {
    return this.authorizedJson<{ vault_sync: boolean; revision: number }>(
      "GET",
      "/v1/vault/switch",
    );
  }

  async setVaultSync(on: boolean): Promise<{ vault_sync: boolean; revision: number }> {
    return this.authorizedJson<{ vault_sync: boolean; revision: number }>(
      "PUT",
      "/v1/vault/switch",
      { vault_sync: on },
    );
  }

  async devices(): Promise<ConnectDevice[]> {
    return this.authorizedJson<ConnectDevice[]>("GET", "/v1/devices");
  }

  async renameDevice(id: string, name: string): Promise<ConnectDevice> {
    return this.authorizedJson<ConnectDevice>("PATCH", `/v1/devices/${id}`, { name });
  }

  /**
   * Renames a computer of the account (ADR-141); `null` gives it its host
   * name again. A rein-connect older than computer names answers 404 or 405
   * without a code.
   */
  async renameMachine(id: string, name: string | null): Promise<MachineRenamed> {
    const body: MachineRenameRequest = { name };
    return this.authorizedJson<MachineRenamed>(
      "PUT",
      `/v1/machines/${encodeURIComponent(id)}/name`,
      body,
    );
  }

  /** The daemon is the one shown when confirming, or absent on an orphaned machine. */
  async removeMachine(id: string, daemonId: string | null): Promise<RemovalReceipt> {
    const query = daemonId ? `?daemon_device_id=${encodeURIComponent(daemonId)}` : "";
    return this.authorizedJson<RemovalReceipt>(
      "DELETE",
      `/v1/machines/${encodeURIComponent(id)}${query}`,
    );
  }

  /** Never fall back to a device DELETE if the relay lacks this guarded route. */
  async revokePreviousInstallation(id: string): Promise<RemovalReceipt> {
    return this.authorizedJson<RemovalReceipt>(
      "DELETE",
      `/v1/devices/${encodeURIComponent(id)}/previous-installation`,
    );
  }

  /** Older relays reply with 204, without a list of the affected devices. */
  async revokeDevice(id: string): Promise<RemovalReceipt | undefined> {
    return this.authorizedJson<RemovalReceipt | undefined>(
      "DELETE",
      `/v1/devices/${encodeURIComponent(id)}?receipt=true`,
    );
  }

  /** Registers or rotates this install's FCM token (ADR-051). */
  async registerPushDevice(input: {
    deviceId: string;
    token: string;
    platform?: "android" | "ios";
    packageName?: string;
    appVersion?: string;
    /** `false` mutes alerts for completed turns only; an older relay ignores it. */
    finished?: boolean;
    /** This build can remove one thread's notification quietly; unset means no. */
    clears?: boolean;
  }): Promise<void> {
    await this.authorized("PUT", "/v1/push/devices", {
      device_id: input.deviceId,
      token: input.token,
      platform: input.platform ?? "android",
      package_name: input.packageName ?? null,
      app_version: input.appVersion ?? null,
      finished: input.finished ?? null,
      clears: input.clears ?? null,
    });
  }

  /** Removes this install's push registration. */
  async deregisterPushDevice(deviceId: string): Promise<void> {
    await this.authorized("DELETE", `/v1/push/devices/${deviceId}`);
  }

  /** Whether this relay can push, and how many installs the account has. */
  async pushStatus(): Promise<ConnectPushStatus> {
    return this.authorizedJson<ConnectPushStatus>("GET", "/v1/push/status");
  }

  async listPairings(): Promise<PairingInfo[]> {
    return this.authorizedJson<PairingInfo[]>("GET", "/v1/pairings");
  }

  async createPairing(machineId: string, scopes?: PairScope[]): Promise<PairingCreateResponse> {
    return this.authorizedJson<PairingCreateResponse>("POST", "/v1/pairings", {
      machine_id: machineId,
      ...(scopes ? { scopes } : {}),
    });
  }

  async revokePairing(id: string): Promise<void> {
    await this.authorized("DELETE", `/v1/pairings/${id}`);
  }

  async claimPairing(payload: string, name: string): Promise<PairingClaimResponse> {
    await loadTransportWasm();
    const identity = await ensureDeviceIdentity();
    const publicIdentity = JSON.parse(identity_public(identity)) as {
      proofPublicKey: string;
      noisePublic: string;
    };
    return this.authorizedJson<PairingClaimResponse>("POST", "/v1/pairings/claim", {
      payload,
      device_public_key: publicIdentity.proofPublicKey,
      noise_static_public_key: publicIdentity.noisePublic,
      device_name: name,
    });
  }

  /** Claims a pairing by the code typed from the daemon, instead of a scanned QR. */
  async claimPairingCode(code: string, name: string): Promise<PairingClaimResponse> {
    await loadTransportWasm();
    const identity = await ensureDeviceIdentity();
    const publicIdentity = JSON.parse(identity_public(identity)) as {
      proofPublicKey: string;
      noisePublic: string;
    };
    return this.authorizedJson<PairingClaimResponse>("POST", "/v1/pairings/claim-code", {
      code,
      device_public_key: publicIdentity.proofPublicKey,
      noise_static_public_key: publicIdentity.noisePublic,
      device_name: name,
    });
  }

  /**
   * The short authentication string for a daemon key connect handed over.
   * Derived in Rust from this device's key and `daemonNoiseKeyHex`.
   */
  async pairingSas(daemonNoiseKeyHex: string): Promise<string> {
    await loadTransportWasm();
    const identity = await ensureDeviceIdentity();
    const own = JSON.parse(identity_public(identity)) as { noisePublic: string };
    return pairing_sas(base64UrlToHex(own.noisePublic), daemonNoiseKeyHex);
  }

  /**
   * Builds an authenticated relay WebSocket URL for one attempt.
   *
   * The access token travels in the URL, so a token that is expired or about
   * to expire is refreshed first: a reconnect after a long idle must not dial
   * the relay with a token it will refuse. Throws {@link RelayMintError}:
   * `signed_out` when the session is gone (revoked, refresh refused, signed
   * out), `network` when rein-connect could not be reached and the token
   * already expired.
   */
  async mintRelayUrl(machineId: string): Promise<string> {
    if (this.closed) throw new RelayMintError("signed_out");
    if (Date.now() >= this.credentials.expires_at - RELAY_TOKEN_REFRESH_MARGIN_MS) {
      try {
        await this.refresh();
      } catch (error) {
        if (isDeviceRevoked(error)) {
          this.revoked(error);
          throw new RelayMintError("signed_out", errorText(error));
        }
        if (isSessionRefusal(error)) throw new RelayMintError("signed_out", errorText(error));
        // rein-connect was not reachable. `expires_at` is stored 30 s early,
        // so a token inside that margin is still worth one try.
        if (Date.now() >= this.credentials.expires_at + TOKEN_EXPIRY_SLACK_MS) {
          throw new RelayMintError("network", errorText(error));
        }
      }
    }
    if (this.closed) throw new RelayMintError("signed_out");
    const proof = await this.proof("GET", "/relay");
    const url = new URL(join(this.connectUrl, "/relay"));
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    url.searchParams.set("access_token", this.credentials.tokens.access_token);
    url.searchParams.set("proof", proof.proof);
    url.searchParams.set("timestamp", proof.timestamp);
    url.searchParams.set("nonce", proof.nonce);
    url.searchParams.set("machine_id", machineId);
    return url.toString();
  }

  /**
   * Ends the session on the relay without touching local credentials.
   *
   * Deliberately skips refresh and persistence: sign-out deletes the stored
   * credentials in parallel, and a token refresh here could write them back.
   */
  async revokeSession(timeoutMs = CONNECT_REQUEST_TIMEOUT_MS): Promise<void> {
    refuseInDemo();
    const proof = await this.proof("POST", "/v1/auth/logout");
    await fetch(join(this.connectUrl, "/v1/auth/logout"), {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${this.credentials.tokens.access_token}`,
        [PROOF_HEADERS.proof]: proof.proof,
        [PROOF_HEADERS.timestamp]: proof.timestamp,
        [PROOF_HEADERS.nonce]: proof.nonce,
      },
      body: JSON.stringify({ refresh_token: this.credentials.tokens.refresh_token }),
      signal: requestTimeoutSignal(timeoutMs),
    });
  }

  async logout(): Promise<void> {
    try {
      await this.revokeSession();
    } catch {
      // Local sign-out must still succeed when the relay is unreachable.
    }
    await clearCredentials();
  }
}
