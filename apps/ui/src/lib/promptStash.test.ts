// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";

import type { Attachment } from "@/gen";
import {
  parseStash,
  readStash,
  resetStashMemory,
  stashAction,
  stashKey,
  writeStash,
} from "@/lib/promptStash";

const file = { id: "blob_1", name: "a.png", mime: "image/png", size: 10 } as Attachment;

describe("prompt stash", () => {
  beforeEach(() => {
    window.localStorage.clear();
    resetStashMemory();
  });

  it("round-trips text, files and chips through storage", () => {
    const key = stashKey("thread", "h", "thr_1");
    const stash = {
      text: "half a thought",
      attachments: [file],
      references: [{ kind: "thread" as const, threadId: "thr_2", host: "h", title: "Other" }],
      at: 1,
    };
    writeStash(key, stash);
    resetStashMemory();
    expect(readStash(key)).toEqual(stash);
    writeStash(key, null);
    resetStashMemory();
    expect(readStash(key)).toBeNull();
  });

  it("keeps one stash per draft", () => {
    writeStash(stashKey("thread", "h", "a"), { text: "a", attachments: [], references: [], at: 1 });
    expect(readStash(stashKey("thread", "h", "b"))).toBeNull();
    expect(readStash(stashKey("new-thread", "h", "a"))).toBeNull();
  });

  it("stashes a composer with anything in it and restores into an empty one", () => {
    const saved = { text: "x", attachments: [], references: [], at: 1 };
    expect(stashAction({ text: "draft", attachments: [], references: [] }, null)).toBe("stash");
    expect(stashAction({ text: " ", attachments: [file], references: [] }, saved)).toBe("stash");
    expect(stashAction({ text: "  ", attachments: [], references: [] }, saved)).toBe("restore");
    expect(stashAction({ text: "", attachments: [], references: [] }, null)).toBe("none");
  });

  it("reads an empty or malformed stash as none", () => {
    expect(parseStash('{"text":"  ","attachments":[],"references":[]}')).toBeNull();
    expect(parseStash('{"text":5}')).toBeNull();
    expect(parseStash("{")).toBeNull();
    expect(
      parseStash('{"text":"ok","attachments":[{"id":1}],"references":[{"kind":"x"}]}'),
    ).toEqual({ text: "ok", attachments: [], references: [], at: 0 });
  });
});
