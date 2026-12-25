import { useSyncExternalStore } from "react";

import type {
  ClientRequest,
  GitCommitResult,
  GitPushResult,
  GitTarget,
  GitThreadStatus,
  ResponseBody,
} from "@/gen";
import { getClient } from "@/lib/store/appStore";

/**
 * Typed git-action requests for the thread surface.
 *
 * The daemon owns every git call; this client only names a thread and the
 * fields the panel shows. Keeping the wire details here means the panel never
 * branches on a response tag and a test can hand in a fake transport.
 */
export type GitActionsRequest = (
  request: ClientRequest,
  options?: { timeoutMs?: number },
) => Promise<ResponseBody>;

/** A generated pull request title and body. */
export type PullRequestText = {
  title: string;
  body: string;
  /** Written from the branch's commits because no model could write it. */
  fallback?: boolean;
};

/** A generated commit message. */
export type CommitText = {
  message: string;
  /** Written from the changed files because no model could write it. */
  fallback: boolean;
};

/** A commit message can take a model's whole timeout. */
const GENERATE_TIMEOUT_MS = 40_000;
/** The daemon gives a fetch a minute; the status read follows it. */
const FETCH_TIMEOUT_MS = 100_000;
/** A hook or a remote may take minutes; keep the socket open for it. */
export const ACTION_TIMEOUT_MS = 200_000;

/**
 * The daemon gives a whole commit request one 30-minute budget, shared by its
 * reads, `git add`'s filters, the commit's hooks and their lock retries
 * (ADR-208). After the commit lands it only reads the result (a few short
 * reads), so this waits the budget plus two minutes: a slow pre-commit hook
 * is reported as its real outcome, never as a client timeout before a commit
 * that lands later.
 */
export const COMMIT_BUDGET_MS = 30 * 60_000;
export const COMMIT_TIMEOUT_MS = COMMIT_BUDGET_MS + 2 * 60_000;

/**
 * Opening a pull request shares one 220 s budget on the daemon (lookup, push
 * and forge call); this leaves a 20 s transport margin around it.
 */
export const OPEN_PR_TIMEOUT_MS = 240_000;

export class GitActionsApi {
  constructor(private readonly request: GitActionsRequest) {}

  private async call<K extends ResponseBody["type"]>(
    request: ClientRequest,
    type: K,
    options?: { timeoutMs?: number },
  ): Promise<Extract<ResponseBody, { type: K }>> {
    const response = await this.request(request, options);
    if (response.type !== type) {
      // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
      throw new Error(`expected ${type}, got ${response.type}`);
    }
    return response as Extract<ResponseBody, { type: K }>;
  }

  async status(threadId: string): Promise<GitThreadStatus> {
    const status = await this.call({ type: "git_status", thread_id: threadId }, "git_status");
    return status.status;
  }

  /**
   * The status after fetching what it is counted against, when that is due.
   * Only for a daemon whose status says `can_pull`.
   */
  async fetch(threadId: string): Promise<GitThreadStatus> {
    const response = await this.call({ type: "git_fetch", thread_id: threadId }, "git_status", {
      timeoutMs: FETCH_TIMEOUT_MS,
    });
    return response.status;
  }

  /** Fast-forwards the branch; checking out its files can take a while. */
  async pull(threadId: string, expect: GitTarget): Promise<GitThreadStatus> {
    const response = await this.call(
      { type: "git_pull", thread_id: threadId, expect },
      "git_status",
      { timeoutMs: COMMIT_TIMEOUT_MS },
    );
    return response.status;
  }

  /** Switches the workspace to a new branch at `HEAD`; its files stay as they are. */
  async createBranch(threadId: string, name: string, expect: GitTarget): Promise<GitThreadStatus> {
    const response = await this.call(
      { type: "git_create_branch", thread_id: threadId, name, expect },
      "git_status",
      { timeoutMs: COMMIT_TIMEOUT_MS },
    );
    return response.status;
  }

  /**
   * Checks a removed worktree out again; `commit` makes its deleted branch
   * again there. Only for a daemon whose status names a `missing_worktree`.
   */
  async restoreWorktree(threadId: string, commit: string | null): Promise<GitThreadStatus> {
    const response = await this.call(
      { type: "restore_worktree", thread_id: threadId, ...(commit ? { commit } : {}) },
      "git_status",
      { timeoutMs: COMMIT_TIMEOUT_MS },
    );
    return response.status;
  }

  /**
   * Runs the setup a fork's checkout was made without. Only for a daemon whose
   * status says `setup_held`.
   */
  async setUpWorktree(threadId: string): Promise<GitThreadStatus> {
    const response = await this.call(
      { type: "set_up_worktree", thread_id: threadId },
      "git_status",
      { timeoutMs: COMMIT_TIMEOUT_MS },
    );
    return response.status;
  }

