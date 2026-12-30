import { afterEach, describe, expect, test, vi } from "vitest";

import type {
  ClientRequest,
  ForgeAccount,
  ForgeChecks,
  ForgeComment,
  ForgeCommits,
  ForgeDiffPage,
  ForgeFileDiff,
  ForgePrSummary,
  ForgeRepoRef,
  ForgeReviewComment,
  ForgeReviewThread,
  ResponseBody,
} from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";

import {
  accountsForRepo,
  appendComment,
  checksLabel,
  ForgeApi,
  forgeLabel,
  keyedChecks,
  linkedPullLabel,
  logCheck,
  mergeableLabel,
  mergeDiffPages,
  PR_ACTION_TIMEOUT_MS,
  parsePatch,
  parsePullRequestUrl,
  prWebUrl,
  removeComment,
  requiredMark,
  rerunAction,
  reviewChip,
  reviewVerdict,
  shortSha,
  stateLabel,
  summaryChecksLabel,
  threadForLine,
} from "./store";

await ensureNamespaces(["pullRequests"]);

const repo: ForgeRepoRef = {
  forge: "github",
  base_url: "https://github.com",
  owner: "rein",
  repo: "api",
};

const account: ForgeAccount = {
  account_id: "a1",
  forge: "github",
  base_url: "https://github.com/",
  username: "you",
  display_name: null,
  scopes: ["repo"],
  source: "pat",
  created_at: "2026-01-01T00:00:00Z",
};

describe("optimistic comments", () => {
  const first: ForgeComment = {
    comment_id: "c1",
    author: "you",
    body: "one",
    created_at: "2026-01-01T00:00:00Z",
    updated_at: null,
    web_url: null,
  };

  test("append ignores a duplicate id", () => {
    const once = appendComment([], first);
    expect(appendComment(once, first)).toHaveLength(1);
  });

  test("remove drops only the failed id", () => {
    const temporary = { ...first, comment_id: "tmp_1" };
    expect(removeComment([first, temporary], "tmp_1")).toEqual([first]);
  });
});

describe("diff paging", () => {
  const file = (path: string): ForgeFileDiff => ({
    path,
    previous_path: null,
    status: "modified",
    additions: 1,
    deletions: 0,
    patch: null,
    binary: false,
    truncated: false,
  });

  test("appends a page without repeating a loaded file", () => {
    const page: ForgeDiffPage = {
      repo,
      number: 1,
      files: [file("a.ts"), file("b.ts")],
      page: 2,
      per_page: 2,
      has_more: false,
    };
    expect(mergeDiffPages([file("a.ts")], page).map((item) => item.path)).toEqual(["a.ts", "b.ts"]);
  });
});

