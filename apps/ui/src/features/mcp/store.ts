/**
 * The MCP servers surface state.
 *
 * The daemon owns every decision: this module only sends typed `McpRequest`
 * values, keeps the last `McpServerView` list, and applies the transient
 * `McpServerStatus` / `McpToolCalled` events. Toggles are optimistic because a
 * switch must feel immediate; a failed request rolls the matrix back and says
 * what happened in a toast.
 */
import { useEffect, useState, useSyncExternalStore } from "react";
import type {
  Event,
  HarnessKind,
  HostId,
  McpCaller,
  McpConflictResolution,
  McpEnabledMatrix,
  McpImportPreview,
  McpRequest,
  McpServerInput,
  McpServerPatch,
  McpServerView,
  McpShareApproval,
  McpSharePolicy,
  McpSignIn,
  McpSyncResolution,
  McpSyncStatus,
  McpTestCallResult,
  McpToolInfo,
  ProtoError,
  ResponseBody,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientProto, ReinRequestError, toProtoError } from "@/lib/client/errors";
import { i18n, translateNamespace } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { getClient, getState, onClientChange, pushToast } from "@/lib/store/appStore";
import { mcpServerChanged, normaliseMcpName } from "./editor";
import { MCP_HARNESSES } from "./status";

export type McpState = {
  servers: McpServerView[];
  loading: boolean;
  refreshing: boolean;
  /** Why the list could not load, kept as sent so a client error relabels. */
  error: ProtoError | null;
  /** Which request failed, worded by the page as `library:errors.actions.<kind>`. */
  errorAction: McpAction | null;
  /** Wall-clock time of the last authoritative list or status event. */
  checkedAt: number | null;
  /** Recent live tool calls, newest first. */
  activity: McpToolActivity[];
  /** In-flight mutations, keyed by `name:kind`. */
  pending: Record<string, boolean>;
  /** Shared tool calls waiting for this machine's decision, oldest first. */
  approvals: McpShareApproval[];
  /** MCP sync between the account's machines (ADR-136); null until read. */
  sync: McpSyncStatus | null;
};

/** A request whose failure the MCP page shows in its error banner. */
export type McpAction = "listServers";

export type McpToolActivity = {
  id: string;
  server: string;
  tool: string;
  qualifiedName: string;
  caller: McpCaller;
  ok: boolean;
  durationMs: number;
  error: string | null;
  at: string;
};

const MAX_ACTIVITY = 40;

const initialState: McpState = {
  servers: [],
  loading: false,
  refreshing: false,
  error: null,
  errorAction: null,
  checkedAt: null,
  activity: [],
  pending: {},
  approvals: [],
  sync: null,
};

let state: McpState = initialState;
const listeners = new Set<() => void>();

