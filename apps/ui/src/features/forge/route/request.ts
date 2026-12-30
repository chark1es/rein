/**
 * Pull request reads and actions through one named computer.
 *
 * Each request goes to that computer's own client and its daemon uses its own
 * account, so no token crosses between computers and its own permission check
 * decides. A computer that cannot be reached is an error: a request never moves
 * to another computer by itself, because that would act as someone else.
 */
import type { ClientRequest, ResponseBody } from "@/gen";
import { i18n } from "@/lib/i18n";
import { clientFor, getClient, getState } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { ForgeApi } from "../store";
import { NotSentError, type WriteWords, writeOnce } from "../writeOnce";

/** How long a request waits for a reconnect that is already under way. */
const REACH_MS = 3_000;

export const READS: ReadonlySet<ClientRequest["type"]> = new Set<ClientRequest["type"]>([
  "forge_list_accounts",
  "forge_list_prs",
  "forge_repo_info",
  "forge_get_pr",
  "forge_get_pr_diff",
  "forge_list_pr_comments",
  "forge_list_checks",
  "forge_list_pr_commits",
  "forge_pr_actions",
  "forge_get_pr_lifecycle",
  "forge_get_pr_stack",
  "forge_get_pr_review_tools",
  "forge_list_pr_choices",
  "forge_list_pr_artifacts",
  "forge_open_pr_artifact",
  "forge_read_pr_artifact",
]);

export const WRITES: ReadonlySet<ClientRequest["type"]> = new Set<ClientRequest["type"]>([
  "forge_act_on_pr",
  "forge_apply_pr_lifecycle",
  "forge_merge_pr_stack",
  "forge_restack_prs",
  "forge_comment",
  "forge_reply",
  "forge_rerun_checks",
  "forge_write_pr",
]);

/** Writes that belong to a thread, so they stay on the thread's computer. */
export const THREAD_WRITES: ReadonlySet<ClientRequest["type"]> = new Set<ClientRequest["type"]>([
  "forge_open_pr",
  "forge_hand_pr_to_agent",
]);

/** The computer picked for the repository has no working connection. */
export class RouteOfflineError extends NotSentError {}

const PULL_WORDS: WriteWords = {
  pending: () => i18n.t("pullRequests:account.stillSending"),
  lost: () => i18n.t("pullRequests:route.unconfirmed"),
};

/** The computer in front, held even if another one comes to the front meanwhile. */
export function frontApi(): ForgeApi {
  const client = getClient();
  return new ForgeApi((request, options) => {
    const send = (): Promise<ResponseBody> =>
      options ? client.request(request, options) : client.request(request);
    return WRITES.has(request.type) || THREAD_WRITES.has(request.type)
      ? writeOnce(client, request, send, PULL_WORDS)
      : send();
  });
}

/** `machine`, whether or not it is in front. `name` is said if it is gone. */
export function computerApi(machine: MachineKey, name: string): ForgeApi {
  const offline = () =>
    new RouteOfflineError(
      i18n.t("pullRequests:route.offline", {
        computer: getState().machines[machine]?.name || name,
      }),
    );
  // Held as in `frontApi`: a computer that was paired again is another client,
  // and what was asked of the old one is not asked of it.
  const held = clientFor(machine);
  return new ForgeApi((request, options) => {
    const write = WRITES.has(request.type);
    if (!write && !READS.has(request.type)) {
      // Thread ids and credentials mean something on their own computer only.
      // i18n-ignore-next-line: a request of the wrong kind is a bug, not a state to word
      return Promise.reject(new Error(`${request.type} cannot go through another computer`));
    }
    const client = clientFor(machine);
    if (!client || client !== held) return Promise.reject(offline());
    const send = async (): Promise<ResponseBody> => {
      if (!(await client.reachableWithin(REACH_MS))) throw offline();
      // The computer was removed or paired again while this waited.
      if (clientFor(machine) !== client) throw offline();
      // A write must not wait in a dead connection and land minutes later.
      if (write && client.getSnapshot().status !== "online") throw offline();
      return client.request(request, options);
    };
    return write ? writeOnce(client, request, send, PULL_WORDS) : send();
  });
}