describe("account matching", () => {
  test("ignores a trailing slash on the host", () => {
    expect(accountsForRepo([account], repo)[0]?.account_id).toBe("a1");
  });

  test("does not match another forge on the same host", () => {
    expect(accountsForRepo([account], { ...repo, forge: "gitlab" })).toEqual([]);
  });

  test("does not match a self-hosted account", () => {
    expect(accountsForRepo([account], { ...repo, base_url: "https://ghe.example.com" })).toEqual(
      [],
    );
  });

  test("matches an Azure DevOps DefaultCollection alias in both directions", () => {
    const azure = (baseUrl: string): ForgeAccount => ({
      ...account,
      forge: "azure_devops",
      base_url: baseUrl,
    });
    const azureRepo = (baseUrl: string): ForgeRepoRef => ({
      forge: "azure_devops",
      base_url: baseUrl,
      owner: "platform",
      repo: "widget",
    });

    expect(
      accountsForRepo(
        [azure("https://acme.visualstudio.com/DefaultCollection")],
        azureRepo("https://acme.visualstudio.com"),
      )[0]?.base_url,
    ).toBe("https://acme.visualstudio.com/DefaultCollection");
    expect(
      accountsForRepo(
        [azure("https://acme.visualstudio.com")],
        azureRepo("https://acme.visualstudio.com/DefaultCollection/"),
      )[0]?.base_url,
    ).toBe("https://acme.visualstudio.com");
  });

  test("compares the Azure DevOps host case-insensitively", () => {
    const azure: ForgeAccount = {
      ...account,
      forge: "azure_devops",
      base_url: "https://ACME.VisualStudio.com/DefaultCollection",
    };
    expect(
      accountsForRepo([azure], {
        forge: "azure_devops",
        base_url: "https://acme.visualstudio.com",
        owner: "platform",
        repo: "widget",
      })[0]?.account_id,
    ).toBe("a1");
  });

  test("matches a lowercase DefaultCollection suffix", () => {
    const azure: ForgeAccount = {
      ...account,
      forge: "azure_devops",
      base_url: "https://acme.visualstudio.com",
    };
    expect(
      accountsForRepo([azure], {
        forge: "azure_devops",
        base_url: "https://acme.visualstudio.com/defaultcollection/",
        owner: "platform",
        repo: "widget",
      })[0]?.account_id,
    ).toBe("a1");
  });

  test("keeps DefaultCollection distinct for a non-Visual Studio host", () => {
    const azure: ForgeAccount = {
      ...account,
      forge: "azure_devops",
      base_url: "https://ado.example.test/DefaultCollection",
    };
    expect(
      accountsForRepo([azure], {
        forge: "azure_devops",
        base_url: "https://ado.example.test",
        owner: "platform",
        repo: "widget",
      }),
    ).toEqual([]);
  });

  test("keeps every account that serves the repository, in their order", () => {
    const work = { ...account, account_id: "a2", username: "you-work" };
    expect(accountsForRepo([account, work], repo)).toEqual([account, work]);
  });
});

describe("labels", () => {
  test("names every forge", () => {
    expect(
      (
        [
          "github",
          "gitlab",
          "gitea",
          "forgejo",
          "bitbucket",
          "azure_devops",
          "bitbucket_data_center",
          "gitcafe",
          "cursor_origin",
          "tanstack_source",
        ] as const
      ).map(forgeLabel),
    ).toEqual([
      "GitHub",
      "GitLab",
      "Gitea",
      "Forgejo",
      "Bitbucket Cloud",
      "Azure DevOps",
      "Bitbucket Data Center",
      "GitCafe",
      "Cursor Origin",
      "TanStack Source",
    ]);
  });

  test("maps state to a tone", () => {
    expect(stateLabel("open")).toEqual({ label: "Open", tone: "ok" });
    expect(stateLabel("closed")).toEqual({ label: "Closed", tone: "danger" });
  });

  test("summarises checks", () => {
    expect(checksLabel("passing", 4, 5)).toBe("4 of 5 checks passed");
    expect(checksLabel("failing", 4, 5)).toBe("1 failing");
    expect(checksLabel("pending", 0, 0)).toBe("Checks running");
    expect(checksLabel("unknown", 0, 0)).toBe("No checks");
  });

  test("a list row never invents check counts", () => {
    expect(summaryChecksLabel("passing")).toBe("All checks passed");
    expect(summaryChecksLabel("failing")).toBe("Checks failing");
    expect(summaryChecksLabel("pending")).toBe("Checks running");
    expect(summaryChecksLabel("unknown")).toBeNull();
  });

  test("review chips match the design's words", () => {
    expect(reviewChip("changes_requested")).toEqual({
      label: "Changes requested",
      tone: "warn",
    });
    expect(reviewChip("pending")).toBeNull();
    expect(reviewChip("dismissed")).toBeNull();
  });

  test("reviews that were not all read are neither an approval nor a missing one", () => {
    for (const review of ["approved", "pending", "commented", "dismissed"] as const) {
      const verdict = reviewVerdict({ review, reviews_incomplete: true });
      expect(verdict).toBe("unknown");
      expect(reviewChip(verdict)).toEqual({ label: "Review unknown", tone: "" });
      expect(reviewVerdict({ review })).toBe(review);
    }
    // What was read of a request for changes stands.
    expect(reviewVerdict({ review: "changes_requested", reviews_incomplete: true })).toBe(
      "changes_requested",
    );
  });

  test("mergeability says nothing when the forge cannot tell", () => {
    expect(mergeableLabel("conflicting")).toEqual({ label: "Merge conflicts", tone: "danger" });
    expect(mergeableLabel("unknown")).toBeNull();
  });
});

