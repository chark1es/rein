import { readFileSync } from "node:fs";
import { expect, it } from "vitest";

const css = readFileSync(new URL("./quiet.css", import.meta.url), "utf8").replace(
  /\/\*[\s\S]*?\*\//g,
  "",
);

/**
 * Pointing at a folded thread group shows its ⋯. The count and "Needs you" once
 * stepped aside for it, so they jumped under the pointer: the heading's hover
 * and focus rules may show things, never give them another place or size.
 */
it("moves nothing in a thread group's heading on hover or focus", () => {
  const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].filter(([, selector]) =>
    /\.q-tg-h:(?:hover|focus-within)/.test(selector ?? ""),
  );
  expect(rules.length).toBeGreaterThan(0);
  const set = rules.flatMap(([, , body]) =>
    (body ?? "")
      .split(";")
      .map((line) => line.split(":")[0]?.trim())
      .filter(Boolean),
  );
  expect(new Set(set)).toEqual(new Set(["opacity"]));
});
