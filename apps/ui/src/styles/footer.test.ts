import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

import { quietCss } from "@/test/sheets";

/**
 * The footer under the composer is one row on the desktop and the phone
 * (ThreadContextBar, UsageFooter). jsdom lays nothing out, so this pins the
 * rules that keep it one row instead.
 */
describe("the footer row's layout", () => {
  const plain = (css: string) => css.replace(/\/\*[\s\S]*?\*\//g, "");
  const css = plain(readFileSync(new URL("./conversation.css", import.meta.url), "utf8"));
  const every = plain(quietCss());
  const rule = (selector: string, from = 0) => {
    const start = css.indexOf(`${selector} {`, from);
    expect(start, `${selector} is missing`).toBeGreaterThan(-1);
    return css.slice(start, css.indexOf("}", start));
  };

  it("never wraps: the stats past the free space drop out of sight", () => {
    const more = rule(".q-foot-stats > .more");
    // Their own width never asks the row for room, and a stat that does not
    // fit wraps under a one-line box that clips it.
    expect(more).toMatch(/contain: inline-size/);
    expect(more).toMatch(/flex-wrap: wrap/);
    expect(more).toMatch(/height: 16px/);
    expect(more).toMatch(/overflow: hidden/);
    // An empty first item, so even the first stat wraps away whole instead
    // of showing clipped.
    expect(rule(".q-foot-stats > .more::before")).toMatch(/content: ""/);
    for (const row of [".q-ctx-foot", ".q-usage-foot"]) {
      expect(rule(row)).toMatch(/container: q-foot \/ inline-size/);
      expect(rule(row)).toMatch(/white-space: nowrap/);
    }
    // No rule anywhere lets the footer wrap again, the phone's included.
    expect(every).not.toMatch(/\.q-usage-foot[^{]*\{[^}]*flex-wrap: wrap/);
    expect(every).not.toMatch(/\.q-usage-foot > \.q-ctxmeter \{[^}]*flex-basis/);
  });
});
