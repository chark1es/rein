import { describe, expect, it } from "vitest";
import { protoError, ReinRequestError } from "@/lib/client/errors";

import { CommentPages, joined } from "./commentPages";

type Comment = { id: string };
type Page = { comments: Comment[]; next: string | null };

/** `total` comments, one a page; the cursor is the next one's place. */
function tracker(total: number, prefix = "c") {
  const page = (at: number): Page => ({
    comments: [{ id: `${prefix}${at}` }],
    next: at + 1 < total ? String(at + 1) : null,
  });
  return { first: () => Promise.resolve(page(0)), read: async (cursor: string) => page(+cursor) };
}
const ids = (page: Page) => page.comments.map((comment) => comment.id);

describe("the comment pages of an issue", () => {
  it("are read again as deep as they were, a page on its way included", async () => {
    const pages = new CommentPages();
    const from = tracker(5);
    expect(ids(await pages.reread(from.first(), from.read))).toEqual(["c0"]);
    await pages.more(
      () => from.read("1"),
      () => undefined,
    );
    let land = (_page: Page) => {};
    const taken: Page[] = [];
    const late = pages.more(
      () =>
        new Promise<Page>((resolve) => {
          land = resolve;
        }),
      (page) => taken.push(page),
    );
    const again = tracker(5, "new");
    expect(ids(await pages.reread(again.first(), again.read))).toEqual(["new0", "new1", "new2"]);
    // Asked for before that read: its place is among the old comments.
    land({ comments: [{ id: "c2" }], next: "3" });
    await late;
    expect(taken).toEqual([]);
  });

  it("keep nothing once a later page is refused, as access is gone for all of them", async () => {
    const pages = new CommentPages();
    const from = tracker(3);
    await pages.reread(from.first(), from.read);
    await pages.more(
      () => from.read("1"),
      () => undefined,
    );
    const refused = () => Promise.reject(new ReinRequestError(protoError("forbidden", "no")));
    await expect(pages.reread(from.first(), refused)).rejects.toThrow("no");
  });

  it("go no deeper for a page that failed, and keep the ones before a failure", async () => {
    const pages = new CommentPages();
    const from = tracker(3);
    await pages.reread(from.first(), from.read);
    const refused = () => Promise.reject(new Error("unreachable"));
    await expect(pages.more(refused, () => undefined)).rejects.toThrow("unreachable");
    expect(ids(await pages.reread(from.first(), from.read))).toEqual(["c0"]);
    await pages.more(
      () => from.read("1"),
      () => undefined,
    );
    expect(await pages.reread(from.first(), refused)).toEqual({
      comments: [{ id: "c0" }],
      next: "1",
    });
  });

  it("say that one is refused though the issue is read again by then, and no other failure", async () => {
    const pages = new CommentPages();
    const from = tracker(3);
    await pages.reread(from.first(), from.read);
    let fail = (_cause: Error) => {};
    const waiting = () =>
      new Promise<Page>((_resolve, reject) => {
        fail = reject;
      });
    for (const [cause, isHeard] of [
      [new ReinRequestError(protoError("forbidden", "no access")), true],
      [new Error("unreachable"), false],
    ] as const) {
      const more = pages.more(waiting, () => undefined);
      const ended = more.then(
        () => null,
        (heard: unknown) => heard,
      );
      await pages.reread(from.first(), from.read);
      fail(cause);
      expect(await ended).toBe(isHeard ? cause : null);
    }
  });

  it("ask for no further page once the pane is gone", async () => {
    const pages = new CommentPages();
    const from = tracker(5);
    await pages.reread(from.first(), from.read);
    await pages.more(
      () => from.read("1"),
      () => undefined,
    );
    const asked: string[] = [];
    let answer = (_page: Page) => {};
    const first = new Promise<Page>((resolve) => {
      answer = resolve;
    });
    const again = pages.reread(first, (cursor) => {
      asked.push(cursor);
      return from.read(cursor);
    });
    pages.stop();
    answer({ comments: [{ id: "c0" }], next: "1" });
    await again;
    expect(asked).toEqual([]);
  });

  it("show a comment posted here once, when its page comes", () => {
    const posted = { comment_id: "c9" };
    expect(joined([{ comment_id: "c1" }, posted], [{ comment_id: "c2" }, posted])).toEqual([
      { comment_id: "c1" },
      posted,
      { comment_id: "c2" },
    ]);
  });
});
