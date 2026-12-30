import { beforeEach, describe, expect, it } from "vitest";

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
    const scope = { target: "machine:m_9" };
    const before = savedThreadsEpoch(scope);
    await forgetSavedTarget("machine:m_9");
    expect(savedThreadsEpoch(scope)).toBeGreaterThan(before);
  });

  it("goes on saving every other computer", async () => {
    const other = { target: "machine:m_2", hostKey: "journal:jrn_b" };
    noteLiveIdentity({ target: "machine:m_1", hostKey: "journal:jrn_a" });
    noteLiveIdentity(other);
    const gone = savedThreadsEpoch({ hostKey: "journal:jrn_a" });
    const kept = savedThreadsEpoch(other);
    await forgetSavedTarget("machine:m_1");
    // By its host too, which is all an image being downloaded knows.
    expect(savedThreadsEpoch({ hostKey: "journal:jrn_a" })).not.toBe(gone);
    expect(savedThreadsEpoch(other)).toBe(kept);
    await forgetSavedThreads();
    expect(savedThreadsEpoch(other)).not.toBe(kept);
  });
});

describe("forgetRemovedMachines", () => {
  it("stops the still-connected session from writing a removed machine back", async () => {
    await cache.saveHost("machine:m_1", { ...host, hostKey: "journal:jrn_a", machineId: "m_1" });
    noteLiveIdentity({ target: "machine:m_1", hostKey: "journal:jrn_a" });
    const scope = { target: "machine:m_1", hostKey: "journal:jrn_a" };
    const epoch = savedThreadsEpoch(scope);
    forgetRemovedMachines(["m_2"]);
    // A save the live session queued right after: fenced when it runs.
    await cache.saveHost(
      "machine:m_1",
      { ...host, hostKey: "journal:jrn_a", machineId: "m_1" },
      () => epoch === savedThreadsEpoch(scope),
    );
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
  });

  it("never touches a paired daemon whose own account machine is not listed", async () => {
    await cache.saveHost("paired:key_a", { ...host, hostKey: "journal:jrn_a", machineId: "m_1" });
    noteLiveIdentity({ target: "paired:key_a", hostKey: "journal:jrn_a" });
    const scope = { target: "paired:key_a", hostKey: "journal:jrn_a" };
    const epoch = savedThreadsEpoch(scope);
    forgetRemovedMachines([]);
    await cache.saveHost(
      "paired:key_a",
      { ...host, hostKey: "journal:jrn_a", machineId: "m_1", cursor: 9 },
      () => epoch === savedThreadsEpoch(scope),
    );
    expect(savedThreadsEpoch(scope)).toBe(epoch);
    expect((await cache.loadHost("journal:jrn_a"))?.cursor).toBe(9);
  });

  it("keeps saving for a machine still in the account", async () => {
    await cache.saveHost("machine:m_1", { ...host, hostKey: "journal:jrn_a", machineId: "m_1" });
    noteLiveIdentity({ target: "machine:m_1", hostKey: "journal:jrn_a" });
    const scope = { target: "machine:m_1", hostKey: "journal:jrn_a" };
    const epoch = savedThreadsEpoch(scope);
    forgetRemovedMachines(["m_1"]);
    expect(savedThreadsEpoch(scope)).toBe(epoch);
    expect(await cache.loadHost("journal:jrn_a")).not.toBeNull();
  });
});
