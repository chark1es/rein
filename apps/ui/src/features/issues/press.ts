import { useState } from "react";

import type { ClientRequest } from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import type { ReinClient } from "@/lib/client/client";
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

/** The trackers through `client`, even if another one is in front by the time they are asked. */
export function issueApis(client: ReinClient = getClient()): IssuePress {
  const request = (body: ClientRequest) => client.request(body);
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
