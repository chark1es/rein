import { useCallback, useLayoutEffect, useSyncExternalStore } from "react";
import { catalogKey } from "@/features/models/modelStore";
import type { DroppedSetting, HarnessKind, RuntimeMode, ThreadSummary } from "@/gen";
import { formatList, i18n } from "@/lib/i18n";
import {
  pushToast,
  setThreadFast,
  setThreadModel,
  setThreadReasoningEffort,
  switchThreadHarness,
  useApp,
} from "@/lib/store/appStore";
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

async function apply(threadId: string, queue: Queue, pick: ModelPick) {
  const from = queue.confirmed ?? queue.observed;
  if (from.key === pick.key) return setThreadModel(threadId, pick.model);
  const result = await switchThreadHarness(threadId, pick.harness, pick.model, pick.agentId);
  if (!result.ok) {
    const latest = queue.latest.pick;
    if (latest && same(latest, pick))
      latest.onRefusal?.(result.hint ? `${result.message} ${result.hint}` : result.message);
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

type Setting = ({ kind: "effort"; value: string } | { kind: "fast"; value: boolean }) & {
  accepted?: boolean;
};

// The composer, header and command palette can all pick for the same thread.
// A request outlives its panel. Only the latest choice waits behind it.
type Queue = {
  // A new pick replaces the entire snapshot, including its unsent settings.
  latest: { pick: ModelPick | null; settings: Setting[] };
  reported: { effort: string | null; fast: boolean };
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

// Keep successful changes visible until their summary catches up. A summary
// for the previous model cannot confirm the new model's settings.
function publish(id: string, queue: Queue) {
  const { pick, settings } = queue.latest;
  if (!pick) {
    const remaining = settings.filter(
      (setting) => !setting.accepted || queue.reported[setting.kind] !== setting.value,
    );
    if (remaining.length !== settings.length) queue.latest = { pick, settings: remaining };
  }
  if (!queue.running && (!listeners.has(id) || (!pick && !queue.latest.settings.length))) {
    queues.delete(id);
  }
  notify(id);
}

async function drain(id: string, queue: Queue) {
  queue.running = true;
  while (true) {
    // An acknowledgement and its summary can arrive in either order. Route
    // the next request using the last success, even before its summary lands.
    const { pick, settings } = queue.latest;
    if (pick && !same(queue.confirmed ?? queue.observed, pick)) {
      const before = queue.observed;
      const ok = await apply(id, queue, pick);
      if (ok) {
        // A return to C after D cannot be confirmed by the original C summary.
        const seen = before !== queue.observed && same(queue.observed, pick);
        queue.confirmed = seen ? null : pick;
      }
      const latest = queue.latest;
      if (latest.pick && same(latest.pick, pick)) {
        queue.latest = { pick: queue.confirmed, settings: ok ? latest.settings : [] };
        publish(id, queue);
      }
      continue;
    }
    // A return to the already active model needs no model request.
    if (pick !== queue.confirmed) queue.latest = { pick: queue.confirmed, settings };
    const setting = settings.find((entry) => !entry.accepted);
    if (!setting) break;
    const ok = await (setting.kind === "fast"
      ? setThreadFast(id, setting.value)
      : setThreadReasoningEffort(id, setting.value));
    // A later pick or edit may have replaced this exact request while it ran.
    const latest = queue.latest;
    if (latest.settings.includes(setting)) {
      queue.latest = {
        pick: latest.pick,
        settings: ok
          ? latest.settings.map((entry) =>
              entry === setting ? { ...entry, accepted: true } : entry,
            )
          : latest.settings.filter((entry) => entry !== setting),
      };
      publish(id, queue);
    }
  }
  queue.running = false;
  publish(id, queue);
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

  const effort = summary.reasoning_effort ?? null;
  const fast = summary.fast ?? false;
  useLayoutEffect(() => {
    const queue = queues.get(id);
    if (!queue) return;
    const observed = { key, model };
    queue.reported = { effort, fast };
    if (!same(queue.observed, observed)) {
      queue.observed = observed;
      if (queue.confirmed && same(queue.confirmed, observed)) {
        if (queue.latest.pick === queue.confirmed) queue.latest = { ...queue.latest, pick: null };
        queue.confirmed = null;
      } else if (!queue.latest.pick) {
        // Another client moved the thread while a setting was in flight.
        queue.latest = { pick: null, settings: [] };
      }
    }
    publish(id, queue);
  }, [id, key, model, effort, fast]);

  const enqueue = (next: Queue["latest"]) => {
    const queue = queues.get(id) ?? {
      observed: { key, model },
      reported: { effort, fast },
      confirmed: null,
      running: false,
      latest: next,
    };
    queue.latest = next;
    queues.set(id, queue);
    notify(id);
    if (!queue.running) void drain(id, queue);
  };

  const pickModel = (target: ModelPick) => {
    if (same(queues.get(id)?.latest.pick ?? { key, model }, target)) return;
    enqueue({ pick: target, settings: [] });
  };

  const pickSetting = (setting: Setting) => {
    const current = queues.get(id)?.latest;
    const settings = current?.settings.filter((entry) => entry.kind !== setting.kind) ?? [];
    enqueue({ pick: current?.pick ?? null, settings: [...settings, setting] });
  };

  return {
    choice: latest?.pick ?? { key, model, harness: summary.harness },
    effort: latest?.settings.find((entry) => entry.kind === "effort")?.value,
    fast: latest?.settings.find((entry) => entry.kind === "fast")?.value ?? fast,
    pickModel,
    pickEffort: (value: string) => pickSetting({ kind: "effort", value }),
    pickFast: (value: boolean) => pickSetting({ kind: "fast", value }),
  };
}
