/**
 * What the Subagents tab, the phone sheet and the Delegate dialog do: spawn,
 * stop, follow up, and read a harness subagent's transcript. Kept apart from
 * the store so it loads with those screens, not at startup (ADR-114).
 */

import { useEffect, useState } from "react";

import type {
  HarnessKind,
  HostId,
  NativeSubagent,
  NativeSubagentTranscript,
  SpawnSubagentRequest,
  SubagentId,
  SubagentIsolation,
  SubagentView,
  ThreadId,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { threadHarnessLabel } from "@/lib/entities";
import { i18n } from "@/lib/i18n";
import { getClient, newStartId, pushToast, threadTarget } from "@/lib/store/appStore";
import { frontOwner, ownedKey } from "@/lib/store/pageOwner";
import type { LaunchChoices } from "./delegateLaunch";
import { nestedId, type SubagentRow } from "./subagentRows";
import { patch, remove, subagentStore, upsert } from "./subagentStore";

/** How often an open transcript is read again while its subagent works. */
const TRANSCRIPT_POLL_MS = 1_500;

export type TranscriptState = {
  transcript: NativeSubagentTranscript | null;
  loading: boolean;
  error: string | null;
};

/**
 * Folds a partial answer (only the entries changed after the cursor) into
 * what was read before, by item id; a full answer replaces it.
 */
export function mergeTranscript(
  previous: NativeSubagentTranscript | null,
  next: NativeSubagentTranscript,
): NativeSubagentTranscript {
  if (!next.partial || !previous) return next;
  if (next.entries.length === 0) return { ...previous, cursor: next.cursor };
  const entries = [...previous.entries];
  const index = new Map(entries.map((entry, position) => [entry.item.item_id, position]));
  for (const entry of next.entries) {
    const at = index.get(entry.item.item_id);
    if (at === undefined) {
      index.set(entry.item.item_id, entries.length);
      entries.push(entry);
    } else {
      entries[at] = entry;
    }
  }
  return { ...next, entries, partial: false, truncated: previous.truncated || next.truncated };
}

/**
 * Reads what one of the harness's own subagents did, from the harness's own
 * record of it on the thread's computer (ADR-156). Read again every
 * {@link TRANSCRIPT_POLL_MS} while the subagent is live, and once more when
 * it finishes, so the view follows it as T3 Code's child thread does. Each
 * read after the first asks only for what changed since the last one.
 */
export function useNativeTranscript(
  threadId: ThreadId,
  subagent: NativeSubagent,
  live: boolean,
): TranscriptState & { reload: () => void } {
  const [state, setState] = useState<TranscriptState>({
    transcript: null,
    loading: true,
    error: null,
  });
  const [round, setRound] = useState(0);
  const { task_id: taskId } = subagent;
  // biome-ignore lint/correctness/useExhaustiveDependencies: `round` is the reload trigger, and a live change reads once more as it finishes.
  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;
    let current: NativeSubagentTranscript | null = null;
    // Whose cursor `current` holds. Another client starts from the beginning, and so
    // does another computer behind the same one.
    let from: ReinClient | null = null;
    let computer: number | undefined;
    const read = async () => {
      const { threadId: own, client } = threadTarget(threadId);
      if (!client) {
        setState((previous) => ({ ...previous, loading: false, error: null }));
        return;
      }
      if (client !== from || client.computer !== computer) current = null;
      from = client;
      computer = client.computer;
      try {
        const response = await client.request({
          type: "subagent",
          request: {
            type: "get_native_subagent_transcript",
            thread_id: own,
            task_id: taskId,
            ...(current?.found ? { after: current.cursor } : {}),
          },
        });
        if (cancelled) return;
        if (response.type === "native_subagent_transcript") {
          current = mergeTranscript(current, response.transcript);
          setState({ transcript: current, loading: false, error: null });
        }
      } catch (error) {
        if (cancelled) return;
        setState((previous) => ({
          ...previous,
          loading: false,
          error: error instanceof Error ? error.message : String(error),
        }));
      }
      if (live && !cancelled) timer = window.setTimeout(read, TRANSCRIPT_POLL_MS);
    };
    void read();
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [threadId, taskId, live, round]);
  return { ...state, reload: () => setRound((value) => value + 1) };
}

export type SpawnInput = {
  parentThread: ThreadId;
  task: string;
  harness: HarnessKind | null;
  host: HostId | null;
  /** On another computer, the project there to run in (ADR-157). */
  workspace?: string | null;
  model: string | null;
  reasoningEffort?: string;
  fast?: boolean;
  isolation: SubagentIsolation;
  maxTurns: number | null;
  maxWallTimeSecs: number | null;
  maxTokens: number | null;
  contextSummary: string | null;
  /** Title, role, limits and configured agent; only what the person chose. */
  launch?: LaunchChoices;
};

/**
 * Request ids of delegations that have not been answered with a child, by
 * what they asked for. An error does not say whether the child started (the
 * connection may have dropped after the request arrived), so the same
 * request sent again carries the same id and the daemon starts it once. Any
 * change to the request makes it another one, with an id of its own.
 */
const unanswered = new Map<string, string>();

function requestIdFor(content: string): string {
  const id = unanswered.get(content) ?? newStartId();
  unanswered.set(content, id);
  return id;
}

