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
});