  async commit(
    threadId: string,
    message: string,
    includeUnstaged: boolean,
    paths: string[] | null = null,
    expect: GitTarget | null = null,
  ): Promise<GitCommitResult> {
    const response = await this.call(
      {
        type: "git_commit",
        thread_id: threadId,
        message,
        include_unstaged: includeUnstaged,
        paths,
        ...(expect ? { expect } : {}),
      },
      "git_committed",
      { timeoutMs: COMMIT_TIMEOUT_MS },
    );
    return response.result;
  }

  async push(
    threadId: string,
    setUpstream: boolean,
    expect: GitTarget | null = null,
  ): Promise<GitPushResult> {
    const response = await this.call(
      {
        type: "git_push",
        thread_id: threadId,
        set_upstream: setUpstream,
        ...(expect ? { expect } : {}),
      },
      "git_pushed",
      { timeoutMs: ACTION_TIMEOUT_MS },
    );
    return response.result;
  }

  async generateCommitMessage(
    threadId: string,
    includeUnstaged: boolean,
    paths: string[] | null = null,
  ): Promise<string> {
    return (await this.writeCommitMessage(threadId, includeUnstaged, paths, false)).message;
  }

  /**
   * A commit message; with `fallback`, a plain one from the changed files
   * when no model can write it (the one-click chain asks for this).
   */
  async writeCommitMessage(
    threadId: string,
    includeUnstaged: boolean,
    paths: string[] | null,
    fallback: boolean,
  ): Promise<CommitText> {
    const response = await this.call(
      {
        type: "generate_git_commit_message",
        thread_id: threadId,
        include_unstaged: includeUnstaged,
        paths,
        fallback,
      },
      "generated_commit_message",
      { timeoutMs: GENERATE_TIMEOUT_MS },
    );
    return { message: response.message, fallback: response.fallback === true };
  }

  async generatePullRequest(
    threadId: string,
    base: string | null,
    fallback = false,
    baseRemote: string | null = null,
  ): Promise<PullRequestText> {
    const response = await this.call(
      {
        type: "generate_pull_request_text",
        thread_id: threadId,
        base,
        fallback,
        ...(baseRemote ? { base_remote: baseRemote } : {}),
      },
      "generated_pull_request_text",
      { timeoutMs: GENERATE_TIMEOUT_MS },
    );
    return { title: response.title, body: response.body, fallback: response.fallback === true };
  }
}

/**
 * What a person wrote and chose in one thread's panel, kept until a commit
 * takes it: closing the panel, another thread or a hook that rejects the
 * commit never loses it. In memory only, like review comments.
 */
export type CommitDraft = {
  message: string;
  /** `null` until the person decides. */
  includeUnstaged: boolean | null;
  /** Paths taken out of the commit; a file that appears later is in it. */
  excluded: readonly string[];
};

const NO_DRAFT: CommitDraft = { message: "", includeUnstaged: null, excluded: [] };
const drafts = new Map<string, CommitDraft>();
/** The message being written for each thread, while nothing newer took its place. */
const writing = new Map<string, symbol>();
const draftListeners = new Set<() => void>();

function subscribeDrafts(listener: () => void): () => void {
  draftListeners.add(listener);
  return () => draftListeners.delete(listener);
}

function draftsChanged(): void {
  for (const listener of draftListeners) listener();
}

/** Changes one thread's draft. A new message is what counts, not one still being written. */
export function editCommitDraft(threadId: string, patch: Partial<CommitDraft>): void {
  if (patch.message !== undefined) writing.delete(threadId);
  drafts.set(threadId, { ...(drafts.get(threadId) ?? NO_DRAFT), ...patch });
  draftsChanged();
}

/** Forgets a thread's draft once a commit took it. */
export function clearCommitDraft(threadId: string): void {
  writing.delete(threadId);
  if (drafts.delete(threadId)) draftsChanged();
}

/**
 * Starts writing a thread's message for the person. The answer can take a
 * while and outlive the panel, so what it returns puts the message in the
 * draft only while nobody typed, committed or asked for another one since.
 */
export function startCommitMessage(threadId: string): (message: string) => void {
  const mine = Symbol(threadId);
  writing.set(threadId, mine);
  return (message) => {
    if (writing.get(threadId) === mine) editCommitDraft(threadId, { message });
  };
}

/** Calls off a message still being written: a commit took the draft as it is. */
export function dropCommitMessage(threadId: string): void {
  writing.delete(threadId);
}

/** One thread's draft, kept current. */
export function useCommitDraft(threadId: string): CommitDraft {
  const read = () => drafts.get(threadId) ?? NO_DRAFT;
  return useSyncExternalStore(subscribeDrafts, read, read);
}

/** The live client. */
export function gitActionsApi(): GitActionsApi {
  return new GitActionsApi((request, options) => getClient().request(request, options));
}
