// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import {
  addReference,
  type ComposerReference,
  chipKey,
  MAX_REFERENCES,
  mergeReferences,
  newChip,
  parseReferences,
  readReferences,
  referenceMemorySizes,
  referencesKey,
  resetReferenceMemory,
  subscribeReferences,
  writeReferences,
} from "@/lib/composerReferences";
import { draftStorageKey, drafts } from "@/lib/drafts";
import { isBusy } from "@/lib/platform/otaSafeApply";
import type { ThreadLog } from "@/lib/store/projection";
import { latestReply, serializeMessage, threadIdFromLink } from "./referenceText";

const threadRef: ComposerReference = {
  kind: "thread",
  threadId: "thr_1",
  host: "h",
  title: "Old title",
};
const prRef: ComposerReference = {
  kind: "pr",
  number: 7,
  title: "Add retries",
  url: "https://github.com/o/r/pull/7",
  repo: "o/r",
};

describe("chips that storage does not say", () => {
  it("are not replaced by one added meanwhile", () => {
    window.localStorage.clear();
    resetReferenceMemory();
    const key = referencesKey("thread", "h", "t");
    writeReferences(key, [threadRef]);
    resetReferenceMemory();
    const busy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("the disk is busy");
    });
    expect(readReferences(key)).toEqual([]);
    writeReferences(key, [prRef]);
    expect(readReferences(key)).toEqual([prRef]);
    expect(isBusy()).toBe(true);
    busy.mockRestore();
    // Asked before a reload, it is stored beside what was there.
    expect(isBusy()).toBe(false);
    expect(readReferences(key)).toEqual([threadRef, prRef]);
    resetReferenceMemory();
    expect(readReferences(key)).toEqual([threadRef, prRef]);
  });
});

describe("a chip and the words typed before it", () => {
  const chips = referencesKey("thread", "h", "t");
  const text = draftStorageKey("thread", "h", "t");

  beforeEach(() => {
    drafts.clearThreadDraft("h", "t");
    drafts.flush();
    window.localStorage.clear();
    resetReferenceMemory();
    drafts.writeThreadDraft("h", "t", "look at this one");
  });

  it("reach storage in that order, for another window to read", () => {
    // Typed, and waiting to be written.
    expect(window.localStorage.getItem(text)).toBeNull();
    const setItem = vi.spyOn(Storage.prototype, "setItem");
    writeReferences(chips, [threadRef]);
    const written = setItem.mock.calls.map(([key]) => key);
    setItem.mockRestore();
    expect(written.indexOf(text)).toBeGreaterThanOrEqual(0);
    expect(written.indexOf(chips)).toBeGreaterThan(written.indexOf(text));
  });

  it("wait together where storage does not take the words", () => {
    const real = Storage.prototype.setItem;
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      key: string,
      value: string,
    ) {
      if (key === text) throw new Error("the disk is busy");
      real.call(this, key, value);
    });
    writeReferences(chips, [threadRef]);
    expect(window.localStorage.getItem(chips)).toBeNull();
    // This window still has it, and is not reloaded over it.
    expect(readReferences(chips)).toEqual([threadRef]);
    expect(isBusy()).toBe(true);
    setItem.mockRestore();
    expect(isBusy()).toBe(false);
    expect(window.localStorage.getItem(text)).toContain("look at this one");
    expect(parseReferences(window.localStorage.getItem(chips))).toEqual([threadRef]);
  });
});

const words = {
  thread: (v: { title: string; id: string; harness: string; workspace: string }) =>
    `Thread "${v.title}" ${v.id} ${v.harness} ${v.workspace}`.trim(),
  threadLatest: (v: { text: string }) => `Latest: ${v.text}`,
  pr: (v: { number: number; title: string; url: string }) => `PR #${v.number} ${v.title} ${v.url}`,
};

function logWith(texts: string[]): ThreadLog {
  return {
    turns: [
      {
        items: texts.map((text) => ({ kind: "message", role: "assistant", text })),
      },
    ],
  } as unknown as ThreadLog;
}

describe("serializeMessage", () => {
  it("sends plain text unchanged when there are no chips", () => {
    expect(
      serializeMessage("hello", [], words, {
        thread: () => undefined,
        log: () => undefined,
        harnessName: () => "",
      }),
    ).toBe("hello");
  });

  it("adds a line per chip after the text, with the live title and latest reply", () => {
    const summary = {
      thread_id: "thr_1",
      title: "Live title",
      workspace_path: "/code/api",
      harness: "codex",
    } as ThreadSummary;
    const text = serializeMessage("Look at these  \n", [threadRef, prRef], words, {
      thread: (id) => (id === "thr_1" ? summary : undefined),
      log: () => logWith(["first", "the   latest\nreply"]),
      harnessName: () => "Codex",
    });
    expect(text).toBe(
      [
        "Look at these",
        "",
        'Thread "Live title" thr_1 Codex /code/api',
        "Latest: the latest reply",
        "PR #7 Add retries https://github.com/o/r/pull/7",
      ].join("\n"),
    );
  });

  it("keeps the chip's own title for a thread this device no longer has", () => {
    const text = serializeMessage("", [threadRef], words, {
      thread: () => undefined,
      log: () => undefined,
      harnessName: () => "",
    });
    expect(text).toBe('Thread "Old title" thr_1');
  });
});

describe("latestReply", () => {
  it("is the newest assistant text, clipped", () => {
    expect(latestReply(logWith(["a", "b"]))).toBe("b");
    expect(latestReply(logWith(["x".repeat(2000)]))?.length).toBeLessThanOrEqual(600);
    expect(latestReply(undefined)).toBeNull();
  });
});

