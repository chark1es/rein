// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  attachmentStorageKey,
  newThreadTrayKey,
  threadTrayKey,
} from "@/features/attachments/trayIndex";
import { referencesKey } from "./composerReferences";
import { stashKey } from "./draftContents";
import { draftStorageKey, drafts, parseDraftStorageKey } from "./drafts";
import {
  hasAnyAfter,
  type IsAsked,
  isAfter,
  type KeptHosts,
  keptEntries,
  mayGoTo,
  newThreadHost,
  oldEntries,
  ownedHost,
  parseKeptKey,
  resetKeptHostsForTests,
  setKeptHosts,
  setOldOwner,
  storedHost,
  takeOldSlot,
  threadPlace,
} from "./keptHost";
import { writePendingDraftStart } from "./pendingStarts";
import { stashesOf } from "./promptStash";
import { approvalDrafts, formDrafts, queuedEdits } from "./sideDrafts";

const HOST = "host_studio";
const [A, B] = ["paired:a", "paired:b"];
const words = (text: string) => JSON.stringify({ text, updatedAt: Date.now(), nonce: "n" });
const keys = () => Object.keys(localStorage).sort();

/** Two computers named studio: `t_a` is on the first, `t_b` on the second, which is in front. */
function twoStudios(way = "machine:b", mayTake: KeptHosts["mayTake"] = () => true): void {
  setKeptHosts({
    ofThread: (host, id) => (host !== HOST ? null : id === "t_a" ? A : id === "t_b" ? B : null),
    ofComputer: (machine) => (machine === "machine:a" ? A : B),
    ofClient: (client) => (client as { owner: string }).owner,
    front: () => way,
    countOf: () => 1,
    hasThread: () => false,
    mayTake,
    remember: () => undefined,
  });
}

beforeEach(() => {
  // What an earlier test typed is written a moment later, and would come into this one.
  for (const store of [drafts, approvalDrafts, queuedEdits, formDrafts]) store.flush();
  localStorage.clear();
  resetKeptHostsForTests();
});
afterEach(() => {
  vi.restoreAllMocks();
  resetKeptHostsForTests();
});

describe("the keys of everything kept by host (ADR-323)", () => {
  it("are read and rebuilt just as each store writes them", () => {
    const folder = "~/my.code/a b";
    drafts.writeNewThreadDraft(HOST, folder, "x");
    drafts.writeLastWorkspace(HOST, folder);
    drafts.flush();
    approvalDrafts.write([HOST, "t_1", "approval.1"], {
      answers: [{ picked: [], text: "yes" }],
      feedback: "",
    });
    queuedEdits.write([HOST, "t_1"], { messageId: "m", originalText: "a", text: "b" });
    formDrafts.write(["side-reply", HOST, "t_1"], { text: "x" });
    formDrafts.write(["open-pr", "github:x/y", HOST, "t_1"], { title: "x" });
    for (const store of [approvalDrafts, queuedEdits, formDrafts]) store.flush();
    const submission = { host: HOST, workspace: folder, text: "x", slotWorkspace: folder };
    writePendingDraftStart({
      startId: "s",
      at: Date.now(),
      input: {},
      submission: { ...submission, revision: null },
    } as never);
    for (const key of [
      attachmentStorageKey(threadTrayKey(HOST, "t_1")),
      attachmentStorageKey(newThreadTrayKey(HOST, folder)),
      referencesKey("thread", HOST, "t_1"),
      referencesKey("new-thread", HOST, folder),
      stashKey("thread", HOST, "t_1"),
      stashKey("new-thread", HOST, folder),
      draftStorageKey("thread", HOST, "t_1"),
    ]) {
      localStorage.setItem(key, "[]");
    }
    const all = keys();
    expect(all).toHaveLength(14);
    for (const key of all) {
      const kept = parseKeptKey(key);
      expect(kept?.host, key).toBe(HOST);
      expect(kept?.under(HOST), key).toBe(key);
      expect(["t_1", folder, ""], key).toContain(kept?.target);
      const moved = parseKeptKey(kept?.under(ownedHost(HOST, A)) ?? "");
      expect(moved, key).toMatchObject({ host: ownedHost(HOST, A), target: kept?.target });
    }
    expect(stashKey("new-thread", ownedHost(HOST, A), folder)).toBe(
      parseKeptKey(stashKey("new-thread", HOST, folder))?.under(ownedHost(HOST, A)),
    );
    // A form about no thread is not kept by host.
    expect(parseKeptKey("rein.form-draft.v1.pr-line.account.x")).toBeNull();
  });

  it("are read by an older build as those of a host nobody has", () => {
    const key = draftStorageKey("new-thread", ownedHost(HOST, A), "~/code");
    // The parser is the older build's own: it asks for the hosts it knows by name.
    expect(parseDraftStorageKey(key)?.host).not.toBe(HOST);
    expect(parseDraftStorageKey(key)).toMatchObject({ scope: "new-thread", target: "~/code" });
  });
});