describe("patch parsing", () => {
  test("numbers both sides and skips the git envelope", () => {
    const rows = parsePatch(
      [
        "diff --git a/a.ts b/a.ts",
        "--- a/a.ts",
        "+++ b/a.ts",
        "@@ -1,2 +1,3 @@",
        " keep",
        "-old",
        "+new",
        "+extra",
      ].join("\n"),
    );
    expect(rows.map((row) => row.kind)).toEqual(["hunk", "context", "del", "add", "add"]);
    expect(rows[1]).toMatchObject({ oldLine: 1, newLine: 1 });
    expect(rows[2]).toMatchObject({ oldLine: 2, newLine: null });
    expect(rows[4]).toMatchObject({ oldLine: null, newLine: 3 });
  });

  test("a deleted SQL comment is a line, not a file header", () => {
    const rows = parsePatch(
      [
        "--- a/a.sql",
        "+++ b/a.sql",
        "@@ -10,4 +10,3 @@",
        " select 1;",
        "--- drop audit check",
        "-delete from t;",
        "+++ counter",
        " select 2;",
        "diff --git a/b.sql b/b.sql",
        "--- a/b.sql",
        "+++ b/b.sql",
        "@@ -1 +1 @@",
        "-x",
      ].join("\n"),
    );
    expect(rows.map((row) => [row.kind, row.text, row.oldLine, row.newLine])).toEqual([
      ["hunk", "@@ -10,4 +10,3 @@", null, null],
      ["context", "select 1;", 10, 10],
      ["del", "-- drop audit check", 11, null],
      ["del", "delete from t;", 12, null],
      ["add", "++ counter", null, 11],
      ["context", "select 2;", 13, 12],
      ["hunk", "@@ -1 +1 @@", null, null],
      ["del", "x", 1, null],
    ]);
  });

  test("an absent patch is an empty list", () => {
    expect(parsePatch(null)).toEqual([]);
  });
});

describe("inline threads", () => {
  const thread: ForgeReviewThread = {
    thread_id: "rt1",
    path: "a.ts",
    line: 4,
    side: "right",
    resolved: false,
    outdated: false,
    comments: [] as ForgeReviewComment[],
  };

  test("finds the thread anchored to a line", () => {
    expect(threadForLine([thread], "a.ts", 4)?.thread_id).toBe("rt1");
    expect(threadForLine([thread], "a.ts", 5)).toBeUndefined();
  });

  test("a null line matches the file's thread", () => {
    expect(threadForLine([thread], "a.ts", null)?.thread_id).toBe("rt1");
  });
});

describe("PR rows", () => {
  test("the summary type is usable as a row", () => {
    const row: ForgePrSummary = {
      repo,
      number: 1,
      title: "One",
      state: "draft",
      author: "you",
      head_branch: "head",
      base_branch: "main",
      head_sha: null,
      updated_at: "2026-01-01T00:00:00Z",
      web_url: "https://github.com/rein/api/pull/1",
      checks: "unknown",
      review: "pending",
      draft: true,
    };
    expect(stateLabel(row.state).label).toBe("Draft");
  });
});

const gitHubChecks: ForgeChecks = {
  repo,
  number: 7,
  head_sha: "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d",
  state: "failing",
  total: 3,
  passed: 1,
  failed: 2,
  pending: 0,
  checks: [
    {
      name: "build",
      status: "success",
      details_url: "https://github.com/acme/widget/runs/1",
      description: null,
      started_at: null,
      completed_at: null,
      duration_ms: null,
      required: true,
    },
    {
      name: "test",
      status: "failure",
      details_url: "https://github.com/acme/widget/runs/2",
      description: null,
      started_at: null,
      completed_at: null,
      duration_ms: null,
      required: true,
    },
    {
      name: "lint",
      status: "failure",
      details_url: null,
      description: null,
      started_at: null,
      completed_at: null,
      duration_ms: null,
      required: null,
    },
  ],
  rerun: { supported: true, reason: null },
  updated_at: "2026-11-13T00:00:00Z",
};

