import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { recordEdit, stepEdit } from "@/features/composer/draftUndo";

import { rereadOldEntries } from "../../keptHost";
import { endRefusals, keptDataAccess, noteRefusal, REFUSED_KEEP_MS, refusalOf } from "../refusals";
import { memoryBackend } from "./backend";
import {
  askedAccount,
  forgetLongRefused,
  forgetRemovedMachines,
  forgetSavedTarget,
  forgetSavedThreads,
  hereSince,
  reachSaved,
  replaceSavedThreads,
  setAccountArrival,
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

/** A hello of a computer: leave to save it. */
function reach(target: string, hostKey: string) {
  const pass = reachSaved(target, hostKey);
  if (!pass) throw new Error("nothing may be saved");
  return pass;
}

/** Gives this page a storage; the entries are what it holds. */
function browserStorage(): Map<string, string> {
  const stored = new Map<string, string>();
  const localStorage = {
    getItem: (key: string) => stored.get(key) ?? null,
    setItem: (key: string, value: string) => stored.set(key, value),
    removeItem: (key: string) => stored.delete(key),
    key: (index: number) => [...stored.keys()][index] ?? null,
    get length() {
      return stored.size;
    },
  };
  vi.stubGlobal("window", { localStorage });
  return stored;
}

describe("since when what is kept without a name can be anybody's (ADR-323)", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("is not that sign-out for the account that made it, once it is back", async () => {
    browserStorage();
    let account: { came: number; row: string } | null = { came: 1_000, row: "device_a" };
    setAccountArrival(
      () => account?.came ?? null,
      () => account?.row ?? null,
    );
    try {
      await forgetSavedThreads();
      account = null;
      const left = hereSince() ?? 0;
      expect(left).toBeGreaterThan(1_000);
      account = { came: 2_000, row: "device_b" };
      expect(hereSince()).toBe(left);
      account = { came: 1_000, row: "device_a" };
      expect(hereSince()).toBe(1_000);
      // Another account was here in between.
      account = { came: 2_000, row: "device_b" };
      await forgetSavedThreads();
      account = { came: 1_000, row: "device_a" };
      expect(hereSince()).toBeGreaterThan(2_000);
    } finally {
      setAccountArrival(
        () => null,
        () => null,
      );
    }
  });

  it("is after all that an older build had kept at the sign-out, also with a clock that was ahead", async () => {
    const stored = browserStorage();
    // Three hours ahead when it was written, and set right since.
    const at = Date.now() + 3 * 60 * 60_000;
    const words = JSON.stringify({ text: "next task", updatedAt: at });
    stored.set("rein.draft.v2.thread.host_studio.t_1", words);
    rereadOldEntries();
    await forgetSavedThreads();
    expect(hereSince()).toBe(at);
    stored.clear();
    rereadOldEntries();
    await forgetSavedThreads();
    expect(hereSince()).toBeLessThanOrEqual(Date.now());
  });
});

