// @vitest-environment jsdom

import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ForgeFileDiff } from "@/gen";
import { noteAccountRemoved, noteAccountsAdded } from "../removedAccounts";
import { prKey } from "../review/key";
import {
  asLineComment,
  type DraftComment,
  forgetReviews,
  missingFrom,
  parseReviews,
  placeOf,
  REVIEWS_KEY,
  reloadReviews,
  reviewsIn,
  unclaimedReviews,
  useDraftReview,
} from "./draftReview";

const OLD = "1".repeat(40);
const NEW = "2".repeat(40);

const file: ForgeFileDiff = {
  path: "a.ts",
  previous_path: null,
  status: "modified",
  additions: 1,
  deletions: 1,
  patch: "@@ -1,2 +1,2 @@\n keep\n-before\n+after",
  binary: false,
  truncated: false,
};

const github = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};
const comment: Omit<DraftComment, "id"> = {
  path: "a.ts",
  previousPath: null,
  oldLine: null,
  newLine: 2,
  line: "after",
  head: OLD,
  body: " Why? ",
};
const drafted: DraftComment = { ...comment, id: "d1" };

afterEach(() => {
  window.localStorage.clear();
  reloadReviews();
});

describe("a started review", () => {
  it("survives a reload, one per pull request, and goes when it is empty", () => {
    const { result, rerender } = renderHook(({ key }) => useDraftReview(key), {
      initialProps: { key: "a#1" },
    });
    act(() => result.current.add(comment));
    act(() => result.current.setSummary("Nearly"));
    act(() => reloadReviews());
    expect(result.current.review).toMatchObject({ summary: "Nearly", comments: [comment] });

    rerender({ key: "a#2" });
    expect(result.current.review.comments).toEqual([]);

    rerender({ key: "a#1" });
    act(() => result.current.submitted(result.current.review));
    expect(window.localStorage.getItem(REVIEWS_KEY)).toBe("{}");
  });

  it("keeps what was written after it was sent", () => {
    const { result } = renderHook(() => useDraftReview("a#1", "acct_1"));
    act(() => result.current.add(comment));
    act(() => result.current.setSummary("First"));
    const sent = result.current.review;
    act(() => result.current.add({ ...comment, body: "Later" }));
    act(() => result.current.edit(sent.comments[0]?.id ?? "", "Changed since"));
    act(() => result.current.setSummary("Second"));
    act(() => result.current.submitted(sent));
    expect(result.current.review.comments.map(({ body }) => body)).toEqual([
      "Changed since",
      "Later",
    ]);
    expect(result.current.review.summary).toBe("Second");
    act(() => result.current.submitted(result.current.review));
    expect(result.current.review.comments).toEqual([]);
  });

  it("goes with the account that started it", () => {
    const { result } = renderHook(() => useDraftReview("a#1", "acct_1"));
    act(() => result.current.add(comment));
    act(() => forgetReviews("acct_2"));
    expect(result.current.review.comments).toHaveLength(1);
    act(() => forgetReviews("acct_1"));
    expect(result.current.review.comments).toEqual([]);
  });

  it("is one account's: another one neither reads nor submits it", () => {
    const mine = renderHook(() => useDraftReview("a#1", "acct_1")).result;
    const theirs = renderHook(() => useDraftReview("a#1", "acct_2")).result;
    act(() => mine.current.add(comment));
    act(() => mine.current.setSummary("Mine"));
    expect(theirs.current.review).toMatchObject({ summary: "", comments: [] });
    act(() => theirs.current.setSummary("Theirs"));
    expect(mine.current.review.summary).toBe("Mine");
    act(() => forgetReviews("acct_1"));
    expect(theirs.current.review.summary).toBe("Theirs");
  });

  it("is not written over the others while storage does not say which it has", () => {
    const pulls = [prKey(github, 7), prKey(github, 8)];
    const [mine, other] = pulls.map(
      (pull) => renderHook(() => useDraftReview(pull, "acct_1")).result,
    );
    act(() => other?.current.setSummary("Of another pull request"));
    const busy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("the disk is busy");
    });
    act(() => reloadReviews());
    let isAdded = true;
    act(() => {
      isAdded = mine?.current.add(comment) ?? true;
    });
    expect(isAdded).toBe(false);
    expect(mine?.current.review.comments).toEqual([]);
    // Kept until the reload at the person's word, it is changed under the name it got.
    act(() => void mine?.current.add(comment, true));
    const id = mine?.current.review.comments[0]?.id ?? "";
    act(() => void mine?.current.edit(id, "Why not?", true));
    busy.mockRestore();
    expect(window.localStorage.getItem(REVIEWS_KEY)).toContain("Of another pull request");
    act(() => mine?.current.setSummary("Mine"));
    expect(mine?.current.review).toMatchObject({
      summary: "Mine",
      comments: [{ id, body: "Why not?" }],
    });
    expect(other?.current.review.summary).toBe("Of another pull request");
    act(() => reloadReviews());
    expect(mine?.current.review.comments).toHaveLength(1);
    expect(other?.current.review.summary).toBe("Of another pull request");
  });

  it("goes beside what another window saved while storage refused it", () => {
    const pull = prKey(github, 7);
    const mine = renderHook(() => useDraftReview(pull, "acct_1")).result;
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    act(() => mine.current.setSummary("Refused at first"));
    expect(mine.current.review.summary).toBe("Refused at first");
    full.mockRestore();
    // The other window's event has not come yet.
    const theirs = JSON.stringify(["acct_1", prKey(github, 8)]);
    const saved = { at: 5, summary: "Of the other window", comments: [] };
    window.localStorage.setItem(REVIEWS_KEY, JSON.stringify({ [theirs]: saved }));
    // Asked before the page goes, which is a try as well.
    window.dispatchEvent(new Event("beforeunload", { cancelable: true }));
    const stored = parseReviews(window.localStorage.getItem(REVIEWS_KEY));
    expect(
      Object.values(stored)
        .map(({ summary }) => summary)
        .sort(),
    ).toEqual(["Of the other window", "Refused at first"]);
  });

  it("keeps a changed comment that waits when another window submits the old one", () => {
    const pull = prKey(github, 21);
    const { result } = renderHook(() => useDraftReview(pull, "acct_1"));
    act(() => void result.current.add(comment));
    const id = result.current.review.comments[0]?.id ?? "";
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    act(() => void result.current.edit(id, "Said better", true));
    full.mockRestore();
    // The other window's review went to the forge as it was.
    window.localStorage.setItem(REVIEWS_KEY, "{}");
    window.dispatchEvent(new Event("pagehide"));
    act(() => reloadReviews());
    expect(result.current.review.comments).toEqual([{ ...comment, id, body: "Said better" }]);
    // Sent as it is now, it goes like any other.
    act(() => result.current.submitted(result.current.review));
    expect(result.current.review.comments).toEqual([]);
  });

  it("keeps the words another window gave a comment and a summary, when a refused discard runs", () => {
    const pull = prKey(github, 31);
    const { result } = renderHook(() => useDraftReview(pull, "acct_1"));
    act(() => void result.current.add({ ...comment, body: "Taken out here" }));
    act(() => void result.current.add({ ...comment, body: "Taken out as well" }));
    act(() => result.current.setSummary("Summary to discard"));
    const [first, second] = result.current.review.comments;
    if (!first || !second) throw new Error("no comments");
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    act(() => result.current.remove(first.id));
    act(() => result.current.remove(second.id));
    act(() => reviewsIn("acct_1", github, 31)[0]?.clearSummary());
    expect(result.current.review.comments).toEqual([]);
    full.mockRestore();
    const theirs = {
      at: 5,
      summary: "Summary written there",
      comments: [{ ...first, body: "Written there since" }, second],
    };
    const key = JSON.stringify(["acct_1", pull]);
    window.localStorage.setItem(REVIEWS_KEY, JSON.stringify({ [key]: theirs }));
    window.dispatchEvent(new Event("pagehide"));
    act(() => reloadReviews());
    expect(result.current.review).toMatchObject({
      summary: "Summary written there",
      comments: [{ id: first.id, body: "Written there since" }],
    });
    expect(result.current.review.comments).toHaveLength(1);
  });

  /** Runs `late` while storage refuses it, and then stores what another window has by then. */
  const lateBeside = (
    pull: string,
    theirs: (now: ReturnType<typeof stored>) => object,
    late: () => void,
  ) => {
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    late();
    full.mockRestore();
    const key = JSON.stringify(["acct_1", pull]);
    window.localStorage.setItem(REVIEWS_KEY, JSON.stringify({ [key]: theirs(stored(pull)) }));
    window.dispatchEvent(new Event("pagehide"));
    act(() => reloadReviews());
  };
  const stored = (pull: string) =>
    parseReviews(window.localStorage.getItem(REVIEWS_KEY))[JSON.stringify(["acct_1", pull])];

  it("keeps a summary typed late below the one another window wrote since", () => {
    const pull = prKey(github, 41);
    const { result } = renderHook(() => useDraftReview(pull, "acct_1"));
    act(() => result.current.setSummary("First"));
    lateBeside(
      pull,
      (now) => ({ ...now, summary: "Written there" }),
      () => {
        for (const text of ["F", "", "T", "Ty", "Typed here"]) {
          act(() => result.current.setSummary(text));
        }
      },
    );
    expect(result.current.review.summary).toBe("Written there\n\nTyped here");
    // Submitted as it is, nothing of it is left.
    act(() => result.current.submitted(result.current.review));
    expect(result.current.review.summary).toBe("");
  });

  it("takes no words of another window for its own because they say the same", () => {
    const pull = prKey(github, 45);
    const { result } = renderHook(() => useDraftReview(pull, "acct_1"));
    act(() => result.current.setSummary("Looks good"));
    lateBeside(
      pull,
      (now) => ({ ...now, summary: "Two questions.\n\nLooks good" }),
      () => act(() => result.current.setSummary("Not yet")),
    );
    expect(result.current.review.summary).toBe("Two questions.\n\nLooks good\n\nNot yet");
  });

  it("undoes no words another window gave a comment by a late edit, or its discard", () => {
    const pull = prKey(github, 42);
    const { result } = renderHook(() => useDraftReview(pull, "acct_1"));
    act(() => void result.current.add({ ...comment, body: "Before" }));
    const id = result.current.review.comments[0]?.id ?? "";
    const theirs = (body: string) => (now: ReturnType<typeof stored>) => ({
      ...now,
      comments: now?.comments.map((item) => ({ ...item, body })),
    });
    const bodies = () => result.current.review.comments.map(({ body }) => body);
    lateBeside(pull, theirs("Written there"), () => {
      act(() => void result.current.edit(id, "Edited", true));
      act(() => result.current.remove(id));
    });
    expect(bodies()).toEqual(["Written there"]);
    lateBeside(pull, theirs("Written there again"), () => {
      act(() => void result.current.edit(id, "Edited", true));
      act(() => void result.current.edit(id, "Edited twice", true));
    });
    expect(bodies()).toEqual(["Written there again", "Edited twice"]);
  });

  it("of an account another window removed does not come back with a late change", () => {
    const pull = prKey(github, 43);
    const { result } = renderHook(() => useDraftReview(pull, "acct_1"));
    const kept = renderHook(() => useDraftReview(pull, "acct_2")).result;
    act(() => void result.current.add(comment));
    const id = result.current.review.comments[0]?.id ?? "";
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    act(() => void result.current.edit(id, "Kept until the reload", true));
    act(() => kept.current.setSummary("Of another account"));
    full.mockRestore();
    window.localStorage.setItem(REVIEWS_KEY, "{}");
    window.localStorage.setItem("rein.forge.removed-accounts.v1", JSON.stringify(["acct_1"]));
    window.dispatchEvent(new Event("pagehide"));
    act(() => reloadReviews());
    expect(result.current.review.comments).toEqual([]);
    expect(kept.current.review.summary).toBe("Of another account");
  });

  it("is kept again for an account that was removed and comes back with its id", () => {
    const pull = prKey(github, 46);
    const { result } = renderHook(() => useDraftReview(pull, "acct_1"));
    act(() => noteAccountRemoved("acct_1"));
    act(() => void result.current.add(comment));
    expect(result.current.review.comments).toEqual([]);
    noteAccountsAdded([{ account_id: "acct_1" }]);
    act(() => expect(result.current.add(comment)).toBe(true));
    expect(result.current.review.comments).toMatchObject([comment]);
  });

  it("of an account that left goes also when storage answers only at the second look", () => {
    const { result } = renderHook(() => useDraftReview(prKey(github, 22), "acct_1"));
    act(() => result.current.setSummary("Private words"));
    const read = Storage.prototype.getItem;
    let refusals = Number.POSITIVE_INFINITY;
    const busy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string,
    ) {
      refusals -= 1;
      if (refusals >= 0) throw new Error("the disk is busy");
      return read.call(this, key);
    });
    act(() => reloadReviews());
    refusals = 1;
    act(() => forgetReviews("acct_1"));
    busy.mockRestore();
    window.dispatchEvent(new Event("pagehide"));
    expect(window.localStorage.getItem(REVIEWS_KEY)).toBe("{}");
  });

  it("has nothing to lose after an account without one left, though storage is full", () => {
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    act(() => forgetReviews("acct_nobody"));
    const leaving = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(leaving);
    expect(leaving.defaultPrevented).toBe(false);
    full.mockRestore();
  });

  it("of an account that left goes once storage can be read, when it could not then", () => {
    const { result } = renderHook(() => useDraftReview(prKey(github, 7), "acct_1"));
    act(() => result.current.setSummary("Theirs"));
    const busy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("the disk is busy");
    });
    act(() => forgetReviews("acct_1"));
    busy.mockRestore();
    window.dispatchEvent(new Event("pagehide"));
    expect(window.localStorage.getItem(REVIEWS_KEY)).toBe("{}");
  });

  it("from before that shows no words until somebody says whose it is", () => {
    const pull = prKey(github, 7);
    const old = { at: 1, summary: "Old words", comments: [drafted] };
    window.localStorage.setItem(REVIEWS_KEY, JSON.stringify({ [pull]: old }));
    act(() => reloadReviews());
    const mine = renderHook(() => useDraftReview(pull, "acct_1")).result;
    act(() => mine.current.setSummary("New words"));
    expect(reviewsIn("acct_1", github, 7).map(({ review }) => review.summary)).toEqual([
      "New words",
    ]);
    expect(unclaimedReviews(github, null)).toHaveLength(1);
    act(() => unclaimedReviews(github, 7)[0]?.claim("acct_1"));
    expect(mine.current.review.summary).toBe("New words\n\nOld words");
    expect(mine.current.review.comments).toEqual([drafted]);
    expect(unclaimedReviews(github, 7)).toEqual([]);
  });

  it("from before that goes with an account only where it can have no other author", () => {
    const old = { at: 1, summary: "Old words", comments: [] };
    const elsewhere = prKey({ ...github, base_url: "https://git.example" }, 7);
    const stored = JSON.stringify({ [prKey(github, 7)]: old, [elsewhere]: old });
    window.localStorage.setItem(REVIEWS_KEY, stored);
    act(() => reloadReviews());
    act(() => forgetReviews("acct_1"));
    expect(unclaimedReviews(github, 7)).toHaveLength(1);
    act(() => forgetReviews("acct_1", github));
    expect(unclaimedReviews(github, 7)).toEqual([]);
    expect(window.localStorage.getItem(REVIEWS_KEY)).toContain("git.example");
  });

  it("drops what storage holds in another shape", () => {
    expect(parseReviews("nonsense")).toEqual({});
    const raw = JSON.stringify({ a: { at: 1, summary: 3, comments: [drafted, { id: 2 }] }, b: 1 });
    expect(parseReviews(raw)).toEqual({ a: { at: 1, summary: "", comments: [drafted] } });
  });
});

describe("a comment after a push", () => {
  it("stays only where the line still says the same", () => {
    expect(placeOf(drafted, OLD, [], false)).toBe("placed");
    expect(placeOf(drafted, NEW, [file], false)).toBe("placed");
    expect(placeOf({ ...drafted, line: "other" }, NEW, [file], false)).toBe("moved");
    expect(placeOf(drafted, NEW, [], true)).toBe("unknown");
    expect(placeOf(drafted, NEW, [], false)).toBe("moved");
  });
});

it("names both sides of the diff and trims the text", () => {
  expect(asLineComment({ ...drafted, oldLine: 1, previousPath: "b.ts" })).toEqual({
    path: "a.ts",
    previous_path: "b.ts",
    old_line: 1,
    new_line: 2,
    body: " Why? ",
  });
});

it("asks for what the forge would refuse to do without", () => {
  expect(missingFrom("approve", "", 0)).toBeNull();
  expect(missingFrom("comment", " ", 0)).toBe("anything");
  expect(missingFrom("comment", "", 1)).toBeNull();
  expect(missingFrom("request_changes", "", 1)).toBe("summary");
});
