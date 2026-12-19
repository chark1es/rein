// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

import { store } from "@/lib/store/appStore";
import { OTA_APPLY_AWAY_MS, resetSafeApplyForTests, watchSafeApply } from "./otaSafeApply";

const IOS_USER_AGENT =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148";

afterEach(() => {
  document.body.innerHTML = "";
  store.setState({
    ...store.getState(),
    ui: { ...store.getState().ui, route: { kind: "inbox" } },
  });
  vi.unstubAllGlobals();
});

async function bootWithPendingLink(url: string | null): Promise<void> {
  vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(IOS_USER_AGENT);
  const invoke = vi.fn(async (command: string) => {
    if (command === "push_take_pending_link") return { url };
    if (command === "deep_link_current") return [];
    if (command === "secret_get") return null;
    return null;
  });
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  // The module reads the shell once when it loads, so import it after the stub.
  const { preparePlatform: boot } = await import("./mobile");
  await boot();
  return;
}

describe("an alert tap that cold-starts the iPhone app", () => {
  it("opens the thread the delegate buffered before the page loaded", async () => {
    await bootWithPendingLink("rein://thread/th_cold");

    // The tap's route is the same one a warm `rein-deep-link` takes.
    await vi.waitFor(() =>
      expect(store.getState().ui.route).toEqual({ kind: "thread", threadId: "th_cold" }),
    );
  });

  it("opens nothing when the launch was not a tap", async () => {
    await bootWithPendingLink(null);

    // Give the deferred route a turn before checking it stayed put.
    await new Promise((resolve) => window.setTimeout(resolve, 10));
    expect(store.getState().ui.route).toEqual({ kind: "inbox" });
  });
});

describe("a link or alert tap that comes with a return to the app (WP39)", () => {
  it("cancels switching to a staged interface on that return", async () => {
    await bootWithPendingLink(null);
    resetSafeApplyForTests();
    const page = Object.assign(new EventTarget(), {
      visibilityState: "visible" as DocumentVisibilityState,
      activeElement: null,
    });
    let clock = 0;
    let applied = 0;
    let waiting: Array<() => void> = [];
    const stop = watchSafeApply({
      document: page as unknown as Document,
      apply: () => {
        applied += 1;
      },
      now: () => clock,
      schedule: (run) => {
        let live = true;
        waiting.push(() => live && run());
        return () => {
          live = false;
        };
      },
    });
    const comeBack = () => {
      page.visibilityState = "hidden";
      page.dispatchEvent(new Event("visibilitychange"));
      clock += OTA_APPLY_AWAY_MS;
      page.visibilityState = "visible";
      page.dispatchEvent(new Event("visibilitychange"));
    };
    const tick = () => {
      const due = waiting;
      waiting = [];
      for (const run of due) run();
    };
    try {
      comeBack();
      window.dispatchEvent(
        new CustomEvent("rein-deep-link", { detail: ["rein://thread/th_warm"] }),
      );
      tick();
      expect(applied).toBe(0);
      await vi.waitFor(() =>
        expect(store.getState().ui.route).toEqual({ kind: "thread", threadId: "th_warm" }),
      );
      comeBack();
      tick();
      expect(applied).toBe(1);
    } finally {
      stop();
      resetSafeApplyForTests();
    }
  });
});
