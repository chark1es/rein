import { useCallback, useLayoutEffect, useSyncExternalStore } from "react";
import { catalogKey } from "@/features/models/modelStore";
import type { DroppedSetting, HarnessKind, RuntimeMode, ThreadSummary } from "@/gen";
import { formatList, i18n } from "@/lib/i18n";
import { pushToast, setThreadModel, switchThreadHarness, useApp } from "@/lib/store/appStore";
import { scopedThreadId, splitThreadId } from "@/lib/store/machines";
import { modeLabel } from "@/lib/threadControls";

/** A dropped value in the words the thread control already uses. */
function droppedLabel(dropped: DroppedSetting): string {
  switch (dropped.setting) {
    case "runtime_mode":
      // The same labels the permission picker shows, so "plan" reads as the
      // "Plan" the person chose rather than a slug with a suffix.
      return modeLabel(dropped.value as RuntimeMode);
    case "reasoning_effort":
      return i18n.t("thread:harnessSwitch.droppedEffort", { value: dropped.value });
    case "fast":
      return i18n.t("thread:harnessSwitch.droppedFast");
  }
}

type Choice = { key: string; model: string };
export type ModelPick = Choice & {
  harness: HarnessKind;
  agentId: string | null;
  label: string;
  onRefusal?: (message: string) => void;
};

function same(a: Choice, b: Choice) {
  return a.key === b.key && a.model === b.model;
}

async function apply(threadId: string, queue: Queue) {
  const pick = queue.latest;
  const from = queue.confirmed ?? queue.observed;
  if (from.key === pick.key) return setThreadModel(threadId, pick.model);
  const result = await switchThreadHarness(threadId, pick.harness, pick.model, pick.agentId);
  if (!result.ok) {
    if (same(queue.latest, pick))
      queue.latest.onRefusal?.(result.hint ? `${result.message} ${result.hint}` : result.message);
    return false;
  }
  if (result.dropped.length > 0) {
    pushToast({
      variant: "success",
      title: i18n.t("thread:harnessSwitch.switched", { harness: pick.label }),
      description: i18n.t("thread:harnessSwitch.dropped", {
        settings: formatList(result.dropped.map(droppedLabel)),
      }),
    });
  }
  return true;
}

// The composer, header and command palette can all pick for the same thread.
// A request outlives its panel. Only the latest choice waits behind it.
type Queue = {
  latest: ModelPick;
  // A successful request whose summary has not arrived yet.
  confirmed: ModelPick | null;
  observed: Choice;
  running: boolean;
};
const queues = new Map<string, Queue>();
const listeners = new Map<string, Set<() => void>>();

function notify(id: string) {
  for (const listener of listeners.get(id) ?? []) listener();
}

async function drain(id: string, queue: Queue) {
  queue.running = true;
  // An acknowledgement and its summary can arrive in either order. Route
  // the next request using the last success, even before its summary lands.
  while (!same(queue.confirmed ?? queue.observed, queue.latest)) {
    const request = queue.latest;
    const before = queue.observed;
    const ok = await apply(id, queue);
    // A return to C after D cannot be confirmed by the original C summary.
    if (ok) {
      const seen = before !== queue.observed && same(queue.observed, request);
      queue.confirmed = seen ? null : request;
    }
    if (same(queue.latest, request)) break;
  }
  queue.running = false;
  if (!listeners.has(id) || !queue.confirmed) queues.delete(id);
  else queue.latest = queue.confirmed;
  notify(id);
}

export function useThreadModelChoice(summary: ThreadSummary) {
  const focus = useApp((state) => state.focus);
  const own = summary.thread_id;
  const id = focus && !splitThreadId(own).machine ? scopedThreadId(focus, own) : own;
  const key = catalogKey(summary.harness, summary.agent_id);
  const model = summary.model;
  const subscribe = useCallback(
    (listener: () => void) => {
      const readers = listeners.get(id) ?? new Set();
      listeners.set(id, readers);
      readers.add(listener);
      return () => {
        readers.delete(listener);
        if (!readers.size) {
          listeners.delete(id);
          if (!queues.get(id)?.running) queues.delete(id);
        }
      };
    },
    [id],
  );
  const latest = useSyncExternalStore(subscribe, () => queues.get(id)?.latest);

  useLayoutEffect(() => {
    const queue = queues.get(id);
    if (!queue) return;
    const observed = { key, model };
    if (same(queue.observed, observed)) return;
    queue.observed = observed;
    if (queue.confirmed && same(queue.confirmed, observed)) queue.confirmed = null;
    if (!queue.running && same(queue.latest, observed)) {
      queues.delete(id);
      notify(id);
    }
  }, [id, key, model]);

  const pickModel = (target: ModelPick) => {
    const existing = queues.get(id);
    const observed = { key, model };
    if (same(existing?.latest ?? observed, target)) return;
    const queue = existing ?? { observed, confirmed: null, latest: target, running: false };
    queue.latest = target;
    queues.set(id, queue);
    notify(id);
    if (!queue.running) void drain(id, queue);
  };

  return { choice: latest ?? { key, model, harness: summary.harness }, pickModel };
}
