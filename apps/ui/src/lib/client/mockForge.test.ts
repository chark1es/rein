import { describe, expect, it } from "vitest";

import type { ClientRequest, ForgePrStack, ForgeStackPin, ResponseBody } from "@/gen";

import { MockForge } from "./mockForge";

const titles: Record<string, string> = {
  thr_a: "Fix flaky auth test",
  thr_b: "Ship relay retry with backoff",
  thr_c: "Audit dependency tree",
};

function call(forge: MockForge, request: ClientRequest): ResponseBody {
  let answer: ResponseBody | null = null;
  const handled = forge.handle(request as { type: string }, {
    ok: (body) => {
      answer = body;
    },
    err: (code, message, hint) => {
      throw new Error(`${code}: ${message} ${hint ?? ""}`);
    },
    later: () => undefined,
    transient: () => undefined,
    threadTitle: (threadId) => titles[threadId] ?? null,
  });
  if (!handled || !answer) throw new Error(`the mock did not answer ${request.type}`);
  return answer;
}

const repo = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "rein",
  repo: "api",
};

describe("the dev mock's thread pull request links", () => {
  it("lists, links, watches, unlinks and reverse-lists the same PR data", () => {
    const forge = new MockForge();

    const seeded = call(forge, { type: "list_thread_pull_requests", thread_id: "thr_a" });
    if (seeded.type !== "thread_pull_requests") throw new Error(seeded.type);
    expect(seeded.pulls).toHaveLength(1);
    expect(seeded.pulls[0]?.number).toBe(482);
    expect(seeded.pulls[0]?.watching).toBe(true);
    expect(seeded.pulls[0]?.summary?.title).toBe("Fix flaky auth test");

    const linked = call(forge, {
      type: "link_pull_request",
      thread_id: "thr_c",
      account_id: null,
      repo,
      number: 476,
    });
    if (linked.type !== "thread_pull_request") throw new Error(linked.type);
    expect(linked.pull.number).toBe(476);
    expect(linked.pull.watching).toBe(false);

    expect(
      call(forge, {
        type: "watch_pull_request",
        thread_id: "thr_c",
        repo,
        number: 476,
      }).type,
    ).toBe("ack");
    const watched = call(forge, { type: "list_thread_pull_requests", thread_id: "thr_c" });
    if (watched.type !== "thread_pull_requests") throw new Error(watched.type);
    expect(watched.pulls[0]?.watching).toBe(true);

    const reverse = call(forge, { type: "list_pr_threads", repo, number: 476 });
    if (reverse.type !== "pr_threads") throw new Error(reverse.type);
    expect(reverse.threads).toEqual([
      {
        thread_id: "thr_c",
        title: "Audit dependency tree",
        watching: true,
      },
    ]);

    expect(
      call(forge, {
        type: "unwatch_pull_request",
        thread_id: "thr_c",
        repo,
        number: 476,
      }).type,
    ).toBe("ack");
    const stopped = call(forge, { type: "list_thread_pull_requests", thread_id: "thr_c" });
    if (stopped.type !== "thread_pull_requests") throw new Error(stopped.type);
    expect(stopped.pulls[0]?.watching).toBe(false);

    expect(
      call(forge, {
        type: "unlink_pull_request",
        thread_id: "thr_c",
        repo,
        number: 476,
      }).type,
    ).toBe("ack");
    const unlinked = call(forge, { type: "list_thread_pull_requests", thread_id: "thr_c" });
    if (unlinked.type !== "thread_pull_requests") throw new Error(unlinked.type);
    expect(unlinked.pulls).toEqual([]);
    const gone = call(forge, { type: "list_pr_threads", repo, number: 476 });
    if (gone.type !== "pr_threads") throw new Error(gone.type);
    expect(gone.threads).toEqual([]);
  });
});

