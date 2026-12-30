/**
 * Optional fields of a request that an older daemon ignores although the request
 * depends on them, with what in the hello says that they are read. `ReinClient.request`
 * asks both tables right before it writes: what a caller saw of the hello can be of the
 * daemon before a reconnect. `guards.test.ts` has every other optional field, and why
 * it is none of these.
 */
import type { ClientRequest, ResponseBody } from "@/gen";

export type Hello = Extract<ResponseBody, { type: "hello" }>;
/** What is known of a hello; nothing before the first. */
export type Offers = Partial<Omit<Hello, "type">>;

type Offered = (hello: Offers) => boolean;
type Kind =
  | "guardedRevertUnsupported"
  | "guardedDeleteUnsupported"
  | "stagedSelectionUnsupported"
  | "guardUnsupported";
export type Guard = {
  /** Where the field is in the request, with dots into what it holds. */
  readonly field: string;
  readonly offered: Offered;
  /** What the refusal says. */
  readonly kind: Kind;
  /**
   * The field was there before a hello said that it is read, and goes to every daemon.
   * One that never offered the check is asked as it always was. Only a request made
   * while it was offered is held back from a daemon that does not.
   */
  readonly isUnasked?: true;
};

const guard = (field: string, offered: Offered, kind: Kind = "guardUnsupported"): Guard => ({
  field,
  offered,
  kind,
});

const pinned = (field: string): Guard => ({
  ...guard(field, (hello) => hello.pinned_writes === true),
  isUnasked: true,
});

// The branch pin predates checking the selected files. Even an empty
// list means something here: no file may take new unstaged edits.
const stagedSelection = guard(
  "whole",
  (hello) => hello.staged_selections === true,
  "stagedSelectionUnsupported",
);

/** What the daemon has to compare or keep to: without that, the request is not written. */
export const GUARDS: { readonly [K in ClientRequest["type"]]?: readonly Guard[] } = {
  queue_message: [guard("expected_revision", (hello) => hello.queue_message_revisions === true)],
  update_schedule: [
    guard("expected_updated_at", (hello) => hello.schedule_revision === true),
    guard("task.webhook_filters", (hello) => hello.schedule_filters === true),
  ],
  create_schedule: [guard("task.webhook_filters", (hello) => hello.schedule_filters === true)],
  linear_create_issue: [guard("expected", (hello) => hello.issue_create_expectations === true)],
  jira_create_issue: [guard("expected", (hello) => hello.issue_create_expectations === true)],
  set_project_config_overrides: [
    guard("fields", (hello) => hello.project_override_fields === true),
    guard("expected_overrides", (hello) => hello.project_override_fields === true),
  ],
  ungroup_threads: [guard("thread_ids", (hello) => hello.ungroup_members === true)],
  set_hidden_usage_models: [guard("seen_rows", (hello) => hello.usage_model_merges === true)],
  generate_git_commit_message: [stagedSelection, pinned("expect")],
  generate_pull_request_text: [pinned("expect")],
  git_commit: [stagedSelection, pinned("expect")],
  git_push: [pinned("expect")],
  git_pull: [pinned("expect")],
  git_create_branch: [pinned("expect")],
  forge_open_pr: [pinned("expect")],
  forge_rerun_checks: [pinned("expected_head")],
  clear_worktrees: [pinned("seen")],
  // ADR-222: it would delete, or write over, whatever the path holds.
  fs_delete: [
    guard("revert", (hello) => hello.guarded_revert === true, "guardedRevertUnsupported"),
    guard("base_etag", (hello) => hello.guarded_delete === true, "guardedDeleteUnsupported"),
  ],
  fs_write: [guard("revert", (hello) => hello.guarded_revert === true, "guardedRevertUnsupported")],
};

/** The value at `field`; an empty list of filters is as good as none. */
function carries(body: ClientRequest, field: string): boolean {
  let value: unknown = body;
  for (const name of field.split(".")) {
    value = (value as Record<string, unknown> | null | undefined)?.[name];
  }
  if (field.endsWith("webhook_filters") && Array.isArray(value)) return value.length > 0;
  return value !== undefined && value !== null;
}

/**
 * The guard `body` relies on and the daemon that said `hello` does not know; null for
 * none. `madeWith` is the hello its caller knew.
 */
export function unknownGuard(body: ClientRequest, hello: Offers, madeWith: Offers): Guard | null {
  const isMissing = ({ field, offered, isUnasked }: Guard) =>
    carries(body, field) && !offered(hello) && (!isUnasked || offered(madeWith));
  return GUARDS[body.type]?.find(isMissing) ?? null;
}

/**
 * The ids by which a daemon knows a request it was sent before. A first copy may go to
 * one that does not read them, a second may not.
 */
export const REPEAT_IDS: { readonly [K in ClientRequest["type"]]?: Guard } = {
  create_thread: guard("start_id", (hello) => (hello.thread_lifecycle ?? 1) >= 5),
  send_message: guard("client_message_id", (hello) => hello.client_message_ids === true),
  start_side_chat: guard("start_id", (hello) => hello.side_chat_start_ids === true),
};

/** Whether the daemon that said `hello` knows a second copy of `body` by its id. */
export function knowsRepeat(body: ClientRequest, hello: Offers): boolean {
  const id = REPEAT_IDS[body.type];
  return id !== undefined && carries(body, id.field) && id.offered(hello);
}
