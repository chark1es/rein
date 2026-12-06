/**
 * The machine-wide Labs switch "Open fork pull requests in the main project".
 *
 * The daemon owns and enforces it: while it is off, a git status names no
 * fork candidates (so the git button never asks the forge about a fork and
 * opens every pull request where the branch is pushed, as before), and the
 * daemon refuses an open pinned to any other repository. This store mirrors
 * the daemon's answer for Settings → Labs.
 */

import { useSyncExternalStore } from "react";

import type { ProtoError } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient, pushToast } from "@/lib/store/appStore";

export type GitLabsState = {
  /** Whether fork pull requests open in the main project; `null` until loaded. */
  forkPrs: boolean | null;
  loading: boolean;
  saving: boolean;
  /** The last failure, worded again in the active language where shown. */
  error: ProtoError | null;
};

const initialState: GitLabsState = { forkPrs: null, loading: false, saving: false, error: null };

let state: GitLabsState = initialState;
const listeners = new Set<() => void>();

function update(patch: Partial<GitLabsState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

function getGitLabsState(): GitLabsState {
  return state;
}

function subscribeGitLabs(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Re-renders the caller when the switch changes. */
export function useGitLabs(): GitLabsState {
  return useSyncExternalStore(subscribeGitLabs, getGitLabsState, getGitLabsState);
}

/** Clears the store between tests. */
export function resetGitLabsForTests(): void {
  state = initialState;
  listeners.clear();
}

/** Reads the machine-wide switch once per mount. */
export async function loadGitLabs(): Promise<void> {
  if (state.loading) return;
  update({ loading: true });
  try {
    const response = await getClient().request({ type: "get_git_settings" });
    if (response.type === "git_settings") {
      update({ loading: false, forkPrs: response.settings.fork_prs, error: null });
    } else {
      update({ loading: false });
    }
  } catch (error) {
    update({ loading: false, error: toProtoError(error) });
  }
}

/** Turns fork pull requests in the main project on or off for this machine. */
export async function setForkPrsEnabled(enabled: boolean): Promise<boolean> {
  update({ saving: true, error: null });
  try {
    const response = await getClient().request({ type: "set_git_fork_prs_enabled", enabled });
    if (response.type === "git_settings") {
      update({ saving: false, forkPrs: response.settings.fork_prs });
      return response.settings.fork_prs === enabled;
    }
    update({ saving: false });
    return false;
  } catch (error) {
    const proto = toProtoError(error);
    update({ saving: false, error: proto });
    pushToast({
      variant: "error",
      title: i18n.t("settings:labs.forkPrsFailed"),
      description: errorWords(proto).message,
    });
    return false;
  }
}