function set(patch: Partial<McpState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function getMcpState(): McpState {
  return state;
}

/** Test seam: replace the protocol client with a deterministic responder. */
let requester: ((request: McpRequest) => Promise<ResponseBody>) | null = null;

export function setMcpRequesterForTests(
  next: ((request: McpRequest) => Promise<ResponseBody>) | null,
): void {
  requester = next;
}

/** Test seam: whether the daemon answers `create`/`update`; null asks the client. */
let editsForTests: boolean | null = null;

export function setMcpEditsForTests(next: boolean | null): void {
  editsForTests = next;
}

/**
 * Whether the daemon in front answers the editor's `create` and `update`
 * (`hello.mcp_edits`). An older one gets `upsert`, guarded here as far as a
 * client can.
 */
export function mcpEditsSupported(): boolean {
  if (editsForTests !== null) return editsForTests;
  try {
    return getClient().mcpEdits;
  } catch {
    return false;
  }
}

/**
 * Bumped whenever another computer comes to the front (ADR-115): what was
 * read, or is put back, for the computer before it says nothing about this one.
 */
let hubGeneration = 0;

/**
 * The computer in front as a request starts. All of that request goes there,
 * however many steps it takes, and nothing it brings back or puts back reaches
 * the list of another computer that came to the front meanwhile (ADR-265).
 */
function thisHub() {
  const generation = hubGeneration;
  let app: ReinClient | null = null;
  try {
    app = requester ? null : getClient();
  } catch {
    // No client yet: `send` says so, where its caller hears it.
  }
  const inFront = () => generation === hubGeneration;
  return {
    inFront,
    send: async (
      request: McpRequest,
      options: { timeoutMs?: number } = {},
    ): Promise<ResponseBody> => {
      if (requester) return requester(request);
      return (app ?? getClient()).request({ type: "mcp", request }, options);
    },
    set: (patch: Partial<McpState>) => {
      if (inFront()) set(patch);
    },
  };
}

type Hub = ReturnType<typeof thisHub>;

/** The list was asked for, so the next computer's is read as well. */
let listWanted = false;
/** The generation a list read is on its way for. */
let listReading: number | null = null;

export function resetMcpStore(): void {
  state = initialState;
  listWanted = false;
  listReading = null;
  for (const listener of listeners) listener();
}

/** Subscribes one component to a slice of the MCP surface. */
export function useMcp<T>(selector: (value: McpState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

function sortServers(servers: McpServerView[]): McpServerView[] {
  return [...servers].sort((left, right) => left.name.localeCompare(right.name));
}

function sortApprovals(approvals: McpShareApproval[]): McpShareApproval[] {
  return [...approvals].sort((left, right) => {
    const byTime = Date.parse(left.requested_at) - Date.parse(right.requested_at);
    return byTime === 0 ? left.approval_id.localeCompare(right.approval_id) : byTime;
  });
}

/** Approvals that have not already expired locally. */
export function pendingMcpApprovals(
  approvals: McpShareApproval[] = state.approvals,
  now: number = Date.now(),
): McpShareApproval[] {
  return approvals.filter((approval) => {
    const expires = Date.parse(approval.expires_at);
    return Number.isNaN(expires) || expires > now;
  });
}

function replaceServer(server: McpServerView): McpServerView[] {
  const exists = state.servers.some((entry) => entry.name === server.name);
  return sortServers(
    exists
      ? state.servers.map((entry) => (entry.name === server.name ? server : entry))
      : [...state.servers, server],
  );
}

/** Lists every server, keeping the previous rows on screen while refreshing. */
export async function loadMcpServers(options: { force?: boolean } = {}): Promise<void> {
  listWanted = true;
  const generation = hubGeneration;
  if (listReading === generation && (state.loading || !options.force)) return;
  listReading = generation;
  const hub = thisHub();
  hub.set({
    loading: state.servers.length === 0,
    refreshing: state.servers.length > 0,
    error: null,
    errorAction: null,
  });
  try {
    const response = await hub.send({ type: "list_servers" });
    if (response.type !== "mcp_servers") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the server list.`);
    }
    hub.set({
      servers: sortServers(response.servers),
      loading: false,
      refreshing: false,
      error: null,
      errorAction: null,
      checkedAt: Date.now(),
    });
  } catch (error) {
    hub.set({
      loading: false,
      refreshing: false,
      error: toProtoError(error),
      errorAction: "listServers",
    });
  } finally {
    if (listReading === generation) listReading = null;
  }
}

/**
 * Reads where MCP sync stands. A daemon from before sync answers with an
 * error; the page then shows nothing about sync.
 */
export async function loadMcpSync(): Promise<void> {
  const hub = thisHub();
  try {
    const response = await hub.send({ type: "sync_status" });
    if (response.type === "mcp_sync_status") hub.set({ sync: response.status });
  } catch {
    // Older daemon: no sync to show.
  }
}

/** Settles one sync conflict; the list is read again after. */
export async function resolveMcpSync(
  conflictId: string,
  resolution: McpSyncResolution,
): Promise<boolean> {
  const hub = thisHub();
  const key = `${conflictId}:resolve`;
  hub.set({ pending: { ...state.pending, [key]: true } });
  try {
    const response = await hub.send({ type: "resolve_sync", conflict_id: conflictId, resolution });
    if (response.type === "mcp_sync_status") hub.set({ sync: response.status });
    void loadMcpServers({ force: true });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:mcp.syncResolveFailed"),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    const { [key]: _, ...rest } = state.pending;
    hub.set({ pending: rest });
  }
}

/**
 * Answers "Send MCP secrets to …?" for one computer (ADR-136). The
 * fingerprint is the one the person compared; the daemon refuses it when the
 * computer's key changed since, and refuses any app but the computer's own.
 */
export async function confirmMcpMachine(
  deviceId: string,
  fingerprint: string,
  trust: boolean,
): Promise<boolean> {
  const hub = thisHub();
  const key = `${deviceId}:confirm`;
  hub.set({ pending: { ...state.pending, [key]: true } });
  try {
    const response = await hub.send({
      type: "confirm_sync_machine",
      device_id: deviceId,
      fingerprint,
      send: trust,
    });
    if (response.type === "mcp_sync_status") hub.set({ sync: response.status });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:mcp.syncConfirmFailed"),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    const { [key]: _, ...rest } = state.pending;
    hub.set({ pending: rest });
  }
}

/**
 * How an editor's save ended. A refusal changed nothing:
 * - `nameTaken`: another server has the name.
 * - `gone`: the server was removed elsewhere; it is not brought back.
 * - `changed`: it was renamed or reconfigured elsewhere since the editor
 *   opened; the list now shows that version.
 * - `failed`: anything else, already shown in a toast.
 */
export type McpSaveResult =
  | { ok: true; server: McpServerView }
  | { ok: false; reason: "nameTaken" | "gone" | "changed" | "failed" };

function saveFailedToast(name: string, error: unknown): void {
  const proto = toProtoError(error);
  pushToast({
    title: i18n.t("shell:mcp.saveFailed", { name }),
    description: joinSentences([proto.message, i18n.t("shell:mcp.nothingChanged"), proto.hint]),
    variant: "error",
  });
}

/**
 * Reads the list again for a save's check, even while a load is running. A
 * list that cannot be read leaves the last one in place.
 */
async function rereadServers(hub: Hub): Promise<void> {
  try {
    const response = await hub.send({ type: "list_servers" });
    if (response.type === "mcp_servers") {
      hub.set({ servers: sortServers(response.servers), checkedAt: Date.now() });
    }
  } catch {
    // The daemon's own answer still decides; the list stays as it was.
  }
}

function withPending<T>(hub: Hub, key: string, run: () => Promise<T>): Promise<T> {
  hub.set({ pending: { ...state.pending, [key]: true } });
  return run().finally(() => {
    const pending = { ...state.pending };
    delete pending[key];
    hub.set({ pending });
  });
}

/**
 * Adds a server only when its name is free: a taken name is refused, never
 * replaced. An older daemon only has `upsert`, so the name is checked against
 * the list just read first.
 */
export async function createMcpServer(input: McpServerInput): Promise<McpSaveResult> {
  const hub = thisHub();
  const edits = mcpEditsSupported();
  return withPending(hub, `${input.name}:upsert`, async () => {
    const name = normaliseMcpName(input.name);
    try {
      if (!edits) {
        await rereadServers(hub);
        if (state.servers.some((server) => server.name === name)) {
          return { ok: false, reason: "nameTaken" } as const;
        }
      }
      const response = await hub.send(
        edits ? { type: "create", input } : { type: "upsert", input },
      );
      if (response.type !== "mcp_server") {
        // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
        throw new Error(`The daemon answered \`${response.type}\`, not the saved server.`);
      }
      hub.set({ servers: replaceServer(response.server), checkedAt: Date.now() });
      return { ok: true, server: response.server } as const;
    } catch (error) {
      if (toProtoError(error).code === "conflict") {
        void rereadServers(hub);
        return { ok: false, reason: "nameTaken" } as const;
      }
      saveFailedToast(input.name, error);
      return { ok: false, reason: "failed" } as const;
    }
  });
}

