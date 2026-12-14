/**
 * Workflows (ADR-152): the small part that runs from startup.
 *
 * It knows whether the selected computer speaks workflows (`hello.workflows`),
 * whether Settings → Labs → Workflows is on there, and which runs are waiting
 * for an answer, so a question can raise a notification and Settings → Tools
 * can show the count while the page itself is not loaded. Definitions, runs
 * and run detail live in `pageStore.ts`, which loads with the page.
 */
import { useSyncExternalStore } from "react";
import type {
  Event,
  ProtoError,
  ResponseBody,
  WorkflowAsk,
  WorkflowRequest,
  WorkflowSettingsView,
} from "@/gen";
import { clientSource, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient, getState, onClientChange } from "@/lib/store/appStore";

export type WorkflowsState = {
  /** Whether the computer speaks workflows: null until the first read. */
  supported: boolean | null;
  settings: WorkflowSettingsView | null;
  settingsError: ProtoError | null;
  saving: boolean;
  /** Open questions, oldest first. */
  asks: WorkflowAsk[];
};

const initialState: WorkflowsState = {
  supported: null,
  settings: null,
  settingsError: null,
  saving: false,
  asks: [],
};

let state: WorkflowsState = initialState;
const listeners = new Set<() => void>();

/**
 * Bumped on every computer switch, and shared with the page's store. The old
 * computer's client stays connected in the background, so a reply from it can
 * still arrive after the switch: whatever asked before the switch drops it.
 */
let generation = 0;

/** The current connection generation (see `notifyWorkflowConnection`). */
export function workflowGeneration(): number {
  return generation;
}

