// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import { draftStorageKey, drafts } from "../drafts";
import { keptEntries, ownedHost, resetKeptHostsForTests } from "../keptHost";
import {
  keptComputers,
  noteKeptComputer,
  ownerFor,
  ownersOf,
  rememberComputer,
  sweepKeptComputers,
} from "./keptComputers";
import { endRefusals, hostRefused, noteRefusal } from "./refusals";

const DAY = 24 * 60 * 60 * 1000;
const HOST = "host_studio";
const studio = { way: "local", name: "studio", hosts: [HOST] };
const write = (owner: string, text: string, folder = "~/code") => {
  drafts.writeNewThreadDraft(ownedHost(HOST, owner), folder, text);
  drafts.flush();
};
const read = (owner: string) => drafts.readNewThreadDraft(ownedHost(HOST, owner), "~/code");

beforeEach(() => {
  localStorage.clear();
  resetKeptHostsForTests();
  endRefusals(() => true);
});

describe("the computers words are kept for (ADR-323)", () => {
  it("are one computer, paired directly and on the account, by the daemon's key", () => {
    expect(noteKeptComputer(["paired:k", "key:k"], studio)).toBe("paired:k");
    // Known before that way in ever answered.
    expect(ownerFor(["machine:m_1", "key:k"])).toBe("paired:k");
    noteKeptComputer(["machine:m_1", "key:k"], { ...studio, way: "machine:m_1" });
    expect(Object.keys(keptComputers())).toEqual(["paired:k"]);
    expect(ownersOf("machine:m_1")).toEqual(["paired:k"]);
    noteRefusal("machine:m_1", { name: "studio", host: HOST });
    expect(hostRefused(ownedHost(HOST, "paired:k"))).toBe(true);
    // Another one of that name accepts this device.
    expect(hostRefused(ownedHost(HOST, "paired:other"))).toBe(false);
  });

  it("are two when only what they say is the same, as a restored backup does", () => {
    // Both named one journal. Nobody even asks for it here: the keys are not the same.
    expect(noteKeptComputer(["paired:a", "key:a"], studio)).toBe("paired:a");
    expect(noteKeptComputer(["machine:m_b", "key:b"], studio)).toBe("machine:m_b");
    expect(Object.keys(keptComputers())).toEqual(["paired:a", "machine:m_b"]);
  });

  it("are two for two entries of the account's list, also with one key", () => {
    noteKeptComputer(["machine:m_1", "key:k"], studio);
    expect(noteKeptComputer(["machine:m_2", "key:k"], studio)).toBe("machine:m_2");
    // The key alone does not say which of the two a direct pairing is with.
    expect(ownerFor(["paired:k", "key:k"])).toBe("paired:k");
  });

  it("become one, words included, once a key proves it", () => {
    noteKeptComputer(["paired:k", "key:k"], studio);
    // The account had not said its key yet.
    noteKeptComputer(["machine:m_1"], studio);
    write("machine:m_1", "from the account");
    write("paired:k", "at home", "~/other");
    const owner = noteKeptComputer(["machine:m_1", "key:k"], studio);
    expect(owner).toBe("machine:m_1");
    expect(Object.keys(keptComputers())).toEqual([owner]);
    expect(ownerFor(["paired:k", "key:k"])).toBe(owner);
    expect([...new Set(keptEntries().map(({ host }) => host))]).toEqual([ownedHost(HOST, owner)]);
    // A box that is still open under the other name goes on with the same words.
    expect(drafts.readNewThreadDraft(ownedHost(HOST, "paired:k"), "~/other")).toBe("at home");
    write("paired:k", "typed there", "~/third");
    expect(drafts.readNewThreadDraft(ownedHost(HOST, owner), "~/third")).toBe("typed there");
  });

  it("keep both words where each had some for one folder, and offer the others", () => {
    noteKeptComputer(["paired:k", "key:k"], studio);
    noteKeptComputer(["machine:m_1"], studio);
    write("machine:m_1", "from the account");
    write("paired:k", "at home");
    noteKeptComputer(["machine:m_1", "key:k"], studio);
    expect(read("machine:m_1")).toBe("from the account");
    expect(read("paired:k")).toBe("at home");
    expect(keptComputers()["paired:k"]).toMatchObject({ replaced: true, proofs: [] });
  });

  it("stay the entry's when the account says that it has a new key", () => {
    noteKeptComputer(["paired:old", "key:old"], studio);
    noteKeptComputer(["machine:m_1", "key:old"], studio);
    write("paired:old", "words");
    noteKeptComputer(["machine:m_1", "key:new"], studio);
    expect(ownerFor(["machine:m_1", "key:new"])).toBe("paired:old");
    // Whatever still answers with the old key is another one, with a name of its own.
    expect(ownerFor(["paired:old", "key:old"])).toBe("paired:old~2");
  });

  it("are told apart by the journal at an address, where one gave way to the other", () => {
    noteKeptComputer([], studio, { named: "journal:a" });
    noteKeptComputer([], studio, { named: "journal:b" });
    expect(keptComputers()["journal:a"]?.replaced).toBe(true);
    // It answers there again.
    noteKeptComputer([], studio, { named: "journal:a" });
    expect(keptComputers()["journal:a"]?.replaced).toBeUndefined();
    // Nor is one that says so taken for it once it is paired.
    expect(noteKeptComputer(["paired:k", "key:k"], studio)).toBe("paired:k");
    expect(keptComputers()["journal:a"]?.replaced).toBe(true);
  });

  it("are noted before words go to them, or none do", () => {
    expect(rememberComputer(["machine:m_1"], studio)).toBe(true);
    expect(keptComputers()["machine:m_1"]).toMatchObject({ hosts: [HOST] });
  });

  it("are forgotten after a month without any hello, but not while words of theirs are here", () => {
    for (const id of ["a", "b"]) noteKeptComputer([`machine:${id}`], studio, { now: 0 });
    write("machine:b", "words");
    // A chosen folder is a key of its own, and no words.
    for (const id of ["a", "b", "c"]) {
      drafts.writeLastWorkspace(ownedHost(HOST, `machine:${id}`), "~/code");
    }
    const home = { workspace: "~/code", host: ownedHost(HOST, "machine:a") };
    localStorage.setItem("rein.newThread.homeTarget", JSON.stringify(home));
    sweepKeptComputers(31 * DAY);
    // The third was known by its folder only: its month begins now.
    expect(Object.keys(keptComputers()).sort()).toEqual(["machine:b", "machine:c"]);
    expect(localStorage.getItem("rein.newThread.homeTarget")).toBeNull();
    expect(drafts.readLastWorkspace(ownedHost(HOST, "machine:a"))).toBe("");
    localStorage.removeItem(draftStorageKey("new-thread", ownedHost(HOST, "machine:b"), "~/code"));
    sweepKeptComputers(63 * DAY);
    expect(keptComputers()).toEqual({});
    expect(keptEntries()).toEqual([]);
  });
});