/** Why a save was refused, read from the list as it is now. */
function refusal(base: McpServerView, rename: string | undefined): McpSaveResult {
  const live = state.servers.find((server) => server.id === base.id);
  if (!live) return { ok: false, reason: "gone" };
  if (mcpServerChanged(base, live)) return { ok: false, reason: "changed" };
  // Still the server the editor opened: only the new name can be in the way.
  return { ok: false, reason: rename !== undefined ? "nameTaken" : "changed" };
}

/**
 * Saves what an editor changed on the server it opened as `base`: only the
 * fields in `patch`, keyed by the server's id, and only while the server is
 * still the one the editor showed. A server removed elsewhere is never
 * brought back and one changed elsewhere is never reverted; its tags and
 * enable switches are never sent. A rename keeps the server (its id, secrets
 * and grants) and frees the old name.
 *
 * An older daemon only has `upsert` by name: the list is read again first
 * and the save refused when the server is gone or changed, and a rename is
 * refused there (it would copy the server without its secrets).
 */
export async function updateMcpServer(
  base: McpServerView,
  patch: McpServerPatch,
): Promise<McpSaveResult> {
  const rename =
    patch.name !== undefined && normaliseMcpName(patch.name) !== base.name
      ? normaliseMcpName(patch.name)
      : undefined;
  const hub = thisHub();
  const edits = mcpEditsSupported();
  return withPending(hub, `${base.name}:upsert`, async () => {
    try {
      if (!edits) {
        await rereadServers(hub);
        const live = state.servers.find((server) => server.id === base.id);
        if (!live || mcpServerChanged(base, live)) return refusal(base, rename);
        if (rename !== undefined) {
          // The editor offers no rename there; this is the last guard.
          throw new ReinRequestError(clientProto("unsupported", "mcpEditsUnsupported"));
        }
        if (!patch.transport) return { ok: true, server: live } as const;
        const response = await hub.send({
          type: "upsert",
          input: {
            name: live.name,
            transport: patch.transport,
            tags: live.tags,
            enabled: live.enabled,
          },
        });
        if (response.type !== "mcp_server") {
          // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
          throw new Error(`The daemon answered \`${response.type}\`, not the saved server.`);
        }
        hub.set({ servers: replaceServer(response.server), checkedAt: Date.now() });
        return { ok: true, server: response.server } as const;
      }
      if (rename === undefined && !patch.transport) {
        // Save on an unchanged form: nothing to write or sync.
        const live = state.servers.find((server) => server.id === base.id) ?? base;
        return { ok: true, server: live } as const;
      }
      const response = await hub.send({
        type: "update",
        id: base.id,
        expected: {
          name: base.name,
          transport: base.transport,
          ...(base.revision ? { revision: base.revision } : {}),
        },
        patch: {
          ...(rename !== undefined ? { name: rename } : {}),
          ...(patch.transport ? { transport: patch.transport } : {}),
        },
      });
      if (response.type !== "mcp_server") {
        // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
        throw new Error(`The daemon answered \`${response.type}\`, not the saved server.`);
      }
      const saved = response.server;
      hub.set({
        servers: sortServers([
          ...state.servers.filter((server) => server.id !== saved.id && server.name !== saved.name),
          saved,
        ]),
        checkedAt: Date.now(),
      });
      return { ok: true, server: saved } as const;
    } catch (error) {
      const code = toProtoError(error).code;
      if (code === "not_found" || code === "conflict") {
        await rereadServers(hub);
        // The daemon's answer decides: a server it could not find is gone
        // whatever an older list still shows.
        if (code === "not_found") return { ok: false, reason: "gone" } as const;
        return refusal(base, rename);
      }
      saveFailedToast(base.name, error);
      return { ok: false, reason: "failed" } as const;
    }
  });
}

