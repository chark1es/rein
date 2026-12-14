// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

import { startingCustomTheme } from "@/lib/theme/palette";
import { downloadTheme, parseThemeJson, themeJson } from "./themeFile";

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

describe("theme files", () => {
  it("reads back what it exports", () => {
    const theme = { ...startingCustomTheme("paper"), name: "Warm" };
    const result = parseThemeJson(themeJson(theme));
    expect(result).toEqual({ ok: true, theme });
  });

  it("refuses files that are not rein themes, and colours that could break out of CSS", () => {
    expect(parseThemeJson("not json")).toEqual({ ok: false, reason: "notJson" });
    expect(parseThemeJson("{}")).toEqual({ ok: false, reason: "notTheme" });
    const theme = JSON.parse(themeJson(startingCustomTheme()));
    expect(parseThemeJson(JSON.stringify({ ...theme, version: 99 }))).toEqual({
      ok: false,
      reason: "newer",
    });
    theme.dark.fg = "#fff;}*{color:red";
    expect(parseThemeJson(JSON.stringify(theme))).toEqual({ ok: false, reason: "notTheme" });
  });

  it("downloads through an anchor on the page and frees the URL later, as WebKit needs", () => {
    vi.useFakeTimers();
    const created: string[] = [];
    const revoked: string[] = [];
    URL.createObjectURL = vi.fn(() => {
      created.push("blob:theme");
      return "blob:theme";
    });
    URL.revokeObjectURL = vi.fn((url: string) => {
      revoked.push(url);
    });
    let clicked: { inPage: boolean; download: string; rel: string } | null = null;
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      clicked = { inPage: this.isConnected, download: this.download, rel: this.rel };
    });
    downloadTheme({ ...startingCustomTheme(), name: "Harbour blue" });
    expect(clicked).toEqual({ inPage: true, download: "Harbour-blue.json", rel: "noopener" });
    // Not revoked in the same tick, so the download is not cancelled.
    expect(revoked).toEqual([]);
    expect(document.querySelector("a")).toBeNull();
    vi.advanceTimersByTime(10_000);
    expect(revoked).toEqual(created);
  });
});
