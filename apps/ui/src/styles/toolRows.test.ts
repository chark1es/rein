import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * A fold's "running <tool>" meta on a narrow phone.
 *
 * An MCP tool's name can be fifty letters long. At 320 px it pushed the
 * chevron off the screen and squeezed the call count to nothing (checked in
 * Chromium against this stylesheet), so the meta is capped and ellipsised.
 */
describe("tool rows", () => {
  const css = readFileSync(new URL("./toolRows.css", import.meta.url), "utf8");

  function rule(selector: string): string {
    const start = css.indexOf(selector);
    expect(start).toBeGreaterThan(-1);
    return css.slice(start, css.indexOf("}", start));
  }

  it("caps a fold's running-tool meta so the count and chevron fit", () => {
    const meta = rule(".q-tool-group .m {");
    expect(meta).toMatch(/max-width: 40%/);
    expect(meta).toMatch(/min-width: 0/);
    expect(meta).toMatch(/flex: 0 1 auto/);
    expect(meta).toMatch(/text-overflow: ellipsis/);
    expect(meta).toMatch(/white-space: nowrap/);
  });

  it("ends a squeezed count and kinds in an ellipsis instead of clipping them", () => {
    for (const selector of [".q-tool-group .cnt {", ".q-tool-group .tgt.kinds {"]) {
      const r = rule(selector);
      expect(r).toMatch(/min-width: 0/);
      expect(r).toMatch(/text-overflow: ellipsis/);
      expect(r).toMatch(/white-space: nowrap/);
    }
    // The kinds give way before the count does.
    expect(rule(".q-tool-group .tgt.kinds {")).toMatch(/flex: 0 1000 auto/);
    expect(rule(".q-tool-group .cnt {")).toMatch(/flex: 0 1 auto/);
  });

  it("keeps the chevron from shrinking", () => {
    expect(rule(".q-tool .q-icon.chev {")).toMatch(/flex: none/);
  });

  it("animates a running row with transforms alone, and only where motion is wanted", () => {
    // A moving background is painted again on every step, on the main thread,
    // for as long as the tool runs.
    const endless = [...css.matchAll(/animation:\s*([\w-]+)[^;]*\binfinite\b/g)].map(
      (match) => match[1] as string,
    );
    expect(endless).toContain("q-tool-shine");
    expect(endless).toContain("q-tool-shine-words");
    for (const name of endless) {
      const start = css.indexOf(`@keyframes ${name} {`);
      expect(start, name).toBeGreaterThan(-1);
      const frames = css.slice(start, css.indexOf("\n}\n", start));
      expect(frames, name).not.toMatch(/background|width|height|left|right|top|bottom/);
    }
    expect(rule(".q-tool-shine {")).toMatch(/display: none/);
  });

  it("lights every word of a running row, a fold's kinds included", () => {
    // More specific than the row's own colours, or the highlight is invisible.
    const words = css.indexOf(".q-tool[data-running] .q-tool-shine-words > * {");
    expect(words).toBeGreaterThan(css.indexOf(".q-tool-group .tgt.kinds {"));
    expect(rule(".q-tool[data-running] .q-tool-shine-words > * {")).toMatch(/color: var\(--fg\)/);
  });
});
