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
  const css = readFileSync(new URL("./quiet.css", import.meta.url), "utf8");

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

  it("keeps room for what kinds ran beside a long running tool", () => {
    expect(rule(".q-tool-group .tgt.kinds {")).toMatch(/min-width: 4\.5rem/);
  });

  it("keeps the count and chevron from shrinking", () => {
    expect(rule(".q-tool-group .cnt {")).toMatch(/flex: none/);
    expect(rule(".q-tool .q-icon.chev {")).toMatch(/flex: none/);
  });
});
