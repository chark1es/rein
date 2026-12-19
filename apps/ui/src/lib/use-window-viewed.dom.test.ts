// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

import { watchWindowViewed, windowViewed } from "./use-window-viewed";

afterEach(() => {
  vi.restoreAllMocks();
});

describe("windowViewed", () => {
  it("is true only while the page is shown and the window focused", () => {
    let focused = true;
    let visibility: DocumentVisibilityState = "visible";
    vi.spyOn(document, "hasFocus").mockImplementation(() => focused);
    vi.spyOn(document, "visibilityState", "get").mockImplementation(() => visibility);
    expect(windowViewed()).toBe(true);
    focused = false;
    expect(windowViewed()).toBe(false);
    focused = true;
    visibility = "hidden";
    expect(windowViewed()).toBe(false);
  });

  it("re-checks on show, hide, focus, blur and the phone shell's resume, until stopped", () => {
    const onChange = vi.fn();
    const stop = watchWindowViewed(onChange);
    document.dispatchEvent(new Event("visibilitychange"));
    window.dispatchEvent(new Event("focus"));
    window.dispatchEvent(new Event("blur"));
    window.dispatchEvent(new Event("rein-app-resumed"));
    expect(onChange).toHaveBeenCalledTimes(4);
    stop();
    window.dispatchEvent(new Event("focus"));
    document.dispatchEvent(new Event("visibilitychange"));
    expect(onChange).toHaveBeenCalledTimes(4);
  });
});
