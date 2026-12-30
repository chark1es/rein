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
  keptEntries,
  moveOldTo,
  newThreadHost,
  ownedHost,
  parseKeptKey,
  renameOwner,
  resetKeptHostsForTests,
  setKeptHosts,
  setOnlyOne,
  threadPlace,
} from "./keptHost";
import { writePendingDraftStart } from "./pendingStarts";
import { approvalDrafts, formDrafts, queuedEdits } from "./sideDrafts";

const HOST = "host_studio";
const [A, B] = ["journal:a", "journal:b"];
const words = (text: string) => JSON.stringify({ text, updatedAt: Date.now(), nonce: "n" });
const keys = () => Object.keys(localStorage).sort();

/** Two computers named studio: `t_a` is on the first, `t_b` on the second, which is in front. */
function twoStudios(): void {
  setKeptHosts({
    ofThread: (host, id) => (host !== HOST ? null : id === "t_a" ? A : id === "t_b" ? B : null),
    ofComputer: (machine) => (machine === "machine:a" ? A : B),
  });
}

beforeEach(() => {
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

  it("stays, with its files, where other words are there already", () => {
    localStorage.setItem(old, words("old words"));
    localStorage.setItem(tray, "{}");
    localStorage.setItem(moved(old), words("new words"));
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("new words");
    expect(keys()).toEqual([old, tray, moved(old)].sort());
  });

  it("is used where it is while storage has no room for the copy", () => {
    localStorage.setItem(old, words("old words"));
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    twoStudios();
    expect(drafts.readThreadDraft(HOST, "t_a")).toBe("old words");
    expect(keys()).toEqual([old]);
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

  it("is not guessed onto a computer for a next thread, unless only one has the name", () => {
    const slot = draftStorageKey("new-thread", HOST, "~/code");
    localStorage.setItem(slot, words("next task"));
    twoStudios();
    // Not known yet, and then known to be two.
    for (const answer of [null, false]) {
      setOnlyOne(() => answer);
      expect(drafts.readNewThreadDraft(newThreadHost(HOST), "~/code")).toBe("");
      expect(keys()).toEqual([slot]);
    }
    setOnlyOne(() => true);
    expect(drafts.readNewThreadDraft(newThreadHost(HOST), "~/code")).toBe("next task");
    expect(keptEntries().map(({ host }) => host)).toEqual([ownedHost(HOST, B)]);
  });

  it("goes as a whole to the only computer that has the name, one conflict aside", () => {
    const other = draftStorageKey("new-thread", HOST, "~/other");
    localStorage.setItem(old, words("archived thread"));
    localStorage.setItem(other, words("old"));
    localStorage.setItem(moved(other), words("new"));
    expect(moveOldTo(HOST, A)).toBe(ownedHost(HOST, A));
    expect(keys()).toEqual([other, moved(other), moved(old)].sort());
  });
});

describe("a computer whose journal has another name", () => {
  it("keeps its words", () => {
    twoStudios();
    drafts.writeThreadDraft(HOST, "t_a", "still here");
    drafts.flush();
    expect(renameOwner(A, "journal:a2")).toBe(true);
    expect(keptEntries().map(({ host }) => host)).toEqual([ownedHost(HOST, "journal:a2")]);
  });
});
