// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DRAFT_MAX_AGE_MS } from "./drafts";
import { isBusy } from "./platform/otaSafeApply";
import { createSideDrafts } from "./sideDrafts";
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
