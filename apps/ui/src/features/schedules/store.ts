/**
 * The Scheduled tasks surface state.
 *
 * The daemon owns the timer, the journal and the webhook secret. This module
 * sends the `schedule_*` requests, keeps the last list and applies the
 * transient `ScheduleEvent` frames the runner emits after a run.
 */

import { useSyncExternalStore } from "react";
import type {
  ClientRequest,
  ProtoError,
  ResponseBody,
  ScheduleDraft,
  ScheduleEvent,
  ScheduleRun,
  ScheduleTask,
  ScheduleTaskId,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { getClient } from "@/lib/store/appStore";

export type SchedulesState = {
  tasks: ScheduleTask[];
  loaded: boolean;
  loading: boolean;
  saving: boolean;
  error: ProtoError | null;
  saveError: string | null;
  /** Runs per task, loaded when a history is opened. */
  runs: Record<string, ScheduleRun[]>;
  runsLoading: string | null;
  runsError: string | null;
  /**
   * Webhook paths by task, fetched only through the admin request.
   *
   * A listed task never carries its path; the editor asks for it when a
   * webhook panel opens.
   */
  webhookPaths: Record<string, string>;
  webhookPathLoading: string | null;
  /** Why the reveal failed, for the task whose panel asked. */
  webhookPathError: { task_id: ScheduleTaskId; message: string } | null;
};

const initialState: SchedulesState = {
  tasks: [],
  loaded: false,
  loading: false,
  saving: false,
  error: null,
  saveError: null,
  runs: {},
  runsLoading: null,
  runsError: null,
  webhookPaths: {},
  webhookPathLoading: null,
  webhookPathError: null,
};

type ScheduleRequest = Extract<
  ClientRequest,
  {
    type:
      | "list_schedules"
      | "create_schedule"
      | "update_schedule"
      | "delete_schedule"
      | "set_schedule_enabled"
      | "run_schedule_now"
      | "list_schedule_runs"
      | "rotate_schedule_webhook"
      | "get_schedule_webhook_url";
  }
>;

/** Test seam: answer schedule requests without a socket. */
let sendImpl: ((request: ScheduleRequest) => Promise<ResponseBody>) | null = null;

export function setSchedulesRequesterForTests(
  next: ((request: ScheduleRequest) => Promise<ResponseBody>) | null,
): void {
  sendImpl = next;
}

async function sendTo(client: ReinClient, request: ScheduleRequest): Promise<ResponseBody> {
  if (sendImpl) return sendImpl(request);
  return (await client.request(request as never)) as unknown as ResponseBody;
}

function describe(error: unknown): string {
  const proto = toProtoError(error);
  return proto.hint ? `${proto.message} ${proto.hint}` : proto.message;
}

/** Keeps list order stable and oldest first, as the daemon returns it. */
export function sortedTasks(tasks: ScheduleTask[]): ScheduleTask[] {
  return [...tasks].sort((left, right) => left.created_at.localeCompare(right.created_at));
}

/**
 * The store for one computer (ADR-159): Settings makes one per connected
 * computer through `storeForComputer`; the module's own exports below are the
 * instance for the computer in front.
 */
export function createSchedulesStore(clientOf: () => ReinClient) {
  const send = (request: ScheduleRequest) => sendTo(clientOf(), request);
  let state: SchedulesState = initialState;
  const listeners = new Set<() => void>();

  function set(patch: Partial<SchedulesState>): void {
    state = { ...state, ...patch };
    for (const listener of listeners) listener();
  }

  function getSchedulesState(): SchedulesState {
    return state;
  }

  function resetSchedulesStore(): void {
    state = initialState;
    for (const listener of listeners) listener();
  }

  // biome-ignore lint/correctness/noComponentHookFactories: made once per computer's store (ADR-159), never per render
  function useSchedules<T>(selector: (value: SchedulesState) => T): T {
    return useSyncExternalStore(
      (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      () => selector(state),
      () => selector(state),
    );
  }

  /**
   * Loads every task. A failed read keeps the rows already shown. Resolves
   * whether the list was refreshed.
   */
  async function loadSchedules(): Promise<boolean> {
    set({ loading: true, error: null });
    try {
      const response = await send({ type: "list_schedules" });
      if (response.type !== "schedules") {
        set({ loading: false, loaded: true });
        return false;
      }
      set({ tasks: response.tasks, loaded: true, loading: false, error: null });
      return true;
    } catch (error) {
      set({ loading: false, loaded: true, error: toProtoError(error) });
      return false;
    }
  }

  /** Creates a task and adds it to the list. */
  async function createSchedule(draft: ScheduleDraft): Promise<ScheduleTask | null> {
    set({ saving: true, saveError: null });
    try {
      const response = await send({ type: "create_schedule", task: draft });
      if (response.type !== "schedule_task") {
        set({ saving: false });
        return null;
      }
      upsert(response.task);
      set({ saving: false, loaded: true });
      return response.task;
    } catch (error) {
      set({ saving: false, saveError: describe(error) });
      return null;
    }
  }

  /** Saves an existing task's fields. */
  async function updateSchedule(
    taskId: ScheduleTaskId,
    draft: ScheduleDraft,
    expected?: string,
    client = clientOf(),
    /** Answers whether the editor says itself what is different. */
    onConflict?: () => Promise<boolean>,
  ): Promise<ScheduleTask | null> {
    set({ saving: true, saveError: null });
    try {
      const response = await sendTo(client, {
        type: "update_schedule",
        task_id: taskId,
        task: draft,
        ...(client.scheduleRevision && expected ? { expected_updated_at: expected } : {}),
      });
      if (response.type !== "schedule_task") {
        set({ saving: false });
        return null;
      }
      upsert(response.task);
      set({ saving: false });
      return response.task;
    } catch (error) {
      const isTold = toProtoError(error).code === "conflict" && (await onConflict?.()) === true;
      set({ saving: false, saveError: isTold ? null : describe(error) });
      return null;
    }
  }

  /**
   * Saves an open editor's changes over the task as it is now, not as it was
   * when the editor opened: it is read once more first, since another device
   * may have paused it. `merge` says what to send for it, or null to send
   * nothing yet. A task that is gone is sent as it is, and the daemon says so.
   *
   * The save names the version it was merged with, so one that changed between
   * the two is refused (ADR-313). It is read again then, and `merge` asked once
   * more to say what is different. Nothing is sent until the person saves again.
   */
  async function saveSchedule(
    taskId: ScheduleTaskId,
    merge: (now: ScheduleTask | null) => ScheduleDraft | null,
  ): Promise<ScheduleTask | null> {
    set({ saving: true, saveError: null });
    let draft: ScheduleDraft | null;
    let seen: ScheduleTask | undefined;
    const client = clientOf();
    try {
      const response = await sendTo(client, { type: "list_schedules" });
      const tasks = response.type === "schedules" ? response.tasks : state.tasks;
      set({ tasks, loaded: true });
      seen = tasks.find((task) => task.task_id === taskId);
      draft = merge(seen ?? null);
    } catch (error) {
      set({ saving: false, saveError: describe(error) });
      return null;
    }
    if (!draft) {
      set({ saving: false });
      return null;
    }
    return updateSchedule(taskId, draft, seen?.updated_at, client, async () => {
      const response = await sendTo(client, { type: "list_schedules" }).catch(() => null);
      if (response?.type !== "schedules") return false;
      set({ tasks: response.tasks });
      return merge(response.tasks.find((task) => task.task_id === taskId) ?? null) === null;
    });
  }

  /** Deletes a task and its history. */
  async function deleteSchedule(taskId: ScheduleTaskId): Promise<boolean> {
    set({ saveError: null });
    try {
      const response = await send({ type: "delete_schedule", task_id: taskId });
      if (response.type !== "ack") return false;
      const { [taskId]: _removedPath, ...webhookPaths } = state.webhookPaths;
      set({
        tasks: state.tasks.filter((task) => task.task_id !== taskId),
        webhookPaths,
      });
      return true;
    } catch (error) {
      set({ saveError: describe(error) });
      return false;
    }
  }

  /** Enables or disables a task. */
  async function setScheduleEnabled(taskId: ScheduleTaskId, enabled: boolean): Promise<boolean> {
    set({ saveError: null });
    try {
      const response = await send({ type: "set_schedule_enabled", task_id: taskId, enabled });
      if (response.type !== "schedule_task") return false;
      upsert(response.task);
      return true;
    } catch (error) {
      set({ saveError: describe(error) });
      return false;
    }
  }

  /** Runs a clock task once. The response carries its fresh last run. */
  async function runScheduleNow(taskId: ScheduleTaskId): Promise<boolean> {
    set({ saveError: null });
    try {
      const response = await send({ type: "run_schedule_now", task_id: taskId });
      if (response.type !== "schedule_task") return false;
      upsert(response.task);
      return true;
    } catch (error) {
      set({ saveError: describe(error) });
      return false;
    }
  }

  /** Reads one task's bounded history, newest first. */
  async function loadScheduleRuns(taskId: ScheduleTaskId): Promise<void> {
    set({ runsLoading: taskId, runsError: null });
    try {
      const response = await send({ type: "list_schedule_runs", task_id: taskId });
      if (response.type !== "schedule_runs") {
        set({ runsLoading: null });
        return;
      }
      set({
        runs: { ...state.runs, [taskId]: response.runs },
        runsLoading: null,
      });
    } catch (error) {
      set({ runsLoading: null, runsError: describe(error) });
    }
  }

  /**
   * Reads a webhook task's secret path.
   *
   * The list never carries it, so the editor asks through this admin request
   * when the panel opens or after a rotation.
   */
  async function loadScheduleWebhookUrl(taskId: ScheduleTaskId): Promise<void> {
    set({ webhookPathLoading: taskId, webhookPathError: null });
    try {
      const response = await send({ type: "get_schedule_webhook_url", task_id: taskId });
      if (response.type !== "schedule_webhook_url" || !response.path) {
        set({ webhookPathLoading: null });
        return;
      }
      set({
        webhookPaths: { ...state.webhookPaths, [taskId]: response.path },
        webhookPathLoading: null,
      });
    } catch (error) {
      set({
        webhookPathLoading: null,
        webhookPathError: { task_id: taskId, message: describe(error) },
      });
    }
  }

  /** Replaces a webhook task's path; every earlier URL stops working. */
  async function rotateScheduleWebhook(taskId: ScheduleTaskId): Promise<boolean> {
    set({ saveError: null });
    try {
      const response = await send({ type: "rotate_schedule_webhook", task_id: taskId });
      if (response.type !== "schedule_webhook_url" || !response.path) return false;
      set({
        webhookPaths: { ...state.webhookPaths, [taskId]: response.path },
        webhookPathLoading: null,
        webhookPathError: null,
      });
      return true;
    } catch (error) {
      set({ saveError: describe(error) });
      return false;
    }
  }

  /** Applies one live change from the runner. */
  function applyScheduleEvent(event: ScheduleEvent): void {
    if (event.kind === "removed") {
      const { [event.task_id]: _removedPath, ...webhookPaths } = state.webhookPaths;
      set({
        tasks: state.tasks.filter((task) => task.task_id !== event.task_id),
        webhookPaths,
      });
      return;
    }
    upsert(event.task);
  }

  function upsert(task: ScheduleTask): void {
    const existing = state.tasks.findIndex((entry) => entry.task_id === task.task_id);
    const tasks =
      existing === -1
        ? [...state.tasks, task]
        : state.tasks.map((entry, index) => (index === existing ? task : entry));
    set({ tasks, loaded: true });
  }

  return {
    getSchedulesState,
    resetSchedulesStore,
    useSchedules,
    loadSchedules,
    createSchedule,
    updateSchedule,
    saveSchedule,
    deleteSchedule,
    setScheduleEnabled,
    runScheduleNow,
    loadScheduleRuns,
    loadScheduleWebhookUrl,
    rotateScheduleWebhook,
    applyScheduleEvent,
  };
}

export type SchedulesStore = ReturnType<typeof createSchedulesStore>;

export const frontSchedulesStore = createSchedulesStore(() => getClient());

export const {
  getSchedulesState,
  resetSchedulesStore,
  useSchedules,
  loadSchedules,
  createSchedule,
  updateSchedule,
  saveSchedule,
  deleteSchedule,
  setScheduleEnabled,
  runScheduleNow,
  loadScheduleRuns,
  loadScheduleWebhookUrl,
  rotateScheduleWebhook,
  applyScheduleEvent,
} = frontSchedulesStore;