describe("two computers of the same name", () => {
  it("never share a next thread's words, whichever is in front", () => {
    twoStudios();
    const second = newThreadHost(HOST);
    const first = newThreadHost(`${HOST}@@machine:a`);
    expect([first, second]).toEqual([ownedHost(HOST, A), ownedHost(HOST, B)]);
    drafts.writeNewThreadDraft(first, "~/code", "for the first");
    expect(drafts.readNewThreadDraft(second, "~/code")).toBe("");
    // The place a box got once stays that computer's.
    expect(newThreadHost(first)).toBe(first);
  });

  it("have a thread's words by the thread, not by which one is in front", () => {
    twoStudios();
    expect(threadPlace(HOST, "t_a")).toEqual([ownedHost(HOST, A), "t_a"]);
    expect(threadPlace(HOST, "t_b")).toEqual([ownedHost(HOST, B), "t_b"]);
    // Nobody has it: it stays as it was.
    expect(threadPlace(HOST, "t_c")).toEqual([HOST, "t_c"]);
    // One that is only starting never reaches storage.
    expect(threadPlace(HOST, "local-thread-1")).toEqual([HOST, "local-thread-1"]);
  });
});

describe("what an older build kept under the name alone", () => {
  const old = draftStorageKey("thread", HOST, "t_a");
  const tray = attachmentStorageKey(threadTrayKey(HOST, "t_a"));
  const moved = (key: string) => parseKeptKey(key)?.under(ownedHost(HOST, A)) ?? "";

  it("goes to the thread's computer once that is there, and a repeat changes nothing", () => {
    localStorage.setItem(old, words("old words"));
    localStorage.setItem(tray, "{}");
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("old words");
    expect(keys()).toEqual([moved(old), moved(tray)].sort());
    // Another window that found the same, a moment later.
    resetKeptHostsForTests();
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("old words");
    expect(keys()).toEqual([moved(old), moved(tray)].sort());
  });

  it("stays, words and files, where it can be another person's from before a sign-out", () => {
    const at = Date.now() - 1_000;
    localStorage.setItem(old, JSON.stringify({ text: "old words", updatedAt: at, nonce: "n" }));
    localStorage.setItem(tray, JSON.stringify({ updatedAt: at, items: [] }));
    const mayTake = vi.fn(() => false);
    twoStudios("machine:b", mayTake);
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("");
    expect(mayTake).toHaveBeenCalledWith(A, at);
    expect(keys()).toEqual([old, tray].sort());
  });

  describe("where two people wrote before and after a sign-out", () => {
    const LEFT = 1_000;
    const stash = stashKey("thread", HOST, "t_a");
    const entry = (text: string, at: number) => ({ text, attachments: [], references: [], at });
    const mayTake = (_owner: string, at: number | null) => at !== null && at > LEFT;
    const put = (...stashed: ReturnType<typeof entry>[]) => {
      localStorage.setItem(old, JSON.stringify({ text: "mine", updatedAt: 3_000, nonce: "n" }));
      localStorage.setItem(stash, JSON.stringify({ entries: stashed }));
    };

    it("stays whole, though its newest words are from after it", () => {
      put(entry("another person's", 500), entry("mine too", 2_000));
      twoStudios("machine:b", mayTake);
      expect(drafts.readThreadDraft(HOST, "t_a")).toBe("");
      expect(keys()).toEqual([old, stash].sort());
    });

    it("goes where all of it is from after it", () => {
      put(entry("mine too", 2_000));
      twoStudios("machine:b", mayTake);
      expect(drafts.readThreadDraft(HOST, "t_a")).toBe("mine");
      expect(keys()).toEqual([moved(old), moved(stash)].sort());
    });

    it("stays where a part does not say when it was written", () => {
      put(entry("mine too", 2_000));
      localStorage.setItem(tray, "{}");
      twoStudios("machine:b", mayTake);
      expect(drafts.readThreadDraft(HOST, "t_a")).toBe("");
      expect(keys()).toEqual([old, stash, tray].sort());
    });

    it("stays where a part is dated in the future, by a clock that was ahead", () => {
      const ahead = Date.now() + 3 * 60 * 60_000;
      put(entry("another person's", ahead), entry("mine too", 2_000));
      twoStudios("machine:b", mayTake);
      expect(drafts.readThreadDraft(HOST, "t_a")).toBe("");
      expect(keys()).toEqual([old, stash].sort());
      expect(isAfter(ahead, LEFT)).toBe(false);
      // Where nobody else was here, no time matters.
      expect(isAfter(ahead, 0)).toBe(true);
    });

    it("offers each part by its own time", () => {
      put(entry("another person's", 500), entry("mine too", 2_000));
      const isAsked: IsAsked = (slot, at) =>
        slot.host === HOST && (at === undefined || isAfter(at, LEFT));
      expect(stashesOf(isAsked).map(({ stash }) => stash.text)).toEqual(["mine too"]);
      const isAskedLater: IsAsked = (slot, at) =>
        slot.host === HOST && (at === undefined || isAfter(at, 4_000));
      expect(drafts.slots.all(isAskedLater)).toEqual([]);
      expect(oldEntries().map((each) => [each.key, hasAnyAfter(each, LEFT)])).toEqual(
        expect.arrayContaining([
          [old, true],
          [stash, true],
        ]),
      );
      expect(oldEntries().some((each) => hasAnyAfter(each, 4_000))).toBe(false);
    });
  });

  it("is there once after a crash between the copy and the removal", () => {
    localStorage.setItem(old, words("old words"));
    const removeItem = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(() => {
      throw new Error("the app was closed");
    });
    twoStudios();
    threadPlace(HOST, "t_a");
    expect(localStorage.getItem(old)).not.toBeNull();
    removeItem.mockRestore();
    resetKeptHostsForTests();
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("old words");
    expect(keys()).toEqual([moved(old)]);
  });

  it("stays, with its files, where anything is there already", () => {
    localStorage.setItem(old, words("old words"));
    localStorage.setItem(tray, "{}");
    localStorage.setItem(moved(old), words("new words"));
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("new words");
    expect(keys()).toEqual([old, tray, moved(old)].sort());
  });

  it("does not join files that are there on their own", () => {
    localStorage.setItem(old, words("old words"));
    localStorage.setItem(moved(tray), "{}");
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("");
    expect(keys()).toEqual([old, moved(tray)].sort());
  });

  it("can be thrown away where it stayed, and nothing else with it", () => {
    localStorage.setItem(old, words("old words"));
    localStorage.setItem(moved(old), words("new words"));
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("new words");
    const [offered] = drafts.slots.all(({ host }) => host === HOST);
    if (!offered) throw new Error("nothing is offered");
    drafts.slots.clearIfRevision({ ...offered, host: storedHost(offered.host) }, offered.revision);
    expect(keys()).toEqual([moved(old)]);
  });

  it("stays whole while storage has no room for all of it", () => {
    localStorage.setItem(old, words("old words"));
    localStorage.setItem(tray, "{}");
    const real = Storage.prototype.setItem;
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      key: string,
      value: string,
    ) {
      if (key === moved(tray)) throw new DOMException("full", "QuotaExceededError");
      real.call(this, key, value);
    });
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("");
    expect(keys()).toEqual([old, tray].sort());
  });

  it("is found by a list that had read it before", () => {
    const parts = [HOST, "t_a"];
    queuedEdits.write(parts, { messageId: "m", originalText: "a", text: "b" });
    queuedEdits.flush();
    twoStudios();
    expect(queuedEdits.read(parts)?.text).toBe("b");
    queuedEdits.write(parts, null);
    expect(keys()).toEqual([]);
  });

  it("goes to a next thread's box only when it opens and is certainly for it", () => {
    const slot = draftStorageKey("new-thread", HOST, "~/code");
    const other = draftStorageKey("new-thread", HOST, "~/other");
    localStorage.setItem(slot, words("next task"));
    localStorage.setItem(other, words("another"));
    twoStudios();
    const place = newThreadHost(HOST);
    expect(place).toBe(ownedHost(HOST, B));
    // Not known yet, and then known to be two.
    for (const answer of [null, false]) {
      setOldOwner(() => answer);
      expect(takeOldSlot(place, "~/code")).toBe(false);
    }
    setOldOwner((_name, owner) => owner === B);
    expect(takeOldSlot(ownedHost(HOST, A), "~/code")).toBe(false);
    expect(keys()).toEqual([slot, other].sort());
    expect(takeOldSlot(place, "~/code")).toBe(true);
    expect(drafts.readNewThreadDraft(place, "~/code")).toBe("next task");
    // The other folder's waits for its own box.
    expect(
      keptEntries()
        .map(({ host }) => host)
        .sort(),
    ).toEqual([HOST, place].sort());
  });

  it("stays in a box that opened before its computer was known", () => {
    setKeptHosts({
      ofThread: () => null,
      ofComputer: () => null,
      ofClient: () => null,
      front: () => "machine:b",
      countOf: () => 0,
      hasThread: () => false,
      mayTake: () => true,
      remember: () => undefined,
    });
    drafts.writeThreadDraft(HOST, "t_a", "typed");
    twoStudios();
    // Its key does not change under it.
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("typed");
    drafts.flush();
    expect(keys()).toEqual([old]);
  });
});