describe("forgetSavedTarget", () => {
  it("forgets the host the live connection reached through it, even with no pointer saved yet", async () => {
    // Saved before any pointer was written (a fresh pairing's first session).
    await cache.saveHost(null, { ...host, hostKey: "journal:jrn_a" });
    reachSaved("paired:key_a", "journal:jrn_a");
    await forgetSavedTarget("paired:key_a");
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
  });

  it("leaves the connected host alone when another target is forgotten", async () => {
    await cache.saveHost("machine:m_1", { ...host, hostKey: "journal:jrn_a" });
    reachSaved("machine:m_1", "journal:jrn_a");
    await forgetSavedTarget("paired:key_b");
    expect(await cache.loadHost("journal:jrn_a")).not.toBeNull();
  });

  it("ends the pass of every save from before it, and no other computer's", async () => {
    const first = { ...host, hostKey: "journal:jrn_a" };
    const second = { ...host, hostKey: "journal:jrn_b" };
    const gone = reach("machine:m_1", "journal:jrn_a");
    const kept = reach("machine:m_2", "journal:jrn_b");
    await forgetSavedTarget("machine:m_1");
    expect(await cache.saveHost("machine:m_1", first, gone)).toBe(false);
    expect(await cache.saveHost("machine:m_2", second, kept)).toBe(true);
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
    // Added back, a hello gives a pass that holds.
    const again = reach("machine:m_1", "journal:jrn_a");
    expect(await cache.saveHost("machine:m_1", first, again)).toBe(true);

    await forgetSavedThreads();
    expect(await cache.saveHost("machine:m_2", second, kept)).toBe(false);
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
    const pass = reach("machine:m_1", "journal:jrn_a");
    await forgetLongRefused();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
    expect(await cache.loadTarget("machine:m_2")).not.toBeNull();
    // It still refuses: nothing of it may be shown or kept.
    expect(keptDataAccess("machine:m_1")).toBe("delete");
    // But nobody forgot it: once it is accepted, saving goes on by itself.
    const saved = { ...host, hostKey: "journal:jrn_a" };
    expect(await cache.saveHost("machine:m_1", saved, pass)).toBe(true);
  });

  it("keeps threads that another way in still reaches", async () => {
    await cache.saveHost("paired:key_a", { ...host, hostKey: "journal:jrn_a" });
    noteRefusal("machine:m_1", about, longAgo());
    await forgetLongRefused();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
    expect((await cache.loadTarget("paired:key_a"))?.hostKey).toBe("journal:jrn_a");
  });

  it("deletes at once on the account's own answer, Remove or a sign-out", async () => {
    noteRefusal("machine:m_1", about);
    noteRefusal("machine:m_2", about);
    forgetRemovedMachines(["m_2"]);
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
    // Not refusing any more: it left the account, and only unsent words are offered.
    expect(refusalOf("machine:m_1")).toMatchObject({ name: "atlas", left: true });
    expect(keptDataAccess("machine:m_2")).toBe("hide");
    await forgetSavedTarget("machine:m_2");
    expect(await cache.loadTarget("machine:m_2")).toBeNull();
    expect(keptDataAccess("machine:m_2")).toBe("use");

    noteRefusal("machine:m_3", about);
    await forgetSavedThreads();
    expect(keptDataAccess("machine:m_3")).toBe("use");
    expect(refusalOf("machine:m_1")).toBeNull();
  });
});

describe("forgetRemovedMachines", () => {
  afterEach(() => endRefusals(() => true));
  const saved = { ...host, hostKey: "journal:jrn_a", machineId: "m_1" };

  it("stops the still-connected session from writing a removed machine back", async () => {
    await cache.saveHost("machine:m_1", saved);
    const pass = reach("machine:m_1", "journal:jrn_a");
    forgetRemovedMachines(["m_2"]);
    // A save the live session queued right after: refused when it runs.
    expect(await cache.saveHost("machine:m_1", saved, pass)).toBe(false);
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
  });

  it("never touches a paired daemon whose own account machine is not listed", async () => {
    await cache.saveHost("paired:key_a", saved);
    const pass = reach("paired:key_a", "journal:jrn_a");
    forgetRemovedMachines([]);
    expect(await cache.saveHost("paired:key_a", { ...saved, cursor: 9 }, pass)).toBe(true);
    expect((await cache.loadHost("journal:jrn_a"))?.cursor).toBe(9);
  });

  it("changes nothing by a list that was asked for before a sign-out", async () => {
    const asked = askedAccount();
    await forgetSavedThreads();
    // The next account's computer.
    await cache.saveHost("machine:m_1", saved);
    forgetRemovedMachines([], asked);
    await cache.hostKeys();
    expect(await cache.loadTarget("machine:m_1")).not.toBeNull();
    expect(refusalOf("machine:m_1")).toBeNull();
    // Asked under this one, it counts.
    forgetRemovedMachines([], askedAccount());
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
  });

  it("keeps saving for a machine still in the account", async () => {
    await cache.saveHost("machine:m_1", saved);
    const pass = reach("machine:m_1", "journal:jrn_a");
    forgetRemovedMachines(["m_1"]);
    expect(await cache.saveHost("machine:m_1", { ...saved, cursor: 9 }, pass)).toBe(true);
    expect((await cache.loadHost("journal:jrn_a"))?.cursor).toBe(9);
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
