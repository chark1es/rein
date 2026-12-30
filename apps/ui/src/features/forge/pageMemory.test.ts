import { describe, expect, it, vi } from "vitest";
import type { ForgeAccount, ForgeFileDiff, ForgePullRequest, ForgeRepoRef } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { type DetailMemory, listKey, MAX_DETAILS, MAX_PATCH_CHARS, prMemory } from "./pageMemory";
import { prPlace } from "./prWrites";
import { AHEAD_MS, ReadAhead } from "./readAhead";
import { repoKey } from "./route/choice";

const client = () => ({}) as ReinClient;
const account = (scopes: string[]) => ({ account_id: "a", scopes }) as unknown as ForgeAccount;
const detail = (chars = 0): DetailMemory => ({
  pr: {} as ForgePullRequest,
  comments: null,
  checks: null,
  commits: null,
  diff: {
    page: {} as never,
    files: [{ path: "a", patch: "x".repeat(chars) } as ForgeFileDiff],
  },
});

describe("what the page remembers", () => {
  it("belongs to one client on one computer", () => {
    const one = client();
    const here = { machine: "local", host: "h1" };
    const memory = prMemory(one, here);
    expect(prMemory(one)).toBe(memory);
    expect(prMemory(one, here)).toBe(memory);
    expect(prMemory(client(), here)).not.toBe(memory);
    // Another daemon at the same address.
    expect(prMemory(one, { machine: "local", host: "h2" })).not.toBe(memory);
  });

  it("is not another computer's, though the host is still the last one's", () => {
    const one = client();
    const memory = prMemory(one);
    // Read while it was not in front: the same client, so the same computer.
    expect(prMemory(one, { machine: null, host: null })).toBe(memory);
    expect(prMemory(one, { machine: null, host: "h1" })).toBe(memory);
    expect(prMemory(one, { machine: "studio", host: "h1" })).not.toBe(memory);
  });

  it("goes when an account may do something else, and stays when nothing changed", () => {
    const memory = prMemory(client());
    const first = memory.keepAccess({ accounts: [account(["repo"])], capabilities: [] });
    memory.keepList("k", { prs: [], pages: 1, hasMore: false });
    memory.keepDetail("p", detail());
    expect(memory.keepAccess({ accounts: [account(["repo"])], capabilities: [] })).toBe(first);
    expect(memory.lists.get("k")).toBeDefined();
    memory.keepAccess({ accounts: [account([])], capabilities: [] });
    expect(memory.lists.get("k")).toBeUndefined();
    expect(memory.detail("p")).toBeNull();
  });

  it("forgets one account's repository, and only that", () => {
    const memory = prMemory(client());
    const repo = (name: string) =>
      ({ forge: "github", base_url: "https://github.com", owner: "acme", repo: name }) as const;
    const list = (account: string, name: string) => listKey(account, repoKey(repo(name)), ["open"]);
    const all: [string, string][] = [
      ["a", "widget"],
      ["b", "widget"],
      ["a", "gadget"],
      // Another repository whose name starts the same.
      ["a", "widget-two"],
    ];
    for (const [account, name] of all) {
      memory.keepList(list(account, name), { prs: [], pages: 1, hasMore: false });
      memory.keepDetail(prPlace(null, account, repo(name), 7), detail());
    }
    memory.forgetRepo("a", repo("widget"));
    expect(all.map(([a, n]) => memory.lists.get(list(a, n)) !== undefined)).toEqual([
      false,
      true,
      true,
      true,
    ]);
    expect(all.map(([a, n]) => memory.detail(prPlace(null, a, repo(n), 7)) !== null)).toEqual([
      false,
      true,
      true,
      true,
    ]);
  });

  it("keeps a bounded number of pull requests, and of patches", () => {
    const memory = prMemory(client());
    for (let n = 0; n <= MAX_DETAILS; n += 1) memory.keepDetail(`p${n}`, detail());
    expect(memory.detail("p0")).toBeNull();
    memory.keepDetail("big", detail(MAX_PATCH_CHARS));
    memory.keepDetail("next", detail(10));
    expect(memory.detail("next")?.diff).not.toBeNull();
    expect(memory.detail("big")?.diff).toBeNull();
    expect(memory.detail("big")?.pr).toBeDefined();
  });
});

