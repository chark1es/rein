import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  createDraftStore,
  DRAFT_KEY_PREFIX,
  type DraftChange,
  type DraftStorage,
  draftStorageKey,
  installDraftFlushHandlers,
  MAX_STORED_DRAFTS,
} from "./drafts";
import type { PullRequestStart } from "./pullStart";

type MemoryStorage = DraftStorage & {
  data: Map<string, string>;
};

function memoryStorage(initial?: Record<string, string>, unreadable?: Set<string>): MemoryStorage {
  const data = new Map<string, string>(Object.entries(initial ?? {}));
  return {
    data,
    getItem: (key) => {
      if (unreadable?.has(key)) throw new Error("blocked");
      return data.get(key) ?? null;
    },
    setItem: vi.fn((key: string, value: string) => {
      data.set(key, value);
    }),
    removeItem: vi.fn((key: string) => {
      data.delete(key);
    }),
    key: (index: number) => [...data.keys()][index] ?? null,
    get length() {
      return data.size;
    },
  };
}

function threadKey(host: string, threadId: string): string {
  return draftStorageKey("thread", host, threadId);
}

function storedText(storage: MemoryStorage, key: string): string | null {
  const raw = storage.getItem(key);
  return raw === null ? null : (JSON.parse(raw) as { text: string }).text;
}

const PULL: PullRequestStart = {
  repo: { forge: "github", base_url: "https://github.com", owner: "acme", repo: "widget" },
  number: 7,
  headSha: "abc1234",
  title: "Fix the widget",
};

describe("a new-thread draft's pull request (ADR-266)", () => {
  it("is stored with it, without text too, and goes when it is taken out", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);
    store.writeNewThreadDraft("host_a", "~/code", "", { pull: PULL });
    store.flush();
    const reopened = createDraftStore(storage);
    expect(reopened.readNewThreadDraftEntry("host_a", "~/code")).toMatchObject({
      text: "",
      pull: PULL,
    });
    reopened.writeNewThreadDraft("host_a", "~/code", "", {});
    reopened.flush();
    expect(storage.data.size).toBe(0);
  });

  it("is dropped when what is stored names none, and the text stays", () => {
    const key = draftStorageKey("new-thread", "host_a", "~/code");
    const stored = (pull: unknown) =>
      createDraftStore(
        memoryStorage({
          [key]: JSON.stringify({ text: "look", updatedAt: Date.now(), nonce: "n", pull }),
        }),
      ).readNewThreadDraftEntry("host_a", "~/code");
    expect(stored(PULL).pull).toEqual(PULL);
    for (const pull of [null, "7", { ...PULL, headSha: "" }, { ...PULL, repo: { owner: "a" } }]) {
      expect(stored(pull)).toMatchObject({ text: "look" });
      expect(stored(pull)).not.toHaveProperty("pull");
    }
  });
});

