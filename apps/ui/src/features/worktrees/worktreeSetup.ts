import { useSyncExternalStore } from "react";

import type { GitActionsApi } from "@/features/git-actions/store";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { getState } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { threadKey } from "@/lib/store/pageOwner";
import { pushToast } from "@/lib/toast";
import { noteWorktreeStatus } from "./missingWorktree";

/** The thread the person is asked about, on the computer it was in front of. */
export type SetupAsked = { threadId: string; machine: MachineKey | null };

/**
 * Running the setup a fork's checkout was made without (ADR-266): the thread
 * whose person is being asked, and the threads it runs for now.
 */
let asking: SetupAsked | null = null;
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
  asking = threadId === null ? null : { threadId, machine: getState().focus };
  changed();
}

export function useSetupAsked(): SetupAsked | null {
  return useSyncExternalStore(
    subscribe,
    () => asking,
    () => null,
  );
}

export function useSetupRunning(threadId: string): boolean {
  return useSyncExternalStore(
    subscribe,
    () => running.has(threadKey(threadId)),
    () => false,
  );
}

/**
 * Runs it, on the computer in front when the person agreed. The project's own
 * setup goes on in its terminals afterwards.
 */
export async function runSetup(
  threadId: string,
  git: Pick<GitActionsApi, "setUpWorktree">,
): Promise<void> {
  const key = threadKey(threadId);
  if (running.has(key)) return;
  running.add(key);
  changed();
  try {
    noteWorktreeStatus(threadId, await git.setUpWorktree(threadId), key);
    pushToast({ variant: "success", title: i18n.t("threadShell:worktreeSetup.done") });
  } catch (cause) {
    const { message, hint } = toProtoError(cause);
    pushToast({
      variant: "error",
      title: i18n.t("threadShell:worktreeSetup.failed"),
      description: joinSentences([message, hint]),
    });
  } finally {
    running.delete(key);
    changed();
  }
}
