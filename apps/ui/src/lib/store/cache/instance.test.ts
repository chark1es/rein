import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { recordEdit, stepEdit } from "@/features/composer/draftUndo";

import { endRefusals, keptDataAccess, noteRefusal, REFUSED_KEEP_MS } from "../refusals";
import { memoryBackend } from "./backend";
import {
  forgetLongRefused,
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

describe("a computer that refuses this device (ADR-297)", () => {
  const about = { name: "atlas", host: null };
  const longAgo = () => Date.now() - REFUSED_KEEP_MS;
  beforeEach(async () => {
    await cache.saveHost("machine:m_1", { ...host, hostKey: "journal:jrn_a" });
    await cache.saveHost("machine:m_2", { ...host, hostKey: "journal:jrn_b" });
  });
  afterEach(() => endRefusals(() => true));

  it("keeps its saved threads until it was refused for 7 days", async () => {
    noteRefusal("machine:m_1", about, longAgo() + 60_000);
    await forgetLongRefused();
    expect(await cache.loadTarget("machine:m_1")).not.toBeNull();

    endRefusals(() => true);
    noteRefusal("machine:m_1", about, longAgo());
    const scope = { target: "machine:m_1", hostKey: "journal:jrn_a" };
    const before = savedThreadsEpoch(scope);
    await forgetLongRefused();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
    expect(savedThreadsEpoch(scope)).not.toBe(before);
    expect(await cache.loadTarget("machine:m_2")).not.toBeNull();
    // It still refuses: nothing of it may be shown or kept.
    expect(keptDataAccess("machine:m_1")).toBe("delete");
  });

  it("keeps threads that another way in still reaches", async () => {
    await cache.saveHost("paired:key_a", { ...host, hostKey: "journal:jrn_a" });
    noteRefusal("machine:m_1", about, longAgo());
    await forgetLongRefused();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
    expect((await cache.loadTarget("paired:key_a"))?.hostKey).toBe("journal:jrn_a");
  });

  it("deletes at once on the account's own answer, Remove or a sign-out, which end the record", async () => {
    noteRefusal("machine:m_1", about);
    noteRefusal("machine:m_2", about);
    forgetRemovedMachines(["m_2"]);
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
    expect(keptDataAccess("machine:m_1")).toBe("use");
    expect(keptDataAccess("machine:m_2")).toBe("hide");
    await forgetSavedTarget("machine:m_2");
    expect(await cache.loadTarget("machine:m_2")).toBeNull();
    expect(keptDataAccess("machine:m_2")).toBe("use");

    noteRefusal("machine:m_3", about);
    await forgetSavedThreads();
    expect(keptDataAccess("machine:m_3")).toBe("use");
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

describe("a draft's edits, which hold words that were deleted", () => {
  /** Edits a draft of `computer`; answers whether they can still be undone. */
  const edited = (computer: string) => {
    const draft = { key: computer, host: `host of ${computer}`, computer };
    recordEdit(draft, { text: "a secret", caret: 0 }, { text: "", caret: 0 });
    return () => {
      const step = stepEdit(draft, "", "undo");
      if (step) stepEdit(draft, step.text, "redo");
      return step !== null;
    };
  };

  it("go with the account, also where this browser saves no threads", async () => {
    let there = edited("machine:m_1");
    await forgetSavedThreads();
    expect(there()).toBe(false);
    replaceSavedThreads(null);
    there = edited("machine:m_1");
    await forgetSavedThreads();
    expect(there()).toBe(false);
  });

  it("go with their computer, removed here or elsewhere, and with no other", async () => {
    const [first, second, third] = [edited("machine:m_1"), edited("machine:m_2"), edited("local")];
    await forgetSavedTarget("machine:m_1");
    expect([first(), second(), third()]).toEqual([false, true, true]);
    forgetRemovedMachines(["m_2", "m_3"]);
    expect([second(), third()]).toEqual([true, true]);
    forgetRemovedMachines(["m_3"]);
    expect([second(), third()]).toEqual([false, true]);
  });

  it("stay when it only refuses this device", async () => {
    const there = edited("machine:m_1");
    noteRefusal("machine:m_1", { name: "atlas", host: "host of machine:m_1" });
    await forgetLongRefused();
    expect(there()).toBe(false);
    endRefusals(() => true);
    expect(there()).toBe(true);
  });
});