describe("threadIdFromLink", () => {
  const known = (id: string) => id === "thr_1";
  it("reads Copy link's address, with or without a serving base", () => {
    expect(threadIdFromLink("https://relay.example/app/t/thr_1", known)).toBe("thr_1");
    expect(threadIdFromLink("http://localhost:5173/t/thr_1/", known)).toBe("thr_1");
  });
  it("leaves other text and unknown threads alone", () => {
    expect(threadIdFromLink("https://relay.example/app/t/thr_2", known)).toBeNull();
    expect(threadIdFromLink("see https://relay.example/t/thr_1", known)).toBeNull();
    expect(threadIdFromLink("thr_1", known)).toBeNull();
    expect(threadIdFromLink("javascript:alert(1)//t/thr_1", known)).toBeNull();
  });
});

describe("chips with the draft", () => {
  beforeEach(() => {
    window.localStorage.clear();
    resetReferenceMemory();
  });

  it("adds each reference once, up to the limit", () => {
    let list = addReference([], threadRef);
    list = addReference(list, { ...threadRef, title: "again" });
    expect(list).toEqual([threadRef]);
    for (let index = 0; index < MAX_REFERENCES + 3; index += 1) {
      list = addReference(list, { ...prRef, number: index, url: `u${index}` });
    }
    expect(list).toHaveLength(MAX_REFERENCES);
  });

  it("survive a reload", () => {
    const key = referencesKey("thread", "h", "thr_9");
    writeReferences(key, [threadRef, prRef]);
    resetReferenceMemory();
    expect(readReferences(key)).toEqual([threadRef, prRef]);
    writeReferences(key, []);
    expect(window.localStorage.getItem(key)).toBeNull();
  });

  it.each([
    ["saved once storage takes them", false],
    ["not saved over what another window stored since", true],
  ])("that storage refused are %s, when the page goes", (_what, replaced) => {
    const key = referencesKey("new-thread", "h", "~/p");
    writeReferences(key, [threadRef]);
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    writeReferences(key, [threadRef, prRef]);
    full.mockRestore();
    const theirs = JSON.stringify([{ ...threadRef, threadId: "thr_2" }]);
    if (replaced) {
      window.localStorage.setItem(key, theirs);
      window.dispatchEvent(new StorageEvent("storage", { key, newValue: theirs }));
    }
    window.dispatchEvent(new Event("pagehide"));
    expect(window.localStorage.getItem(key)).toBe(
      replaced ? theirs : JSON.stringify([threadRef, prRef]),
    );
  });

  it("are other chips each time the same reference is added", () => {
    const [one, two] = [newChip(prRef), newChip(prRef)];
    expect(chipKey(one)).not.toBe(chipKey(two));
    expect(addReference([one], two)).toEqual([one]);
    // Also after a reload.
    expect(chipKey(parseReferences(JSON.stringify([one]))[0] ?? two)).toBe(chipKey(one));
  });

  it("do not keep the page for a list that another window has and no box here shows", () => {
    const key = referencesKey("new-thread", "h", "~/changed-there");
    writeReferences(key, [threadRef]);
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    writeReferences(key, [threadRef, prRef]);
    expect(isBusy()).toBe(true);
    full.mockRestore();
    window.localStorage.setItem(key, JSON.stringify([prRef]));
    expect(isBusy()).toBe(false);
    expect(readReferences(key)).toEqual([prRef]);
  });

  it("merge a list back without duplicates, up to the limit", () => {
    const other: ComposerReference = { ...threadRef, threadId: "thr_2", title: "Other" };
    expect(mergeReferences([threadRef, prRef], [prRef, other, threadRef])).toEqual([
      threadRef,
      prRef,
      other,
    ]);
    const many = Array.from({ length: MAX_REFERENCES }, (_, index) => ({
      ...prRef,
      number: index,
      url: `u${index}`,
    }));
    expect(mergeReferences([threadRef], many)).toHaveLength(MAX_REFERENCES);
  });

  it("forgets a draft with no chips once no composer shows it", () => {
    resetReferenceMemory();
    const before = referenceMemorySizes();
    for (let index = 0; index < 50; index += 1) {
      const key = referencesKey("thread", "h", `thr_visit_${index}`);
      const unsubscribe = subscribeReferences(key, () => undefined);
      readReferences(key);
      unsubscribe();
    }
    expect(referenceMemorySizes()).toEqual(before);

    // A draft with chips keeps them: storage may have refused the write.
    const kept = referencesKey("thread", "h", "thr_kept");
    const unsubscribe = subscribeReferences(kept, () => undefined);
    writeReferences(kept, [threadRef]);
    unsubscribe();
    expect(readReferences(kept)).toEqual([threadRef]);
  });

  it("follow another tab's write and a cleared storage", () => {
    const key = referencesKey("thread", "h", "thr_9");
    writeReferences(key, [threadRef]);
    let calls = 0;
    const unsubscribe = subscribeReferences(key, () => {
      calls += 1;
    });
    // Another tab writes the same key: this page's cached copy is stale.
    window.localStorage.setItem(key, JSON.stringify([prRef]));
    window.dispatchEvent(new StorageEvent("storage", { key }));
    expect(calls).toBe(1);
    expect(readReferences(key)).toEqual([prRef]);

    window.dispatchEvent(new StorageEvent("storage", { key: "rein.something-else" }));
    expect(calls).toBe(1);

    window.localStorage.clear();
    window.dispatchEvent(new StorageEvent("storage", { key: null }));
    expect(calls).toBe(2);
    expect(readReferences(key)).toEqual([]);
    unsubscribe();
  });

  it("drop anything malformed from storage", () => {
    expect(parseReferences('[{"kind":"thread","threadId":1},{"kind":"other"}]')).toEqual([]);
    expect(parseReferences("not json")).toEqual([]);
  });
});
