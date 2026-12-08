import { describe, expect, it } from "vitest";

import { parseRoute } from "@/lib/router";
import { type FirstRunFacts, PHONE_RELEASES_URL, shouldOpenWelcome, webAppUrl } from "./welcome";

const fresh: FirstRunFacts = {
  attachedLocally: true,
  seen: false,
  synced: true,
  loadingThreads: false,
  threadCount: 0,
  onInbox: true,
};

describe("the Welcome page opening by itself", () => {
  it("opens once on a fresh desktop install", () => {
    expect(shouldOpenWelcome(fresh)).toBe(true);
  });

  it("stays shut for an upgrade, a second start, the phone, the web and before the list loads", () => {
    expect(shouldOpenWelcome({ ...fresh, threadCount: 3 })).toBe(false);
    expect(shouldOpenWelcome({ ...fresh, seen: true })).toBe(false);
    expect(shouldOpenWelcome({ ...fresh, attachedLocally: false })).toBe(false);
    expect(shouldOpenWelcome({ ...fresh, synced: false })).toBe(false);
    expect(shouldOpenWelcome({ ...fresh, loadingThreads: true })).toBe(false);
    expect(shouldOpenWelcome({ ...fresh, onInbox: false })).toBe(false);
  });

  it("has a route of its own", () => {
    expect(parseRoute("/welcome")).toEqual({
      kind: "placeholder",
      surface: "welcome",
      path: "/welcome",
    });
  });
});

describe("where the phone app comes from", () => {
  it("links a real release page, never a store listing that does not exist", () => {
    expect(PHONE_RELEASES_URL).toBe("https://github.com/chark1es/rein/releases/latest");
  });

  it("points an iPhone at the web app on the account's relay", () => {
    expect(webAppUrl("https://rein.spwnd.dev")).toBe("https://rein.spwnd.dev/app/");
    expect(webAppUrl("https://relay.example.com/")).toBe("https://relay.example.com/app/");
    expect(webAppUrl("not a url")).toBeNull();
  });
});
