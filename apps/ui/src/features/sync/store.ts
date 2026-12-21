/**
 * Vault sync (ADR-249): memory, projects and instructions kept the same on
 * every computer the person trusts, end-to-end encrypted.
 *
 * Two halves:
 * - the account's switch ("Sync memory and instructions"), which only an app
 *   a person signed in to may turn, written to rein-connect directly;
 * - each computer's own state (Settings → Sync), asked of its daemon.
 *
 * Trusting a computer is the same decision MCP sync asks about (one per pair
 * of computers), so it goes through the daemon's MCP confirmation.
 */
import { useSyncExternalStore } from "react";
import type {
  InstructionLayerRef,
  InstructionPutOutcome,
  ResponseBody,
  VaultDraft,
  VaultRequest,
  VaultStatus,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";

type Requester = (request: VaultRequest) => Promise<ResponseBody>;
let requester: Requester | null = null;

/** Answers every vault request in tests instead of a daemon. */
export function setVaultRequesterForTests(next: Requester | null): void {
  requester = next;
}

async function send(client: ReinClient, request: VaultRequest): Promise<ResponseBody> {
  if (requester) return requester(request);
  return client.request({ type: "vault", request });
}

function expect<T extends ResponseBody["type"]>(
  body: ResponseBody,
  type: T,
): Extract<ResponseBody, { type: T }> {
  // i18n-ignore-next-line: a reply of the wrong type is a daemon bug
  if (body.type !== type) throw new Error(`expected ${type}, got ${body.type}`);
  return body as Extract<ResponseBody, { type: T }>;
}

/** A computer's sync state, or `null` when its rein predates vault sync. */
export async function readVaultStatus(client: ReinClient): Promise<VaultStatus | null> {
  try {
    return expect(await send(client, { type: "status" }), "vault_status").status;
  } catch (error) {
    if (isUnsupported(error)) return null;
    throw error;
  }
}

/** An older rein that does not know vault requests. */
function isUnsupported(error: unknown): boolean {
  const code = toProtoError(error).code;
  return code === "not_implemented" || code === "invalid_request";
}

export async function syncNow(client: ReinClient): Promise<VaultStatus> {
  return expect(await send(client, { type: "sync_now" }), "vault_status").status;
}

export async function copyIntoAccount(client: ReinClient): Promise<VaultStatus> {
  return expect(await send(client, { type: "copy_into_account" }), "vault_status").status;
}

export async function dismissNotices(client: ReinClient, through: number): Promise<VaultStatus> {
  return expect(await send(client, { type: "dismiss_notices", through }), "vault_status").status;
}

/** A layer's conflicted draft; `null` when none is kept (or the computer predates it). */
export async function readDraft(
  client: ReinClient,
  layer: InstructionLayerRef,
): Promise<VaultDraft | null> {
  try {
    return expect(await send(client, { type: "draft", layer }), "vault_draft").draft;
  } catch (error) {
    if (isUnsupported(error)) return null;
    throw error;
  }
}

/** What the conflict dialog showed: the layer's revision in use and the draft. */
export interface ShownDraft {
  baseRevision: number;
  draftRev: number | null | undefined;
}

/**
 * "Use mine": saves the kept text as the layer, which then syncs. Names the
 * revision and the draft the person compared, so a pull in between answers
 * stale instead of saving text they did not see.
 */
export async function applyDraft(
  client: ReinClient,
  layer: InstructionLayerRef,
  shown?: ShownDraft,
): Promise<InstructionPutOutcome> {
  const request: VaultRequest = {
    type: "use_draft",
    layer,
    ...(shown ? { base_revision: shown.baseRevision } : {}),
    ...(shown?.draftRev != null ? { draft_rev: shown.draftRev } : {}),
  };
  return expect(await send(client, request), "instruction_put").outcome;
}

/**
 * "Keep theirs": forgets the kept text shown (`draftRev`) while the layer is
 * still the revision it was compared with, never one a later pull kept.
 * Answers the draft kept now: `null`, or the one still to decide on.
 */
export async function discardDraft(
  client: ReinClient,
  layer: InstructionLayerRef,
  shown: ShownDraft,
): Promise<VaultDraft | null> {
  const request: VaultRequest = {
    type: "discard_draft",
    layer,
    base_revision: shown.baseRevision,
    ...(shown.draftRev != null ? { draft_rev: shown.draftRev } : {}),
  };
  return expect(await send(client, request), "vault_draft").draft;
}

type Confirmer = (deviceId: string, fingerprint: string, trust: boolean) => Promise<void>;
let confirmer: Confirmer | null = null;

/** Answers trust decisions in tests instead of a daemon. */
export function setTrustConfirmerForTests(next: Confirmer | null): void {
  confirmer = next;
}

/**
 * "Trust this computer with end-to-end data": the daemon records it for the
 * fingerprint the person compared, and refuses it when that computer's key
 * changed since, or when asked from another computer.
 */
export async function decideTrust(
  client: ReinClient,
  deviceId: string,
  fingerprint: string,
  trust: boolean,
): Promise<void> {
  if (confirmer) return confirmer(deviceId, fingerprint, trust);
  await client.request({
    type: "mcp",
    request: { type: "confirm_sync_machine", device_id: deviceId, fingerprint, send: trust },
  });
}

// ----- the account's switch --------------------------------------------------

export type VaultSwitchState = {
  /** On or off; `null` until read. */
  on: boolean | null;
  /** `signed_out`, `needs_relay` (an older rein-connect), or `null`. */
  unavailable: "signed_out" | "needs_relay" | null;
  saving: boolean;
  error: string | null;
};

const initial: VaultSwitchState = { on: null, unavailable: null, saving: false, error: null };
let state: VaultSwitchState = initial;
const listeners = new Set<() => void>();

function set(patch: Partial<VaultSwitchState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function useVaultSwitch<T>(selector: (value: VaultSwitchState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(initial),
  );
}

/** Whether the account syncs memory and instructions now. */
export function useVaultSyncOn(): boolean {
  return useVaultSwitch((value) => value.on === true);
}

type SwitchApi = {
  read(): Promise<{ vault_sync: boolean } | null>;
  write(on: boolean): Promise<{ vault_sync: boolean } | null>;
};

let switchApi: SwitchApi | null = null;

/** Replaces rein-connect in tests. */
export function setVaultSwitchApiForTests(next: SwitchApi | null): void {
  switchApi = next;
  state = initial;
}

function statusOf(error: unknown): number | null {
  const status = (error as { status?: unknown } | null)?.status;
  return typeof status === "number" ? status : null;
}

/** The signed-in rein-connect client, loaded when first needed. */
async function connectClient() {
  const { loadConnectClient } = await import("@/features/remote/session");
  return loadConnectClient();
}

const connectSwitch: SwitchApi = {
  async read() {
    const client = await connectClient();
    return client ? client.vaultSwitch() : null;
  },
  async write(on) {
    const client = await connectClient();
    return client ? client.setVaultSync(on) : null;
  },
};

function api(): SwitchApi {
  return switchApi ?? connectSwitch;
}

/** Reads the account's switch from rein-connect. */
export async function loadVaultSwitch(): Promise<void> {
  try {
    const stored = await api().read();
    if (!stored) {
      set({ on: null, unavailable: "signed_out" });
      return;
    }
    set({ on: stored.vault_sync, unavailable: null, error: null });
  } catch (error) {
    const status = statusOf(error);
    if (status === 404 || status === 405) set({ on: null, unavailable: "needs_relay" });
    else set({ error: error instanceof Error ? error.message : String(error) });
  }
}

/** Turns the account's switch; resolves whether it now reads as asked. */
export async function setVaultSync(on: boolean): Promise<boolean> {
  const before = state.on;
  set({ on, saving: true, error: null });
  try {
    const stored = await api().write(on);
    if (!stored) {
      set({ on: before, saving: false, unavailable: "signed_out" });
      return false;
    }
    set({ on: stored.vault_sync, saving: false });
    return stored.vault_sync === on;
  } catch (error) {
    set({
      on: before,
      saving: false,
      error: error instanceof Error ? error.message : String(error),
    });
    return false;
  }
}
