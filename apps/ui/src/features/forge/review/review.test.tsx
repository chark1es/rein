// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { ClientRequest, ForgeFileDiff, ForgePullRequest, ResponseBody } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

vi.mock("@/lib/store/appStore", () => ({ pushToast: vi.fn() }));

import { fileFingerprint, prKey } from "./fingerprint";
import {
  type Guide,
  guideDraft,
  guideFreshness,
  guideInstructions,
  MAX_DRAFT,
  parseGuide,
} from "./guide";
import {
  GUIDES_KEY,
  guideKey,
  parseGuides,
  reloadGuides,
  saveGuide,
  useGuide,
  writeGuide,
} from "./guideStore";
import { FileViewed } from "./ViewedControls";
import { boundViewed, parseViewed, reloadViewed, useViewedFiles } from "./viewedFiles";

await ensureNamespaces(PANE_NAMESPACES.pullRequests);

const repo = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};
const KEY = prKey(repo, 7);
const local = { machine: "local", accountId: "acct_1" };
const otherAccount = { ...local, accountId: "acct_2" };
const elsewhere = { ...local, machine: "machine:office" };
const GUIDE = guideKey(repo, 7, local);

const file = (path: string, change: Partial<ForgeFileDiff> = {}): ForgeFileDiff => ({
  path,
  previous_path: null,
  status: "modified",
  additions: 1,
  deletions: 1,
  patch: `@@ -1 +1 @@\n-old\n+${path}`,
  binary: false,
  truncated: false,
  ...change,
});

const pull = (head: string): ForgePullRequest => ({
  summary: {
    repo,
    number: 7,
    title: "Fix the widget",
    state: "open",
    author: "alice",
    head_branch: "alice/fix",
    base_branch: "main",
    head_sha: head,
    updated_at: "2026-01-02T00:00:00Z",
    web_url: "https://github.com/acme/widget/pull/7",
    checks: "passing",
    review: "pending",
    draft: false,
  },
  body: "Fixes it.",
  labels: [],
  mergeable: "mergeable",
  base_sha: null,
  additions: 2,
  deletions: 2,
  changed_files: 2,
  changed_files_known: true,
  line_counts_known: true,
  commits: 1,
  created_at: "2026-01-01T00:00:00Z",
  reviewers: [],
  merge_commit_sha: null,
});

const REPLY = JSON.stringify({
  summary: "Fixes the widget.",
  steps: [
    { title: "Core", about: "Check the null case.", files: ["F2"] },
    { title: "Tests", about: "Covers it.", files: ["F1", "F2", "F9"] },
  ],
});

beforeEach(() => {
  window.localStorage.clear();
  reloadViewed();
  reloadGuides();
});
afterEach(cleanup);

function Row({ shown, revision }: { shown: ForgeFileDiff; revision: string }) {
  const viewed = useViewedFiles(KEY, revision);
  return (
    <>
      <FileViewed
        file={shown}
        state={viewed.state(shown)}
        folded={viewed.folded(shown)}
        onSet={viewed.set}
        onOpen={viewed.setOpen}
      />
      {viewed.folded(shown) ? null : <p>the diff</p>}
    </>
  );
}

describe("viewed files", () => {
  it("restores a viewed file after a reload and notices a change to it", () => {
    const first = render(<Row shown={file("a.ts")} revision="one" />);
    fireEvent.click(screen.getByRole("checkbox", { name: "Viewed: a.ts" }));
    expect(screen.queryByText("the diff")).toBeNull();
    first.unmount();
    act(reloadViewed);

    // A push that leaves this file's diff alone keeps it viewed.
    const view = render(<Row shown={file("a.ts")} revision="two" />);
    expect(screen.getByRole("checkbox").getAttribute("aria-checked")).toBe("true");

    view.rerender(<Row shown={file("a.ts", { patch: "@@ -1 +1 @@\n+other" })} revision="two" />);
    expect(screen.getByText("Changed since viewed")).toBeTruthy();
    expect(screen.getByText("the diff")).toBeTruthy();
    expect(screen.getByRole("checkbox").getAttribute("aria-checked")).toBe("false");
  });

  it("ties a file whose patch is incomplete to the revision", () => {
    for (const change of [{ patch: null }, { truncated: true }, { binary: true }]) {
      expect(fileFingerprint(file("a", change), "one")).not.toBe(
        fileFingerprint(file("a", change), "two"),
      );
    }
    expect(fileFingerprint(file("a"), "one")).toBe(fileFingerprint(file("a"), "two"));
  });

  it("drops the oldest pull requests first and survives bad storage", () => {
    const prs = {
      old: { at: 1, files: { a: "1", b: "1" } },
      new: { at: 2, files: { a: "1", b: "1" } },
    };
    expect(Object.keys(boundViewed(prs, 3))).toEqual(["new"]);
    expect(parseViewed("{")).toEqual({});
    expect(parseViewed('{"x":{"at":1,"files":{"a":5}},"y":null}')).toEqual({});
  });
});

