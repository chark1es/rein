import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", () => ({}));

import { ISSUE_WRITES } from "@/features/issues/press";
import { PR_ACTS, type PrAct } from "./reads";
import { READS, THREAD_WRITES, WRITES } from "./route/request";

/**
 * Every change the Pull requests and Issues pages can make at a forge or a
 * tracker, and where it is made. A new one fails here until it is sent through a
 * press (`reads.ts`, `issues/press.ts`), which asks the rule at that moment and
 * holds on to the client, and until its control is drawn by the same rule.
 */
const CALLS: Record<string, string[]> = {
  "forge/PullRequestsPage.tsx": [
    "actOnPr",
    "comment",
    "handToAgent",
    "openPr",
    "reply",
    "rerunChecks",
  ],
  "forge/actions/PrActions.tsx": ["applyPrLifecycle"],
  "forge/discussion/usePrDiscussion.ts": ["writePr"],
  "forge/list/listActions.ts": ["applyPrLifecycle"],
  "forge/stack/StackDialog.tsx": ["mergePrStack", "restackPrs"],
  "issues/IssuesPage.tsx": [
    "commentForgeIssue",
    "commentLinearIssue",
    "linkIssue",
    "unlinkIssue",
    "updateForgeIssue",
  ],
  "issues/JiraIssueDetail.tsx": ["comment", "linkIssue", "transition", "unlinkIssue", "update"],
  "issues/NewIssueDialog.tsx": ["create", "createForgeIssue", "createLinearIssue"],
};

/** The thread header's own list of links: it is no part of these pages. */
const ELSEWHERE = ["forge/ThreadPullRequestBadge.tsx"];

/** Acts that send nothing: a viewed mark and a drafted line stay on this device. */
const LOCAL: readonly PrAct[] = ["lines"];
/** Acts the discussion's hook asks for, by what is written (`actOfWrite`). */
const BY_WRITE: readonly PrAct[] = ["edit", "discuss", "review"];

/**
 * Requests that change nothing at a forge or tracker, or belong to Settings and
 * to a thread's own links. Whoever adds one says here that it is none of the above.
 */
const NO_ACTION = new Set([
  // Reads.
  "forge_detect_repo",
  "forge_get_issue",
  "forge_list_issue_comments",
  "forge_list_issues",
  "jira_get_issue",
  "jira_list_accounts",
  "jira_list_issue_types",
  "jira_list_issues",
  "jira_list_projects",
  "jira_project_bindings",
  "linear_get_issue",
  "linear_list_accounts",
  "linear_list_issues",
  "linear_list_teams",
  "linear_project_teams",
  "list_issue_filters",
  "list_pr_threads",
  "list_thread_issues",
  "list_thread_pull_requests",
  // Accounts and projects, in Settings.
  "forge_add_account",
  "forge_device_flow_poll",
  "forge_device_flow_start",
  "forge_import_cli",
  "forge_remove_account",
  "jira_connect",
  "jira_remove_account",
  "jira_set_project_binding",
  "linear_connect",
  "linear_remove_account",
  "linear_set_project_team",
  // The computer's own saved filters.
  "delete_issue_filter",
  "save_issue_filter",
  // A thread's links, from the thread.
  "link_pull_request",
  "unlink_pull_request",
  "unwatch_pull_request",
  "watch_pull_request",
]);

const features = new URL("../", import.meta.url);
const APIS = ["forge/store.ts", "issues/store.ts", "issues/jira.ts"];
const code = (path: string) =>
  readFileSync(new URL(path, features), "utf8").replace(/\/\*[\s\S]*?\*\/|(?<!:)\/\/.*/g, "");

