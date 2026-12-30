// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { draftStorageKey, drafts } from "../drafts";
import { keptEntries, ownedHost, resetKeptHostsForTests } from "../keptHost";
import {
  keptComputers,
  mayBeFor,
  noteKeptComputer,
  ownerFor,
  ownersOf,
  rememberComputer,
  setAccountKeys,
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
  setAccountKeys(() => new Map([["machine:m_1", "k"]]));
});
afterEach(() => setAccountKeys(() => null));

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

  it("do not take over a pairing whose key two entries of the list have", () => {
    noteKeptComputer(["paired:k", "key:k"], studio);
    write("paired:k", "at home");
    noteKeptComputer(["machine:m_b", "key:other"], studio);
    noteKeptComputer(["machine:m_b", "key:k"], studio);
    // The first one comes later, with the same key. It is neither of the two.
    expect(noteKeptComputer(["machine:m_a", "key:k"], studio)).toBe("machine:m_a");
    expect(ownerFor(["paired:k", "key:k"])).toBe("paired:k");
    expect(read("paired:k")).toBe("at home");
  });

  it("are not taken for one by a list that has another with the key, or is not known", () => {
    noteKeptComputer(["paired:k", "key:k"], studio);
    write("paired:k", "at home");
    const asked = ["machine:m_1", "key:k"];
    for (const keys of [
      // The other one was never reached from here.
      new Map([
        ["machine:m_1", "k"],
        ["machine:m_2", "k"],
      ]),
      // One whose key nobody knows can have it, too.
      new Map<string, string | null>([
        ["machine:m_1", "k"],
        ["machine:m_2", null],
      ]),
      null,
    ]) {
      setAccountKeys(() => keys);
      expect(ownerFor(asked)).toBe("machine:m_1");
    }
    setAccountKeys(() => new Map([["machine:m_1", "k"]]));
    expect(ownerFor(asked)).toBe("paired:k");
  });

  it("keep apart what was kept for each way in before a key showed that they are one", () => {
    noteKeptComputer(["paired:k", "key:k"], studio);
    noteKeptComputer(["machine:m_1"], studio);
    write("machine:m_1", "from the account");
    write("paired:k", "at home");
    expect(noteKeptComputer(["machine:m_1", "key:k"], studio)).toBe("machine:m_1");
    expect([read("machine:m_1"), read("paired:k")]).toEqual(["from the account", "at home"]);
  });

  it("stay the entry's when the account says that it has a new key", () => {
    noteKeptComputer(["paired:old", "key:old"], studio);
    setAccountKeys(() => new Map([["machine:m_1", "old"]]));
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

  it("of an account get no old words from before a sign-out, and this device's own do", () => {
    noteKeptComputer(["machine:m_1", "key:k"], studio);
    const [before, left, after] = [1_000, 2_000, 3_000];
    expect(mayBeFor("machine:m_1", before, null)).toBe(true);
    expect(mayBeFor("machine:m_1", after, left)).toBe(true);
    expect(mayBeFor("machine:m_1", before, left)).toBe(false);
    // Chips do not say when they were written.
    expect(mayBeFor("machine:m_1", null, left)).toBe(false);
    expect(mayBeFor("paired:k", before, left)).toBe(true);
    // It is on the account as well, by the same record.
    noteKeptComputer(["paired:p", "key:p"], studio);
    setAccountKeys(() => new Map([["machine:m_2", "p"]]));
    expect(noteKeptComputer(["machine:m_2", "key:p"], studio)).toBe("paired:p");
    expect(mayBeFor("paired:p", before, left)).toBe(true);
  });

  it("are noted before words go to them", () => {
    rememberComputer(["machine:m_1"], studio);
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
