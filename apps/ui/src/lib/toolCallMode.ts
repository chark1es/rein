/**
 * How much of an agent's work a turn shows (T3 Code's "Tool calls in chat").
 *
 * - **Show all**: every tool call, folded into its group.
 * - **Hide successful**: a call shows while it runs and stays only when it
 *   failed or was denied.
 * - **Hide all**: no tool calls; the live line still names what is running.
 * - **Zen**: no tool calls and no intermediate replies either. A turn shows
 *   your prompt and, once it ends, the agent's final reply (plus any reply it
 *   finished before you steered it).
 *
 * Approvals, questions, limits, notices and errors are always shown. The choice lives
 * on this device; a thread can override it from its header for this device.
 */
import { useSyncExternalStore } from "react";

import type { MessageItem, TurnItem, TurnStatusOrRunning } from "@/lib/store/projection";
import { storedSetting } from "@/lib/storedSetting";

export const TOOL_CALL_MODES = ["all", "hide-successful", "hide-all", "zen"] as const;
export type ToolCallMode = (typeof TOOL_CALL_MODES)[number];

/** The device setting. */
export const TOOL_CALL_MODE_KEY = "rein.chat.toolCalls";
/** The on/off switch this setting replaced; read once and then removed. */
export const LEGACY_SHOW_TOOL_CALLS_KEY = "rein.chat.showToolCalls";
/** Per-thread overrides on this device, as `{ [threadId]: mode }`. */
export const THREAD_TOOL_CALL_MODES_KEY = "rein.chat.toolCalls.threads";
/** Overrides kept, newest last; older ones fall back to the device setting. */
export const MAX_THREAD_OVERRIDES = 200;

export function isToolCallMode(value: unknown): value is ToolCallMode {
  return typeof value === "string" && (TOOL_CALL_MODES as readonly string[]).includes(value);
}

type StorageLike = Pick<Storage, "getItem" | "setItem" | "removeItem">;

function storage(): StorageLike | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

/**
 * Reads the device setting, migrating the old on/off switch: Off becomes
 * **Hide all** (what Off did), On or unset becomes **Show all**. The old key is
 * removed once the new one is written, so the migration runs once.
 */
export function readToolCallMode(store: StorageLike | null = storage()): ToolCallMode {
  if (!store) return "all";
  try {
    const saved = store.getItem(TOOL_CALL_MODE_KEY);
    if (isToolCallMode(saved)) return saved;
    const legacy = store.getItem(LEGACY_SHOW_TOOL_CALLS_KEY);
    if (legacy === null) return "all";
    const migrated: ToolCallMode = legacy === "false" ? "hide-all" : "all";
    store.setItem(TOOL_CALL_MODE_KEY, migrated);
    store.removeItem(LEGACY_SHOW_TOOL_CALLS_KEY);
    return migrated;
  } catch {
    return "all";
  }
}

function readThreadOverrides(store: StorageLike | null = storage()): Map<string, ToolCallMode> {
  const overrides = new Map<string, ToolCallMode>();
  if (!store) return overrides;
  try {
    const raw = store.getItem(THREAD_TOOL_CALL_MODES_KEY);
    if (!raw) return overrides;
    const parsed: unknown = JSON.parse(raw);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      for (const [threadId, mode] of Object.entries(parsed)) {
        if (isToolCallMode(mode)) overrides.set(threadId, mode);
      }
    }
  } catch {
    // A damaged value only loses the overrides.
  }
  return overrides;
}

const listeners = new Set<() => void>();

function notify(): void {
  for (const listener of listeners) listener();
}

// Both are kept current across tabs (`storedSetting`): a change starts from
// what is stored now, so another tab's thread choices stay.
const storedMode = storedSetting<ToolCallMode>({
  key: TOOL_CALL_MODE_KEY,
  read: () => readToolCallMode(),
  write: (value) => storage()?.setItem(TOOL_CALL_MODE_KEY, value),
  onChange: () => {
    deviceMode = storedMode.get();
    notify();
  },
});
const storedThreadModes = storedSetting<Map<string, ToolCallMode>>({
  key: THREAD_TOOL_CALL_MODES_KEY,
  read: () => readThreadOverrides(),
  write: (value) =>
    storage()?.setItem(THREAD_TOOL_CALL_MODES_KEY, JSON.stringify(Object.fromEntries(value))),
  onChange: () => {
    threadModes = storedThreadModes.get();
    notify();
  },
});

