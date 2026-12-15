// @vitest-environment jsdom

import { beforeEach, describe, expect, it, vi } from "vitest";

const store = vi.hoisted(() => ({
  route: { kind: "thread", threadId: "t1" } as { kind: string; threadId?: string },
  shown: [] as string[],
}));

vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({ ui: { route: store.route } }),
  setPanelTab: vi.fn(),
  showServerList: (threadId: string) => store.shown.push(threadId),
}));
vi.mock("@/lib/platform/secrets", () => ({ secretShell: () => "mobile" }));

import { openLocalLink, serverLink, takeServerLink } from "./browserLinks";

beforeEach(() => {
  store.shown = [];
});

describe("a localhost link without the built-in browser", () => {
  it("shows the thread's servers in place of whatever Preview showed, and opens the link's page", () => {
    expect(openLocalLink("http://localhost:5173/settings?tab=2#top")).toBe(true);
    // The Preview tab is told to show the server list (a file open there gives way).
    expect(store.shown).toEqual(["t1"]);
    // The list opens the link's server at the link's own page, once.
    expect(takeServerLink("t1", 3000)).toBeNull();
    expect(takeServerLink("t2", 5173)).toBeNull();
    expect(takeServerLink("t1", 5173)).toEqual({ route: "/settings?tab=2#top", secure: false });
    expect(takeServerLink("t1", 5173)).toBeNull();
  });

  it("forgets a link whose server never shows up", () => {
    vi.useFakeTimers();
    try {
      openLocalLink("http://localhost:4000/");
      vi.advanceTimersByTime(16_000);
      expect(takeServerLink("t1", 4000)).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("reads a link's port and page", () => {
    expect(serverLink("http://127.0.0.1:8000")).toEqual({ port: 8000, route: "", secure: false });
    // The scheme goes with it: another computer's HTTPS is never opened as HTTP.
    expect(serverLink("https://localhost/a")).toEqual({ port: 443, route: "/a", secure: true });
  });
});
