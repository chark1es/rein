// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

import type { Attachment } from "@/gen";
import { isBusy } from "@/lib/platform/otaSafeApply";
import {
  keepStash,
  MAX_STASHES,
  type PromptStash,
  parseStashes,
  pushStash,
  readStashes,
  resetStashMemory,
  stashAction,
  stashKey,
  popStash as takeStash,
} from "@/lib/promptStash";

const file = { id: "blob_1", name: "a.png", mime: "image/png", size: 10 } as Attachment;
const entry = (text: string, at = 1) => ({ text, attachments: [], references: [], at });

/** Brings the newest back into a draft that storage takes. */
const popStash = (key: string) =>
  takeStash(
    key,
    () => undefined,
    () => true,
  );

/** Runs `run` while storage refuses to write what `refuses` names. */
function whileFull(refuses: (key: string, value: string) => boolean, run: () => void): void {
  const setItem = Storage.prototype.setItem;
  const quota = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    key: string,
    value: string,
  ) {
    if (refuses(key, value)) throw new DOMException("full", "QuotaExceededError");
    setItem.call(this, key, value);
  });
  try {
    run();
  } finally {
    quota.mockRestore();
  }
}

describe("prompt stash", () => {
  beforeEach(() => {
    window.localStorage.clear();
    resetStashMemory();
  });

  it("replaces no list that cannot be read, and holds a reload back for what waits", () => {
    const key = stashKey("thread", "h", "t");
    pushStash(key, entry("first"));
    const unread = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("the disk is busy");
    });
    expect(pushStash(key, entry("second", 2))).toBe(false);
    expect(keepStash(key, entry("third", 3))).toBe(false);
    expect(isBusy()).toBe(true);
    unread.mockRestore();
    expect(isBusy()).toBe(false);
    expect(readStashes(key).map(({ text }) => text)).toEqual(["first", "third"]);
  });

  it("keeps a new-thread draft's pull request with its text", () => {
    const key = stashKey("new-thread", "h", "~/code");
    const pull = {
      repo: { forge: "github", base_url: "https://github.com", owner: "a", repo: "w" },
      number: 7,
      headSha: "abc1234",
      title: "Fix the widget",
    } as const;
    expect(pushStash(key, { ...entry("look at it"), pull })).toBe(true);
    resetStashMemory();
    expect(popStash(key)).toMatchObject({ text: "look at it", pull });
  });

  it("round-trips text, files and chips through storage", () => {
    const key = stashKey("thread", "h", "thr_1");
    const stash = {
      text: "half a thought",
      attachments: [file],
      references: [{ kind: "thread" as const, threadId: "thr_2", host: "h", title: "Other" }],
      at: 1,
    };
    expect(pushStash(key, stash)).toBe(true);
    resetStashMemory();
    expect(readStashes(key)).toEqual([stash]);
    expect(popStash(key)).toEqual(stash);
    resetStashMemory();
    expect(readStashes(key)).toEqual([]);
    expect(window.localStorage.getItem(key)).toBeNull();
  });

  it("reads only explicit, valid permission choices from saved prompts", () => {
    const entries = [
      entry("legacy"),
      { ...entry("first"), pickedMode: "plan" },
      { ...entry("second"), pickedMode: "bypass" },
    ];
    expect(parseStashes(JSON.stringify({ entries }))).toEqual([
      entry("legacy"),
      { ...entry("first"), pickedMode: "plan" },
      entry("second"),
    ]);
  });

  it("keeps a second stash beside the first and brings back the newest first", () => {
    const key = stashKey("thread", "h", "thr_1");
    pushStash(key, entry("first", 1));
    pushStash(key, entry("second", 2));
    expect(readStashes(key).map((stash) => stash.text)).toEqual(["first", "second"]);
    expect(popStash(key)?.text).toBe("second");
    expect(popStash(key)?.text).toBe("first");
    expect(popStash(key)).toBeNull();
  });

  it("refuses a stash past the limit instead of dropping the oldest", () => {
    const key = stashKey("thread", "h", "thr_1");
    for (let index = 0; index < MAX_STASHES; index += 1) {
      expect(pushStash(key, entry(`prompt ${index}`))).toBe(true);
    }
    expect(pushStash(key, entry("one too many"))).toBe(false);
    expect(readStashes(key)).toHaveLength(MAX_STASHES);
    expect(readStashes(key)[0]?.text).toBe("prompt 0");
  });

  it("works from what storage holds now, so another tab's stash is kept", () => {
    const key = stashKey("thread", "h", "thr_1");
    pushStash(key, entry("this tab"));
    // Another tab adds its own after this one read the list.
    window.localStorage.setItem(
      key,
      JSON.stringify({ entries: [entry("this tab"), entry("other tab")] }),
    );
    pushStash(key, entry("this tab again"));
    expect(readStashes(key).map((stash) => stash.text)).toEqual([
      "this tab",
      "other tab",
      "this tab again",
    ]);
  });

  it("refuses a stash that storage does not take, and keeps the ones it has", () => {
    const key = stashKey("thread", "h", "thr_1");
    pushStash(key, entry("saved"));
    whileFull(
      () => true,
      () => {
        expect(pushStash(key, entry("unsaved"))).toBe(false);
        expect(readStashes(key).map((stash) => stash.text)).toEqual(["saved"]);
      },
    );
    const blocked = vi.spyOn(window, "localStorage", "get").mockImplementation(() => {
      throw new DOMException("blocked", "SecurityError");
    });
    try {
      expect(pushStash(key, entry("unsaved"))).toBe(false);
    } finally {
      blocked.mockRestore();
    }
    resetStashMemory();
    expect(readStashes(key).map((stash) => stash.text)).toEqual(["saved"]);
  });

  it("keeps its copy of a prompt until the draft with it is stored", () => {
    const key = stashKey("thread", "h", "thr_1");
    pushStash(key, entry("older"));
    pushStash(key, entry("newest"));
    const put = vi.fn();
    const stored = vi.fn((_stash: PromptStash) => false);
    expect(takeStash(key, put, stored)?.text).toBe("newest");
    expect(put).toHaveBeenCalledOnce();
    // A restart now has it in the stash.
    resetStashMemory();
    expect(readStashes(key).map((stash) => stash.text)).toEqual(["older", "newest"]);

    stored.mockReturnValue(true);
    takeStash(key, put, stored);
    expect(readStashes(key).map((stash) => stash.text)).toEqual(["older"]);
  });

  it("puts one below the newest, and a pull request without words", () => {
    const key = stashKey("new-thread", "h", "~/code");
    const pull = {
      repo: { forge: "github", base_url: "https://github.com", owner: "a", repo: "w" },
      number: 8,
      headSha: "def5678",
      title: "Other",
    } as const;
    pushStash(key, entry("newest"));
    expect(pushStash(key, { ...entry(""), pull }, { below: true })).toBe(true);
    resetStashMemory();
    expect(popStash(key)?.text).toBe("newest");
    expect(popStash(key)).toMatchObject({ text: "", pull });
  });

  it("refuses a stash it can't read back", () => {
    const key = stashKey("thread", "h", "thr_1");
    const getItem = vi.spyOn(Storage.prototype, "getItem").mockReturnValue(null);
    try {
      expect(pushStash(key, entry("lost"))).toBe(false);
    } finally {
      getItem.mockRestore();
    }
  });

  it("keeps one list per draft", () => {
    pushStash(stashKey("thread", "h", "a"), entry("a"));
    expect(readStashes(stashKey("thread", "h", "b"))).toEqual([]);
    expect(readStashes(stashKey("new-thread", "h", "a"))).toEqual([]);
  });

  it("stashes a composer with anything in it and restores into an empty one", () => {
    expect(stashAction({ text: "draft", attachments: [], references: [] }, 0)).toBe("stash");
    expect(stashAction({ text: " ", attachments: [file], references: [] }, 1)).toBe("stash");
    expect(stashAction({ text: "  ", attachments: [], references: [] }, 2)).toBe("restore");
    expect(stashAction({ text: "", attachments: [], references: [] }, 0)).toBe("none");
  });

  it("reads empty or malformed entries as none, and a single stash as a list of one", () => {
    expect(parseStashes('{"text":"  ","attachments":[],"references":[]}')).toEqual([]);
    expect(parseStashes('{"text":5}')).toEqual([]);
    expect(parseStashes("{")).toEqual([]);
    expect(
      parseStashes('{"text":"ok","attachments":[{"id":1}],"references":[{"kind":"x"}]}'),
    ).toEqual([{ text: "ok", attachments: [], references: [], at: 0 }]);
    expect(
      parseStashes(JSON.stringify({ entries: [entry("a"), { text: 3 }, entry("b")] })).map(
        (stash) => stash.text,
      ),
    ).toEqual(["a", "b"]);
  });
});
