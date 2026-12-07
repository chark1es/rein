import { beforeEach, describe, expect, it } from "vitest";

import { memoryBackend } from "./backend";
import {
  forgetSavedTarget,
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
