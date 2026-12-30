// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { threadSummary as thread } from "@/test/threadSummary";
import { matchesQuery } from "./inbox";
import { parseSearchQuery, threadMatches, threadSearchFields } from "./threadSearch";
import {
  clearSearchHistory,
  findTextForHit,
  readSearchHistory,
  rememberQuery,
  rememberSearch,
  resetSearchHistoryCache,
  searchThreads,
  targetOfHit,
} from "./threadSearchHits";

describe("parseSearchQuery", () => {
  it("splits words and quoted phrases, folding case", () => {
    expect(parseSearchQuery('Fix "Login Page"  now')).toEqual({
      words: ["fix", "now"],
      phrases: ["login page"],
    });
  });

  it("runs an unclosed quote to the end and accepts typographic quotes", () => {
    expect(parseSearchQuery('"fix the')).toEqual({ words: [], phrases: ["fix the"] });
    expect(parseSearchQuery("“exact words”")).toEqual({ words: [], phrases: ["exact words"] });
  });

  it("drops accents on Latin letters only", () => {
    expect(parseSearchQuery("Configuración").words).toEqual(["configuracion"]);
  });
});

describe("threadMatches", () => {
  const base = thread({
    title: "Fix the login page",
    branch: "feat/oauth-callback",
    workspace_path: "/work/rein/.worktrees/w1",
    project_path: "/work/rein",
  });

  it("needs every word, in any order and any field", () => {
    expect(threadMatches(base, parseSearchQuery("login fix"))).toBe(true);
    expect(threadMatches(base, parseSearchQuery("login oauth"))).toBe(true);
    expect(threadMatches(base, parseSearchQuery("login signup"))).toBe(false);
  });

  it("matches a quoted phrase only with its words together", () => {
    expect(threadMatches(base, parseSearchQuery('"login page"'))).toBe(true);
    expect(threadMatches(base, parseSearchQuery('"fix login"'))).toBe(false);
  });

  it("finds a thread by its branch, project and host name", () => {
    expect(threadMatches(base, parseSearchQuery("oauth-callback"))).toBe(true);
    expect(threadMatches(base, parseSearchQuery("rein"))).toBe(true);
    expect(threadMatches(base, parseSearchQuery("build box"), "Build box")).toBe(true);
    expect(threadMatches(base, parseSearchQuery("build box"))).toBe(false);
  });

  it("folds a thread's fields once, until its summary or its host's name changes", () => {
    const fields = threadSearchFields(base, "Build box");
    expect(threadSearchFields(base, "Build box")).toBe(fields);
    expect(threadSearchFields(base, "Laptop").rest).toContain("laptop");
    expect(threadSearchFields({ ...base, title: "New name" }, "Laptop").title).toBe("new name");
  });

  it("does not let a phrase span two fields", () => {
    expect(threadMatches(base, parseSearchQuery('"page feat"'))).toBe(false);
  });

  it("is what the list filter uses", () => {
    expect(matchesQuery(base, '"login page" oauth')).toBe(true);
    expect(matchesQuery(base, "   ")).toBe(true);
  });
});

describe("searchThreads", () => {
  it("finds every thread, not only recent ones, title matches first", () => {
    const threads = Array.from({ length: 30 }, (_, index) =>
      thread({
        thread_id: `t${index}`,
        title: index === 29 ? "Old deploy notes" : `Thread ${index}`,
        ...(index === 3 ? { branch: "deploy-fix" } : {}),
        last_activity: new Date(Date.UTC(2026, 0, 1, 0, index)).toISOString(),
      }),
    );
    // The oldest by activity still turns up, and its title match outranks
    // a newer thread that matches only by branch.
    const found = searchThreads(threads, "deploy").map((item) => item.thread_id);
    expect(found).toEqual(["t29", "t3"]);
  });

  it("orders equal matches by most recent activity and leaves out subagents", () => {
    const threads = [
      thread({ thread_id: "a", title: "Bug one", last_activity: "2026-01-01T00:00:00Z" }),
      thread({ thread_id: "b", title: "Bug two", last_activity: "2026-01-02T00:00:00Z" }),
      thread({ thread_id: "c", title: "Bug child", parent_thread_id: "b" }),
    ];
    expect(searchThreads(threads, "bug").map((item) => item.thread_id)).toEqual(["b", "a"]);
  });
});

