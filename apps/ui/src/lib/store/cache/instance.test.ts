import { beforeEach, describe, expect, it } from "vitest";

import { recordEdit, stepEdit } from "@/features/composer/draftUndo";

import { memoryBackend } from "./backend";
import {
  forgetRemovedMachines,
  forgetSavedTarget,
  forgetSavedThreads,
  noteLiveIdentity,
  replaceSavedThreads,
  savedThreadsEpoch,
} from "./instance";
import { ThreadCache } from "./threadCache";

const host = {
  journalId: "jrn_a",
  machineId: null,
  cursor: 7,
  threads: [],
  threadSeqs: {},
  hosts: [],
  localHostId: null,
};

let cache: ThreadCache;

beforeEach(() => {
  cache = new ThreadCache(memoryBackend());
  replaceSavedThreads(cache);
});

describe("forgetSavedTarget", () => {
  it("forgets the host the live connection reached through it, even with no pointer saved yet", async () => {
    // Saved before any pointer was written (a fresh pairing's first session).
    await cache.saveHost(null, { ...host, hostKey: "journal:jrn_a" });
    noteLiveIdentity({ target: "paired:key_a", hostKey: "journal:jrn_a" });
    await forgetSavedTarget("paired:key_a");
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
  });

  it("leaves the connected host alone when another target is forgotten", async () => {
    await cache.saveHost("machine:m_1", { ...host, hostKey: "journal:jrn_a" });
    noteLiveIdentity({ target: "machine:m_1", hostKey: "journal:jrn_a" });
    await forgetSavedTarget("paired:key_b");
    expect(await cache.loadHost("journal:jrn_a")).not.toBeNull();
  });

  it("starts a new epoch, so saves from before it are fenced", async () => {
    const before = savedThreadsEpoch();
    await forgetSavedTarget("machine:m_9");
    expect(savedThreadsEpoch()).toBeGreaterThan(before);
  });
});

describe("forgetRemovedMachines", () => {
  it("stops the still-connected session from writing a removed machine back", async () => {
    await cache.saveHost("machine:m_1", { ...host, hostKey: "journal:jrn_a", machineId: "m_1" });
    noteLiveIdentity({ target: "machine:m_1", hostKey: "journal:jrn_a" });
    const epoch = savedThreadsEpoch();
    forgetRemovedMachines(["m_2"]);
    // A save the live session queued right after: fenced when it runs.
    await cache.saveHost(
      "machine:m_1",
      { ...host, hostKey: "journal:jrn_a", machineId: "m_1" },
      () => epoch === savedThreadsEpoch(),
    );
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
  });

  it("never touches a paired daemon whose own account machine is not listed", async () => {
    await cache.saveHost("paired:key_a", { ...host, hostKey: "journal:jrn_a", machineId: "m_1" });
    noteLiveIdentity({ target: "paired:key_a", hostKey: "journal:jrn_a" });
    const epoch = savedThreadsEpoch();
    forgetRemovedMachines([]);
    await cache.saveHost(
      "paired:key_a",
      { ...host, hostKey: "journal:jrn_a", machineId: "m_1", cursor: 9 },
      () => epoch === savedThreadsEpoch(),
    );
    expect(savedThreadsEpoch()).toBe(epoch);
    expect((await cache.loadHost("journal:jrn_a"))?.cursor).toBe(9);
  });

  it("keeps saving for a machine still in the account", async () => {
    await cache.saveHost("machine:m_1", { ...host, hostKey: "journal:jrn_a", machineId: "m_1" });
    noteLiveIdentity({ target: "machine:m_1", hostKey: "journal:jrn_a" });
    const epoch = savedThreadsEpoch();
    forgetRemovedMachines(["m_1"]);
    expect(savedThreadsEpoch()).toBe(epoch);
    expect(await cache.loadHost("journal:jrn_a")).not.toBeNull();
  });
});

describe("a draft's edits, which hold words that were deleted", () => {
  const edited = () => {
    recordEdit("draft", { text: "a secret", caret: 0 }, { text: "", caret: 0 });
    return () => stepEdit("draft", "", "undo") !== null;
  };

  it("go with the account, and with a computer removed here", async () => {
    let there = edited();
    await forgetSavedThreads();
    expect(there()).toBe(false);
    there = edited();
    await forgetSavedTarget("machine:m_1");
    expect(there()).toBe(false);
  });

  it("go where this browser saves no threads", async () => {
    replaceSavedThreads(null);
    const there = edited();
    await forgetSavedThreads();
    expect(there()).toBe(false);
  });

  it("go with a computer removed elsewhere, and stay when its list is only read again", () => {
    forgetRemovedMachines(["m_1", "m_2"]);
    const there = edited();
    forgetRemovedMachines(["m_2", "m_1", "m_3"]);
    expect(there()).toBe(true);
    recordEdit("draft", { text: "a secret", caret: 0 }, { text: "", caret: 0 });
    forgetRemovedMachines(["m_1", "m_3"]);
    expect(there()).toBe(false);
  });
});
