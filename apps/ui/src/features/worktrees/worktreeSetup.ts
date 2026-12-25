import { useSyncExternalStore } from "react";

import { type GitActionsApi, gitActionsApi } from "@/features/git-actions/store";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { getState } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";
import { noteWorktreeStatus } from "./missingWorktree";

/**
 * Running the setup a fork's checkout was made without (ADR-266): the thread
 * whose person is being asked, and the threads it runs for now.
 */
let asking: string | null = null;
const running = new Set<string>();
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Asks before somebody else's code runs; null closes the question. */
export function askToRunSetup(threadId: string | null): void {
  asking = threadId;
  changed();
}

export function useSetupAsked(threadId: string): boolean {
  return useSyncExternalStore(
    subscribe,
    () => asking === threadId,
    () => false,
  );
}

export function useSetupRunning(threadId: string): boolean {
  return useSyncExternalStore(
    subscribe,
    () => running.has(threadId),
    () => false,
  );
}

/**
 * Runs it, on the computer in front when the person agreed. The project's own
 * setup goes on in its terminals afterwards.
 */
export async function runSetup(
  threadId: string,
  git: Pick<GitActionsApi, "setUpWorktree"> = gitActionsApi(getState().focus),
): Promise<void> {
  if (running.has(threadId)) return;
  running.add(threadId);
  changed();
  try {
    noteWorktreeStatus(threadId, await git.setUpWorktree(threadId));
    pushToast({ variant: "success", title: i18n.t("thread:worktreeSetup.done") });
  } catch (cause) {
    const { message, hint } = toProtoError(cause);
    pushToast({
      variant: "error",
      title: i18n.t("thread:worktreeSetup.failed"),
      description: joinSentences([message, hint]),
    });
  } finally {
    running.delete(threadId);
    changed();
  }
}
