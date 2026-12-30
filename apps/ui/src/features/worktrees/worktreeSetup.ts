import { useSyncExternalStore } from "react";

import type { GitActionsApi } from "@/features/git-actions/store";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { getState } from "@/lib/store/appStore";
import { type MachineKey, splitThreadId, stableThreadId } from "@/lib/store/machines";
import { threadKey } from "@/lib/store/pageOwner";
import { pushToast } from "@/lib/toast";
import { noteWorktreeStatus } from "./missingWorktree";

/**
 * The thread the person is asked about: its computer, its own id there, and the key
 * (`threadKey`) that names both. A row in the list can be another computer's.
 */
export type SetupAsked = { threadId: string; machine: MachineKey | null; key: string };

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
  if (threadId === null) asking = null;
  else {
    const { machine, threadId: own } = splitThreadId(threadId);
    const { focus } = getState();
    const key = threadKey(stableThreadId(threadId, focus));
    asking = { threadId: own, machine: machine ?? focus, key };
  }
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
 * Runs it on the thread's own computer, which `git` asks. The project's own
 * setup goes on in its terminals afterwards.
 */
export async function runSetup(
  { threadId, machine, key }: SetupAsked,
  git: Pick<GitActionsApi, "setUpWorktree">,
): Promise<void> {
  if (running.has(key)) return;
  running.add(key);
  changed();
  try {
    // Another computer can have taken the place of that one while the question stood.
    if (threadKey(stableThreadId(threadId, machine)) !== key) {
      throw new Error(i18n.t("shell:capture.computerChanged"));
    }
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