function set(patch: Partial<WorkflowsState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function getWorkflowsState(): WorkflowsState {
  return state;
}

export function useWorkflows<T>(selector: (state: WorkflowsState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(initialState),
  );
}

/** Whether workflows can be used here: the computer speaks them and they are on. */
export function useWorkflowsOn(): boolean {
  return useWorkflows(
    (value) => value.supported === true && value.settings?.settings.enabled === true,
  );
}

/** Test seam: answer workflow requests without a socket. */
let requester: ((request: WorkflowRequest) => Promise<ResponseBody>) | null = null;

export function setWorkflowRequesterForTests(
  next: ((request: WorkflowRequest) => Promise<ResponseBody>) | null,
): void {
  requester = next;
}

export function resetWorkflowsForTests(): void {
  state = initialState;
  seenAsks.clear();
  // A refresh an earlier test scheduled must not land in the next one.
  if (refreshTimer) clearTimeout(refreshTimer);
  refreshTimer = null;
  for (const listener of listeners) listener();
}

/** Sends one workflow request to the selected computer. */
export async function sendWorkflow(request: WorkflowRequest): Promise<ResponseBody> {
  if (requester) return requester(request);
  return getClient().request({ type: "workflow", request });
}

export function expectBody<T extends ResponseBody["type"]>(
  body: ResponseBody,
  type: T,
): Extract<ResponseBody, { type: T }> {
  if (body.type !== type) {
    // i18n-ignore-next-line: an internal check that can only fail on a bug
    throw new Error(`expected ${type}, got ${body.type}`);
  }
  return body as Extract<ResponseBody, { type: T }>;
}

/** The client refused it: this computer's rein predates workflows. */
function unsupported(error: ProtoError): boolean {
  return clientSource(error)?.kind === "workflowsUnsupported";
}

/** The daemon refused it because Labs → Workflows is off. */
export function isWorkflowsOff(error: ProtoError): boolean {
  return error.code === "unsupported" && clientSource(error) === null;
}

export async function loadWorkflowSettings(): Promise<void> {
  const asked = generation;
  try {
    const reply = await sendWorkflow({ type: "get_settings" });
    if (asked !== generation) return;
    const body = expectBody(reply, "workflow_settings");
    set({ supported: true, settings: body.settings, settingsError: null });
    if (body.settings.settings.enabled) void loadAsks();
    else set({ asks: [] });
  } catch (error) {
    if (asked !== generation) return;
    const proto = toProtoError(error);
    if (unsupported(proto)) {
      set({ supported: false, settings: null, asks: [] });
      return;
    }
    set({ settingsError: proto });
  }
}

/** Turns workflows on or off on the selected computer. */
export async function setWorkflowsEnabled(enabled: boolean): Promise<ProtoError | null> {
  const asked = generation;
  set({ saving: true });
  try {
    const reply = await sendWorkflow({ type: "set_settings", settings: { enabled } });
    if (asked !== generation) return null;
    const body = expectBody(reply, "workflow_settings");
    set({ settings: body.settings, settingsError: null });
    if (enabled) void loadAsks();
    else set({ asks: [] });
    return null;
  } catch (error) {
    // The computer it was meant for is gone; nothing here to report.
    if (asked !== generation) return null;
    const proto = toProtoError(error);
    set({ settingsError: proto });
    return proto;
  } finally {
    set({ saving: false });
  }
}

export async function loadAsks(): Promise<void> {
  const asked = generation;
  try {
    const reply = await sendWorkflow({ type: "asks" });
    // Another computer's questions, with their agent output, never land here.
    if (asked !== generation) return;
    const body = expectBody(reply, "workflow_asks");
    for (const ask of body.asks) seenAsks.add(askKey(ask));
    set({ asks: body.asks });
  } catch {
    // The page shows the error; the count simply keeps its last value.
  }
}

/** Answers a question. Returns the error for the caller to show. */
export async function answerAsk(ask: WorkflowAsk, choice: string): Promise<ProtoError | null> {
  const asked = generation;
  try {
    await sendWorkflow({ type: "answer", run_id: ask.run_id, step_id: ask.step_id, choice });
    if (asked !== generation) return null;
    set({ asks: state.asks.filter((entry) => askKey(entry) !== askKey(ask)) });
    return null;
  } catch (error) {
    if (asked !== generation) return null;
    void loadAsks();
    return toProtoError(error);
  }
}

function askKey(ask: WorkflowAsk): string {
  return `${ask.run_id}:${ask.step_id}`;
}

/** Questions already announced, so a reconnect does not announce them again. */
const seenAsks = new Set<string>();

/** Something the page should re-read; it subscribes while it is open. */
const changeListeners = new Set<(event: Extract<Event, { type: "workflow_changed" }>) => void>();

export function onWorkflowChanged(
  listener: (event: Extract<Event, { type: "workflow_changed" }>) => void,
): () => void {
  changeListeners.add(listener);
  return () => changeListeners.delete(listener);
}

/**
 * A desktop or browser notification for a new question, under the same
 * Approvals notification choice as an agent's question. It stays quiet
 * while the person is looking at the Workflows page.
 */
async function announce(ask: WorkflowAsk): Promise<void> {
  const [{ notificationChannel, notificationId }, { getNotificationSettings }] = await Promise.all([
    import("@/features/notifications/channel"),
    import("@/features/notifications/settings"),
  ]);
  if (!getNotificationSettings().approvals) return;
  const route = getState().ui.route;
  const onPage =
    route.kind === "placeholder" &&
    route.surface === "library" &&
    route.path.startsWith("/library/workflows");
  if (onPage && typeof document !== "undefined" && document.hasFocus()) return;
  const channel = notificationChannel();
  if (!channel) return;
  const permission = await channel.permission();
  if (permission !== "granted" && permission !== "unknown") return;
  const key = `workflow:${askKey(ask)}`;
  channel.show({
    id: notificationId(key),
    key,
    title: i18n.t("shell:workflowAsk.title", { workflow: ask.workflow_title }),
    body: ask.title,
    threadId: null,
  });
}

/** Applies one daemon event; exported so tests need no socket. */
export function applyWorkflowEvent(event: Event): void {
  if (event.type !== "workflow_changed") return;
  if (event.reason === "settings") {
    void loadWorkflowSettings();
  } else if (state.settings?.settings.enabled) {
    const opened = event.ask;
    if (opened && !seenAsks.has(askKey(opened))) {
      seenAsks.add(askKey(opened));
      set({ asks: [...state.asks.filter((ask) => askKey(ask) !== askKey(opened)), opened] });
      void announce(opened);
    } else if (event.reason === "run") {
      scheduleAsksRefresh();
    }
  }
  for (const listener of changeListeners) listener(event);
}

let refreshTimer: ReturnType<typeof setTimeout> | null = null;

/** Several run changes in a row re-read the questions once. */
function scheduleAsksRefresh(): void {
  if (refreshTimer) clearTimeout(refreshTimer);
  refreshTimer = setTimeout(() => {
    refreshTimer = null;
    void loadAsks();
  }, 150);
}

/**
 * The connection the page's data belongs to: `switched` when the client is
 * replaced (another computer, a sign-in), `ready` after every handshake,
 * including a reconnect to the same computer.
 */
export type WorkflowConnectionChange = "switched" | "ready";

const connectionListeners = new Set<(change: WorkflowConnectionChange) => void>();

export function onWorkflowConnection(
  listener: (change: WorkflowConnectionChange) => void,
): () => void {
  connectionListeners.add(listener);
  return () => connectionListeners.delete(listener);
}

/** Tells the page a connection change; exported so tests need no socket. */
export function notifyWorkflowConnection(change: WorkflowConnectionChange): void {
  if (change === "switched") generation += 1;
  for (const listener of [...connectionListeners]) listener(change);
}

let unsubscribe: (() => void) | null = null;
let unsubscribeReady: (() => void) | null = null;

function attach(client: ReturnType<typeof getClient>): void {
  unsubscribe?.();
  unsubscribeReady?.();
  unsubscribe = client.onEvent(({ event }) => applyWorkflowEvent(event));
  unsubscribeReady = client.onReady(() => {
    void loadWorkflowSettings();
    notifyWorkflowConnection("ready");
  });
}

/**
 * Follows workflow events and re-reads the settings after every handshake,
 * following the client across a computer switch or sign-in.
 */
export function ensureWorkflowEvents(): void {
  if (unsubscribe) return;
  attach(getClient());
  onClientChange((client) => {
    // A new computer may not speak workflows; its first handshake says.
    set({ supported: null, settings: null, saving: false, settingsError: null, asks: [] });
    seenAsks.clear();
    notifyWorkflowConnection("switched");
    attach(client);
  });
  if (getState().connection.status === "online") void loadWorkflowSettings();
}
