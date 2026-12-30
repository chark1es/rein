// @vitest-environment jsdom

import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSearchHit } from "@/gen";

const mock = vi.hoisted(() => ({ request: vi.fn(), client: { computer: 1 } }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => Object.assign(mock.client, { request: mock.request }),
  useApp: (selector: (state: unknown) => unknown) => selector({}),
}));

import { protoError, ReinRequestError } from "@/lib/client/errors";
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

  it("keeps the hits of the pages read before one fails, and resumes at the failed page", async () => {
    const request = vi
      .fn()
      .mockResolvedValueOnce({ hits: [hit("th_a")], next_before_seq: 800 })
      .mockResolvedValueOnce({ hits: [hit("th_b")], next_before_seq: 500 })
      .mockRejectedValueOnce(new Error("socket closed"));
    const result = await collectMessageHits(request, "deploy");
    expect(result.hits.map((h) => h.thread_id)).toEqual(["th_a", "th_b"]);
    expect(result.failed).toBe(true);
    // The failed page asked for messages before 500: that is where to go on.
    expect(result.next).toBe(500);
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
    expect(mock.request).toHaveBeenCalledWith(
      expect.objectContaining({ before_seq: 900 }),
      expect.anything(),
    );
    expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_new", "th_old"]);
    expect(result.current.more).toBe(false);
  });

  it("shows the hits found before a page fails", async () => {
    mock.request
      .mockResolvedValueOnce({ hits: [hit("th_a")], next_before_seq: 800 })
      .mockRejectedValueOnce(new Error("socket closed"));
    const { result } = renderHook(() => useMessageSearch("deploy", true));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_a"]);
    expect(result.current.loading).toBe(false);
    expect(result.current.more).toBe(true);
    expect(result.current.failed).toBe(true);
  });

  it("sends nothing to another computer that answers there, until it is asked again", async () => {
    mock.client = { computer: 1 };
    mock.request.mockResolvedValueOnce({ hits: [hit("th_a")], next_before_seq: 900 });
    mock.request.mockResolvedValue({ hits: [], next_before_seq: 900 });
    const { result, rerender } = renderHook(() => useMessageSearch("deploy", true));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    expect(result.current.hits).toHaveLength(1);
    mock.request.mockClear();

    mock.client.computer = 2;
    rerender();
    expect(result.current).toMatchObject({ hits: [], more: false, failed: true, loading: false });
    expect(mock.request).not.toHaveBeenCalled();

    mock.request.mockResolvedValue({ hits: [hit("th_b")] });
    await act(async () => {
      result.current.searchOlder();
      await vi.runAllTimersAsync();
    });
    // From its own newest message: the cursor was the first one's.
    expect(mock.request.mock.calls[0]?.[0]).not.toHaveProperty("before_seq");
    expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_b"]);
    expect(result.current.failed).toBe(false);
    mock.client = { computer: 1 };
  });

  it("is for the computer it was typed on, not one that answers there within the pause", async () => {
    mock.client = { computer: 1 };
    mock.request.mockRejectedValue(new Error("not connected"));
    const { result } = renderHook(() => useMessageSearch("typed before", true));
    mock.client.computer = 2;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    // The client writes it to no other one (`guards.test.ts`).
    expect(mock.request.mock.calls.map(([, options]) => options)).toEqual([{ computer: 1 }]);
    expect(result.current).toMatchObject({ hits: [], failed: true, loading: false });
    mock.client = { computer: 1 };
  });

  it("asks one computer for every page, whichever is in front by the next", async () => {
    const other = vi.fn(async () => ({ hits: [] }));
    const first = mock.request;
    first
      .mockImplementationOnce(async () => {
        mock.request = other;
        mock.client = { computer: 1 };
        return { hits: [hit("th_a")], next_before_seq: 800 };
      })
      .mockRejectedValueOnce(new Error("socket closed"))
      .mockResolvedValueOnce({ hits: [hit("th_b")] });
    try {
      const { result } = renderHook(() => useMessageSearch("deploy", true));
      await act(async () => {
        await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
      });
      await act(async () => {
        result.current.searchOlder();
        await vi.runAllTimersAsync();
      });
      expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_a", "th_b"]);
      expect(first).toHaveBeenCalledTimes(3);
      expect(other).not.toHaveBeenCalled();
    } finally {
      mock.request = first;
    }
  });

  it("says that the first page failed, and reads it again", async () => {
    mock.request.mockRejectedValueOnce(new Error("socket closed"));
    const { result } = renderHook(() => useMessageSearch("deploy", true));
    expect(result.current).toMatchObject({ loading: true, failed: false });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    expect(result.current).toMatchObject({ loading: false, failed: true, hits: [] });
    mock.request.mockResolvedValueOnce({ hits: [hit("th_a")] });
    await act(async () => {
      result.current.searchOlder();
      await vi.runAllTimersAsync();
    });
    expect(result.current).toMatchObject({ loading: false, failed: false, more: false });
    expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_a"]);
  });

  it("drops the failure of a query that was changed meanwhile", async () => {
    let refuse = (_cause: Error) => {};
    mock.request.mockReturnValueOnce(
      new Promise((_resolve, reject) => {
        refuse = reject;
      }),
    );
    const { result, rerender } = renderHook(({ query }) => useMessageSearch(query, true), {
      initialProps: { query: "first" },
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    rerender({ query: "second" });
    mock.request.mockResolvedValue({ hits: [hit("th_second")] });
    await act(async () => {
      refuse(new Error("socket closed"));
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    expect(result.current).toMatchObject({ query: "second", failed: false });
    expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_second"]);
  });

  it("offers no other try to a daemon that does not know the search", async () => {
    mock.request.mockRejectedValue(
      new ReinRequestError(protoError("invalid_request", "unknown request")),
    );
    const { result } = renderHook(() => useMessageSearch("deploy", true));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    expect(result.current).toMatchObject({ loading: false, failed: false, more: false });
  });

  it("after a failed older search, goes on from the last page it merged", async () => {
    mock.request.mockResolvedValueOnce({ hits: [hit("th_new")], next_before_seq: 900 });
    mock.request.mockResolvedValue({ hits: [], next_before_seq: 900 });
    const { result } = renderHook(() => useMessageSearch("deploy", true));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MESSAGE_SEARCH_DELAY_MS);
    });
    mock.request.mockReset();
    mock.request
      .mockResolvedValueOnce({ hits: [hit("th_mid")], next_before_seq: 400 })
      .mockRejectedValueOnce(new Error("socket closed"));
    await act(async () => {
      result.current.searchOlder();
      await vi.runAllTimersAsync();
    });
    // The page that answered is kept; the one that failed is the next to ask.
    expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_new", "th_mid"]);
    expect(result.current.more).toBe(true);
    expect(result.current.loading).toBe(false);

    mock.request.mockReset();
    mock.request.mockResolvedValue({ hits: [hit("th_old")] });
    await act(async () => {
      result.current.searchOlder();
      await vi.runAllTimersAsync();
    });
    expect(mock.request.mock.calls.map(([call]) => call.before_seq)).toEqual([400]);
    expect(result.current.hits.map((h) => h.thread_id)).toEqual(["th_new", "th_mid", "th_old"]);
    expect(result.current.more).toBe(false);
  });
});