describe("waiting for a new-thread draft to be stored (ADR-270)", () => {
  const SLOT = { scope: "new-thread", host: "host_a", target: "~/code" } as const;
  /** A storage that refuses writes while `full`. */
  function fillable() {
    const storage = memoryStorage();
    const state = { full: true };
    storage.setItem = vi.fn((key: string, value: string) => {
      if (state.full) throw new Error("QuotaExceededError");
      storage.data.set(key, value);
    });
    return { storage, state };
  }
  function kept(store: ReturnType<typeof createDraftStore>, text: string) {
    const revision = store.writeNewThreadDraft("host_a", "~/code", text);
    if (!revision) throw new Error("no revision");
    const settled = vi.fn();
    void store.slots.kept(SLOT, revision).then(settled);
    return settled;
  }
  const tick = () => new Promise((resolve) => setImmediate(resolve));

  it("settles at once when it is, though the debounce had not run", async () => {
    const storage = memoryStorage();
    const settled = kept(createDraftStore(storage), "shared");
    await tick();
    expect(settled).toHaveBeenCalledOnce();
    expect(createDraftStore(storage).readNewThreadDraft("host_a", "~/code")).toBe("shared");
  });

  it("waits while storage is full, and settles with the write that lands", async () => {
    const { storage, state } = fillable();
    const store = createDraftStore(storage);
    const settled = kept(store, "shared");
    store.flush();
    await tick();
    expect(store.readNewThreadDraft("host_a", "~/code")).toBe("shared");
    expect(settled).not.toHaveBeenCalled();
    // An app killed now has nothing of it.
    expect(createDraftStore(storage).readNewThreadDraft("host_a", "~/code")).toBe("");

    state.full = false;
    store.writeNewThreadDraft("host_a", "~/code", "shared, and more");
    store.flush();
    await tick();
    expect(settled).toHaveBeenCalledOnce();
    expect(createDraftStore(storage).readNewThreadDraft("host_a", "~/code")).toBe(
      "shared, and more",
    );
  });

  it("never settles without a storage, until the person sent or emptied the draft", async () => {
    const store = createDraftStore(null);
    const settled = kept(store, "shared");
    store.flush();
    await tick();
    expect(settled).not.toHaveBeenCalled();
    store.clearNewThreadDraft("host_a", "~/code");
    await tick();
    expect(settled).toHaveBeenCalledOnce();
  });

  it("is not settled by what comes after words that left for a start", async () => {
    const { storage, state } = fillable();
    const store = createDraftStore(storage);
    const settled = kept(store, "shared");
    const sent = store.readNewThreadDraftRevision("host_a", "~/code");
    const answered = store.slots.takeWaits(SLOT, sent);
    store.clearNewThreadDraftIfRevision("host_a", "~/code", sent);
    state.full = false;
    store.writeNewThreadDraft("host_a", "~/code", "the next task");
    store.flush();
    store.clearNewThreadDraft("host_a", "~/code");
    await tick();
    expect(settled).not.toHaveBeenCalled();
    answered();
    answered();
    await tick();
    expect(settled).toHaveBeenCalledOnce();
  });

  it("leaves words that came after the start to their own draft", async () => {
    const { storage, state } = fillable();
    const store = createDraftStore(storage);
    const first = kept(store, "first");
    const sent = store.readNewThreadDraftRevision("host_a", "~/code");
    const second = kept(store, "first\n\nsecond");
    store.slots.takeWaits(SLOT, sent)();
    await tick();
    expect(first).toHaveBeenCalledOnce();
    expect(second).not.toHaveBeenCalled();
    state.full = false;
    store.flush();
    await tick();
    expect(second).toHaveBeenCalledOnce();
  });

  it("settles when the person empties the box and leaves its pull request", async () => {
    const { storage } = fillable();
    const store = createDraftStore(storage);
    const settled = kept(store, "shared");
    store.writeNewThreadDraft("host_a", "~/code", "", { pull: PULL });
    await tick();
    expect(settled).toHaveBeenCalledOnce();
  });

  it("is not settled by a send that another tab's text overtook", async () => {
    const { storage, state } = fillable();
    const store = createDraftStore(storage);
    const settled = kept(store, "shared");
    const sent = store.readNewThreadDraftRevision("host_a", "~/code");
    storage.data.set(
      draftStorageKey("new-thread", "host_a", "~/code"),
      JSON.stringify({ text: "theirs", updatedAt: Date.now() + 1000, nonce: "other" }),
    );
    expect(store.clearNewThreadDraftIfRevision("host_a", "~/code", sent)).toBe(false);
    state.full = false;
    store.writeNewThreadDraft("host_a", "~/code", "mine again");
    store.flush();
    await tick();
    expect(settled).not.toHaveBeenCalled();
  });

  it("knows whether a restart finds the words, the mode and the pull request as they are", () => {
    const { storage, state } = fillable();
    const store = createDraftStore(storage);
    const draft = { text: "words", pickedMode: "plan" as const, pull: PULL };
    store.slots.write(SLOT, draft);
    expect(store.slots.isStored(SLOT, draft)).toBe(false);
    state.full = false;
    expect(store.slots.isStored(SLOT, draft)).toBe(true);
    for (const other of [
      { ...draft, text: "others" },
      { ...draft, pickedMode: undefined },
      { text: "words", pickedMode: "plan" as const },
      { ...draft, pull: { ...PULL, headSha: "another" } },
      { text: "" },
    ]) {
      expect(store.slots.isStored(SLOT, other as typeof draft)).toBe(false);
    }
    const nowhere = createDraftStore(null);
    nowhere.slots.write(SLOT, draft);
    expect(nowhere.slots.isStored(SLOT, draft)).toBe(false);
  });

  it("does not take a missing pull request without words for a stored one", () => {
    const { storage, state } = fillable();
    const store = createDraftStore(storage);
    expect(store.slots.isStored(SLOT, { text: "" })).toBe(true);
    for (const draft of [
      { text: "", pull: PULL },
      { text: "", pickedMode: "plan" as const },
    ]) {
      state.full = true;
      store.slots.write(SLOT, draft);
      expect(store.slots.isStored(SLOT, draft)).toBe(false);
      state.full = false;
      expect(store.slots.isStored(SLOT, draft)).toBe(true);
      expect(createDraftStore(storage).slots.read(SLOT)).toMatchObject(draft);
    }
  });

  it("never settles when another tab's newer text took its place", async () => {
    const { storage, state } = fillable();
    const store = createDraftStore(storage);
    const settled = kept(store, "shared");
    state.full = false;
    const key = draftStorageKey("new-thread", "host_a", "~/code");
    storage.data.set(
      key,
      JSON.stringify({ text: "theirs", updatedAt: Date.now() + 1000, nonce: "other" }),
    );
    store.flush();
    await tick();
    expect(store.readNewThreadDraft("host_a", "~/code")).toBe("theirs");
    expect(settled).not.toHaveBeenCalled();
  });
});