describe("a thread and its restored copy on another computer of the same name", () => {
  it("have words of their own, and neither takes over an old one's", () => {
    let front = "machine:a";
    setKeptHosts({
      // The same id on both: the one in front answers for a plain id.
      ofThread: (_host, _id, machine) => ((machine ?? front) === "machine:a" ? A : B),
      ofComputer: () => (front === "machine:a" ? A : B),
      ofClient: () => null,
      front: () => front,
      countOf: () => 2,
      hasThread: () => true,
      mayTake: () => true,
      remember: () => undefined,
    });
    const old = draftStorageKey("thread", storedHost(HOST), "t_1");
    localStorage.setItem(old, words("from before"));
    expect(drafts.readThreadDraft(HOST, "t_1")).toBe("");
    drafts.writeThreadDraft(HOST, "t_1", "for the first");
    front = "machine:b";
    expect(drafts.readThreadDraft(HOST, "t_1")).toBe("");
    expect(threadPlace(HOST, "t_1@@machine:a")).toEqual([ownedHost(HOST, A), "t_1"]);
    front = "machine:a";
    expect(drafts.readThreadDraft(HOST, "t_1")).toBe("for the first");
    expect(localStorage.getItem(old)).not.toBeNull();
    drafts.writeThreadDraft(HOST, "t_1", "");
  });
});

