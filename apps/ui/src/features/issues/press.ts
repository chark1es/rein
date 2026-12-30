import { useState } from "react";
import { type WriteWords, writeOnce } from "@/features/forge/route/request";
import type { ClientRequest } from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import type { ReinClient } from "@/lib/client/client";
import { i18n } from "@/lib/i18n";
import { getClient } from "@/lib/store/appStore";
import { JiraApi } from "./jira";
import { IssueApi } from "./store";

/** What a change to an issue goes through: one client, held from the press to the answer. */
export type IssuePress = {
  issues: IssueApi;
  jira: JiraApi;
  /** The daemon compares where a new issue was said to go (ADR-324). */
  expects: boolean;
};

/** Requests that change an issue, or what it is linked to. Each is sent through a press. */
export const ISSUE_WRITES: ReadonlySet<ClientRequest["type"]> = new Set<ClientRequest["type"]>([
  "forge_create_issue",
  "forge_update_issue",
  "forge_comment_issue",
  "linear_create_issue",
  "linear_comment_issue",
  "jira_create_issue",
  "jira_update_issue",
  "jira_transition_issue",
  "jira_comment_issue",
  "link_issue",
  "unlink_issue",
]);

/**
 * How long a change may take: the computer asks the tracker several times for
 * one, and each answer may take it half a minute. Given up on sooner, a change
 * that was made would read as one nobody knows about.
 */
export const ISSUE_WRITE_TIMEOUT_MS = 90_000;

const ISSUE_WORDS: WriteWords = {
  pending: () => i18n.t("issues:detail.stillSending"),
  lost: () => i18n.t("issues:detail.lostAnswer"),
};

/** The trackers through `client`, even if another one is in front by the time they are asked. */
export function issueApis(client: ReinClient = getClient()): IssuePress {
  // A change is sent once, and a lost answer to it is told apart from a refusal
  // (`wasRefused`), as on the pull request page.
  const request = (body: ClientRequest) =>
    ISSUE_WRITES.has(body.type)
      ? writeOnce(
          client,
          body,
          () => client.request(body, { timeoutMs: ISSUE_WRITE_TIMEOUT_MS }),
          ISSUE_WORDS,
        )
      : client.request(body);
  return {
    issues: new IssueApi(request),
    jira: new JiraApi(request),
    expects: client.issueCreateExpectations === true,
  };
}

/**
 * The only way to a change of an issue. It refuses, or hands out the client the
 * page was opened with. `ready` is the page's own word for having read what the
 * change is about; the buttons are drawn by it, and it is asked again here.
 */
export function useIssuePress(ready: boolean): () => IssuePress | null {
  const [opened] = useState(getClient);
  const latest = useLatest(ready);
  return () => (latest.current && getClient() === opened ? issueApis(opened) : null);
}