describe("the guide", () => {
  it("keeps the request inside the daemon's limits and says when it left something out", () => {
    const files = [
      file("huge.lock", { patch: "x".repeat(90_000) }),
      file("small.ts", { patch: "+small change" }),
    ];
    const draft = guideDraft(pull("one"), files, false);
    expect(draft.text.length).toBeLessThanOrEqual(MAX_DRAFT);
    expect(draft.text).toContain("+small change");
    expect(draft.partial).toBe(true);
    expect(guideDraft(pull("one"), [file("a.ts")], false).partial).toBe(false);
    const many = Array.from({ length: 900 }, (_, index) => file(`src/file-${index}.ts`));
    expect(guideDraft(pull("one"), many, false).text.length).toBeLessThanOrEqual(MAX_DRAFT);
    expect(guideInstructions("zh-CN").length).toBeLessThan(4_000);
  });

  it("maps references to files and drops repeats and made-up ones", () => {
    const guide = parseGuide(`Here it is:\n${REPLY}`, ["a.test.ts", "a.ts"]);
    expect(guide.steps.map((step) => step.files)).toEqual([["a.ts"], ["a.test.ts"]]);
    expect(() => parseGuide("I cannot do that.", ["a.ts"])).toThrow(/usable guide/);
    expect(() => parseGuide('{"steps":[null]}', ["a.ts"])).toThrow(/usable guide/);
  });

  const serve = (heads: string[], reply = REPLY) => {
    const sent: ClientRequest[] = [];
    let reads = 0;
    const request = vi.fn(async (body: ClientRequest): Promise<ResponseBody> => {
      sent.push(body);
      switch (body.type) {
        case "forge_get_pr":
          return { type: "forge_pr", pr: pull(heads[reads++] ?? heads.at(-1) ?? "") };
        case "forge_get_pr_diff":
          return {
            type: "forge_diff",
            diff: {
              repo,
              number: 7,
              files: [file(body.page === 1 ? "a.test.ts" : "a.ts")],
              page: body.page,
              per_page: 1,
              has_more: body.page === 1,
            },
          };
        case "enhance_prompt":
          return { type: "prompt_enhanced", text: reply };
        default:
          throw new Error(`unexpected ${body.type}`);
      }
    });
    return { client: { request }, sent };
  };
  const writer = {
    harness: "claude_code" as const,
    model: "haiku",
    generatorId: null,
    label: "Haiku",
  };
  const stored = (key = GUIDE): Guide | undefined =>
    parseGuides(window.localStorage.getItem(GUIDES_KEY))[key];

  it("reads every diff page, stores the guide and reports what changed later", async () => {
    const { client, sent } = serve(["one"]);
    await writeGuide(client, repo, 7, local, writer);
    expect(sent.filter((body) => body.type === "forge_get_pr_diff")).toHaveLength(2);
    expect(sent).toContainEqual(
      expect.objectContaining({ type: "enhance_prompt", review_guide: true }),
    );
    const guide = stored();
    if (!guide) throw new Error("no guide was stored");
    expect(guide).toMatchObject({ head: "one", writer: "Haiku", step: 0, partial: false });

    const same = [file("a.test.ts"), file("a.ts")];
    expect(guideFreshness(guide, "one", "one", same).outdated).toBe(false);
    const later = guideFreshness(guide, "two", "two", [
      file("a.test.ts"),
      file("a.ts", { patch: "+new" }),
      file("b.ts"),
    ]);
    expect(later.outdated).toBe(true);
    expect([...later.changed]).toEqual(["a.ts"]);
    expect(later.uncovered).toEqual(["b.ts"]);
  });

  it("asks no model when a push lands during the read, and keeps the guide it had", async () => {
    await writeGuide(serve(["one"]).client, repo, 7, local, writer);
    const before = stored();
    const { client, sent } = serve(["two", "three"]);
    await writeGuide(client, repo, 7, local, writer);
    expect(sent.some((body) => body.type === "enhance_prompt")).toBe(false);
    await writeGuide(serve(["two"], "no idea").client, repo, 7, local, writer);
    expect(stored()).toEqual(before);
  });

  it.each([otherAccount, elsewhere])(
    "isolates saved guides and errors from $machine / $accountId",
    async (source) => {
      const { client, sent } = serve(["one"]);
      await writeGuide(client, repo, 7, local, writer);
      const reads = sent.filter((body) => body.type !== "enhance_prompt");
      // The pull request before and after, and two diff pages.
      expect(reads).toHaveLength(4);
      for (const body of reads) expect(body).toMatchObject({ account_id: "acct_1" });

      const other = guideKey(repo, 7, source);
      const refused = vi.fn(async (): Promise<ResponseBody> => {
        throw new Error("no access");
      });
      await writeGuide({ request: refused }, repo, 7, source, writer);
      const { result, rerender } = renderHook((key: string) => useGuide(key), {
        initialProps: other,
      });
      expect(result.current.guide).toBeFalsy();
      expect(result.current.work?.state).toBe("failed");
      rerender(GUIDE);
      expect(result.current.guide).toBeTruthy();
      expect(result.current.work).toBeFalsy();
    },
  );

  it("says why the pull request could not be read, and nothing of a model that failed", async () => {
    const readFailed = vi.fn();
    const refusal = new Error("no access");
    const refused = { request: vi.fn(() => Promise.reject(refusal)) };
    await writeGuide(refused, repo, 7, local, writer, undefined, readFailed);
    expect(readFailed.mock.calls).toEqual([[refusal]]);

    const { client } = serve(["one"]);
    const model = {
      request: vi.fn((body: ClientRequest) =>
        body.type === "enhance_prompt" ? Promise.reject(refusal) : client.request(body),
      ),
    };
    await writeGuide(model, repo, 7, local, writer, undefined, readFailed);
    expect(readFailed).toHaveBeenCalledTimes(1);
  });

  it.each([otherAccount, elsewhere])(
    "allows a concurrent guide for $machine / $accountId",
    async (source) => {
      let answer: (body: ResponseBody) => void = () => undefined;
      const slow = {
        request: vi.fn(
          () =>
            new Promise<ResponseBody>((resolve) => {
              answer = resolve;
            }),
        ),
      };
      const first = writeGuide(slow, repo, 7, local, writer);
      await writeGuide(serve(["two"]).client, repo, 7, source, writer);
      // The first read answers late with something unusable.
      answer({ type: "ack" });
      await first;
      expect(stored()).toBeUndefined();
      expect(stored(guideKey(repo, 7, source))).toMatchObject({ head: "two" });
    },
  );

  it("does not reuse guides saved without a computer or account", async () => {
    await writeGuide(serve(["one"]).client, repo, 7, local, writer);
    const guide = stored();
    if (!guide) throw new Error("Missing guide");
    const legacy = { [KEY]: guide, [`${KEY} acct_1`]: guide };
    window.localStorage.setItem(GUIDES_KEY, JSON.stringify(legacy));
    reloadGuides();
    const { result } = renderHook(() => useGuide(GUIDE));
    expect(result.current.guide).toBeFalsy();
  });

  it("keeps the twenty newest guides", async () => {
    await writeGuide(serve(["one"]).client, repo, 7, local, writer);
    const guide = stored();
    if (!guide) throw new Error("no guide was stored");
    for (let index = 0; index < 25; index += 1) saveGuide(`pr-${index}`, { ...guide, at: index });
    const kept = parseGuides(window.localStorage.getItem(GUIDES_KEY));
    expect(Object.keys(kept)).toHaveLength(20);
    expect(kept[GUIDE]).toBeDefined();
    expect(kept["pr-0"]).toBeUndefined();
  });
});
