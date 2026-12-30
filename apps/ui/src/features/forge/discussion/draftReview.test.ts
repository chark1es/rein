// @vitest-environment jsdom

import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import type { ForgeFileDiff } from "@/gen";
import {
  asLineComment,
  type DraftComment,
  forgetReviews,
  missingFrom,
  parseReviews,
  placeOf,
  REVIEWS_KEY,
  reloadReviews,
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
    body: "Why?",
  });
});

it("asks for what the forge would refuse to do without", () => {
  expect(missingFrom("approve", "", 0)).toBeNull();
  expect(missingFrom("comment", " ", 0)).toBe("anything");
  expect(missingFrom("comment", "", 1)).toBeNull();
  expect(missingFrom("request_changes", "", 1)).toBe("summary");
});
