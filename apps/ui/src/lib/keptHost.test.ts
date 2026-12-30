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
  mayGoTo,
  newThreadHost,
  ownedHost,
  parseKeptKey,
  resetKeptHostsForTests,
  setKeptHosts,
  setOnlyOne,
  storedHost,
  takeOldSlot,
  threadPlace,
} from "./keptHost";
import { writePendingDraftStart } from "./pendingStarts";
import { approvalDrafts, formDrafts, queuedEdits } from "./sideDrafts";

const HOST = "host_studio";
const [A, B] = ["paired:a", "paired:b"];
const words = (text: string) => JSON.stringify({ text, updatedAt: Date.now(), nonce: "n" });
const keys = () => Object.keys(localStorage).sort();

/** Two computers named studio: `t_a` is on the first, `t_b` on the second, which is in front. */
function twoStudios(): void {
  setKeptHosts({
    ofThread: (host, id) => (host !== HOST ? null : id === "t_a" ? A : id === "t_b" ? B : null),
    ofComputer: (machine) => (machine === "machine:a" ? A : B),
    ofClient: (client) => (client as { owner: string }).owner,
    remember: () => undefined,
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
    const [offered] = drafts.slots.all((host) => host === HOST);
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
      setOnlyOne(() => answer);
      expect(takeOldSlot(place, "~/code")).toBe(false);
    }
    setOnlyOne((_name, owner) => owner === B);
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

describe("what a computer may be sent", () => {
  it("is what is kept for it, and not for another one of the same name", () => {
    twoStudios();
    expect(mayGoTo(ownedHost(HOST, A), { owner: A })).toBe(true);
    expect(mayGoTo(ownedHost(HOST, A), { owner: B })).toBe(false);
    // Kept by a session that knows no computers, as the demo.
    expect(mayGoTo(HOST, { owner: B })).toBe(true);
  });
});
