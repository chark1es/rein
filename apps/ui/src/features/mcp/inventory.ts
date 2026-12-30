/** The sidebar's server list, approval count and live events, even before MCP opens. */
import { useSyncExternalStore } from "react";
import type {
  Event,
  HostId,
  McpCaller,
  McpRequest,
  McpServerView,
  McpShareApproval,
  McpSyncStatus,
  ProtoError,
  ResponseBody,
} from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import {
  answerOf,
  clientFor,
  getClient,
  getState,
  onClientChange,
  pushToast,
} from "@/lib/store/appStore";
import { assertStillOn, openedOn } from "@/lib/store/openedOn";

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

export let state: McpState = initialState;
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
export function thisHub() {
  const generation = hubGeneration;
  // None before there is a client: `send` says so, where its caller hears it.
  const on = requester ? null : openedOn();
  const inFront = () => generation === hubGeneration;
  return {
    inFront,
    send: async (
      request: McpRequest,
      options: { timeoutMs?: number } = {},
    ): Promise<ResponseBody> => {
      if (requester) return requester(request);
      if (!on) return getClient().request({ type: "mcp", request }, options);
      // Each step is for the computer the first one was for.
      assertStillOn(on);
      return on.client.request({ type: "mcp", request }, { ...options, computer: on.computer });
    },
    set: (patch: Partial<McpState>) => {
      if (inFront()) set(patch);
    },
  };
}

export type Hub = ReturnType<typeof thisHub>;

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

export function sortServers(servers: McpServerView[]): McpServerView[] {
  return [...servers].sort((left, right) => left.name.localeCompare(right.name));
}

function sortApprovals(approvals: McpShareApproval[]): McpShareApproval[] {
  return [...approvals].sort((left, right) => {
    const byTime = Date.parse(left.requested_at) - Date.parse(right.requested_at);
    return byTime === 0 ? left.approval_id.localeCompare(right.approval_id) : byTime;
  });
}

/**
 * This device's `clientMs` on the clock of the computer in front, which stamps
 * when a request runs out: with another clock, a fresh one would look over.
 */
export function hubNow(clientMs: number = Date.now()): number {
  try {
    return clientFor(getState().focus)?.toDaemonClock?.(clientMs) ?? clientMs;
  } catch {
    // No client yet, so no other clock.
    return clientMs;
  }
}

/** Approvals that have not run out yet; `now` by their own computer's clock. */
export function pendingMcpApprovals(
  approvals: McpShareApproval[] = state.approvals,
  now: number = hubNow(),
): McpShareApproval[] {
  return approvals.filter((approval) => {
    const expires = Date.parse(approval.expires_at);
    return Number.isNaN(expires) || expires > now;
  });
}

export function replaceServer(server: McpServerView): McpServerView[] {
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
    const waiting = new Set(response.approvals.map((approval) => approval.approval_id));
    for (const [id, answer] of answering) if (!waiting.has(id)) answer.settled = true;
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

/** The answers on their way, and whether the computer has since said that request is over. */
const answering = new Map<string, { settled: boolean }>();

/**
 * Approves or denies one shared tool call.
 *
 * The card disappears immediately; a rejection puts that one request back in
 * the queue as it is by then, so the owner never believes a call ran when it
 * did not. One that was answered elsewhere or ran out meanwhile stays away.
 */
export async function respondMcpApproval(
  approvalId: string,
  decision: "approve" | "deny" | "cancel",
): Promise<boolean> {
  const asked = state.approvals.find((approval) => approval.approval_id === approvalId);
  const answer = { settled: false };
  answering.set(approvalId, answer);
  const hub = thisHub();
  hub.set({
    approvals: state.approvals.filter((approval) => approval.approval_id !== approvalId),
  });
  try {
    await hub.send({ type: "respond_approval", approval_id: approvalId, decision });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    // The computer does not know it any more: answered on another device, which
    // may have approved it, or run out.
    const isOver = proto.code === "not_found" || answer.settled;
    // Restored only while the same computer is in front: its cards are not
    // another computer's to show.
    if (asked && !isOver && pendingMcpApprovals([asked]).length > 0) {
      const others = state.approvals.filter((approval) => approval.approval_id !== approvalId);
      hub.set({ approvals: sortApprovals([...others, asked]) });
    }
    // Written, but no answer came back: the call may have run (ADR-210).
    if (answerOf(error) === "unclear") {
      pushToast({
        title: i18n.t("shell:mcp.answerUnclear"),
        description: i18n.t("shell:mcp.answerUnclearHint"),
        variant: "info",
      });
      return false;
    }
    if (isOver) {
      pushToast({
        title: i18n.t("shell:mcp.answerOver"),
        description: i18n.t("shell:mcp.answerOverHint"),
        variant: "info",
      });
      if (hub.inFront()) void loadMcpApprovals();
      return false;
    }
    pushToast({
      title: i18n.t("shell:mcp.answerFailed"),
      description: joinSentences([proto.message, i18n.t("shell:mcp.callBlocked"), proto.hint]),
      variant: "error",
    });
    return false;
  } finally {
    if (answering.get(approvalId) === answer) answering.delete(approvalId);
  }
}

// ---------------------------------------------------------------------------
// Transient daemon events
// ---------------------------------------------------------------------------

let unsubscribe: (() => void) | null = null;
let unsubscribeReady: (() => void) | null = null;
let unsubscribeClient: (() => void) | null = null;

/** Another computer's hub from here on: nothing of the one before it stays. */
function startOver(): void {
  hubGeneration += 1;
  set({ ...initialState, loading: listWanted });
}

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
    let answered = client.computer;
    unsubscribeReady = client.onReady(() => {
      // Another computer took its place at the same address: as with one in front.
      if (answered && client.computer !== answered) startOver();
      answered = client.computer;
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
    startOver();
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
    const answer = answering.get(event.approval_id);
    if (answer) answer.settled = true;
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