describe("a thread whose way in leads to another computer after a new pairing", () => {
  it("has a place of its own there", () => {
    let paired = A;
    setKeptHosts({
      ofThread: () => paired,
      ofComputer: () => paired,
      ofClient: () => null,
      front: () => "local",
      countOf: () => 1,
      hasThread: () => true,
      mayTake: () => true,
      remember: () => undefined,
    });
    drafts.writeThreadDraft(HOST, "t_1", "for the first");
    paired = B;
    expect(threadPlace(HOST, "t_1")).toEqual([ownedHost(HOST, B), "t_1"]);
    expect(drafts.readThreadDraft(HOST, "t_1")).toBe("");
    paired = A;
    expect(drafts.readThreadDraft(HOST, "t_1")).toBe("for the first");
    drafts.writeThreadDraft(HOST, "t_1", "");
  });
});

describe("a box that opened before its computer said who it is", () => {
  it("keeps its place, and shares it with no computer that answers there later", () => {
    let there: string | null = null;
    setKeptHosts({
      ofThread: () => there,
      ofComputer: () => there,
      ofClient: () => null,
      front: () => "local",
      countOf: () => 1,
      hasThread: () => true,
      mayTake: () => true,
      remember: () => undefined,
    });
    drafts.writeThreadDraft(HOST, "t_early", "typed before the hello");
    there = A;
    expect(drafts.readThreadDraft(HOST, "t_early")).toBe("typed before the hello");
    drafts.flush();
    there = B;
    expect(threadPlace(HOST, "t_early")).toEqual([ownedHost(HOST, B), "t_early"]);
    expect(drafts.readThreadDraft(HOST, "t_early")).toBe("");
    there = A;
    expect(drafts.readThreadDraft(HOST, "t_early")).toBe("typed before the hello");
    drafts.writeThreadDraft(HOST, "t_early", "");
  });
});

