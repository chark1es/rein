// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadId } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { forgetSavedThreads } from "@/lib/store/cache/instance";
import * as keptWork from "@/lib/store/cache/keptWork";
import { noteWorkOwner } from "@/lib/store/cache/keptWork";
import {
  addReviewComment,
  deleteReviewComment,
  editReviewComment,
  listReviewComments,
  type ReviewCommentInput,
  type ReviewPlace,
  readReviewDraft,
  resetReviewComments,
  restoreReviewComments,
  sendCommentsToDraft,
  updateReviewComment,
  useReviewDraft,
  useReviewEdit,
} from "./reviewComments";

await ensureNamespaces(["ide"]);

const thread = "th_1" as ThreadId;
const input: ReviewCommentInput = {
  threadId: thread,
  path: "a.ts",
  side: "new",
  startLine: 2,
  endLine: 2,
  lines: [{ number: 2, sign: "+", text: "let x = 1;" }],
  text: "Keep it const.",
  scope: "head",
  source: "head",
  sourceLabel: "HEAD",
};
const place: ReviewPlace = { threadId: thread, path: "a.ts", scope: "head" };
const words = () => listReviewComments(thread).map((comment) => comment.text);

/** The thread's view opens on a live connection to the daemon. */
async function open(hostKey = "journal:a", target: string | null = null): Promise<void> {
  const { renderHook } = await import("@testing-library/react");
  noteWorkOwner({ hostKey, target });
  const { result } = renderHook(() => keptWork.useWorkOwner(target));
  if (!result.current) throw new Error("no owner");
  restoreReviewComments(result.current, thread);
}

/** Everything in the page's memory goes; what was kept comes back. */
async function restart(): Promise<void> {
  resetReviewComments();
  expect(words()).toEqual([]);
  await open();
}

async function type(text: string): Promise<void> {
  const { act, renderHook } = await import("@testing-library/react");
  const { result } = renderHook(() => useReviewDraft(place));
  const { side, startLine, endLine, lines } = input;
  act(() => result.current[1](() => ({ quote: { side, startLine, endLine, lines }, text })));
}

function leave(): boolean {
  const event = new Event("beforeunload", { cancelable: true });
  window.dispatchEvent(event);
  return event.defaultPrevented;
}

beforeEach(() => {
  // What the last case left waiting is written first, then cleared.
  resetReviewComments();
  localStorage.clear();
});
afterEach(() => vi.restoreAllMocks());

describe("review comments kept on this device", () => {
  it("come back after a restart, with the edit and the new comment being typed", async () => {
    const { renderHook } = await import("@testing-library/react");
    await open();
    const first = addReviewComment(input);
    addReviewComment({ ...input, path: "b.ts", text: "And here.", scope: "base:main" });
    updateReviewComment(first.id, "Keep it const, please.");
    editReviewComment(first.id, "Keep it const, or");
    await type("Half a thought");
    await restart();

    expect(words()).toEqual(["Keep it const, please.", "And here."]);
    expect(listReviewComments(thread)[0]).toMatchObject({ lines: input.lines, scope: "head" });
    expect(renderHook(() => useReviewEdit(first.id)).result.current).toBe("Keep it const, or");
    expect(readReviewDraft(place)?.text).toBe("Half a thought");
    expect(leave()).toBe(false);
  });

  it("stay gone once deleted", async () => {
    await open();
    const { id } = addReviewComment(input);
    await restart();
    editReviewComment(id, "changed");
    deleteReviewComment(id);
    await restart();
    expect(words()).toEqual([]);
    expect(Object.keys(localStorage).filter((key) => key.includes(id))).toEqual([]);
  });

  it("are kept when they were written before the connection answered", async () => {
    addReviewComment(input);
    expect(leave()).toBe(true);
    await open();
    expect(leave()).toBe(false);
    await restart();
    expect(words()).toEqual(["Keep it const."]);
  });

  it("stay on screen when storage refuses them, and the page asks before it is left", async () => {
    await open();
    const refuse = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    addReviewComment(input);
    expect(leave()).toBe(true);
    expect(words()).toEqual(["Keep it const."]);
    refuse.mockRestore();
    expect(leave()).toBe(false);
    await restart();
    expect(words()).toEqual(["Keep it const."]);
  });

  it("go once the draft that has them is stored, and take no newer one along", async () => {
    await open();
    addReviewComment(input);
    let stored: () => void = () => undefined;
    const send = () =>
      sendCommentsToDraft({
        host: "host_1",
        threadId: thread,
        comments: listReviewComments(thread),
        read: () => "",
        write: () => ({ updatedAt: 1, nonce: "a" }),
        stored: () => new Promise<void>((resolve) => (stored = resolve)),
        remove: deleteReviewComment,
      });
    send();
    expect(words()).toEqual([]);
    // The page went before the draft reached the disk: nothing is lost.
    await restart();
    expect(words()).toEqual(["Keep it const."]);

    send();
    addReviewComment({ ...input, text: "Written since." });
    stored();
    await Promise.resolve();
    await restart();
    expect(words()).toEqual(["Written since."]);
  });

  it("go at sign-out, and are not written back from the page", async () => {
    await open("journal:a", "machine:m_1");
    addReviewComment(input);
    await forgetSavedThreads();
    expect(words()).toEqual([]);
    await type("After");
    window.dispatchEvent(new Event("pagehide"));
    expect(Object.keys(localStorage).filter((key) => key.includes("ide-review"))).toEqual([]);
  });

  it("follow another window that deletes or adds one", async () => {
    await open();
    const { id } = addReviewComment(input);
    window.dispatchEvent(new Event("pagehide"));
    const key = Object.keys(localStorage).find((name) => name.includes(id)) as string;
    const row = localStorage.getItem(key) as string;
    window.dispatchEvent(new StorageEvent("storage", { key, newValue: null }));
    expect(words()).toEqual([]);
    window.dispatchEvent(
      new StorageEvent("storage", { key, newValue: row.replace("Keep it const.", "Theirs.") }),
    );
    expect(words()).toEqual(["Theirs."]);
  });
});