describe("check actions", () => {
  test("keeps separate rows when a run and a commit status share a name", () => {
    const [build] = gitHubChecks.checks as [ForgeChecks["checks"][number]];
    const status = { ...build, status: "failure" as const, details_url: null };
    const rows = keyedChecks([build, status, status]);
    expect(new Set(rows.map(({ key }) => key)).size).toBe(3);
    expect(rows.map(({ check }) => check)).toEqual([build, status, status]);
    expect(keyedChecks([status, build])[1]?.key).toBe(rows[0]?.key);
  });

  test("marks only the checks the forge says are required", () => {
    const [build, test_, lint] = gitHubChecks.checks as [
      ForgeChecks["checks"][number],
      ForgeChecks["checks"][number],
      ForgeChecks["checks"][number],
    ];
    expect(requiredMark(build)).toBe("required");
    expect(requiredMark(test_)).toBe("required");
    // Unknown (`null`) is not shown as optional.
    expect(requiredMark(lint)).toBeNull();
    expect(requiredMark({ ...build, required: false })).toBeNull();
  });

  test("says when a required check has not reported yet", () => {
    const [build] = gitHubChecks.checks as [ForgeChecks["checks"][number]];
    const expected = { ...build, status: "queued" as const, required: true, expected: true };
    expect(requiredMark(expected)).toBe("required, not reported yet");
    // A daemon that predates the field sends none: a plain required mark.
    const { expected: _absent, ...older } = expected;
    expect(requiredMark(older)).toBe("required");
  });

  test("View log picks a failing check that has a link", () => {
    expect(logCheck(gitHubChecks)?.name).toBe("test");
    const passing: ForgeChecks = {
      ...gitHubChecks,
      checks: gitHubChecks.checks.map((check) => ({ ...check, status: "success" as const })),
    };
    expect(logCheck(passing)?.name).toBe("build");
    expect(logCheck({ ...gitHubChecks, checks: [] })).toBeNull();
  });

  test("Re-run failed is ready, idle or unsupported with the daemon's reason", () => {
    expect(rerunAction(gitHubChecks)).toEqual({ kind: "ready", head: null });
    expect(rerunAction({ ...gitHubChecks, failed: 0 })).toEqual({
      kind: "nothing",
      reason: "No checks failed",
    });
    expect(
      rerunAction({
        ...gitHubChecks,
        rerun: { supported: false, reason: "Gitea posts CI results as commit statuses" },
      }),
    ).toEqual({ kind: "unsupported", reason: "Gitea posts CI results as commit statuses" });
    // A missing reason still gives the tooltip something to say.
    expect(
      rerunAction({ ...gitHubChecks, rerun: { supported: false, reason: null } }),
    ).toMatchObject({ kind: "unsupported" });
  });

  test("abbreviates a commit id to 7 characters", () => {
    expect(shortSha("5d1c0aa83e7f4b6c9d2a1e0f3b4c5d6e7f8a9b0c")).toBe("5d1c0aa");
  });
});