describe("a takeover that a crash cut short", () => {
  it("is finished at the next start, whatever was removed and sent by then", () => {
    const old = draftStorageKey("thread", HOST, "t_a");
    const tray = attachmentStorageKey(threadTrayKey(HOST, "t_a"));
    localStorage.setItem(tray, "{}");
    localStorage.setItem(old, words("old words"));
    // The app dies once the file is gone: the words are the next to be removed.
    const real = Storage.prototype.removeItem;
    vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (
      this: Storage,
      key: string,
    ) {
      if (key !== old && !key.startsWith("rein.kept.over.")) real.call(this, key);
    });
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("old words");
    expect(localStorage.getItem(tray)).toBeNull();
    expect(localStorage.getItem(old)).not.toBeNull();
    vi.restoreAllMocks();
    resetKeptHostsForTests();
    twoStudios();
    drafts.writeThreadDraft(HOST, "t_a", "");
    localStorage.removeItem(parseKeptKey(tray)?.under(ownedHost(HOST, A)) ?? "");
    resetKeptHostsForTests();
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("");
    expect(keys()).toEqual([]);
  });

  it("leaves alone what an older build wrote under the old name since", () => {
    const old = draftStorageKey("thread", HOST, "t_a");
    localStorage.setItem(old, words("newer"));
    localStorage.setItem("rein.kept.over.x", JSON.stringify({ [old]: "another print" }));
    expect(oldEntries().map(({ key }) => key)).toEqual([old]);
    expect(keys()).toEqual([old]);
  });
});

describe("a host with a dot in its name", () => {
  const DOTTED = "host_wsl_ubuntu-22.04";
  const folder = "~/my.code/a";

  it("is the host of all that is kept for it", () => {
    for (const key of [
      referencesKey("new-thread", DOTTED, folder),
      stashKey("new-thread", DOTTED, folder),
      draftStorageKey("new-thread", DOTTED, folder),
      attachmentStorageKey(newThreadTrayKey(DOTTED, folder)),
    ]) {
      expect(parseKeptKey(key), key).toMatchObject({ host: DOTTED, target: folder });
    }
    const submission = { host: DOTTED, workspace: folder, text: "x", slotWorkspace: folder };
    writePendingDraftStart({ startId: "s", at: 1, input: {}, submission } as never);
    expect(keptEntries()).toMatchObject([{ host: DOTTED, target: folder }]);
  });

  it("is read from the keys that an older build wrote without escaping it", () => {
    const encoded = `${DOTTED}.${encodeURIComponent(folder)}`;
    for (const [key, target] of [
      [`rein.composer-refs.v1.new-thread.${encoded}`, folder],
      [`rein.prompt-stash.v1.new-thread.${encoded}`, folder],
      [`rein.pendingStart.v1.${encoded}`, folder],
      [`rein.prompt-stash.v1.new-thread.${DOTTED}.${encodeURIComponent("::chat")}`, "::chat"],
      [`rein.composer-refs.v1.thread.${DOTTED}.t_1`, "t_1"],
    ] as const) {
      expect(parseKeptKey(key), key).toMatchObject({ host: DOTTED, target });
    }
    // Taken over, it has the key that this build looks for.
    const own = ownedHost(DOTTED, A);
    expect(parseKeptKey(`rein.composer-refs.v1.new-thread.${encoded}`)?.under(own)).toBe(
      referencesKey("new-thread", own, folder),
    );
  });
});

describe("what a computer may be sent", () => {
  it("is what is kept for it, and not for another one of the same name", () => {
    twoStudios();
    expect(mayGoTo(ownedHost(HOST, A), { owner: A })).toBe(true);
    expect(mayGoTo(ownedHost(HOST, A), { owner: B })).toBe(false);
    // Kept by a session that knows no computers, as the demo.
    expect(mayGoTo(HOST, { owner: B })).toBe(true);
  });
});
