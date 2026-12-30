import { useEffect, useSyncExternalStore } from "react";

import type {
  ClientRequest,
  GitCommitResult,
  GitPushResult,
  GitTarget,
  GitThreadStatus,
  ResponseBody,
  SkippedWorktree,
  ThreadSummary,
} from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { setBounded } from "@/lib/boundedMap";
import { i18n } from "@/lib/i18n";
import { clientFor, getClient } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { dropWithOwner, isRetired, threadKey } from "@/lib/store/pageOwner";
import type { ChainPhase } from "./chain";
import type { ForgeContext, GitChainAction } from "./logic";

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
export const ACTION_TIMEOUT_MS = 32 * 60_000;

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
 * Allow a 30-minute hook, the remote lookup and the forge request (ADR-311).
 */
export const OPEN_PR_TIMEOUT_MS = 36 * 60_000;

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
   *
   * With `asItIs`, the identity of what a checkout that was cut short left, that
   * is used as it is instead, and nothing more is run in it.
   */
  async restoreWorktree(
    threadId: string,
    commit: string | null,
    asItIs: string | null = null,
  ): Promise<GitThreadStatus> {
    const response = await this.call(
      {
        type: "restore_worktree",
        thread_id: threadId,
        ...(commit ? { commit } : {}),
        ...(asItIs ? { use_as_it_is: asItIs } : {}),
      },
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

  /**
   * Removes the checkout at `path` with everything in it, while it is still the one
   * shown as `identity`. Answers why it stayed, or null when it is gone.
   */
  async removeWorktreeAnyway(path: string, identity: string): Promise<SkippedWorktree | null> {
    const response = await this.call(
      {
        type: "clear_worktrees",
        paths: [path],
        force: true,
        bulk: false,
        seen: { [path]: identity },
      },
      "worktrees_cleared",
      { timeoutMs: COMMIT_TIMEOUT_MS },
    );
    return response.skipped[0] ?? null;
  }

  async commit(
    threadId: string,
    message: string,
    includeUnstaged: boolean,
    paths: string[] | null = null,
    expect: GitTarget | null = null,
    whole: string[] = [],
  ): Promise<GitCommitResult> {
    const response = await this.call(
      {
        type: "git_commit",
        thread_id: threadId,
        message,
        include_unstaged: includeUnstaged,
        paths,
        ...(paths && !includeUnstaged ? { whole } : {}),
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
    expect: GitTarget | null = null,
    whole: string[] = [],
  ): Promise<string> {
    return (await this.writeCommitMessage(threadId, includeUnstaged, paths, false, expect, whole))
      .message;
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
    expect: GitTarget | null = null,
    whole: string[] = [],
  ): Promise<CommitText> {
    const response = await this.call(
      {
        type: "generate_git_commit_message",
        thread_id: threadId,
        include_unstaged: includeUnstaged,
        paths,
        ...(paths && !includeUnstaged ? { whole } : {}),
        fallback,
        ...(expect ? { expect } : {}),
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
    expect: GitTarget | null = null,
  ): Promise<PullRequestText> {
    const response = await this.call(
      {
        type: "generate_pull_request_text",
        thread_id: threadId,
        base,
        fallback,
        ...(expect ? { expect } : {}),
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
  /**
   * Where they were taken out. The same path on another branch is another
   * change, which nobody unchecked.
   */
  excludedOn: { workspace: string; branch: string } | null;
};

const NO_DRAFT: CommitDraft = {
  message: "",
  includeUnstaged: null,
  excluded: [],
  excludedOn: null,
};
const drafts = new Map<string, CommitDraft>();
/** The message being written for each thread, while nothing newer took its place. */
const writing = new Map<string, symbol>();
// They go with their computer, and what comes for them later is not kept.
dropWithOwner(drafts);
dropWithOwner(writing);
const draftListeners = new Set<() => void>();

function subscribeDrafts(listener: () => void): () => void {
  draftListeners.add(listener);
  return () => draftListeners.delete(listener);
}

function draftsChanged(): void {
  for (const listener of draftListeners) listener();
}

/**
 * Changes the draft of one thread, by its {@link gitThreadKey}. A new message is what
 * counts, not one still being written.
 */
export function editCommitDraft(thread: string, patch: Partial<CommitDraft>): void {
  if (isRetired(thread)) return;
  if (patch.message !== undefined) writing.delete(thread);
  drafts.set(thread, { ...(drafts.get(thread) ?? NO_DRAFT), ...patch });
  draftsChanged();
}

/** The paths left out of a commit in `workspace` on `branch`; none that were for another one. */
export function excludedFor(
  { excluded, excludedOn: on }: CommitDraft,
  workspace: string,
  branch: string | null,
): readonly string[] {
  // No branch checked out is no other branch: a rebase comes back to its own.
  const here = on === null || (on.workspace === workspace && [null, on.branch].includes(branch));
  return here ? excluded : NO_DRAFT.excluded;
}

/**
 * Forgets the exclusions once a status read just now names another branch than
 * theirs, and says which they were: those files are ticked again. Never call it
 * with a status that may be old.
 */
export function dropStrayExclusions(
  thread: string,
  workspace: string,
  branch: string | null,
): readonly string[] {
  const draft = drafts.get(thread);
  if (!draft || excludedFor(draft, workspace, branch) === draft.excluded) return [];
  editCommitDraft(thread, { excluded: [], excludedOn: null });
  return draft.excluded;
}

/** rein made `to` from `from` for the same changes, so what was left out of them stays out. */
export function carryExclusions(thread: string, from: string, to: string): void {
  const on = drafts.get(thread)?.excludedOn;
  if (on?.branch === from) editCommitDraft(thread, { excludedOn: { ...on, branch: to } });
}

/** A thread's draft as it is when a commit is sent. */
export type SentCommitDraft = { draft: CommitDraft | undefined; writing: symbol | undefined };

export function sentCommitDraft(thread: string): SentCommitDraft {
  return { draft: drafts.get(thread), writing: writing.get(thread) };
}

/**
 * Forgets what a commit took. Without `sent`, all of it; with it, only what was
 * not changed since the press: a message typed while git worked is the next
 * one's, though the files left out were still this one's.
 */
export function clearCommitDraft(thread: string, sent?: SentCommitDraft): void {
  if (!sent || writing.get(thread) === sent.writing) writing.delete(thread);
  const now = drafts.get(thread);
  if (!now) return;
  const was = sent ? (sent.draft ?? NO_DRAFT) : now;
  const next: CommitDraft = {
    message: now.message === was.message ? NO_DRAFT.message : now.message,
    includeUnstaged: now.includeUnstaged === was.includeUnstaged ? null : now.includeUnstaged,
    ...(now.excluded === was.excluded
      ? { excluded: NO_DRAFT.excluded, excludedOn: null }
      : { excluded: now.excluded, excludedOn: now.excludedOn }),
  };
  if (next.message === "" && next.includeUnstaged === null && next.excluded.length === 0) {
    drafts.delete(thread);
  } else drafts.set(thread, next);
  draftsChanged();
}

/**
 * Starts writing a thread's message for the person. The answer can take a
 * while and outlive the panel, so what it returns puts the message in the
 * draft only while nobody typed, committed or asked for another one since.
 */
export function startCommitMessage(thread: string): (message: string) => void {
  const mine = Symbol(thread);
  if (!isRetired(thread)) writing.set(thread, mine);
  return (message) => {
    if (writing.get(thread) === mine) editCommitDraft(thread, { message });
  };
}

/** Calls off a message still being written: a commit took the draft as it is. */
export function dropCommitMessage(thread: string): void {
  writing.delete(thread);
}

/** One thread's draft, kept current. */
export function useCommitDraft(thread: string): CommitDraft {
  const read = () => drafts.get(thread) ?? NO_DRAFT;
  return useSyncExternalStore(subscribeDrafts, read, read);
}

/**
 * Requests to one computer, the one that was in front when a thread was shown
 * (`null` while none is). A chain of requests goes on there, whichever
 * computer comes to the front between two of them.
 */
export function requestTo(machine: MachineKey | null): GitActionsRequest {
  return async (request, options) => {
    const client = machine === null ? getClient() : clientFor(machine);
    if (!client) throw new Error(i18n.t("shell:errors.notConnected.message"));
    return client.request(request, options);
  };
}

/** The live client of the computer `machine`. */
export function gitActionsApi(machine: MachineKey | null): GitActionsApi {
  return new GitActionsApi(requestTo(machine));
}

/** A thread on its computer, for what is kept about its git actions and the next commit. */
export function gitThreadKey(summary: Pick<ThreadSummary, "host" | "thread_id">): string {
  return threadKey(summary.thread_id, summary.host);
}

/** What a thread's git action is doing: a chain's step, or one of its own. */
export type GitStep = ChainPhase | "pulling" | "creating_branch";

/**
 * The git action each thread has running (`null` before its first step). It
 * outlives the button and the panel: opening another thread does not stop it,
 * and coming back neither forgets it nor allows a second one beside it.
 */
const running = new Map<string, GitStep | null>();
const runningListeners = new Set<() => void>();

function runningChanged(): void {
  for (const listener of [...runningListeners]) listener();
}

/** Claims a thread for one git action; false while it has another. */
export function startGitAction(thread: string, step: GitStep | null = null): boolean {
  if (running.has(thread)) return false;
  running.set(thread, step);
  runningChanged();
  return true;
}

export function setGitStep(thread: string, step: GitStep): void {
  if (!running.has(thread)) return;
  running.set(thread, step);
  runningChanged();
}

export function endGitAction(thread: string): void {
  if (running.delete(thread)) runningChanged();
}

/** The step a thread's git action is at; `undefined` while none runs. */
export function useGitStep(thread: string): GitStep | null | undefined {
  const read = () => running.get(thread);
  return useSyncExternalStore(
    (listener) => {
      runningListeners.add(listener);
      return () => runningListeners.delete(listener);
    },
    read,
    read,
  );
}

/**
 * Pushes that landed while the status after them could not be read, counted for
 * each thread. Whoever shows a status holds the count its last read began at
 * against this one: until a later read is in, what it shows is from before the
 * push, and is said to be.
 */
const unreadPushes = new Map<string, number>();
const unreadListeners = new Set<() => void>();

export function noteUnreadPush(thread: string): void {
  setBounded(unreadPushes, thread, unreadPush(thread) + 1, 200);
  for (const listener of [...unreadListeners]) listener();
}

/** How many there were; 0 for none. */
export function unreadPush(thread: string): number {
  return unreadPushes.get(thread) ?? 0;
}

export function useUnreadPush(thread: string): number {
  const read = () => unreadPush(thread);
  return useSyncExternalStore(
    (listener) => {
      unreadListeners.add(listener);
      return () => unreadListeners.delete(listener);
    },
    read,
    read,
  );
}

/** How long after each failed read the status is asked for again. */
export const READ_AGAIN_MS = [2_000, 6_000, 20_000] as const;

/**
 * Asks for a status until one is read, a few times; focus, the menu and the
 * refresh button ask after that. Returns how to stop.
 */
export function readAgain(read: () => Promise<boolean>): () => void {
  let stopped = false;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const attempt = async (at: number) => {
    const done = await read();
    const wait = READ_AGAIN_MS[at];
    if (done || stopped || wait === undefined) return;
    timer = setTimeout(() => void attempt(at + 1), wait);
  };
  void attempt(0);
  return () => {
    stopped = true;
    if (timer) clearTimeout(timer);
  };
}

/** What a chain needs from the person to go on, with what it was decided from. */
export type GitQuestion =
  /** The daemon refused: the workspace is not as the person saw it. */
  | { kind: "look"; from?: GitThreadStatus }
  | {
      kind: "message";
      action: GitChainAction;
      status: GitThreadStatus;
      forge: ForgeContext;
      error?: string;
      /** It stopped because the person left files out, and it takes them all. */
      leftOut?: true;
    }
  | { kind: "details"; status: GitThreadStatus; forge: ForgeContext };

const questions = new Map<string, GitQuestion>();
dropWithOwner(questions);
const askers = new Map<string, () => void>();

/**
 * Asks on the thread the chain ran for: now when its button is on screen
 * (true), else when the thread is opened again. Never on another thread.
 */
export function askGitQuestion(thread: string, question: GitQuestion): boolean {
  if (isRetired(thread)) return false;
  questions.set(thread, question);
  const ask = askers.get(thread);
  ask?.();
  return ask !== undefined;
}

/** Hands `onQuestion` what waits for `thread`, and what is asked while it is shown. */
export function useGitQuestions(thread: string, onQuestion: (question: GitQuestion) => void): void {
  const latest = useLatest(onQuestion);
  useEffect(() => {
    const ask = () => {
      const question = questions.get(thread);
      if (!question) return;
      questions.delete(thread);
      latest.current(question);
    };
    askers.set(thread, ask);
    ask();
    return () => {
      if (askers.get(thread) === ask) askers.delete(thread);
    };
  }, [thread]);
}
