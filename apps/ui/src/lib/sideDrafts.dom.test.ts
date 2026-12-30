// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DRAFT_MAX_AGE_MS } from "./drafts";
import { isBusy } from "./platform/otaSafeApply";
import { createSideDrafts, formDrafts, isSaidBy, queuedEdits } from "./sideDrafts";
import { endRefusals, noteRefusal } from "./store/refusals";

const PREFIX = "rein.test-side.v1.";
const text = (value: unknown) => (typeof value === "string" ? value : null);
const store = (now?: () => number) => createSideDrafts<string>(PREFIX, text, now);

beforeEach(() => window.localStorage.clear());
afterEach(() => vi.useRealTimers());

describe("side drafts", () => {
  it("survive a reload, each under its own key", () => {
    const first = store();
    first.write(["host.a", "thread", "q1"], "one");
    first.write(["host.a", "thread", "q2"], "two");
    first.write(["host.a", "other", "q1"], "elsewhere");
    first.flush();

    const reloaded = store();
    expect(reloaded.read(["host.a", "thread", "q1"])).toBe("one");
    expect(reloaded.list(["host.a", "thread"])).toEqual([
      { rest: ["q1"], value: "one" },
      { rest: ["q2"], value: "two" },
    ]);
    reloaded.write(["host.a", "thread", "q1"], null);
    // Gone at once: a reload right after sending must not bring it back.
    expect(store().read(["host.a", "thread", "q1"])).toBeNull();
  });

  it("write soon after typing, and when the page goes away", () => {
    vi.useFakeTimers();
    const drafts = store();
    drafts.write(["h", "t"], "typed");
    expect(store().read(["h", "t"])).toBeNull();
    window.dispatchEvent(new Event("pagehide"));
    expect(store().read(["h", "t"])).toBe("typed");
  });

  it("are there for another window as soon as this one is left", () => {
    vi.useFakeTimers();
    const drafts = store();
    drafts.write(["h", "t"], "typed");
    window.dispatchEvent(new Event("blur"));
    expect(store().read(["h", "t"])).toBe("typed");
  });

  it("are taken by one window only", () => {
    const [one, two] = [store(), store()];
    one.write(["h", "t"], "typed");
    one.flush();
    expect(two.read(["h", "t"])).toBe("typed");
    expect(one.take(["h", "t"])).toBe("typed");
    // The other one has not heard of it yet.
    expect(two.take(["h", "t"])).toBeNull();
    expect(two.read(["h", "t"])).toBeNull();
  });

  it("are taken as they are stored, not as this window had read them", () => {
    const [one, two] = [store(), store()];
    one.write(["h", "t"], "typed");
    one.flush();
    expect(two.read(["h", "t"])).toBe("typed");
    one.write(["h", "t"], "typed, and more");
    one.flush();
    // The other one has not heard of it yet.
    expect(two.take(["h", "t"])).toBe("typed, and more");
    expect(one.take(["h", "t"])).toBeNull();
  });

  it("are read as they are stored now where that is asked for, which tells of the change", () => {
    const [one, two] = [store(), store()];
    const told = vi.fn();
    two.onElsewhere(told);
    one.write(["h", "t"], "typed");
    one.flush();
    expect(two.read(["h", "t"])).toBe("typed");
    expect(two.readNow(["h", "t"])).toBe("typed");
    expect(told).not.toHaveBeenCalled();
    one.write(["h", "t"], "typed, and more");
    one.flush();
    expect(two.read(["h", "t"])).toBe("typed");
    expect(two.readNow(["h", "t"])).toBe("typed, and more");
    expect(told).toHaveBeenCalledTimes(1);
    one.write(["h", "t"], null);
    expect(two.readNow(["h", "t"])).toBeNull();
  });

  it("give way to words typed elsewhere since, where they were only written again", () => {
    let at = 0;
    const clock = () => ++at;
    const [one, two] = [store(clock), store(clock)];
    one.write(["h", "t"], "typed");
    one.flush();
    expect(two.read(["h", "t"])).toBe("typed");
    one.write(["h", "t"], "typed, and more");
    two.write(["h", "t"], "typed", true);
    two.flush();
    one.flush();
    expect(two.readNow(["h", "t"])).toBe("typed, and more");
  });

  it("are not given up by the window that has not stored its words when another takes them", () => {
    const [one, two] = [store(), store()];
    one.write(["h", "t"], "typed");
    one.flush();
    expect(two.read(["h", "t"])).toBe("typed");
    one.write(["h", "t"], "typed, and more");
    expect(two.take(["h", "t"])).toBe("typed");
    expect(one.take(["h", "t"])).toBe("typed, and more");
  });

  it("hold a reload back while storage refuses them", () => {
    const drafts = store();
    drafts.write(["h", "t"], "typed");
    // Stored when asked, so there is nothing to lose.
    expect(isBusy()).toBe(false);
    expect(store().read(["h", "t"])).toBe("typed");
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    drafts.write(["h", "t"], "typed more");
    expect(isBusy()).toBe(true);
    full.mockRestore();
    expect(isBusy()).toBe(false);
  });

  it("do not go over later words of another window once storage takes them", () => {
    const drafts = store(() => 1_000 + Date.now());
    const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    drafts.write(["h", "t"], "refused");
    drafts.flush();
    full.mockRestore();
    const other = store(() => 2_000 + Date.now());
    other.write(["h", "t"], "written since");
    other.flush();
    drafts.flush();
    expect(store().read(["h", "t"])).toBe("written since");
    expect(drafts.read(["h", "t"])).toBe("written since");
  });

  it("are dropped after a month, and when they cannot be read", () => {
    const old = store(() => Date.now() - DRAFT_MAX_AGE_MS - 1_000);
    old.write(["h", "t"], "stale");
    old.flush();
    window.localStorage.setItem(`${PREFIX}h.broken`, "{");
    const drafts = store();
    expect(drafts.read(["h", "t"])).toBeNull();
    expect(drafts.read(["h", "broken"])).toBeNull();
    expect(window.localStorage.length).toBe(0);
  });

  it("of a form outlive the month while the computer it is about refuses this device", async () => {
    const updatedAt = Date.now() - DRAFT_MAX_AGE_MS - 1_000;
    const kept = (key: string) =>
      window.localStorage.setItem(
        `rein.form-draft.v1.${key}`,
        JSON.stringify({ value: { text: "typed" }, updatedAt }),
      );
    kept("side-reply.host_orion.t_1");
    kept("open-pr.repo.host_orion.t_1");
    kept("side-reply.host_nova.t_1");
    noteRefusal("machine:orion", { name: "orion", host: "host_orion" });
    vi.resetModules();
    const { formDrafts } = await import("./sideDrafts");
    expect(formDrafts.read(["side-reply", "host_orion", "t_1"])).toEqual({ text: "typed" });
    expect(formDrafts.read(["open-pr", "repo", "host_orion", "t_1"])).toEqual({ text: "typed" });
    expect(formDrafts.read(["side-reply", "host_nova", "t_1"])).toBeNull();
    endRefusals(() => true);
  });

  it("stay in memory when storage refuses them", () => {
    const refuse = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    const drafts = store();
    drafts.write(["h", "t"], "typed");
    drafts.flush();
    expect(drafts.read(["h", "t"])).toBe("typed");
    refuse.mockRestore();
    drafts.flush();
    expect(store().read(["h", "t"])).toBe("typed");
  });
});