/** Spawns a child and folds the returned view into the panel. */
export async function spawnSubagent(input: SpawnInput): Promise<boolean> {
  const task = input.task.trim();
  if (!task) return false;
  patch({ spawning: true, error: null });
  const request: SpawnSubagentRequest = {
    parent_thread: input.parentThread,
    task,
    harness: input.harness,
    host: input.host,
    ...(input.workspace?.trim() ? { workspace: input.workspace.trim() } : {}),
    model: input.model?.trim() ? input.model.trim() : null,
    ...(input.reasoningEffort ? { reasoning_effort: input.reasoningEffort } : {}),
    ...(input.fast !== undefined ? { fast: input.fast } : {}),
    isolation: input.isolation,
    context: input.contextSummary?.trim()
      ? { kind: "summary", summary: input.contextSummary.trim() }
      : { kind: "none" },
    budget: {
      max_turns: input.maxTurns,
      max_wall_time_secs: input.maxWallTimeSecs,
      max_tokens: input.maxTokens,
    },
    ...(input.launch && Object.keys(input.launch).length > 0 ? { launch: input.launch } : {}),
  };
  // Its computer too: another one never heard of the id.
  const asked = ownedKey(frontOwner(), JSON.stringify(request));
  try {
    const client = getClient();
    // An older daemon knows no request ids. Choices it would ignore are
    // refused by the client rather than sent.
    if (client.subagentLaunch) {
      request.launch = { ...request.launch, request_id: requestIdFor(asked) };
    }
    const response = await client.request({
      type: "subagent",
      request: { type: "spawn_subagent", request },
    });
    if (response.type !== "subagent") return false;
    unanswered.delete(asked);
    upsert(input.parentThread, response.subagent, { selected: true });
    pushToast({
      variant: "success",
      title: i18n.t("thread:subagents.toasts.delegated", {
        harness: threadHarnessLabel(response.subagent.harness, response.subagent.launch?.agent_id),
      }),
    });
    return true;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    patch({ error: message });
    // The open dialog says it beside its button (docs/ux.md); one that was
    // closed meanwhile cannot.
    if (!subagentStore.getState().delegateOpen) {
      pushToast({
        variant: "error",
        title: i18n.t("thread:subagents.toasts.delegateFailed"),
        description: message,
      });
    }
    return false;
  } finally {
    patch({ spawning: false });
  }
}

/** Cancels a child and updates its row from the daemon's answer. */
export async function cancelSubagent(view: SubagentView): Promise<void> {
  patch({ cancelling: view.subagent_id, error: null });
  try {
    const response = await getClient().request({
      type: "subagent",
      request: { type: "cancel_subagent", subagent_id: view.subagent_id },
    });
    if (response.type === "subagent") {
      upsert(response.subagent.parent_thread_id, response.subagent);
    }
    pushToast({ variant: "success", title: i18n.t("thread:subagents.toasts.cancelled") });
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    patch({ error: message });
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.cancelFailed"),
      description: message,
    });
  } finally {
    patch({ cancelling: null });
  }
}

/**
 * Stops a subagent nested in a child on another computer (ADR-157): the
 * child's own harness subagent or a rein subagent it started. The request
 * goes through the parent's daemon to that computer, which decides; the
 * row updates from the child's next report.
 */
export async function stopNestedSubagent(row: SubagentRow): Promise<boolean> {
  const via = row.via;
  if (!via) return false;
  patch({ cancelling: row.key as SubagentId, error: null });
  try {
    await getClient().request({
      type: "subagent",
      request: {
        type: "stop_nested_subagent",
        subagent_id: via.subagent_id,
        nested_id: nestedId(row),
      },
    });
    pushToast({ variant: "success", title: i18n.t("thread:subagents.toasts.stopped") });
    return true;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    patch({ error: message });
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.stopFailed"),
      description: message,
    });
    return false;
  } finally {
    patch({ cancelling: null });
  }
}

/**
 * Hands a finished rein subagent a follow-up message (T3 Code's follow-up):
 * its thread continues with a new turn, on its own computer, and the record
 * follows it again.
 */
export async function followUpSubagent(view: SubagentView, message: string): Promise<boolean> {
  const text = message.trim();
  if (!text) return false;
  try {
    const response = await getClient().request({
      type: "subagent",
      request: { type: "follow_up_subagent", subagent_id: view.subagent_id, message: text },
    });
    if (response.type === "subagent") {
      upsert(response.subagent.parent_thread_id, response.subagent);
    }
    pushToast({ variant: "success", title: i18n.t("thread:subagents.toasts.followUpSent") });
    return true;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.followUpFailed"),
      description: message,
    });
    return false;
  }
}

/**
 * Stops one of the harness's own subagents (ADR-155). The harness reports it
 * stopped through the thread's stream, which updates the row.
 */
export async function stopNativeSubagent(threadId: ThreadId, taskId: string): Promise<boolean> {
  patch({ cancelling: `native:${taskId}` as SubagentId, error: null });
  try {
    const { threadId: own, client } = threadTarget(threadId);
    await (client ?? getClient()).request({
      type: "subagent",
      request: { type: "stop_native_subagent", thread_id: own, task_id: taskId },
    });
    pushToast({ variant: "success", title: i18n.t("thread:subagents.toasts.stopped") });
    return true;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    patch({ error: message });
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.stopFailed"),
      description: message,
    });
    return false;
  } finally {
    patch({ cancelling: null });
  }
}

/** Forgets a finished row locally; the daemon keeps its record. */
export function dismissSubagent(threadId: ThreadId, id: SubagentId): void {
  remove(threadId, id);
}
