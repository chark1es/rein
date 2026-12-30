/**
 * What rein says about a `rein.json` action's run (ADR-147): one toast for an
 * automatic run that failed or was skipped, and "Show output", which puts the
 * run's terminal on screen from wherever the person is.
 *
 * Loaded on demand in the thread extras chunk, not at startup: the store
 * records every run's frame and calls in here only when there is something
 * to say.
 */

import type { ProjectActionRun } from "@/gen";
import { machineName } from "@/hooks/use-inbox-input";
import type { ReinClient } from "@/lib/client/client";
import { i18n } from "@/lib/i18n";
import {
  clientFor,
  clientMachineKey,
  closeNewThread,
  collapsePreview,
  frontMachine,
  getState,
  openThread,
  setUi,
  sliceFor,
} from "@/lib/store/appStore";
import { type MachineKey, scopedThreadId } from "@/lib/store/machines";
import { ownedKey, pageOwner } from "@/lib/store/pageOwner";
import { dismissToast, pushToast, type ToastId } from "@/lib/toast";
import { showTerminal } from "../terminal/attachQueue";
import { openReview } from "./store";

/**
 * Puts `threadId`'s terminal panel on screen to take a queued terminal: the
 * thread's own view, or the IDE showing that thread.
 *
 * - What fills the main area in their place gives way: a new-thread draft
 *   (its text stays saved), a right panel maximised over the conversation
 *   (back beside it), or a full-width preview (back in the panel).
 * - From anywhere else (Settings, which keeps the last selected thread but
 *   shows no panel, or another thread), the thread opens.
 */
function revealThreadPanel(threadId: string): void {
  const { ui } = getState();
  if (ui.newThreadOpen) closeNewThread();
  if (ui.panelMaximized) setUi({ panelMaximized: false });
  if (ui.previewExpanded) collapsePreview();
  const { route, selectedThreadId } = getState().ui;
  const shown =
    route.kind === "thread"
      ? route.threadId === threadId
      : route.kind === "ide" && selectedThreadId === threadId;
  if (!shown) openThread(threadId);
}

/**
 * The computer a run is on: how it is reached, and which one that was. Hosts, folders
 * and threads can be named alike on two.
 */
type Place = { machine: MachineKey; owner: string };
const placeOf = (machine: MachineKey): Place => ({ machine, owner: pageOwner(machine) });

/** Whether that computer is still there. Says so when it is not, for a press on a notice. */
function isThere({ machine, owner }: Place): boolean {
  if (clientFor(machine) !== null && pageOwner(machine) === owner) return true;
  pushToast({ variant: "error", title: i18n.t("shell:errors.notConnected.message") });
  return false;
}

/**
 * Shows a run's terminal in its thread's terminal panel, revealing the panel
 * first; the panel opens and takes the terminal when it mounts. A run on a computer
 * that is not in front brings that one there.
 */
export function showRunOutput(run: ProjectActionRun, on?: Place): void {
  if (!run.terminal_id || !run.thread_id) return;
  const isFront = !on || on.machine === frontMachine();
  if (on && !isThere(on)) return;
  revealThreadPanel(isFront ? run.thread_id : scopedThreadId(on.machine, run.thread_id));
  if (on && on.machine !== frontMachine()) return;
  showTerminal({ threadId: run.thread_id, terminalId: run.terminal_id, label: run.action });
}

/** Words for why an automatic run failed, for its toast. */
export function failureTitle(run: ProjectActionRun): string {
  const name = run.action;
  if (run.skipped === "untrusted") {
    return run.trigger === "settle"
      ? i18n.t("thread:projectActions.toast.settleSkipped", { name })
      : i18n.t("thread:projectActions.toast.setupSkipped", { name });
  }
  if (run.skipped === "timed_out") return i18n.t("thread:projectActions.toast.timedOut", { name });
  if (run.skipped === "spawn_failed")
    return i18n.t("thread:projectActions.toast.notStarted", { name });
  return i18n.t("thread:projectActions.toast.failed", {
    name,
    status: run.exit?.status ?? -1,
  });
}

/** Opens the review of a run's file on its own computer, in front or not. */
function review(run: ProjectActionRun, on: Place): void {
  if (!isThere(on)) return;
  const file = { host: run.host, path: run.cwd };
  if (on.machine === frontMachine()) {
    openReview(file, run.thread_id ?? null);
    return;
  }
  const client = clientFor(on.machine);
  const name = machineName(on.machine, getState().machines[on.machine]?.name || undefined);
  if (client) openReview({ ...file, client, computer: name });
}

/** How long skips of one file's commands keep adding to one toast. */
const SKIP_GROUP_MS = 60_000;

type SkipGroup = {
  runs: Set<string>;
  threads: Set<string>;
  toast: ToastId | null;
  at: number;
};

/**
 * Untrusted skips lately said, per computer, project and file content: the
 * auto-settle sweep can settle many threads of one unapproved project at
 * once, and that is one thing to say, not one per thread and action.
 */
const skipGroups = new Map<string, SkipGroup>();

function noticeSkip(run: ProjectActionRun, on: Place): void {
  const key = ownedKey(on.owner, run.host, run.project_path ?? run.cwd, run.config_hash);
  const now = Date.now();
  let group = skipGroups.get(key);
  if (!group || now - group.at > SKIP_GROUP_MS) {
    group = { runs: new Set(), threads: new Set(), toast: null, at: now };
    skipGroups.set(key, group);
  }
  group.at = now;
  group.runs.add(run.run_id);
  if (run.thread_id) group.threads.add(run.thread_id);
  const many = group.runs.size > 1;
  const onlyThread = group.threads.size === 1 ? [...group.threads][0] : undefined;
  const threadTitle = onlyThread ? sliceFor(on.machine)?.threads[onlyThread]?.title : undefined;
  const description =
    group.threads.size > 1
      ? i18n.t("thread:projectActions.toast.inThreads", { count: group.threads.size })
      : threadTitle;
  // The words change as the group grows, so the old toast gives way.
  if (group.toast !== null) dismissToast(group.toast);
  group.toast = pushToast({
    variant: "error",
    title: many
      ? i18n.t("thread:projectActions.toast.skippedMany", { count: group.runs.size })
      : failureTitle(run),
    ...(description ? { description } : {}),
    action: {
      label: i18n.t("thread:projectActions.review"),
      onClick: () => review(run, on),
    },
  });
}

/**
 * One toast for an automatic run that just failed or was skipped, with the
 * way to its output or to the review; skips of one unapproved file share
 * one. The store decides when a run needs one, and says whose it is.
 */
export function noticeProjectActionRun(run: ProjectActionRun, client?: ReinClient): void {
  const machine = client ? clientMachineKey(client) : frontMachine();
  // A connection that is no longer anybody's.
  if (machine === null) return;
  const on = placeOf(machine);
  if (run.skipped === "untrusted") {
    noticeSkip(run, on);
    return;
  }
  const thread = run.thread_id ? sliceFor(machine)?.threads[run.thread_id] : undefined;
  const description = thread?.title;
  pushToast({
    variant: "error",
    title: failureTitle(run),
    ...(description ? { description } : {}),
    ...(run.terminal_id
      ? {
          action: {
            label: i18n.t("thread:projectActions.showOutput"),
            onClick: () => showRunOutput(run, on),
          },
        }
      : {}),
  });
}

export function resetNoticesForTests(): void {
  skipGroups.clear();
}