describe("forms", () => {
  it.each(["issue", "pr-line", "pr-edit"])(
    "of a removed account are not stored, before this window has heard of it (%s)",
    (form) => {
      const [gone, other] = [
        [form, "acct_1", "place"],
        [form, "acct_2", "place"],
      ];
      formDrafts.write(gone, { text: "typed" });
      formDrafts.write(other, { text: "typed" });
      window.localStorage.setItem("rein.forge.removed-accounts.v1", JSON.stringify(["acct_1"]));
      formDrafts.flush();
      const stored = Object.keys(window.localStorage).filter((key) => key.includes(`.${form}.`));
      expect(stored).toHaveLength(1);
      expect(stored[0]).toContain("acct_2");
      for (const parts of [gone, other]) formDrafts.write(parts, null);
    },
  );
});

describe("unsaved edits of queued messages", () => {
  const edit = (messageId: string, text: string) => ({ messageId, originalText: "before", text });

  it("are each their message's, whichever window writes when", () => {
    queuedEdits.write(["h", "t", "one"], edit("one", "words for one"));
    queuedEdits.write(["h", "t", "two"], edit("two", "words for two"));
    expect(queuedEdits.read(["h", "t", "one"])?.text).toBe("words for one");
    expect(queuedEdits.list(["h", "t"]).map(({ rest }) => rest)).toEqual([["one"], ["two"]]);
    for (const id of ["one", "two"]) queuedEdits.write(["h", "t", id], null);
  });

  it("are found where an older build kept the one of a thread", () => {
    queuedEdits.write(["h", "old"], edit("one", "kept before"));
    expect(queuedEdits.read(["h", "old", "two"])).toBeNull();
    expect(queuedEdits.readNow(["h", "old", "two"])).toBeNull();
    expect(queuedEdits.readNow(["h", "old", "one"])?.text).toBe("kept before");
    expect(queuedEdits.list(["h", "old"])).toEqual([
      { rest: ["one"], value: edit("one", "kept before") },
    ]);
    queuedEdits.write(["h", "old", "one"], edit("one", "typed on"));
    expect(queuedEdits.list(["h", "old"])).toEqual([
      { rest: ["one"], value: edit("one", "typed on") },
    ]);
    expect(queuedEdits.take(["h", "old", "one"])?.text).toBe("typed on");
    expect(queuedEdits.list(["h", "old"])).toEqual([]);
  });

  it("are over only when the message certainly says them", () => {
    const sent = { ...edit("one", "saved"), sent: { text: "saved" } };
    expect(isSaidBy(sent, undefined)).toBe(false);
    expect(isSaidBy(sent, "saved")).toBe(true);
    expect(isSaidBy({ ...sent, text: "before" }, undefined)).toBe(false);
    expect(isSaidBy({ ...sent, text: "before" }, "before")).toBe(true);
    expect(isSaidBy(edit("one", "before"), undefined)).toBe(true);
  });
});
