// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { installExternalLinks, openExternalUrl } from "./openExternal";
import { OTA_APPLY_AWAY_MS, resetSafeApplyForTests, watchSafeApply } from "./otaSafeApply";

let stop: (() => void) | null = null;
afterEach(() => {
  stop?.();
  stop = null;
  document.body.innerHTML = "";
});

function link(href: string, target?: string): HTMLAnchorElement {
  const anchor = document.createElement("a");
  anchor.href = href;
  if (target) anchor.target = target;
  anchor.textContent = "x";
  document.body.appendChild(anchor);
  return anchor;
}

describe("the main view's new-window links", () => {
  it("hands a target=_blank link to the system browser", () => {
    const invoke = vi.fn(async () => undefined);
    stop = installExternalLinks(window, invoke);
    const event = new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 });
    link("https://example.com/docs", "_blank").dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);
    expect(invoke).toHaveBeenCalledWith("plugin:opener|open_url", {
      url: "https://example.com/docs",
    });
  });

  it("leaves ordinary links, handled clicks and other schemes alone", () => {
    const invoke = vi.fn(async () => undefined);
    stop = installExternalLinks(window, invoke);
    link("https://example.com/a").dispatchEvent(
      new MouseEvent("click", { bubbles: true, cancelable: true }),
    );
    const handled = link("https://example.com/b", "_blank");
    handled.addEventListener("click", (event) => event.preventDefault());
    handled.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    link("javascript:void(0)", "_blank").dispatchEvent(
      new MouseEvent("click", { bubbles: true, cancelable: true }),
    );
    expect(invoke).not.toHaveBeenCalled();
    // A Ctrl-click asks for a new window too.
    link("https://example.com/c").dispatchEvent(
      new MouseEvent("click", { bubbles: true, cancelable: true, ctrlKey: true }),
    );
    expect(invoke).toHaveBeenCalledTimes(1);
  });
});

describe("opening a web link outside the app (WP39)", () => {
  it("makes the return from the browser switch no interface", async () => {
    resetSafeApplyForTests();
    const open = vi.spyOn(window, "open").mockImplementation(() => null);
    const page = Object.assign(new EventTarget(), {
      visibilityState: "visible" as DocumentVisibilityState,
      activeElement: null,
    });
    let clock = 0;
    let applied = 0;
    const watching = watchSafeApply({
      document: page as unknown as Document,
      apply: () => {
        applied += 1;
      },
      now: () => clock,
      schedule: (run) => {
        run();
        return () => undefined;
      },
    });
    const away = () => {
      page.visibilityState = "hidden";
      page.dispatchEvent(new Event("visibilitychange"));
      clock += OTA_APPLY_AWAY_MS;
      page.visibilityState = "visible";
      page.dispatchEvent(new Event("visibilitychange"));
    };
    try {
      await openExternalUrl("https://id.example/authorize");
      expect(open).toHaveBeenCalledWith(
        "https://id.example/authorize",
        "_blank",
        "noopener,noreferrer",
      );
      away();
      expect(applied).toBe(0);
      away();
      expect(applied).toBe(1);
    } finally {
      watching();
      open.mockRestore();
      resetSafeApplyForTests();
    }
  });
});