let deviceMode: ToolCallMode = storedMode.get();
let threadModes: Map<string, ToolCallMode> = storedThreadModes.get();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function toolCallMode(): ToolCallMode {
  return deviceMode;
}

export function setToolCallMode(next: ToolCallMode): void {
  // A refused write still applies for this session.
  storedMode.update(() => next);
}

/** The mode a thread shows: its override on this device, else the device setting. */
export function threadToolCallMode(threadId: string): ToolCallMode {
  return threadModes.get(threadId) ?? deviceMode;
}

/** Whether the thread has its own choice on this device. */
export function threadToolCallOverride(threadId: string): ToolCallMode | null {
  return threadModes.get(threadId) ?? null;
}

/**
 * Sets or clears (with `null`) one thread's own choice. Choosing the device
 * setting itself clears the override, so the thread follows later changes.
 */
export function setThreadToolCallMode(threadId: string, next: ToolCallMode | null): void {
  storedThreadModes.update((latest) => {
    const updated = new Map(latest);
    updated.delete(threadId);
    if (next !== null && next !== deviceMode) updated.set(threadId, next);
    while (updated.size > MAX_THREAD_OVERRIDES) {
      const oldest = updated.keys().next().value;
      if (oldest === undefined) break;
      updated.delete(oldest);
    }
    return updated;
  });
}

export function useToolCallMode(): ToolCallMode {
  return useSyncExternalStore(
    subscribe,
    () => deviceMode,
    () => "all",
  );
}

export function useThreadToolCallMode(threadId: string): ToolCallMode {
  return useSyncExternalStore(
    subscribe,
    () => threadToolCallMode(threadId),
    () => "all",
  );
}

export function useThreadToolCallOverride(threadId: string): ToolCallMode | null {
  return useSyncExternalStore(
    subscribe,
    () => threadToolCallOverride(threadId),
    () => null,
  );
}

/** Reloads both values from storage (tests). */
export function reloadToolCallModes(): void {
  storedMode.reload();
  storedThreadModes.reload();
}

function hasWords(item: TurnItem): boolean {
  return item.kind === "message" && item.text.trim() !== "";
}

/**
 * The items a turn shows under `mode`, in order.
 *
 * Pure, so each mode's rules are tested without rendering a turn.
 */
export function visibleTurnItems(
  items: readonly TurnItem[],
  mode: ToolCallMode,
  status: TurnStatusOrRunning,
): TurnItem[] {
  switch (mode) {
    case "all":
      return [...items];
    case "hide-successful":
      return items.filter((item) => item.kind !== "tool" || item.toolCall.status !== "completed");
    case "hide-all":
      return items.filter((item) => item.kind !== "tool");
    case "zen": {
      // One pass from the end finds the replies that stay, as each message
      // needs to know who wrote the next one.
      const replies = new Set<number>();
      // The final reply exists only once the turn has ended.
      let finalReplyDue = status !== "running";
      let nextRole: MessageItem["role"] | null = null;
      for (let index = items.length - 1; index >= 0; index -= 1) {
        const item = items[index];
        if (item?.kind !== "message") continue;
        if (item.role === "assistant") {
          // A reply the agent finished before a steer stays with it, so the
          // steer still answers something on screen.
          const steered = !item.streaming && nextRole === "user";
          if ((finalReplyDue || steered) && hasWords(item)) {
            replies.add(index);
            finalReplyDue = false;
          }
        }
        nextRole = item.role;
      }
      return items.filter((item, index) => {
        switch (item.kind) {
          case "message":
            return item.role !== "assistant" || replies.has(index);
          case "approval":
          case "limit":
          case "system_notice":
          case "error":
          case "harness_switch":
          case "thread_moved":
          case "secret_request":
          case "compaction":
            return true;
          case "tool":
          case "plan":
          case "delegated":
          case "native_subagent":
            return false;
        }
        return false;
      });
    }
  }
}

/** The i18n key stem for a mode (`thread:toolCallModes.<key>` and `<key>Hint`). */
export function toolCallModeKey(mode: ToolCallMode): "all" | "hideSuccessful" | "hideAll" | "zen" {
  switch (mode) {
    case "all":
      return "all";
    case "hide-successful":
      return "hideSuccessful";
    case "hide-all":
      return "hideAll";
    case "zen":
      return "zen";
  }
}
