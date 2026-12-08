// @vitest-environment jsdom

import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSearchHit } from "@/gen";

const mock = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: mock.request }),
}));

import {
  collectMessageHits,
  MESSAGE_SEARCH_DELAY_MS,
  MESSAGE_SEARCH_PAGES,
  useMessageSearch,
} from "./use-message-search";

function hit(thread: string, seq = 1): ThreadSearchHit {
  return { thread_id: thread, kind: "message", role: "user", snippet: thread, seq };
}

type Page = { hits: ThreadSearchHit[]; next_before_seq?: number };

/** A daemon that answers pages in order, each continuing from the last. */
function pages(...answers: Page[]) {
  const request = vi.fn(
    async (_request: { before_seq?: number }) => answers.shift() ?? { hits: [] },
  );
  return request;
}

describe("collectMessageHits", () => {
  it("follows the cursor until a page reaches an old match", async () => {
    // The first answers scanned their bounded slice and found nothing: the
    // only match is in older messages.
    const request = pages(
      { hits: [], next_before_seq: 5000 },
      { hits: [], next_before_seq: 10 },
      { hits: [hit("th_old")] },
    );
    const result = await collectMessageHits(request, "rare");
    expect(result.hits.map((h) => h.thread_id)).toEqual(["th_old"]);
    expect(result.next).toBeUndefined();
    expect(request.mock.calls.map(([call]) => call.before_seq)).toEqual([undefined, 5000, 10]);
  });

  it("lists a thread once across pages and stops after the page budget", async () => {
    const request = pages(
      ...Array.from({ length: MESSAGE_SEARCH_PAGES + 2 }, (_, index) => ({
        hits: [hit("th_same"), hit(`th_${index}`)],
        next_before_seq: 1000 - index,
      })),
    );
    const result = await collectMessageHits(request, "deploy", { want: 100 });
    expect(request).toHaveBeenCalledTimes(MESSAGE_SEARCH_PAGES);
    const ids = result.hits.map((h) => h.thread_id);
    expect(ids.filter((id) => id === "th_same")).toHaveLength(1);
    expect(result.next).toBe(1000 - (MESSAGE_SEARCH_PAGES - 1));
  });

  it("skips threads already listed and stops when no longer wanted", async () => {
    let live = true;
    const request = vi.fn(async () => {
      live = false;
      return { hits: [hit("th_a"), hit("th_b")], next_before_seq: 7 };
    });
    const result = await collectMessageHits(request, "x", {
      seen: new Set(["th_a"]),
      live: () => live,
    });
    expect(request).toHaveBeenCalledTimes(1);
    expect(result.hits.map((h) => h.thread_id)).toEqual(["th_b"]);
    expect(result.next).toBe(7);
  });
});

describe("useMessageSearch", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    mock.request.mockReset();
  });
  afterEach(() => vi.useRealTimers());

  it("never shows one query's hits under another", async () => {
    mock.request.mockResolvedValue({ hits: [hit("th_first")] });
    const { result, rerender } = renderHook(({ query }) => useMessageSearch(query, true), {
      initialProps: { query: "first" },
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_first"]);
    expect(result.current.query).toBe("first");

    // The query changes: the earlier hits are gone in the very next render.
    rerender({ query: "second" });
    expect(result.current.hits).toEqual([]);
    expect(result.current.loading).toBe(true);
    expect(result.current.query).toBe("second");
  });

  it("offers older messages and appends them without repeats", async () => {
    mock.request
      .mockResolvedValueOnce({ hits: [hit("th_new")], next_before_seq: 900 })
      .mockResolvedValue({ hits: [], next_before_seq: 900 });
    const { result } = renderHook(() => useMessageSearch("deploy", true));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    expect(result.current.more).toBe(true);
    mock.request.mockReset();
    mock.request.mockResolvedValue({ hits: [hit("th_new"), hit("th_old")] });
    await act(async () => {
      result.current.searchOlder();
      await vi.runAllTimersAsync();
    });
    expect(mock.request).toHaveBeenCalledWith(expect.objectContaining({ before_seq: 900 }));
    expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_new", "th_old"]);
    expect(result.current.more).toBe(false);
  });
});
