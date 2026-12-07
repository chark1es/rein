import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * A machine's Update in Settings → Hosts (ADR-095). The row's button is
 * compact on a desktop; on a phone a finger needs the full 44 px.
 */
describe("host update controls", () => {
  const css = readFileSync(new URL("./quiet.css", import.meta.url), "utf8");

  it("gives the row's Update a 44 px target on a phone", () => {
    const phone = css.slice(css.lastIndexOf("@media (pointer: coarse), (max-width: 639px)"));
    const start = phone.indexOf(".q-btn.q-host-ver-btn");
    expect(start).toBeGreaterThan(-1);
    expect(phone.slice(start, phone.indexOf("}", start))).toMatch(/min-height: 44px/);
  });
});