describe("draft store", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("persists a draft after the debounce, under its own key", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage, { now: () => 1 });

    store.writeThreadDraft("host_a", "thread_1", "hello");
    expect(storage.data.size).toBe(0);

    vi.advanceTimersByTime(299);
    expect(storage.data.size).toBe(0);
    vi.advanceTimersByTime(1);

    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("hello");
  });

  it("debounces a burst of edits into one write", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);

    store.writeThreadDraft("host_a", "thread_1", "h");
    vi.advanceTimersByTime(200);
    store.writeThreadDraft("host_a", "thread_1", "he");
    vi.advanceTimersByTime(200);
    store.writeThreadDraft("host_a", "thread_1", "hello");
    vi.advanceTimersByTime(299);
    expect(storage.setItem).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);

    expect(storage.setItem).toHaveBeenCalledTimes(1);
    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("hello");
  });

  it("flushes immediately and cancels the pending timer", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);

    store.writeThreadDraft("host_a", "thread_1", "hello");
    store.flush();
    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("hello");

    vi.advanceTimersByTime(300);
    expect(storage.setItem).toHaveBeenCalledTimes(1);
  });

  it("keeps the same thread id on two hosts apart", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);

    store.writeThreadDraft("host_a", "thread_1", "on a");
    store.writeThreadDraft("host_b", "thread_1", "on b");
    store.flush();

    expect(store.readThreadDraft("host_a", "thread_1")).toBe("on a");
    expect(store.readThreadDraft("host_b", "thread_1")).toBe("on b");
  });

  it("clears a draft without a pending write resurrecting it", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);

    store.writeThreadDraft("host_a", "thread_1", "send me");
    store.flush();
    store.writeThreadDraft("host_a", "thread_1", "newer but unsent");
    store.clearThreadDraft("host_a", "thread_1");
    vi.advanceTimersByTime(300);

    expect(store.readThreadDraft("host_a", "thread_1")).toBe("");
    expect(storage.data.size).toBe(0);
  });

  it("never drops or leaves out what was written for a computer that refuses this device (ADR-297)", () => {
    const day = 24 * 60 * 60 * 1000;
    const old = (text: string) => JSON.stringify({ text, updatedAt: 0 });
    const storage = memoryStorage({
      [threadKey("host_a", "th")]: old("for a"),
      [draftStorageKey("new-thread", "host_a", "~/code")]: old("start on a"),
      [threadKey("host_b", "th")]: old("for b"),
    });
    const store = createDraftStore(storage, {
      now: () => 90 * day,
      outOfReach: (host) => host === "host_a",
    });
    expect(store.readThreadDraft("host_b", "th")).toBe("");
    expect(
      store.slots
        .all(({ host }) => host === "host_a" || host === "host_b")
        .map((draft) => draft.text)
        .sort(),
    ).toEqual(["for a", "start on a"]);
  });

  it("drops drafts older than 30 days at load, and keeps the rest", () => {
    const day = 24 * 60 * 60 * 1000;
    const storage = memoryStorage({
      [threadKey("host_a", "old_thread")]: JSON.stringify({ text: "old", updatedAt: 0 }),
      [draftStorageKey("new-thread", "host_a", "~/code")]: JSON.stringify({
        text: "old prompt",
        updatedAt: 0,
      }),
      [threadKey("host_a", "recent_thread")]: JSON.stringify({
        text: "recent",
        updatedAt: 29 * day,
      }),
    });
    const store = createDraftStore(storage, { now: () => 31 * day });

    expect(store.readThreadDraft("host_a", "recent_thread")).toBe("recent");
    expect(store.readThreadDraft("host_a", "old_thread")).toBe("");
    expect(store.readNewThreadDraft("host_a", "~/code")).toBe("");
    expect(storage.data.size).toBe(1);
  });

  it("expires drafts by age, not by which threads a daemon lists", () => {
    const day = 24 * 60 * 60 * 1000;
    const storage = memoryStorage({
      [threadKey("wsl_host", "child_thread")]: JSON.stringify({
        text: "child draft",
        updatedAt: 2 * day,
      }),
      [threadKey("same_id_host", "shared_thread")]: JSON.stringify({
        text: "other machine",
        updatedAt: 2 * day,
      }),
    });
    const store = createDraftStore(storage, { now: () => 3 * day });

    expect(store.readThreadDraft("wsl_host", "child_thread")).toBe("child draft");
    expect(store.readThreadDraft("same_id_host", "shared_thread")).toBe("other machine");
  });

  it("clears a draft only while it is still the revision that was submitted", () => {
    const storage = memoryStorage();
    let time = 100;
    const store = createDraftStore(storage, { now: () => time });
    store.writeThreadDraft("host_a", "thread_1", "submitted");
    store.flush();
    const submitted = store.readThreadDraftRevision("host_a", "thread_1");

    time = 200;
    store.writeThreadDraft("host_a", "thread_1", "newer from another tab");
    store.flush();

    expect(store.clearThreadDraftIfRevision("host_a", "thread_1", submitted)).toBe(false);
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("newer from another tab");

    const newer = store.readThreadDraftRevision("host_a", "thread_1");
    expect(store.clearThreadDraftIfRevision("host_a", "thread_1", newer)).toBe(true);
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("");
  });

  it("keeps another tab's newer draft when a clear would flush an older write", () => {
    const storage = memoryStorage();
    const tabA = createDraftStore(storage, { now: () => 5, nonce: "tab-a" });
    const tabB = createDraftStore(storage, { now: () => 5, nonce: "tab-b" });

    // A's message starts before its debounce fires.
    const submitted = tabA.writeThreadDraft("host_a", "thread_1", "sent from A");
    // B saves newer text for the same slot while the send waits.
    tabB.writeThreadDraft("host_a", "thread_1", "newer from B");
    tabB.flush();

    expect(tabA.clearThreadDraftIfRevision("host_a", "thread_1", submitted)).toBe(false);
    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("newer from B");

    // The queued write is dropped, not flushed over the newer text later.
    tabA.flush();
    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("newer from B");
    expect(tabB.readThreadDraft("host_a", "thread_1")).toBe("newer from B");
  });

  it("does not let a debounced write replace a revision it never saw", () => {
    const storage = memoryStorage();
    // B's edit happened a millisecond later, so A's queued write is stale
    // even though A only gets around to flushing it afterwards.
    const tabA = createDraftStore(storage, { now: () => 5, nonce: "tab-a" });
    const tabB = createDraftStore(storage, { now: () => 6, nonce: "tab-b" });

    tabA.writeThreadDraft("host_a", "thread_1", "older from A");
    tabB.writeThreadDraft("host_a", "thread_1", "newer from B");
    tabB.flush();

    tabA.flush();

    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("newer from B");
    expect(tabA.readThreadDraft("host_a", "thread_1")).toBe("newer from B");
  });

  it("keeps the edit a second tab flushes inside the debounce window", () => {
    const storage = memoryStorage();
    const tabA = createDraftStore(storage, { now: () => 5, nonce: "tab-a" });
    const tabB = createDraftStore(storage, { now: () => 6, nonce: "tab-b" });

    // Both tabs type before either debounce fires. The later flush must land
    // instead of being discarded because storage moved since it was queued.
    tabA.writeThreadDraft("host_a", "thread_1", "from A");
    tabB.writeThreadDraft("host_a", "thread_1", "from B");
    tabA.flush();
    tabB.flush();

    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("from B");
    expect(tabA.readThreadDraft("host_a", "thread_1")).toBe("from B");
  });

  it("reports the winning text when a queued edit was older", () => {
    const storage = memoryStorage();
    const changes: DraftChange[] = [];
    const tabA = createDraftStore(storage, {
      now: () => 5,
      nonce: "tab-a",
      onAdopt: (change) => changes.push(change),
    });
    const tabB = createDraftStore(storage, { now: () => 9, nonce: "tab-b" });

    tabA.writeThreadDraft("host_a", "thread_1", "older");
    tabB.writeThreadDraft("host_a", "thread_1", "newer");
    tabB.flush();
    tabA.flush();

    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("newer");
    expect(tabA.readThreadDraft("host_a", "thread_1")).toBe("newer");
    // The tab whose edit lost has to re-render, or its box keeps showing text
    // the store no longer has.
    expect(changes).toHaveLength(1);
    expect(changes[0]?.text).toBe("newer");
    expect(changes[0]?.revision).toEqual({ updatedAt: 9, nonce: "tab-b" });
  });

  it("knows whether a slot is as this tab last loaded or wrote it, and changes nothing", () => {
    const storage = memoryStorage();
    const tabA = createDraftStore(storage, { now: () => 5, nonce: "tab-a" });
    // The same millisecond: only what is stored tells the two apart.
    const tabB = createDraftStore(storage, { now: () => 5, nonce: "tab-b" });
    const slot = { scope: "new-thread", host: "host_a", target: "~/p" } as const;
    const key = "rein.draft.v2.new-thread.host_a.~%2Fp";
    tabA.readNewThreadDraftEntry("host_a", "~/p");
    expect(tabA.slots.isAsLoaded(slot)).toBe(true);
    tabA.writeNewThreadDraft("host_a", "~/p", "waits");
    expect(tabA.slots.isAsLoaded(slot)).toBe(true);
    tabB.writeNewThreadDraft("host_a", "~/p", "theirs");
    tabB.flush();
    const raw = storage.getItem(key);
    expect(tabA.slots.isAsLoaded(slot)).toBe(false);
    // Neither a plain read nor the event takes it over.
    tabA.slots.read(slot);
    tabA.applyStorageEvent(key, raw);
    expect(tabA.slots.isAsLoaded(slot)).toBe(false);
    expect(storage.getItem(key)).toBe(raw);
    // Opened again, or written over by typing, it is this tab's draft.
    tabA.flush();
    tabA.readNewThreadDraftEntry("host_a", "~/p");
    expect(tabA.slots.isAsLoaded(slot)).toBe(true);
  });

  it("takes the older words out with those that a full storage refused", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);
    store.writeThreadDraft("host_a", "thread_1", "stored");
    store.flush();
    storage.setItem = () => {
      throw new DOMException("full", "QuotaExceededError");
    };
    const revision = store.writeThreadDraft("host_a", "thread_1", "stored, and more");
    expect(store.clearThreadDraftIfRevision("host_a", "thread_1", revision)).toBe(true);
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("");
  });

  it("reads the text and its revision together", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage, { now: () => 42, nonce: "tab-a" });
    store.writeThreadDraft("host_a", "thread_1", "loaded");
    store.flush();

    const fresh = createDraftStore(storage, { now: () => 42 });
    expect(fresh.readThreadDraftEntry("host_a", "thread_1")).toEqual({
      text: "loaded",
      revision: { updatedAt: 42, nonce: "tab-a" },
    });
  });

  it("gives every write its own revision, even across tabs in one millisecond", () => {
    const storage = memoryStorage();
    const tabA = createDraftStore(storage, { now: () => 5, nonce: "tab-a" });
    const tabB = createDraftStore(storage, { now: () => 5, nonce: "tab-b" });

    const first = tabA.writeThreadDraft("host_a", "thread_1", "first");
    tabA.flush();
    const second = tabB.writeThreadDraft("host_a", "thread_1", "second");
    tabB.flush();

    expect(first?.nonce).toBe("tab-a");
    expect(second?.nonce).toBe("tab-b");
    expect(second?.updatedAt).toBeGreaterThan(first?.updatedAt ?? 0);
    expect(tabA.readThreadDraftRevision("host_a", "thread_1")).toEqual(second);
    expect(tabA.readThreadDraft("host_a", "thread_1")).toBe("second");
  });

  it("advances the revision within the same millisecond", () => {
    const store = createDraftStore(memoryStorage(), { now: () => 7, nonce: "tab-a" });
    const first = store.writeThreadDraft("host_a", "thread_1", "one");
    const second = store.writeThreadDraft("host_a", "thread_1", "one more");

    expect(second?.updatedAt).toBeGreaterThan(first?.updatedAt ?? 0);
    expect(second?.nonce).toBe("tab-a");
  });

  it("lets the later flush land when two tabs write in the same millisecond", () => {
    const storage = memoryStorage();
    // Same clock reading, distinct tabs: neither write is known to be newer,
    // so the flush that runs later wins and the other tab re-reads it. A loss
    // here would mean both tabs think their own text is saved.
    const tabA = createDraftStore(storage, { now: () => 50, nonce: "tab-a" });
    const tabB = createDraftStore(storage, { now: () => 50, nonce: "tab-b" });

    tabA.writeThreadDraft("host_a", "thread_1", "from A");
    tabB.writeThreadDraft("host_a", "thread_1", "from B");
    tabA.flush();
    tabB.flush();

    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("from B");
    expect(tabB.readThreadDraft("host_a", "thread_1")).toBe("from B");
    expect(tabA.readThreadDraft("host_a", "thread_1")).toBe("from B");
  });

  it("compares both halves of a revision before clearing", () => {
    const store = createDraftStore(memoryStorage(), { now: () => 10, nonce: "tab-a" });
    store.writeThreadDraft("host_a", "thread_1", "one");
    store.flush();

    expect(
      store.clearThreadDraftIfRevision("host_a", "thread_1", { updatedAt: 10, nonce: "tab-b" }),
    ).toBe(false);
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("one");
  });

  it("retries a failed removal only while the stored revision still matches", () => {
    const key = threadKey("host_a", "thread_1");
    const data = new Map<string, string>();
    let failRemove = false;
    const storage: DraftStorage = {
      getItem: (current) => data.get(current) ?? null,
      setItem: (current, value) => {
        data.set(current, value);
      },
      removeItem: (current) => {
        if (failRemove) throw new Error("blocked");
        data.delete(current);
      },
      key: (index) => [...data.keys()][index] ?? null,
      get length() {
        return data.size;
      },
    };
    const store = createDraftStore(storage, { nonce: "tab-a" });
    store.writeThreadDraft("host_a", "thread_1", "sent");
    store.flush();
    const revision = store.readThreadDraftRevision("host_a", "thread_1");

    failRemove = true;
    expect(store.clearThreadDraftIfRevision("host_a", "thread_1", revision)).toBe(true);
    expect(data.has(key)).toBe(true);

    // Another tab saves newer text before the removal can be retried.
    const updatedAt = (revision?.updatedAt ?? 0) + 1;
    data.set(key, JSON.stringify({ text: "newer", updatedAt, nonce: "tab-b" }));
    failRemove = false;
    store.flush();

    expect(data.has(key)).toBe(true);
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("newer");
  });

  it("clears only the submitted folder's new-thread draft", () => {
    const storage = memoryStorage();
    let time = 100;
    const store = createDraftStore(storage, { now: () => time });
    store.writeNewThreadDraft("host_a", "~/code/api", "api work");
    store.flush();
    const submitted = store.readNewThreadDraftRevision("host_a", "~/code/api");

    time = 200;
    store.writeNewThreadDraft("host_a", "~/code/web", "web work");
    store.flush();

    expect(store.clearNewThreadDraftIfRevision("host_a", "~/code/api", submitted)).toBe(true);
    expect(store.readNewThreadDraft("host_a", "~/code/api")).toBe("");
    expect(store.readNewThreadDraft("host_a", "~/code/web")).toBe("web work");
  });

  it("caps the store by removing the oldest draft keys", () => {
    const storage = memoryStorage();
    let time = 0;
    const store = createDraftStore(storage, { maxDrafts: 3, now: () => ++time });

    store.writeThreadDraft("host_a", "t1", "one");
    store.writeThreadDraft("host_a", "t2", "two");
    store.writeThreadDraft("host_a", "t3", "three");
    store.writeThreadDraft("host_a", "t4", "four");
    store.flush();

    const keys = [...storage.data.keys()].filter((key) => key.startsWith(DRAFT_KEY_PREFIX));
    expect(keys).toHaveLength(3);
    expect(store.readThreadDraft("host_a", "t1")).toBe("");
    expect(store.readThreadDraft("host_a", "t2")).toBe("two");
    expect(store.readThreadDraft("host_a", "t3")).toBe("three");
    expect(store.readThreadDraft("host_a", "t4")).toBe("four");
  });

  it("gives up the spare file copies kept with attachment trays before draft text", () => {
    // A store full of trays whose committed files kept spare byte copies.
    const stored = new Map<string, string>();
    const spare = "x".repeat(4_000);
    for (const tray of ["a", "b", "c", "d"]) {
      stored.set(
        `rein.attachments.v1.thread%3A${tray}`,
        JSON.stringify({
          updatedAt: 1_000,
          items: [
            {
              key: `att-${tray}`,
              name: "shot.png",
              mime: "image/png",
              size: 3_000,
              blob: { id: tray.repeat(64), name: "shot.png", mime: "image/png", size: 3_000 },
              data: spare,
            },
          ],
        }),
      );
    }
    // Room for what is stored and a little more, as a full origin has.
    const quota = [...stored.values()].reduce((sum, value) => sum + value.length, 0) + 500;
    const storage: DraftStorage = {
      getItem: (key) => stored.get(key) ?? null,
      setItem: (key, value) => {
        const others = [...stored].reduce(
          (sum, [other, text]) => (other === key ? sum : sum + text.length),
          0,
        );
        if (others + value.length > quota) throw new Error("QuotaExceededError");
        stored.set(key, value);
      },
      removeItem: (key) => {
        stored.delete(key);
      },
      key: (index) => [...stored.keys()][index] ?? null,
      get length() {
        return stored.size;
      },
    };
    const store = createDraftStore(storage);
    const reply = "a long reply ".repeat(300);

    store.writeThreadDraft("host_a", "t5", reply);
    store.flush();

    // The text reached storage, not only memory: it survives a reload.
    expect(createDraftStore(storage).readThreadDraft("host_a", "t5")).toBe(reply);
    // The trays keep their references, so the files still go by id.
    for (const [key, value] of stored) {
      if (!key.startsWith("rein.attachments.v1.")) continue;
      const [item] = (JSON.parse(value) as { items: Record<string, unknown>[] }).items;
      expect(item?.blob).toBeDefined();
      expect(item?.data).toBeUndefined();
    }
  });

  it("does not count a quota-failed write against the cap", () => {
    const stored = new Map<string, string>();
    const quotaKey = threadKey("host_a", "t3");
    const base = 1_000;
    stored.set(threadKey("host_a", "t1"), JSON.stringify({ text: "one", updatedAt: base + 1 }));
    stored.set(threadKey("host_a", "t2"), JSON.stringify({ text: "two", updatedAt: base + 2 }));
    const storage: DraftStorage = {
      getItem: (key) => stored.get(key) ?? null,
      setItem: (key, value) => {
        if (key === quotaKey) throw new Error("quota exceeded");
        stored.set(key, value);
      },
      removeItem: (key) => {
        stored.delete(key);
      },
      key: (index) => [...stored.keys()][index] ?? null,
      get length() {
        return stored.size;
      },
    };
    const store = createDraftStore(storage, { maxDrafts: 2, now: () => base + 100 });

    store.writeThreadDraft("host_a", "t3", "could not save");
    store.flush();

    // The failed write is still readable from memory, but it never occupied a
    // slot, so neither stored draft was evicted to make room for it.
    expect(store.readThreadDraft("host_a", "t3")).toBe("could not save");
    expect(stored.has(threadKey("host_a", "t1"))).toBe(true);
    expect(stored.has(threadKey("host_a", "t2"))).toBe(true);
  });

  it("trims an over-cap store when it loads", () => {
    const base = 1_700_000_000_000;
    const initial: Record<string, string> = {};
    for (let index = 0; index < MAX_STORED_DRAFTS + 5; index += 1) {
      initial[threadKey("host_a", `t${index}`)] = JSON.stringify({
        text: `draft ${index}`,
        updatedAt: base + index,
      });
    }
    const storage = memoryStorage(initial);
    const store = createDraftStore(storage, { now: () => base + MAX_STORED_DRAFTS + 10 });

    expect(store.readThreadDraft("host_a", "t0")).toBe("");
    expect([...storage.data.keys()].filter((key) => key.startsWith(DRAFT_KEY_PREFIX))).toHaveLength(
      MAX_STORED_DRAFTS,
    );
  });

  it("keeps working when storage throws", () => {
    const storage: DraftStorage = {
      getItem: () => {
        throw new Error("blocked");
      },
      setItem: () => {
        throw new Error("blocked");
      },
      removeItem: () => {
        throw new Error("blocked");
      },
      key: () => {
        throw new Error("blocked");
      },
      get length(): number {
        throw new Error("blocked");
      },
    };
    const store = createDraftStore(storage);

    expect(() => store.writeThreadDraft("host_a", "thread_1", "still here")).not.toThrow();
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("still here");
    expect(() => store.flush()).not.toThrow();
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("still here");
  });

  it("ignores corrupt values, and drops them from storage", () => {
    const key = threadKey("host_a", "thread_1");
    const storage = memoryStorage({ [key]: "not json" });
    const store = createDraftStore(storage);

    expect(store.readThreadDraft("host_a", "thread_1")).toBe("");
    expect(storage.data.has(key)).toBe(false);
    store.writeThreadDraft("host_a", "thread_1", "fresh");
    store.flush();
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("fresh");
  });

  it("keeps a temporary thread's draft in memory until the real id exists", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage, { now: () => 1 });

    store.writeThreadDraft("host_a", "local-thread-1", "typed before it existed");
    store.flush();

    // A temporary id must never reach storage: another session could reuse it.
    expect(storage.data.size).toBe(0);
    expect(store.readThreadDraft("host_a", "local-thread-1")).toBe("typed before it existed");

    store.moveThreadDraft("host_a", "local-thread-1", "thread_1");

    expect(store.readThreadDraft("host_a", "local-thread-1")).toBe("");
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("typed before it existed");
    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("typed before it existed");
    expect(storage.data.has(threadKey("host_a", "local-thread-1"))).toBe(false);
  });

  it("drops a temporary thread key a development build left in storage", () => {
    const tempKey = threadKey("host_a", "local-thread-9");
    const storage = memoryStorage({
      [tempKey]: JSON.stringify({ text: "stale", updatedAt: 1 }),
    });
    const store = createDraftStore(storage, { now: () => 1 });

    expect(store.readThreadDraft("host_a", "local-thread-9")).toBe("");
    expect(storage.data.has(tempKey)).toBe(false);
  });

  it("does not evict a draft whose age it could not read", () => {
    const base = 1_000;
    const unreadable = threadKey("host_a", "unreadable");
    const storage = memoryStorage(
      {
        [unreadable]: JSON.stringify({ text: "keep", updatedAt: base }),
        [threadKey("host_a", "old")]: JSON.stringify({ text: "old", updatedAt: base + 1 }),
        [threadKey("host_a", "new")]: JSON.stringify({ text: "new", updatedAt: base + 2 }),
      },
      new Set([unreadable]),
    );
    createDraftStore(storage, { maxDrafts: 2, now: () => base + 100 }).readThreadDraft(
      "host_a",
      "new",
    );

    // Unknown age means it is not treated as the oldest; the oldest readable
    // draft goes instead.
    expect(storage.data.has(unreadable)).toBe(true);
    expect(storage.data.has(threadKey("host_a", "old"))).toBe(false);
    expect(storage.data.has(threadKey("host_a", "new"))).toBe(true);
  });

  it("works without storage, keeping drafts in memory", () => {
    const store = createDraftStore(null);

    store.writeThreadDraft("host_a", "thread_1", "memory only");
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("memory only");
    expect(() => store.flush()).not.toThrow();
  });

  it("removes a draft when its text becomes empty", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);

    store.writeThreadDraft("host_a", "thread_1", "hello");
    store.flush();
    store.writeThreadDraft("host_a", "thread_1", "");
    store.flush();

    expect(store.readThreadDraft("host_a", "thread_1")).toBe("");
    expect(storage.data.size).toBe(0);
  });

  it("does not resurrect an older stored draft when the box is emptied", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);

    store.writeThreadDraft("host_a", "thread_1", "first");
    store.flush();
    store.writeThreadDraft("host_a", "thread_1", "first and more");
    store.writeThreadDraft("host_a", "thread_1", "");
    vi.advanceTimersByTime(300);

    expect(store.readThreadDraft("host_a", "thread_1")).toBe("");
    expect(storage.data.size).toBe(0);
  });

  it("lets two tabs write their own drafts without erasing each other", () => {
    const storage = memoryStorage();
    const tabA = createDraftStore(storage, { now: () => 1 });
    const tabB = createDraftStore(storage, { now: () => 2 });

    tabA.writeThreadDraft("host_a", "thread_1", "tab A");
    tabA.flush();
    tabB.writeThreadDraft("host_a", "thread_2", "tab B");
    tabB.flush();

    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("tab A");
    expect(storedText(storage, threadKey("host_a", "thread_2"))).toBe("tab B");
    // Each tab reads through to storage, so both see both drafts.
    expect(tabB.readThreadDraft("host_a", "thread_1")).toBe("tab A");
    expect(tabA.readThreadDraft("host_a", "thread_2")).toBe("tab B");
  });

  it("flushes only the keys this tab changed", () => {
    const storage = memoryStorage();
    const tabA = createDraftStore(storage);
    tabA.writeThreadDraft("host_a", "thread_1", "tab A");
    tabA.flush();
    vi.mocked(storage.setItem).mockClear();

    const tabB = createDraftStore(storage);
    tabB.writeThreadDraft("host_a", "thread_2", "tab B");
    tabB.flush();

    expect(storage.setItem).toHaveBeenCalledTimes(1);
    expect(storage.setItem).toHaveBeenCalledWith(
      threadKey("host_a", "thread_2"),
      expect.stringContaining("tab B"),
    );
  });

  it("adopts another tab's change unless this tab has an unsaved edit", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);
    const key = threadKey("host_a", "thread_1");

    store.writeThreadDraft("host_a", "thread_1", "local saved");
    store.flush();

    const remote = JSON.stringify({ text: "from the other tab", updatedAt: 4 });
    storage.data.set(key, remote);

    expect(store.applyStorageEvent(key, remote)?.text).toBe("from the other tab");
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("from the other tab");

    store.writeThreadDraft("host_a", "thread_1", "local, being typed");
    expect(store.applyStorageEvent(key, JSON.stringify({ text: "remote", updatedAt: 5 }))).toBe(
      null,
    );
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("local, being typed");
  });

  it("counts what another tab typed and erased again, though no words are left of it", () => {
    const storage = memoryStorage();
    const slot = { scope: "thread", host: "host_a", target: "thread_1" } as const;
    const key = threadKey("host_a", "thread_1");
    const store = createDraftStore(storage);
    const before = store.slots.mark(slot);
    const typed = JSON.stringify({ text: "And", updatedAt: 4, nonce: "other" });
    storage.data.set(key, typed);
    store.applyStorageEvent(key, typed);
    storage.data.delete(key);
    const between = store.slots.mark(slot);
    store.applyStorageEvent(key, null);
    expect(store.slots.read(slot).revision).toBeNull();
    expect(store.slots.mark(slot)).not.toBe(before);
    // The removal is one of its own.
    expect(store.slots.mark(slot)).not.toBe(between);
  });

  it("says that words are only in memory: refused ones, and those of a thread that starts", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);
    store.writeThreadDraft("host_a", "thread_1", "typed");
    // What only waits is stored first.
    expect(store.holdsWords()).toBe(false);
    expect(storedText(storage, threadKey("host_a", "thread_1"))).toBe("typed");

    const setItem = storage.setItem;
    storage.setItem = () => {
      throw new Error("full");
    };
    store.writeThreadDraft("host_a", "thread_1", "typed more");
    expect(store.holdsWords()).toBe(true);
    storage.setItem = setItem;
    expect(store.holdsWords()).toBe(false);

    store.writeThreadDraft("host_a", "local-thread-1", "while it starts");
    expect(store.holdsWords()).toBe(true);
    store.moveThreadDraft("host_a", "local-thread-1", "thread_2");
    expect(store.holdsWords()).toBe(false);

    const unkept = createDraftStore(null);
    expect(unkept.holdsWords()).toBe(false);
    unkept.writeThreadDraft("host_a", "thread_1", "typed");
    expect(unkept.holdsWords()).toBe(true);
  });

  it("removes a corrupt value reported by another tab", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);
    const key = threadKey("host_a", "thread_1");
    storage.data.set(key, "not json");

    const change = store.applyStorageEvent(key, "not json");

    expect(change).toEqual({
      scope: "thread",
      host: "host_a",
      target: "thread_1",
      text: "",
      revision: null,
    });
    expect(storage.data.has(key)).toBe(false);
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("");
  });

  it("does not delete a value repaired after a stale corrupt event", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);
    const key = threadKey("host_a", "thread_1");
    // The event carries the old garbage, but storage now holds good text
    // written after it (for example by a retry in another tab).
    const repaired = JSON.stringify({
      text: "repaired",
      updatedAt: Date.now(),
      nonce: "tab-b",
    });
    storage.data.set(key, repaired);

    const change = store.applyStorageEvent(key, "not json");

    expect(change?.text).toBe("repaired");
    expect(storage.data.get(key)).toBe(repaired);
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("repaired");
  });

  it("clears the open composer when another tab removes the draft", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);
    store.writeThreadDraft("host_a", "thread_1", "saved");
    store.flush();

    storage.data.delete(threadKey("host_a", "thread_1"));
    const change = store.applyStorageEvent(threadKey("host_a", "thread_1"), null);

    expect(change?.text).toBe("");
    expect(store.readThreadDraft("host_a", "thread_1")).toBe("");
  });

  it("remembers the last folder per host", () => {
    const storage = memoryStorage();
    const store = createDraftStore(storage);

    store.writeLastWorkspace("host_a", "  ~/code/api  ");
    store.writeLastWorkspace("host_b", "~/work");

    expect(store.readLastWorkspace("host_a")).toBe("~/code/api");
    expect(store.readLastWorkspace("host_b")).toBe("~/work");
    expect(store.readLastWorkspace("host_c")).toBe("");
  });
});