/** Removes a server and its secrets. */
export async function removeMcpServer(name: string): Promise<boolean> {
  const hub = thisHub();
  const before = state.servers;
  hub.set({
    servers: state.servers.filter((server) => server.name !== name),
    pending: { ...state.pending, [`${name}:remove`]: true },
  });
  try {
    await hub.send({ type: "remove", name });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    hub.set({ servers: before });
    pushToast({
      title: i18n.t("shell:mcp.removeFailed", { name }),
      description: joinSentences([proto.message, i18n.t("shell:mcp.stillConfigured"), proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    const pending = { ...state.pending };
    delete pending[`${name}:remove`];
    hub.set({ pending });
  }
}

function matrixWithHarness(
  matrix: McpEnabledMatrix,
  harness: HarnessKind,
  enabled: boolean,
): McpEnabledMatrix {
  const byHarness = matrix.by_harness.filter((entry) => entry.harness !== harness);
  byHarness.push({ harness, enabled });
  return { ...matrix, by_harness: byHarness };
}

function matrixWithMachine(
  matrix: McpEnabledMatrix,
  machine: HostId,
  enabled: boolean,
): McpEnabledMatrix {
  const byMachine = matrix.by_machine.filter((entry) => entry.machine !== machine);
  byMachine.push({ machine, enabled });
  return { ...matrix, by_machine: byMachine };
}

export type McpToggleTarget = { harness?: HarnessKind; machine?: HostId };

/**
 * Toggles one harness or machine switch.
 *
 * The switch moves before the request leaves; a rejection restores the prior
 * matrix so the screen never claims a state the daemon refused.
 */
export async function setMcpEnabled(
  name: string,
  target: McpToggleTarget,
  enabled: boolean,
): Promise<boolean> {
  const hub = thisHub();
  const current = state.servers.find((server) => server.name === name);
  if (!current) return false;
  const before = current.enabled;
  const optimistic = target.harness
    ? matrixWithHarness(before, target.harness, enabled)
    : target.machine
      ? matrixWithMachine(before, target.machine, enabled)
      : before;
  const dimension = target.harness ?? target.machine ?? "all";
  const key = `${name}:toggle:${dimension}`;
  hub.set({
    servers: replaceServer({ ...current, enabled: optimistic }),
    pending: { ...state.pending, [key]: true },
  });
  try {
    const response = await hub.send({
      type: "set_enabled",
      name,
      harness: target.harness ?? null,
      machine: target.machine ?? null,
      enabled,
    });
    if (response.type !== "mcp_server") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the updated server.`);
    }
    hub.set({ servers: replaceServer(response.server), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    hub.set({ servers: replaceServer({ ...current, enabled: before }) });
    pushToast({
      title: i18n.t(enabled ? "shell:mcp.turnOnFailed" : "shell:mcp.turnOffFailed", { name }),
      description: joinSentences([proto.message, i18n.t("shell:mcp.switchBack"), proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    const pending = { ...state.pending };
    delete pending[key];
    hub.set({ pending });
  }
}

/**
 * Turns one server's MCP Apps on or off on this computer (ADR-149). The
 * switch flips at once and goes back if the daemon refuses.
 */
export async function setMcpAppsEnabled(name: string, enabled: boolean): Promise<boolean> {
  const hub = thisHub();
  const current = state.servers.find((server) => server.name === name);
  if (!current) return false;
  const key = `${name}:apps`;
  hub.set({
    servers: replaceServer({ ...current, apps_enabled: enabled }),
    pending: { ...state.pending, [key]: true },
  });
  try {
    const response = await hub.send({ type: "set_apps_enabled", name, enabled });
    if (response.type !== "mcp_server") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the updated server.`);
    }
    hub.set({ servers: replaceServer(response.server), checkedAt: Date.now() });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    hub.set({ servers: replaceServer({ ...current, apps_enabled: current.apps_enabled }) });
    pushToast({
      title: await translateNamespace("library", "mcp.apps.failed", { name }),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    const pending = { ...state.pending };
    delete pending[key];
    hub.set({ pending });
  }
}

/**
 * How long a sign-in request may take: the daemon talks to the server and
 * its sign-in site for up to 25 seconds before it answers.
 */
const SIGN_IN_TIMEOUT_MS = 30_000;

/** What went wrong, in one text for the place that asked. */
function errorText(error: unknown): string {
  const proto = toProtoError(error);
  return joinSentences([proto.message, proto.hint]);
}

/**
 * Starts signing in to one server (ADR-265). A failure comes back as words
 * for the sign-in card, not as a toast: the card is where it is fixed.
 */
export async function startMcpSignIn(
  name: string,
): Promise<{ ok: true; signIn: McpSignIn } | { ok: false; message: string }> {
  const hub = thisHub();
  try {
    const response = await hub.send({ type: "sign_in", name }, { timeoutMs: SIGN_IN_TIMEOUT_MS });
    if (response.type !== "mcp_sign_in") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not a sign-in.`);
    }
    return { ok: true, signIn: response.sign_in };
  } catch (error) {
    return { ok: false, message: errorText(error) };
  }
}

/**
 * Finishes a sign-in with the address a browser on another device ended on.
 * Answers `null`, or what was wrong with it.
 */
export async function finishMcpSignIn(name: string, address: string): Promise<string | null> {
  const hub = thisHub();
  try {
    const response = await hub.send(
      { type: "finish_sign_in", name, address },
      { timeoutMs: SIGN_IN_TIMEOUT_MS },
    );
    if (response.type === "mcp_server") {
      hub.set({ servers: replaceServer(response.server), checkedAt: Date.now() });
    }
    return null;
  } catch (error) {
    return errorText(error);
  }
}

/** Forgets this computer's sign-in to one server. */
export async function signOutMcpServer(name: string): Promise<void> {
  const hub = thisHub();
  try {
    const response = await hub.send({ type: "sign_out", name });
    if (response.type === "mcp_server") {
      hub.set({ servers: replaceServer(response.server), checkedAt: Date.now() });
    }
  } catch (error) {
    pushToast({
      title: await translateNamespace("library", "mcp.signIn.signOutFailed", { name }),
      description: errorText(error),
      variant: "error",
    });
  }
}

/** One harness's answer when every harness is scanned at once. */
export type McpHarnessScan =
  | { harness: HarnessKind; preview: McpImportPreview; error?: undefined }
  | { harness: HarnessKind; preview?: undefined; error: string };

/**
 * Reads every harness's native MCP config on the daemon's host, side by side.
 *
 * Detection runs without being asked, so a harness whose file is broken is
 * reported in its own row instead of a toast, and never hides the others.
 */
export async function detectMcpImports(workspace: string | null): Promise<McpHarnessScan[]> {
  const hub = thisHub();
  return Promise.all(
    MCP_HARNESSES.map(async (harness): Promise<McpHarnessScan> => {
      try {
        const response = await hub.send({ type: "import", harness, workspace });
        if (response.type !== "mcp_import_preview") {
          // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
          throw new Error(`The daemon answered \`${response.type}\`, not an import preview.`);
        }
        return { harness, preview: response.preview };
      } catch (error) {
        return { harness, error: toProtoError(error).message };
      }
    }),
  );
}

