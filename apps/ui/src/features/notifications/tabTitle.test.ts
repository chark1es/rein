import { describe, expect, it } from "vitest";
import type { ThreadSummary } from "@/gen";
import { tabTitle, unreadCount } from "./tabTitle";

function thread(fields: Partial<ThreadSummary>): ThreadSummary {
  return { unread: false, snoozed_until: null, ...fields } as ThreadSummary;
}

describe("tab title", () => {
  it("is the app's name with nothing unread", () => {
    expect(tabTitle(0)).toBe("rein");
  });

  it("counts unread threads, capped", () => {
    expect(tabTitle(3)).toBe("(3) rein");
    expect(tabTitle(140)).toBe("(99+) rein");
  });
});

describe("unread count", () => {
  const now = Date.parse("2026-12-07T12:00:00Z");
  it("counts unread threads that are not snoozed", () => {
    const threads = [
      thread({ section: "active", unread: true }),
      thread({ section: "active", unread: true, snoozed_until: "2026-12-08T00:00:00Z" }),
      thread({ section: "active", unread: true, snoozed_until: "2026-12-06T00:00:00Z" }),
      thread({ section: "active", unread: false }),
      // An older daemon's `unread` is not "finished since the last visit".
      thread({ unread: true }),
    ] as ThreadSummary[];
    expect(unreadCount(threads, now)).toBe(2);
  });

  it("never counts a side chat, which has no row to clear it from", () => {
    const threads = [
      thread({ section: "active", unread: true }),
      thread({ section: "active", unread: true, side_chat_of: "parent" }),
    ] as ThreadSummary[];
    expect(unreadCount(threads, now)).toBe(1);
  });
});