describe("ForgeApi commits and re-run", () => {
  const commits: ForgeCommits = {
    repo,
    number: 7,
    truncated: false,
    commits: [
      {
        sha: "1111111111111111111111111111111111111111",
        title: "Add a failing test",
        body: null,
        author: "Alice Example",
        author_login: "alice",
        authored_at: "2026-11-12T09:00:00Z",
        web_url: null,
      },
    ],
  };

  test("lists commits through the typed request", async () => {
    const request = vi.fn().mockResolvedValue({ type: "forge_commits", commits });
    const result = await new ForgeApi(request).commits(repo, 7);
    expect(request).toHaveBeenCalledWith({
      type: "forge_list_pr_commits",
      account_id: null,
      repo,
      number: 7,
    });
    expect(result.commits[0]?.title).toBe("Add a failing test");
  });

  test("re-runs failed checks and returns the refreshed snapshot", async () => {
    const refreshed = { ...gitHubChecks, state: "pending" as const, failed: 0, pending: 2 };
    const request = vi.fn().mockResolvedValue({ type: "forge_checks", checks: refreshed });
    const result = await new ForgeApi(request).rerunChecks(repo, 7);
    expect(request).toHaveBeenCalledWith(
      { type: "forge_rerun_checks", account_id: null, repo, number: 7 },
      { timeoutMs: PR_ACTION_TIMEOUT_MS },
    );
    expect(result.state).toBe("pending");
  });

  test("names the page's account in every read and write", async () => {
    const request = vi.fn(async (_request: ClientRequest): Promise<ResponseBody> => {
      throw new Error("not answered");
    });
    const api = new ForgeApi(request);
    await Promise.allSettled([
      api.listPrs(repo, { type: "open" }, 1, "a2"),
      api.getPr(repo, 7, "a2"),
      api.getDiff(repo, 7, 1, null, "a2"),
      api.comments(repo, 7, "a2"),
      api.checks(repo, 7, "a2"),
      api.commits(repo, 7, "a2"),
      api.rerunChecks(repo, 7, "a2"),
      api.reply(repo, 7, "t1", "c1", "Done", "a2"),
      api.comment(repo, 7, "Done", "a2"),
      api.handToAgent(repo, 7, "thread_1", null, "a2"),
    ]);
    expect(request).toHaveBeenCalledTimes(10);
    for (const [sent] of request.mock.calls) expect(sent).toMatchObject({ account_id: "a2" });
  });

  test("adds an account with the detected repository hint", async () => {
    const bitbucketRepo: ForgeRepoRef = {
      forge: "bitbucket",
      base_url: "https://bitbucket.org",
      owner: "acme",
      repo: "widget",
    };
    const saved: ForgeAccount = {
      ...account,
      account_id: "a2",
      forge: "bitbucket",
      base_url: "https://bitbucket.org",
      username: null,
      display_name: null,
      scopes: [],
      source: "bitbucket_access_token",
    };
    const request = vi.fn().mockResolvedValue({ type: "forge_account", account: saved });
    const result = await new ForgeApi(request).addAccount(
      "bitbucket",
      "https://bitbucket.org",
      "ATBB-token",
      null,
      bitbucketRepo,
    );
    expect(request).toHaveBeenCalledWith({
      type: "forge_add_account",
      forge: "bitbucket",
      base_url: "https://bitbucket.org",
      token: "ATBB-token",
      username: null,
      source: "pat",
      repository: bitbucketRepo,
    });
    expect(result.account_id).toBe("a2");
  });

  test("rejects an unexpected response instead of guessing", async () => {
    const request = vi.fn().mockResolvedValue({ type: "ack" });
    await expect(new ForgeApi(request).commits(repo, 7)).rejects.toThrow("expected forge_commits");
  });
});