/** Servers a scan found that rein does not have yet, counted once per name. */
export function detectedNewServers(scans: McpHarnessScan[]): {
  count: number;
  harnesses: HarnessKind[];
} {
  const names = new Set<string>();
  const harnesses: HarnessKind[] = [];
  for (const scan of scans) {
    const fresh = (scan.preview?.candidates ?? []).filter((candidate) => !candidate.existing);
    if (fresh.length === 0) continue;
    harnesses.push(scan.harness);
    for (const candidate of fresh) names.add(candidate.name);
  }
  return { count: names.size, harnesses };
}

export type McpDetected = ReturnType<typeof detectedNewServers>;

/**
 * Looks for servers already set up in the harnesses on the daemon's host, so
 * the page and the add dialog can offer them instead of asking the user to
 * know they exist. `scanKey` names what is being scanned (the daemon's host);
 * `null` turns it off. A new key scans again. `null` until the scan answers.
 */
export function useDetectedMcpImports(scanKey: string | null): McpDetected | null {
  const [detected, setDetected] = useState<McpDetected | null>(null);
  useEffect(() => {
    setDetected(null);
    if (scanKey === null) return;
    let live = true;
    void detectMcpImports(null).then((scans) => {
      if (live) setDetected(detectedNewServers(scans));
    });
    return () => {
      live = false;
    };
  }, [scanKey]);
  return detected;
}

