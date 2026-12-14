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
import { i18n } from "@/lib/i18n";
import { closeNewThread, collapsePreview, getState, openThread, setUi } from "@/lib/store/appStore";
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
 * Shows a run's terminal in its thread's terminal panel, revealing the panel
 * first; the panel opens and takes the terminal when it mounts.
 */
export function showRunOutput(run: ProjectActionRun): void {
  if (!run.terminal_id || !run.thread_id) return;
  revealThreadPanel(run.thread_id);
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

function noticeSkip(run: ProjectActionRun): void {
  const key = [run.host, run.project_path ?? run.cwd, run.config_hash ?? ""].join("\u0000");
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
  const threadTitle = onlyThread ? getState().threads[onlyThread]?.title : undefined;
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
      onClick: () => openReview({ host: run.host, path: run.cwd }, run.thread_id ?? null),
    },
  });
}

/**
 * One toast for an automatic run that just failed or was skipped, with the
 * way to its output or to the review; skips of one unapproved file share
 * one. The store decides when a run needs one.
 */
export function noticeProjectActionRun(run: ProjectActionRun): void {
  if (run.skipped === "untrusted") {
    noticeSkip(run);
    return;
  }
  const thread = run.thread_id ? getState().threads[run.thread_id] : undefined;
  const description = thread?.title;
  pushToast({
    variant: "error",
    title: failureTitle(run),
    ...(description ? { description } : {}),
    ...(run.terminal_id
      ? {
          action: {
            label: i18n.t("thread:projectActions.showOutput"),
            onClick: () => showRunOutput(run),
          },
        }
      : {}),
  });
}

export function resetNoticesForTests(): void {
  skipGroups.clear();
}