describe("the dev mock's stacked pull requests", () => {
  const read = (forge: MockForge, number: number): ForgePrStack => {
    const answer = call(forge, { type: "forge_get_pr_stack", account_id: null, repo, number });
    if (answer.type !== "forge_pr_stack") throw new Error(answer.type);
    return answer.stack;
  };
  const pinsOf = (stack: ForgePrStack): ForgeStackPin[] =>
    stack.layers.map(({ number, head_sha, base_branch }) => ({ number, head_sha, base_branch }));
  const change = (forge: MockForge, request: ClientRequest) => {
    const answer = call(forge, request);
    if (answer.type !== "forge_pr_stack_changed") throw new Error(answer.type);
    return answer.outcome;
  };
  const merge = (forge: MockForge, pins: ForgeStackPin[]) =>
    change(forge, {
      type: "forge_merge_pr_stack",
      account_id: null,
      repo,
      base_branch: "main",
      pins,
      method: "squash",
    });
  const restack = (forge: MockForge, number: number, pins: ForgeStackPin[]) =>
    change(forge, {
      type: "forge_restack_prs",
      account_id: null,
      repo,
      number,
      base_branch: "main",
      pins,
    });
  const act = (forge: MockForge, number: number, action: "merge" | "convert_to_draft") =>
    call(forge, {
      type: "forge_apply_pr_lifecycle",
      account_id: null,
      repo,
      number,
      expected_head: read(forge, number).layers.find((layer) => layer.number === number)
        ?.head_sha as string,
      action: action === "merge" ? { type: "merge", method: "squash" } : { type: action },
    });

  it("reads the same stack from every layer, and a lone pull request as one", () => {
    const forge = new MockForge();
    for (const number of [476, 477, 478]) {
      const stack = read(forge, number);
      expect(stack.base_branch).toBe("main");
      expect(stack.layers.map(({ number: n, parent, behind }) => [n, parent, behind])).toEqual([
        [476, null, false],
        [477, 476, false],
        [478, 477, true],
      ]);
    }
    expect(read(forge, 482).layers).toHaveLength(1);
    expect(() => read(forge, 999)).toThrow(/^unsupported/);
  });

  it("restacks only what is behind, and refuses the old pins after that", () => {
    const forge = new MockForge();
    const pins = pinsOf(read(forge, 476));
    const done = restack(forge, 476, pins);
    expect(done.steps.map((step) => step.status)).toEqual(["unchanged", "unchanged", "done"]);
    const after = read(forge, 478);
    expect(after.layers[2]).toMatchObject({ behind: false, head_sha: done.steps[2]?.commit });
    expect(() => restack(forge, 476, pins)).toThrow(/^conflict: #478 has new commits/);
    expect(() => restack(forge, 476, pinsOf(after).slice(0, 2))).toThrow(/#478 was added/);
  });

  it("merges the bottom layers and moves the rest onto the base branch", () => {
    const forge = new MockForge();
    const done = merge(forge, pinsOf(read(forge, 476)).slice(0, 2));
    expect(done).toMatchObject({ complete: true, action: "merge" });
    expect(done.steps.map((step) => step.status)).toEqual(["done", "done"]);
    const rest = read(forge, 478);
    expect(rest.merged_base).toBeNull();
    expect(rest.layers).toMatchObject([
      { number: 478, base_branch: "main", parent: null, behind: true },
    ]);
    const listed = call(forge, {
      type: "forge_list_prs",
      account_id: null,
      repo,
      filter: { type: "open" },
      page: 1,
    });
    if (listed.type !== "forge_prs") throw new Error(listed.type);
    expect(listed.prs.map((pr) => pr.number)).toEqual([482, 479, 478]);
  });

  it("changes nothing for a draft layer or a skipped one", () => {
    const forge = new MockForge();
    const pins = pinsOf(read(forge, 476));
    expect(() => merge(forge, pins.slice(1))).toThrow(/does not sit directly on main/);
    act(forge, 478, "convert_to_draft");
    expect(() => merge(forge, pins)).toThrow(/#478 is a draft/);
    expect(read(forge, 476).layers).toHaveLength(3);
  });

  it("asks for a restack once the layer below was merged on its own", () => {
    const forge = new MockForge();
    act(forge, 476, "merge");
    const left = read(forge, 477);
    expect(left).toMatchObject({ base_branch: "main", merged_base: 476 });
    expect(() => merge(forge, pinsOf(left).slice(0, 1))).toThrow(/restack first/);
    restack(forge, 477, pinsOf(left));
    const fixed = read(forge, 477);
    expect(fixed.merged_base).toBeNull();
    expect(fixed.layers.map((layer) => [layer.base_branch, layer.behind])).toEqual([
      ["main", false],
      ["mara/drop-unused-deps", false],
    ]);
  });
});

describe("the dev mock's re-run", () => {
  const rerun = (forge: MockForge, expected_head?: string) =>
    call(forge, {
      type: "forge_rerun_checks",
      account_id: null,
      repo,
      number: 482,
      ...(expected_head === undefined ? {} : { expected_head }),
    });

  it("runs nothing for a commit that is not the newest, as the daemon", () => {
    const forge = new MockForge();
    const read = rerun(forge);
    if (read.type !== "forge_checks") throw new Error(read.type);
    expect(rerun(forge, read.checks.head_sha).type).toBe("forge_checks");
    expect(() => rerun(forge, "0".repeat(40))).toThrow(/^conflict/);
  });
});