/**
 * Applies the non-conflicting candidates from a preview: the ones in `names`,
 * or every one when `names` is left out. Returns the names of the servers it
 * added, or `null` when the daemon refused.
 */
export async function applyMcpImport(
  harness: HarnessKind,
  workspace: string | null,
  names?: string[],
): Promise<string[] | null> {
  const hub = thisHub();
  try {
    const response = await hub.send({
      type: "apply_import",
      harness,
      workspace,
      ...(names ? { names } : {}),
    });
    if (response.type !== "mcp_servers") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the imported servers.`);
    }
    // The reply lists only what this import added, not the whole hub.
    const added = new Map(response.servers.map((server) => [server.name, server]));
    hub.set({
      servers: sortServers([
        ...state.servers.filter((server) => !added.has(server.name)),
        ...added.values(),
      ]),
      checkedAt: Date.now(),
    });
    return [...added.keys()];
  } catch (error) {
    const proto = toProtoError(error);
    // Servers saved before the one that failed are not in the error reply.
    void loadMcpServers({ force: true });
    pushToast({
      title: i18n.t("shell:mcp.importFailed"),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
    return null;
  }
}

/** Settles one import conflict. Conflicts need an explicit answer. */
export async function resolveMcpConflict(
  harness: HarnessKind,
  name: string,
  resolution: McpConflictResolution,
  workspace: string | null,
  /** "import" when it imports a new server for a daemon without selective import. */
  purpose: "conflict" | "import" = "conflict",
): Promise<boolean> {
  const hub = thisHub();
  try {
    const response = await hub.send({
      type: "resolve_conflict",
      harness,
      name,
      resolution,
      workspace,
    });
    if (response.type === "mcp_server") {
      hub.set({ servers: replaceServer(response.server), checkedAt: Date.now() });
    } else if (response.type === "ack") {
      await loadMcpServers({ force: true });
    }
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast(
      purpose === "import"
        ? {
            title: i18n.t("shell:mcp.importFailed"),
            description: joinSentences([proto.message, proto.hint]),
            variant: "error",
          }
        : {
            title: i18n.t("shell:mcp.resolveFailed", { name }),
            description: joinSentences([
              proto.message,
              i18n.t("shell:mcp.conflictOpen"),
              proto.hint,
            ]),
            variant: "error",
          },
    );
    return false;
  }
}

/** Shares a local server with another machine, with an owner-enforced policy. */
export async function shareMcpServer(
  name: string,
  toMachine: HostId,
  policy: McpSharePolicy,
): Promise<boolean> {
  const hub = thisHub();
  try {
    const response = await hub.send({ type: "share", name, to_machine: toMachine, policy });
    if (response.type !== "mcp_server") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the shared server.`);
    }
    hub.set({ servers: replaceServer(response.server) });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:mcp.shareFailed", { name }),
      description: joinSentences([proto.message, i18n.t("shell:mcp.stillLocal"), proto.hint]),
      variant: "error",
    });
    return false;
  }
}

