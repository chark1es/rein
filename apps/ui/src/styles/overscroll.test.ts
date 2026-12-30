import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const sheet = (name: string) => readFileSync(join(here, name), "utf8");

/** A trackpad's sideways scroll past a line's end is the browser's Back gesture. */
describe("code and diffs that scroll sideways", () => {
  for (const [file, selector] of [
    ["quiet.css", ".q-hunk"],
    ["quiet.css", ".q-code"],
    ["globals.css", ".stream-prose pre"],
  ] as const) {
    it(`${selector} keeps the scroll to itself`, () => {
      const rule = sheet(file).split(`\n${file === "globals.css" ? "  " : ""}${selector} {`)[1];
      expect(rule?.slice(0, rule.indexOf("}"))).toContain("overscroll-behavior-x: contain");
    });
  }
});
