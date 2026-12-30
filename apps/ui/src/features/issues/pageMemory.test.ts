import { describe, expect, it } from "vitest";
import type { ForgeIssue, ForgeRepoRef, JiraIssue } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { type IssueMemory, issuesMemory } from "./pageMemory";

const repo = (name: string): ForgeRepoRef => ({
  forge: "github",
  base_url: "https://github.com",
  owner: "acme",
  repo: name,
});
const none = { comments: [], readOnly: false };
const forge = (name: string): IssueMemory => ({
  ...none,
  forge: { summary: { repo: repo(name) } } as ForgeIssue,
});
const jira = (project: string): IssueMemory => ({
  ...none,
  jira: { summary: { site: "https://acme.example", jira_project_id: project } } as JiraIssue,
});

describe("what the Issues page remembers", () => {
  it("forgets the issues of a listing that is refused, and no others", () => {
    const all = issuesMemory({} as ReinClient, { machine: null, host: null });
    all.details.set("widget#1:acct_1", forge("widget"));
    all.details.set("widget#1:acct_2", forge("widget"));
    all.details.set("other#1:acct_1", forge("other"));
    all.details.set("jira#1:acct_1", jira("10000"));
    all.forgetSource({
      kind: "forge",
      accountId: "acct_1",
      repo: repo("widget"),
      page: 1,
      hasMore: false,
    });
    expect(all.details.newest().map(([key]) => key)).toEqual([
      "jira#1:acct_1",
      "other#1:acct_1",
      "widget#1:acct_2",
    ]);
    all.forgetSource({
      kind: "jira",
      accountId: "acct_1",
      projectId: "proj_1",
      jiraProjectId: "10000",
      page: 1,
      cursor: null,
      hasMore: false,
    });
    expect(all.details.get("jira#1:acct_1")).toBeUndefined();
  });

  it("forgets an issue whose read is refused, whoever still waits for it", async () => {
    const all = issuesMemory({} as ReinClient, { machine: null, host: null });
    all.details.set("widget#1:acct_1", forge("widget"));
    const failing = (cause: unknown) =>
      all.reading("widget#1:acct_1", Promise.reject(cause)).catch(() => undefined);
    await failing(new Error("the tracker did not answer"));
    expect(all.details.get("widget#1:acct_1")).toBeDefined();
    await failing(new ReinRequestError(protoError("not_found", "gone")));
    expect(all.details.get("widget#1:acct_1")).toBeUndefined();
  });

  it("is one computer's, though another one has the same host name", () => {
    const client = {} as ReinClient;
    const here = { machine: null, host: "studio", computer: "journal:a" };
    const all = issuesMemory(client, { machine: null, host: "studio", computer: null });
    expect(issuesMemory(client, here)).toBe(all);
    // While nothing says which one it is, it stays the one it was.
    expect(issuesMemory(client, { machine: null, host: "studio", computer: null })).toBe(all);
    expect(issuesMemory(client, { ...here, computer: "journal:b" })).not.toBe(all);
  });
});