/** Revokes one machine's grant. */
export async function unshareMcpServer(name: string, machine: HostId): Promise<boolean> {
  const hub = thisHub();
  try {
    await hub.send({ type: "unshare", name, machine });
    await loadMcpServers({ force: true });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:mcp.unshareFailed", { name }),
      description: joinSentences([proto.message, i18n.t("shell:mcp.stillReachable")]),
      variant: "error",
    });
    return false;
  }
}

/** Lists the tools one server exposes, starting it when needed. */
export async function loadMcpTools(name: string): Promise<McpToolInfo[]> {
  const hub = thisHub();
  try {
    const response = await hub.send({ type: "list_tools", name });
    if (response.type !== "mcp_tools") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the tool list.`);
    }
    hub.set({ checkedAt: Date.now() });
    return response.tools;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:mcp.toolsFailed", { name }),
      description: joinSentences([proto.message, i18n.t("shell:mcp.stillStarting"), proto.hint]),
      variant: "error",
    });
    return [];
  }
}

/** Calls one tool with the local user's authority. */
export async function testMcpTool(
  name: string,
  tool: string,
  args: unknown,
): Promise<McpTestCallResult | null> {
  const hub = thisHub();
  try {
    const response = await hub.send({ type: "test_call", name, tool, arguments: args });
    if (response.type !== "mcp_call") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not a call result.`);
    }
    hub.set({ checkedAt: Date.now() });
    return response.result;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:mcp.callFailed", { tool: `${name}__${tool}` }),
      description: joinSentences([proto.message, proto.hint ?? i18n.t("shell:mcp.checkServer")]),
      variant: "error",
    });
    return null;
  }
}