describe("pull request links", () => {
  test("prWebUrl follows each forge's route shape", () => {
    expect(prWebUrl(repo, 12)).toBe("https://github.com/rein/api/pull/12");
    expect(prWebUrl({ ...repo, forge: "gitlab" }, 12)).toBe(
      "https://github.com/rein/api/-/merge_requests/12",
    );
    expect(prWebUrl({ ...repo, forge: "forgejo" }, 12)).toBe(
      "https://github.com/rein/api/pulls/12",
    );
  });

  test("a GitHub pull URL names its repository and number", () => {
    expect(parsePullRequestUrl("https://github.com/rein/api/pull/42/files")).toEqual({
      repo,
      number: 42,
    });
  });

  test("a GitLab merge request keeps nested groups", () => {
    expect(parsePullRequestUrl("https://gitlab.com/team/platform/api/-/merge_requests/9")).toEqual({
      repo: {
        forge: "gitlab",
        base_url: "https://gitlab.com",
        owner: "team/platform",
        repo: "api",
      },
      number: 9,
    });
  });

  test("a Gitea pull URL uses the pulls route", () => {
    expect(parsePullRequestUrl("https://codeberg.org/owner/repo/pulls/3")).toEqual({
      repo: {
        forge: "forgejo",
        base_url: "https://codeberg.org",
        owner: "owner",
        repo: "repo",
      },
      number: 3,
    });
  });

  test("a custom host is only accepted when a detected repository names it", () => {
    expect(parsePullRequestUrl("https://ghe.example.test/rein/api/pull/5")).toBeNull();
    expect(
      parsePullRequestUrl("https://ghe.example.test/rein/api/pull/5", [
        {
          forge: "github",
          base_url: "https://ghe.example.test",
          owner: "rein",
          repo: "api",
        },
      ]),
    ).toEqual({
      repo: {
        forge: "github",
        base_url: "https://ghe.example.test",
        owner: "rein",
        repo: "api",
      },
      number: 5,
    });
  });

  test("unrelated and malformed URLs are refused", () => {
    expect(parsePullRequestUrl("https://github.com/rein/api/issues/5")).toBeNull();
    expect(parsePullRequestUrl("not a url")).toBeNull();
    expect(parsePullRequestUrl("ftp://github.com/rein/api/pull/5")).toBeNull();
  });

  test("the badge label names the number and state", () => {
    const summary: ForgePrSummary = {
      repo,
      number: 12,
      title: "Add watching",
      state: "open",
      author: "alice",
      head_branch: "rein/watch",
      base_branch: "main",
      head_sha: "abc",
      updated_at: "2026-01-01T00:00:00Z",
      web_url: "https://github.com/rein/api/pull/12",
      checks: "pending",
      review: "pending",
      draft: false,
    };
    expect(
      linkedPullLabel({
        repo,
        number: 12,
        account_id: "a1",
        summary,
        error: null,
        watching: true,
        watch_notice: null,
        linked_at: "2026-01-01T00:00:00Z",
      }),
    ).toBe("#12 Open");
  });
});

describe("Bitbucket and Azure DevOps pull request links", () => {
  test("a Bitbucket Cloud pull request URL", () => {
    expect(parsePullRequestUrl("https://bitbucket.org/acme/widget/pull-requests/12")).toEqual({
      repo: {
        forge: "bitbucket",
        base_url: "https://bitbucket.org",
        owner: "acme",
        repo: "widget",
      },
      number: 12,
    });
  });

  test("an Azure DevOps pull request URL keeps the organization in the base", () => {
    expect(
      parsePullRequestUrl("https://dev.azure.com/acme/My%20Project/_git/api/pullrequest/7"),
    ).toEqual({
      repo: {
        forge: "azure_devops",
        base_url: "https://dev.azure.com/acme",
        owner: "My Project",
        repo: "api",
      },
      number: 7,
    });
  });

  test("a legacy Azure DevOps organization URL", () => {
    expect(
      parsePullRequestUrl("https://acme.visualstudio.com/Project/_git/api/pullrequest/7"),
    ).toEqual({
      repo: {
        forge: "azure_devops",
        base_url: "https://acme.visualstudio.com",
        owner: "Project",
        repo: "api",
      },
      number: 7,
    });
  });

  test("prWebUrl uses the provider route for both", () => {
    expect(
      prWebUrl(
        { forge: "bitbucket", base_url: "https://bitbucket.org", owner: "acme", repo: "widget" },
        12,
      ),
    ).toBe("https://bitbucket.org/acme/widget/pull-requests/12");
    expect(
      prWebUrl(
        {
          forge: "azure_devops",
          base_url: "https://dev.azure.com/acme",
          owner: "Project",
          repo: "api",
        },
        7,
      ),
    ).toBe("https://dev.azure.com/acme/Project/_git/api/pullrequest/7");
  });
});

