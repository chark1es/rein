// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { installExternalLinks } from "./openExternal";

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