/** Re-reads the shared calls waiting for this machine's decision. */
export async function loadMcpApprovals(): Promise<void> {
  const hub = thisHub();
  try {
    const response = await hub.send({ type: "pending_approvals" });
    if (!hub.inFront()) return;
    if (response.type !== "mcp_approvals") {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`The daemon answered \`${response.type}\`, not the pending approvals.`);
    }
    hub.set({ approvals: sortApprovals(response.approvals) });
  } catch (error) {
    if (!hub.inFront()) return;
    // The inbox must not block on a nicety; the event stream will repair it.
    const proto = toProtoError(error);
    pushToast({
      title: i18n.t("shell:mcp.approvalsFailed"),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
  }
}

/**
 * Approves or denies one shared tool call.
 *
 * The card disappears immediately; a rejection restores it so the owner never
 * believes a call ran when it did not.
 */
export async function respondMcpApproval(
  approvalId: string,
  decision: "approve" | "deny" | "cancel",
): Promise<boolean> {
  const before = state.approvals;
  const hub = thisHub();
  hub.set({
    approvals: state.approvals.filter((approval) => approval.approval_id !== approvalId),
  });
  try {
    await hub.send({ type: "respond_approval", approval_id: approvalId, decision });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    // Restored only while the same computer is in front: its cards are not
    // another computer's to show.
    hub.set({ approvals: before });
    pushToast({
      title: i18n.t("shell:mcp.answerFailed"),
      description: joinSentences([proto.message, i18n.t("shell:mcp.callBlocked"), proto.hint]),
      variant: "error",
    });
    return false;
  }
}

// ---------------------------------------------------------------------------
// Transient daemon events
// ---------------------------------------------------------------------------

let unsubscribe: (() => void) | null = null;
let unsubscribeReady: (() => void) | null = null;
let unsubscribeClient: (() => void) | null = null;

/** Subscribes to hub events once; call from the surface's first mount. */
export function ensureMcpEvents(): void {
  if (unsubscribe) return;
  const attach = (client: ReturnType<typeof getClient>) => {
    unsubscribe?.();
    unsubscribeReady?.();
    unsubscribe = client.onEvent(({ event }) => applyMcpEvent(event));
    // Approvals are transient. Re-read them after every handshake so a
    // reconnect never loses a call that is still waiting; before the first
    // handshake the ready callback does the read.
    unsubscribeReady = client.onReady(() => {
      void loadMcpApprovals();
      void loadMcpSync();
      if (listWanted) void loadMcpServers({ force: true });
    });
  };
  attach(getClient());
  // The hub is the computer in front's (ADR-115): another computer coming to
  // the front brings its own servers and approvals, read on its handshake.
  // The previous computer's go at once (with the needs-you count they make),
  // so nothing pressed there can reach the wrong daemon; a computer that has
  // not answered yet shows none until its handshake reads them.
  unsubscribeClient = onClientChange((client) => {
    hubGeneration += 1;
    set({ ...initialState, loading: listWanted });
    attach(client);
  });
  if (getState().connection.status === "online") {
    void loadMcpApprovals();
    void loadMcpSync();
  }
}

export function stopMcpEvents(): void {
  unsubscribe?.();
  unsubscribe = null;
  unsubscribeReady?.();
  unsubscribeReady = null;
  unsubscribeClient?.();
  unsubscribeClient = null;
}

/** Applies one event; exported so tests do not need a socket. */
export function applyMcpEvent(event: Event): void {
  if (event.type === "mcp_sync_changed") {
    set({ sync: event.status });
    // A finished sync (or a settled conflict) may have brought, changed or
    // removed servers.
    if (event.status.state !== "syncing") {
      void loadMcpServers({ force: true });
    }
    return;
  }
  if (event.type === "mcp_apps_changed") {
    // Another client of this computer (a phone, another window) turned a
    // server's apps on or off (ADR-149): the switch shows it, so its next
    // click sends the opposite. Events come only from the computer in front
    // (`ensureMcpEvents`), whose list this is; a server it does not list
    // yet brings its switch when the list is read.
    const server = state.servers.find((entry) => entry.name === event.server);
    if (server && server.apps_enabled !== event.enabled) {
      set({ servers: replaceServer({ ...server, apps_enabled: event.enabled }) });
    }
    return;
  }
  if (event.type === "mcp_server_status") {
    const server = state.servers.find((entry) => entry.name === event.server);
    if (!server) return;
    const { sign_in: _, ...rest } = server;
    set({
      servers: replaceServer({
        ...rest,
        status: event.status,
        tool_count: event.tool_count,
        last_error: event.message,
        ...(event.sign_in ? { sign_in: event.sign_in } : {}),
      }),
      checkedAt: Date.parse(event.at) || Date.now(),
    });
    return;
  }
  if (event.type === "mcp_share_approval_requested") {
    const approvals = state.approvals.filter(
      (approval) => approval.approval_id !== event.approval.approval_id,
    );
    set({ approvals: sortApprovals([...approvals, event.approval]) });
    return;
  }
  if (event.type === "mcp_share_approval_resolved") {
    set({
      approvals: state.approvals.filter((approval) => approval.approval_id !== event.approval_id),
    });
    return;
  }
  if (event.type === "mcp_tool_called") {
    const activity: McpToolActivity = {
      id: `${event.server}:${event.tool}:${event.at}:${state.activity.length}`,
      server: event.server,
      tool: event.tool,
      qualifiedName: event.qualified_name,
      caller: event.caller,
      ok: event.ok,
      durationMs: Number(event.duration_ms),
      error: event.error,
      at: event.at,
    };
    set({ activity: [activity, ...state.activity].slice(0, MAX_ACTIVITY) });
    const server = state.servers.find((entry) => entry.name === event.server);
    if (server && event.ok) {
      set({ checkedAt: Date.parse(event.at) || Date.now() });
    }
  }
}

/** The host id this daemon runs on, or null while connecting. */
export function localHostId(): HostId | null {
  return getState().localHostId;
}