describe("findTextForHit", () => {
  it("drops quote syntax so find opens on a literal match", () => {
    expect(findTextForHit('"login page"', "…the Login page is broken…")).toBe("login page");
    expect(findTextForHit("“login page”", "the login page")).toBe("login page");
  });

  it("uses the words as typed when they occur together", () => {
    expect(findTextForHit("login page", "fix the login page now")).toBe("login page");
  });

  it("falls back to the first term present when the words are apart", () => {
    // Words in any order match the search, but find wants one literal string.
    expect(findTextForHit("page login", "the login form, then the next page")).toBe("page");
    expect(findTextForHit('deploy "staging box"', "on the staging box today")).toBe("staging box");
    expect(findTextForHit("Configuracion", "Abre la Configuración")).toBe("configuracion");
  });
});

describe("recent searches", () => {
  beforeEach(() => {
    window.localStorage.clear();
    resetSearchHistoryCache();
  });

  it("puts the newest first without repeats and keeps eight", () => {
    let history: string[] = [];
    for (let index = 0; index < 10; index += 1) history = rememberQuery(history, `q${index}`);
    history = rememberQuery(history, "  Q5 ");
    expect(history[0]).toBe("Q5");
    expect(history).toHaveLength(8);
    expect(history.filter((entry) => entry.toLowerCase() === "q5")).toHaveLength(1);
  });

  it("does not write back what another window cleared", () => {
    rememberSearch("deploy");
    window.localStorage.removeItem("rein.threadSearchHistory");
    window.dispatchEvent(new StorageEvent("storage", { key: "rein.threadSearchHistory" }));
    rememberSearch("release");
    expect(readSearchHistory()).toEqual(["release"]);
  });

  it("are not mixed with the next account's by a window left open across a sign-out", async () => {
    const openWindow = async () => {
      vi.resetModules();
      return {
        ...(await import("./searchHistory")),
        ...(await import("./store/cache/instance")),
      };
    };
    const old = await openWindow();
    old.rememberSearch("the merger");
    const other = await openWindow();
    await other.forgetSavedThreads();
    other.clearSearchHistory();
    other.rememberSearch("holiday");
    // The old window still shows its results, and one of them is opened.
    old.rememberSearch("the merger");
    expect(old.readSearchHistory()).toEqual([]);
    expect((await openWindow()).readSearchHistory()).toEqual(["holiday"]);

    // A list written at the very moment of the sign-out is nobody's after it.
    const late = { after: null, searches: ["the merger"] };
    window.localStorage.setItem("rein.threadSearchHistory", JSON.stringify(late));
    expect((await openWindow()).readSearchHistory()).toEqual([]);
  });

  it("are not taken over from an older build, whose list does not say whose it is", () => {
    // Somebody may have signed out there, and somebody else in, without a trace.
    window.localStorage.setItem("rein.threadSearchHistory", JSON.stringify(["the merger"]));
    resetSearchHistoryCache();
    expect(readSearchHistory()).toEqual([]);
    expect(window.localStorage.getItem("rein.threadSearchHistory")).toBeNull();
  });

  it("persists per device and survives broken storage", () => {
    rememberSearch("deploy");
    resetSearchHistoryCache();
    expect(readSearchHistory()).toEqual(["deploy"]);
    window.localStorage.setItem("rein.threadSearchHistory", "{not json");
    resetSearchHistoryCache();
    expect(readSearchHistory()).toEqual([]);
    clearSearchHistory();
    expect(readSearchHistory()).toEqual([]);
  });
});

describe("targetOfHit (ADR-314)", () => {
  const hit = { thread_id: "t1", kind: "message" as const, snippet: "fix the login page" };

  it("names the message, and nothing for a daemon that does not", () => {
    expect(targetOfHit("login", { ...hit, turn_id: "u4", item_id: "m6" })).toMatchObject({
      turnId: "u4",
      itemId: "m6",
      quote: hit.snippet,
    });
    expect(targetOfHit("login", hit)).toBeUndefined();
    expect(targetOfHit("login", { ...hit, turn_id: "u4" })).toBeUndefined();
  });

  it("ends with the words of a phrase, which a line break may part", () => {
    const target = targetOfHit('"login page"', { ...hit, turn_id: "u4", item_id: "m6" });
    expect(target?.terms).toEqual(["login page", "login page", "login", "page"]);
    // The longest says most, wherever it stands.
    const parted = targetOfHit('"of the deployment"', { ...hit, turn_id: "u4", item_id: "m6" });
    expect(parted?.terms.slice(2)).toEqual(["deployment", "the", "of"]);
  });
});
