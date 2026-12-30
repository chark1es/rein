/** Editing, signing in and testing tools load with the MCP page. */
import { useEffect, useState } from "react";
import type {
  HarnessKind,
  HostId,
  McpConflictResolution,
  McpEnabledMatrix,
  McpImportPreview,
  McpServerInput,
  McpServerPatch,
  McpServerView,
  McpSharePolicy,
  McpSignIn,
  McpSyncResolution,
  McpTestCallResult,
  McpToolInfo,
} from "@/gen";
import { clientProto, ReinRequestError, toProtoError } from "@/lib/client/errors";
import { i18n, translateNamespace } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { getClient, pushToast } from "@/lib/store/appStore";
import { mcpServerChanged, normaliseMcpName } from "./editor";
import { type Hub, loadMcpServers, replaceServer, sortServers, state, thisHub } from "./inventory";
import { MCP_HARNESSES } from "./status";

export {
  applyMcpEvent,
  ensureMcpEvents,
  getMcpState,
  loadMcpApprovals,
  loadMcpServers,
  loadMcpSync,
  localHostId,
  type McpAction,
  type McpState,
  type McpToolActivity,
  pendingMcpApprovals,
  resetMcpStore,
  respondMcpApproval,
  setMcpRequesterForTests,
  stopMcpEvents,
  thisHub,
  useMcp,
} from "./inventory";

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
      title: i18n.t("library:mcp.syncResolveFailed"),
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
      title: i18n.t("library:mcp.syncConfirmFailed"),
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
    title: i18n.t("library:mcp.saveFailed", { name }),
    description: joinSentences([proto.message, i18n.t("library:mcp.nothingChanged"), proto.hint]),
    variant: "error",
  });
}

/**
 * Reads the list again for a save's check, even while a load is running. Throws where
 * it cannot be read: an older daemon replaces a server by its name, so nothing may be
 * sent to it over a list nobody knows.
 */
async function serversNow(hub: Hub): Promise<McpServerView[]> {
  const response = await hub.send({ type: "list_servers" });
  if (response.type !== "mcp_servers") {
    // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
    throw new Error(`The daemon answered \`${response.type}\`, not the server list.`);
  }
  const servers = sortServers(response.servers);
  hub.set({ servers, checkedAt: Date.now() });
  return servers;
}

/** The same after a refusal: the daemon's own answer decides, and the list may stay as it was. */
const rereadServers = (hub: Hub): Promise<unknown> => serversNow(hub).catch(() => null);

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
        if ((await serversNow(hub)).some((server) => server.name === name)) {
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
        const live = (await serversNow(hub)).find((server) => server.id === base.id);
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
      title: i18n.t("library:mcp.removeFailed", { name }),
      description: joinSentences([
        proto.message,
        i18n.t("library:mcp.stillConfigured"),
        proto.hint,
      ]),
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
      title: i18n.t(enabled ? "library:mcp.turnOnFailed" : "library:mcp.turnOffFailed", { name }),
      description: joinSentences([proto.message, i18n.t("library:mcp.switchBack"), proto.hint]),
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
  /** The hub that an import of several steps began with. */
  hub: Hub = thisHub(),
): Promise<string[] | null> {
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
      title: i18n.t("library:mcp.importFailed"),
      description: joinSentences([proto.message, proto.hint]),
      variant: "error",
    });
    return null;
  }
}

/**
 * Settles one import conflict. Conflicts need an explicit answer. "taken" when rein has a
 * server of the name that "import" was to add, so nothing was sent.
 */
export async function resolveMcpConflict(
  harness: HarnessKind,
  name: string,
  resolution: McpConflictResolution,
  workspace: string | null,
  /** "import" when it imports a new server for a daemon without selective import. */
  purpose: "conflict" | "import" = "conflict",
  /** The hub that an import of several steps began with. */
  hub: Hub = thisHub(),
): Promise<boolean | "taken"> {
  try {
    // This replaces a server of that name, and the scan can be older than one of them.
    if (purpose === "import") {
      const taken = normaliseMcpName(name);
      if ((await serversNow(hub)).some((server) => server.name === taken)) return "taken";
    }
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
            title: i18n.t("library:mcp.importFailed"),
            description: joinSentences([proto.message, proto.hint]),
            variant: "error",
          }
        : {
            title: i18n.t("library:mcp.resolveFailed", { name }),
            description: joinSentences([
              proto.message,
              i18n.t("library:mcp.conflictOpen"),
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
      title: i18n.t("library:mcp.shareFailed", { name }),
      description: joinSentences([proto.message, i18n.t("library:mcp.stillLocal"), proto.hint]),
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
      title: i18n.t("library:mcp.unshareFailed", { name }),
      description: joinSentences([proto.message, i18n.t("library:mcp.stillReachable")]),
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
      title: i18n.t("library:mcp.toolsFailed", { name }),
      description: joinSentences([proto.message, i18n.t("library:mcp.stillStarting"), proto.hint]),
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
      title: i18n.t("library:mcp.callFailed", { tool: `${name}__${tool}` }),
      description: joinSentences([proto.message, proto.hint ?? i18n.t("library:mcp.checkServer")]),
      variant: "error",
    });
    return null;
  }
}
