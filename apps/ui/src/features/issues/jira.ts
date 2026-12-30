import type {
  ForgeIssueCapabilities,
  ForgeIssueFilter,
  ForgeIssueUpdate,
  JiraAccount,
  JiraCommentVisibility,
  JiraIssue,
  JiraIssueComment,
  JiraIssueSummary,
  JiraIssueType,
  JiraProject,
  JiraProjectBinding,
  JiraProjectChoice,
  NewIssue,
} from "@/gen";

import { IssueApi, type IssueRow } from "./store";

/** What the daemon knows about Jira. A daemon without Jira has none of it. */
export type JiraOverview = {
  accounts: JiraAccount[];
  capabilities: ForgeIssueCapabilities;
  bindings: JiraProjectBinding[];
};

/** The Jira requests, beside the ones every tracker shares. */
export class JiraApi extends IssueApi {
  async overview(): Promise<JiraOverview> {
    const [known, bound] = await Promise.all([
      this.call({ type: "jira_list_accounts" }, "jira_accounts"),
      this.call({ type: "jira_project_bindings" }, "jira_project_bindings"),
    ]);
    return {
      accounts: known.accounts,
      capabilities: known.capabilities,
      bindings: bound.bindings,
    };
  }

  async connect(site: string, email: string, apiToken: string): Promise<JiraAccount[]> {
    const response = await this.call(
      { type: "jira_connect", site, email, api_token: apiToken },
      "jira_accounts",
    );
    return response.accounts;
  }

  async remove(accountId: string): Promise<void> {
    await this.call({ type: "jira_remove_account", account_id: accountId }, "ack");
  }

  async projects(accountId: string): Promise<{ projects: JiraProject[]; hasMore: boolean }> {
    const response = await this.call(
      { type: "jira_list_projects", account_id: accountId },
      "jira_projects",
    );
    return { projects: response.projects, hasMore: response.has_more };
  }

  async setBinding(
    projectId: string,
    choice: JiraProjectChoice | null,
  ): Promise<JiraProjectBinding[]> {
    const response = await this.call(
      { type: "jira_set_project_binding", project_id: projectId, choice },
      "jira_project_bindings",
    );
    return response.bindings;
  }

  async issueTypes(projectId: string): Promise<JiraIssueType[]> {
    const response = await this.call(
      { type: "jira_list_issue_types", project_id: projectId },
      "jira_issue_types",
    );
    return response.types;
  }

  async list(
    projectId: string,
    filter: ForgeIssueFilter,
    cursor: string | null,
    query: string | null,
  ): Promise<{
    issues: JiraIssueSummary[];
    nextCursor: string | null;
    readOnly: boolean;
    /** Where the page was read; null from an older daemon. */
    from: JiraProjectChoice | null;
  }> {
    const response = await this.call(
      { type: "jira_list_issues", project_id: projectId, filter, cursor, query },
      "jira_issues",
    );
    return {
      issues: response.issues,
      nextCursor: response.next_cursor,
      readOnly: response.read_only,
      from: response.from ?? null,
    };
  }

  async read(
    accountId: string,
    issueId: string,
    commentsAfter: string | null,
  ): Promise<{ issue: JiraIssue; readOnly: boolean }> {
    const response = await this.call(
      {
        type: "jira_get_issue",
        account_id: accountId,
        issue_id: issueId,
        comments_after: commentsAfter,
      },
      "jira_issue",
    );
    return { issue: response.issue, readOnly: response.read_only };
  }

  /** `expected` is the project that was on screen; the daemon refuses another one (ADR-324). */
  async create(
    projectId: string,
    issue: NewIssue,
    issueType: string | null,
    expected?: JiraProjectChoice,
  ): Promise<JiraIssue> {
    const response = await this.call(
      {
        type: "jira_create_issue",
        project_id: projectId,
        issue,
        issue_type: issueType,
        ...(expected ? { expected } : {}),
      },
      "jira_issue",
    );
    return response.issue;
  }

  async update(
    accountId: string,
    issueId: string,
    change: Partial<ForgeIssueUpdate>,
  ): Promise<JiraIssue> {
    const response = await this.call(
      {
        type: "jira_update_issue",
        account_id: accountId,
        issue_id: issueId,
        update: {
          title: null,
          body: null,
          state: null,
          close_reason: null,
          duplicate_issue_id: null,
          labels: null,
          assignees: null,
          ...change,
        },
      },
      "jira_issue",
    );
    return response.issue;
  }

  async transition(accountId: string, issueId: string, transitionId: string): Promise<JiraIssue> {
    const response = await this.call(
      {
        type: "jira_transition_issue",
        account_id: accountId,
        issue_id: issueId,
        transition_id: transitionId,
      },
      "jira_issue",
    );
    return response.issue;
  }

  /**
   * `visibility` is null only for an issue outside Jira Service Management.
   * The daemon refuses the comment when that is wrong; it is never posted for
   * an audience nobody chose.
   */
  async comment(
    accountId: string,
    issueId: string,
    body: string,
    visibility: JiraCommentVisibility | null,
  ): Promise<JiraIssueComment> {
    const response = await this.call(
      { type: "jira_comment_issue", account_id: accountId, issue_id: issueId, body, visibility },
      "jira_issue_comment_posted",
    );
    return response.comment;
  }
}

export function jiraIssueRow(accountId: string, issue: JiraIssueSummary): IssueRow {
  return {
    key: `jira:${issue.site}:${issue.id}`,
    accountId,
    scope: { tracker: "jira", site: issue.site, jira_project_id: issue.jira_project_id },
    id: issue.id,
    number: issue.key,
    title: issue.title,
    state: issue.status_category === "done" ? "closed" : "open",
    author: issue.author,
    labels: issue.labels.map((name) => ({ name, color: null })),
    assignees: issue.assignees,
    commentCount: 0,
    updatedAt: issue.updated_at ?? "",
    webUrl: issue.url,
    tracker: issue.project_key,
    repository: null,
  };
}

/** `acme.atlassian.net`, the way people name a site. */
export function jiraSiteName(account: JiraAccount): string {
  return account.site.replace(/^https:\/\//, "");
}

/** A Jira project as a place to file an issue. */
export function jiraBindingLabel(binding: JiraProjectBinding): string {
  return `Jira · ${binding.project.name}`;
}