/** What each method of the three APIs sends. */
const methods = new Map<string, Set<string>>();
for (const path of APIS) {
  const parts = code(path).split(/^ {2}async (?=\w+\()/m);
  for (const part of parts.slice(1)) {
    const name = /^\w+/.exec(part)?.[0] ?? "";
    const types = [...part.matchAll(/type: "(\w+)"/g)].map(([, type]) => type ?? "");
    methods.set(name, new Set([...(methods.get(name) ?? []), ...types]));
  }
}
const isWrite = (type: string) =>
  [WRITES, THREAD_WRITES, ISSUE_WRITES].some((writes) => (writes as ReadonlySet<string>).has(type));
const writes = [...methods].filter(([, types]) => [...types].some(isWrite)).map(([name]) => name);

const sources = (["forge/", "issues/"] as const)
  .flatMap((at) =>
    readdirSync(new URL(at, features), { recursive: true, encoding: "utf8" }).map(
      (name) => at + name.replaceAll("\\", "/"),
    ),
  )
  .filter((path) => /\.tsx?$/.test(path) && !/\.test\.tsx?$/.test(path) && !APIS.includes(path))
  .map((path) => ({ path, text: code(path) }));

/** Calls of a write method, with what it is called on. */
const CALL = new RegExp(
  `([\\w$)\\]][\\w$.]*(?:\\([^()]*\\))?)\\s*\\.\\s*(${writes.join("|")})\\(`,
  "g",
);
const calls = sources.flatMap(({ path, text }) =>
  [...text.matchAll(CALL)]
    // A setting kept on this device has an `update`, too.
    .filter(([, on]) => on !== "setting")
    .map(([, on, method]) => ({ path, on: on ?? "", method: method ?? "" })),
);

describe("every action of the pull request and issue pages", () => {
  it("is known as a read, an action, or neither", () => {
    const known = (type: string) =>
      isWrite(type) || (READS as ReadonlySet<string>).has(type) || NO_ACTION.has(type);
    const all = [...methods.values()].flatMap((types) => [...types]);
    expect(all.length).toBeGreaterThan(50);
    expect(all.filter((type) => !known(type))).toEqual([]);
    // Nothing is called harmless and an action at once.
    expect([...NO_ACTION].filter(isWrite)).toEqual([]);
    // Every action has a method here, so none is sent by hand.
    const sent = new Set(all);
    for (const type of [...WRITES, ...THREAD_WRITES, ...ISSUE_WRITES]) {
      expect(sent.has(type), type).toBe(true);
      const byHand = sources.filter(({ path, text }) => {
        const listed = ["forge/route/request.ts", "issues/press.ts"].includes(path);
        return !listed && text.includes(`"${type}"`);
      });
      expect(byHand.map(({ path }) => path)).toEqual([]);
    }
  });

  it("is made where this list says, and only through a press", () => {
    const found: Record<string, string[]> = {};
    for (const { path, on, method } of calls) {
      if (ELSEWHERE.includes(path)) continue;
      expect(on, `${path}: ${method}`).toMatch(/^go\.(api|issues|jira)$/);
      found[path] = [...new Set([...(found[path] ?? []), method])].sort();
    }
    expect(found).toEqual(CALLS);
  });

  it("has its press from the rule and from nowhere else", () => {
    for (const path of Object.keys(CALLS)) {
      const text = sources.find((source) => source.path === path)?.text ?? "";
      const given = [...text.matchAll(/\bgo\s*=(?![=>])\s*([^;]+);/g)].map(
        ([, value]) => value ?? "",
      );
      expect(given.length, path).toBeGreaterThan(0);
      for (const value of given) {
        expect(value, path).toMatch(/\b(?:press(?:ed|Open)?|page\.current\.press)\(/);
        expect(value, path).not.toMatch(/\b(?:api|frontApi|computerApi|issueApis)\(/);
      }
      // Handed on only by what asked for it.
      for (const [around] of text.matchAll(/\S*\s*async \(go\) =>|.{0,12}\(go\) =>/g)) {
        expect(around, path).toMatch(/\bact\(\s*async \(go\) =>$/);
      }
    }
  });

  it("is asked for by the page's rule twice: when it is drawn and when it is sent", () => {
    const page = sources.find(({ path }) => path === "forge/PullRequestsPage.tsx")?.text ?? "";
    const discussion = sources
      .filter(({ path }) => path.startsWith("forge/discussion/"))
      .map(({ text }) => text)
      .join("\n");
    for (const act of PR_ACTS) {
      if (BY_WRITE.includes(act)) continue;
      expect(page.includes(`can("${act}")`), `${act} is drawn by the rule`).toBe(true);
      if (LOCAL.includes(act)) continue;
      expect(page.includes(`press("${act}")`), `${act} is sent by the rule`).toBe(true);
    }
    // The discussion asks by what is written, and each of its writes has a control.
    expect(discussion).toContain("press(actOfWrite(change))");
    expect(page).toContain('can("review")');
    const kinds = [...discussion.matchAll(/case "(\w+)":\s*(?=case|return)/g)].map(
      ([, kind]) => kind,
    );
    const drawn = (kind: string) =>
      kind === "submit_review" ||
      new RegExp(`can\\(\\{ type: "${kind}"|WriteKind =[^;]*type: "${kind}"`).test(discussion);
    for (const kind of [
      "edit",
      "edit_comment",
      "react",
      "resolve_thread",
      "set_labels",
      "set_reviewers",
      "submit_review",
    ]) {
      expect(kinds, kind).toContain(kind);
      expect(drawn(kind), `${kind} is drawn by the rule`).toBe(true);
    }
  });
});