describe("draft flush wiring", () => {
  function fakeTarget() {
    const listeners = new Map<string, Set<() => void>>();
    return {
      addEventListener: vi.fn((type: string, listener: () => void) => {
        const set = listeners.get(type) ?? new Set();
        set.add(listener);
        listeners.set(type, set);
      }),
      removeEventListener: vi.fn((type: string, listener: () => void) => {
        listeners.get(type)?.delete(listener);
      }),
      fire(type: string) {
        for (const listener of [...(listeners.get(type) ?? [])]) listener();
      },
      count(type: string) {
        return listeners.get(type)?.size ?? 0;
      },
    };
  }

  it("flushes on pagehide and on visibilitychange only when hidden", () => {
    const target = fakeTarget();
    const flush = vi.fn();
    let hidden = false;
    installDraftFlushHandlers(target, () => hidden, flush);

    target.fire("visibilitychange");
    expect(flush).not.toHaveBeenCalled();

    hidden = true;
    target.fire("visibilitychange");
    expect(flush).toHaveBeenCalledTimes(1);

    target.fire("pagehide");
    expect(flush).toHaveBeenCalledTimes(2);
  });

  it("removes both listeners when torn down", () => {
    const target = fakeTarget();
    const stop = installDraftFlushHandlers(target, () => true, vi.fn());
    expect(target.count("pagehide")).toBe(1);
    expect(target.count("visibilitychange")).toBe(1);

    stop();

    expect(target.count("pagehide")).toBe(0);
    expect(target.count("visibilitychange")).toBe(0);
  });
});
