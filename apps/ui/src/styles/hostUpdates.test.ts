import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * A machine's Update in Settings → Hosts (ADR-095). The row's button is
 * compact on a desktop. On a touch screen wider than a phone it is a full
 * 44 px target; on a phone it is the phone's 34 px content button (its hit
 * area still reaches 44 px), so it matches every other button there.
 */
describe("host update controls", () => {
  const css = readFileSync(new URL("./quiet.css", import.meta.url), "utf8");
  const ruleIn = (media: string) => {
    const block = css.slice(css.indexOf(media));
    const start = block.indexOf(".q-btn.q-host-ver-btn");
    expect(start).toBeGreaterThan(-1);
    return block.slice(start, block.indexOf("}", start));
  };

  it("gives the row's Update a 44 px target on a touch tablet", () => {
    expect(ruleIn("@media (pointer: coarse) and (min-width: 640px)")).toMatch(/min-height: 44px/);
  });

  it("uses the phone's 34 px button tier on a phone", () => {
    const rule = ruleIn("@media (max-width: 639px) {\n  .q-btn.q-host-ver-btn");
    expect(rule).toMatch(/height: 34px/);
    expect(rule).toMatch(/font-size: 14px/);
  });
});