describe("a refusal nobody waits for any more", () => {
  const repo = (name: string) =>
    ({ forge: "github", base_url: "https://github.com", owner: "acme", repo: name }) as const;
  const at = (name: string) => listKey("a", repoKey(repo(name)), ["open"]);

  it("takes its own repository along, though another one was refused meanwhile", () => {
    const memory = prMemory(client());
    for (const name of ["one", "two"]) {
      memory.keepList(at(name), { prs: [], pages: 1, hasMore: false });
    }
    const asked = memory.era;
    memory.forgetRepo("a", repo("two"));
    expect(memory.lists.get(at("one"))).toBeDefined();
    expect(memory.forgetLate(asked, "a", repo("one"))).toBe(true);
    expect(memory.lists.get(at("one"))).toBeUndefined();
    // Said twice of what was asked for once, and of what went with everything else.
    expect(memory.forgetLate(asked, "a", repo("one"))).toBe(false);
    expect(memory.forgetLate(asked, "a", repo("two"))).toBe(false);
    const later = memory.era;
    memory.forgetRead();
    expect(memory.forgetLate(later, "a", repo("three"))).toBe(false);
  });
});

describe("a page on screen while a read of an earlier visit is refused", () => {
  const repo = { forge: "github", base_url: "https://github.com", owner: "acme", repo: "one" };

  it("is told once for each time that its own reads stop counting", () => {
    const memory = prMemory(client());
    const again = vi.fn();
    memory.onLateEra.add(again);
    const asked = memory.era;
    memory.forgetLate(asked, "a", repo as ForgeRepoRef);
    memory.forgetLate(asked, "a", repo as ForgeRepoRef);
    expect(again).toHaveBeenCalledTimes(1);
    // The accounts themselves, asked for by two visits before this one.
    memory.forgetLateAccess(asked);
    memory.forgetLateAccess(asked);
    expect(again).toHaveBeenCalledTimes(2);
    expect(memory.access).toBeNull();
  });
});

describe("reading ahead", () => {
  const flush = async () => {
    for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
  };

  it("runs one read at a time, then only the last one asked for", async () => {
    const ahead = new ReadAhead<string>();
    let end: (value: string) => void = () => undefined;
    const reads = vi.fn(
      (key: string) =>
        new Promise<string>((resolve) => {
          end = () => resolve(key);
        }),
    );
    for (const key of ["a", "b", "c"]) ahead.start(key, () => reads(key));
    expect(reads.mock.calls).toEqual([["a"]]);
    end("a");
    await flush();
    expect(reads.mock.calls).toEqual([["a"], ["c"]]);
  });

  it("says why a read ended that no page took over, and leaves the others to their page", async () => {
    const ahead = new ReadAhead<string>();
    const failed = vi.fn();
    const start = (key: string) =>
      ahead.start(key, () => Promise.reject(new Error(`${key} is refused`)), failed);
    start("a");
    const taken = ahead.take("a");
    await expect(taken).rejects.toThrow("a is refused");
    await flush();
    expect(failed).not.toHaveBeenCalled();
    start("b");
    start("c");
    await flush();
    await flush();
    expect(failed.mock.calls.map(([cause]) => cause.message)).toEqual([
      "b is refused",
      "c is refused",
    ]);
  });

  it("says why a read ended that was dropped before anybody took it over", async () => {
    const ahead = new ReadAhead<string>();
    const failed = vi.fn();
    ahead.start("a", () => Promise.reject(new Error("refused")), failed);
    // Another repository was refused, and every read on its way is dropped.
    ahead.clear();
    await flush();
    expect(failed).toHaveBeenCalledTimes(1);
  });

  it("gives a read once, while it is recent, and not after a change", async () => {
    vi.useFakeTimers();
    try {
      const ahead = new ReadAhead<string>();
      const start = (key: string) => ahead.start(key, async () => key);
      start("a");
      await flush();
      await expect(ahead.take("a")).resolves.toBe("a");
      expect(ahead.take("a")).toBeNull();
      start("b");
      await flush();
      ahead.forget("b");
      expect(ahead.take("b")).toBeNull();
      start("c");
      await flush();
      vi.advanceTimersByTime(AHEAD_MS);
      expect(ahead.take("c")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });
});