describe("links of the newer forges", () => {
  const dataCenter = (owner: string) =>
    ({
      forge: "bitbucket_data_center",
      base_url: "https://acme.test:8443/bitbucket",
      owner,
      repo: "shop",
    }) as const;

  test("a Data Center link needs a repository of its server", () => {
    const url = "https://acme.test:8443/bitbucket/projects/web/repos/shop/pull-requests/7/overview";
    // A company's server is never guessed from the shape of a URL.
    expect(parsePullRequestUrl(url)).toBeNull();
    const known = [dataCenter("API")];
    expect(parsePullRequestUrl(url, known)).toEqual({ repo: dataCenter("WEB"), number: 7 });
    expect(
      parsePullRequestUrl(
        "https://acme.test:8443/bitbucket/users/ada/repos/shop/pull-requests/7",
        known,
      ),
    ).toEqual({ repo: dataCenter("~ada"), number: 7 });
    for (const other of [
      "https://acme.test/bitbucket/projects/WEB/repos/shop/pull-requests/7",
      "https://acme.test:8443/projects/WEB/repos/shop/pull-requests/7",
      "https://acme.test:8443/bitbucket/projects/WEB/repos/shop/commits/7",
    ]) {
      expect(parsePullRequestUrl(other, known)).toBeNull();
    }
  });

  test("every link reads back as the pull request it was made for", () => {
    const repos = [
      dataCenter("WEB"),
      dataCenter("~ada"),
      { forge: "gitcafe", base_url: "https://git.cafe", owner: "acme", repo: "shop" },
      {
        forge: "cursor_origin",
        base_url: "https://cursor.com/codebase",
        owner: "acme",
        repo: "shop",
      },
      {
        forge: "tanstack_source",
        base_url: "https://source.tanstack.com",
        owner: "acme",
        repo: "shop",
      },
    ] as const;
    expect(repos.map((repo) => prWebUrl(repo, 7))).toEqual([
      "https://acme.test:8443/bitbucket/projects/WEB/repos/shop/pull-requests/7",
      "https://acme.test:8443/bitbucket/users/ada/repos/shop/pull-requests/7",
      "https://git.cafe/acme/shop/pull/7",
      "https://cursor.com/codebase/acme/shop/pull/7",
      "https://source.tanstack.com/@acme/shop/pull/7",
    ]);
    for (const repo of repos) {
      expect(parsePullRequestUrl(prWebUrl(repo, 7), [repo])).toEqual({ repo, number: 7 });
    }
  });

  test("older and private spellings name the same pull request", () => {
    expect(parsePullRequestUrl("https://git.cafe/acme/shop/pulls/7")?.number).toBe(7);
    expect(
      parsePullRequestUrl("https://source.tanstack.com/@acme/shop.private/pull/7")?.repo,
    ).toMatchObject({ owner: "acme", repo: "shop" });
    // Other pages of cursor.com are not Origin's.
    expect(parsePullRequestUrl("https://cursor.com/docs/acme/shop/pull/7")).toBeNull();
  });
});

describe("forge words in another language", () => {
  afterEach(async () => {
    await setLocalePreference("en");
  });

  test("states, checks, review chips and re-run reasons follow the language", async () => {
    await setLocalePreference("es");
    expect(stateLabel("merged")).toEqual({ label: "Fusionado", tone: "ok" });
    expect(checksLabel("passing", 1200, 1500)).toBe("1200 de 1500 comprobaciones superadas");
    expect(checksLabel("failing", 4, 5)).toBe("1 con fallos");
    expect(reviewChip("changes_requested")?.label).toBe("Cambios solicitados");
    expect(mergeableLabel("conflicting")?.label).toBe("Conflictos de fusión");
    await setLocalePreference("ja");
    expect(summaryChecksLabel("failing")).toBe("チェック失敗");
    expect(checksLabel("passing", 4, 5)).toBe("5 件中 4 件のチェックに成功");
    await setLocalePreference("zh-CN");
    expect(checksLabel("failing", 1000, 3000)).toBe("2,000 项失败");
  });
});
