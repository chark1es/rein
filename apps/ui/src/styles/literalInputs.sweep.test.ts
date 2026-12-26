/**
 * A phone keyboard capitalizes and corrects a field unless it says not to,
 * which breaks commands, paths, names and searches. The shared `Input`,
 * `Textarea` and `CommandInput` turn both off by themselves; a raw `<input>`
 * that holds text which is not prose has to say so.
 */
import { readdirSync, readFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { expect, it } from "vitest";

const ROOT = resolve(__dirname, "..");

/** The opening tags of `source`'s raw text fields, attributes and all. */
function rawFields(source: string): string[] {
  return [...source.matchAll(/<(?:input|textarea)\b/g)].map((match) => {
    let depth = 0;
    let end = match.index;
    for (; end < source.length; end += 1) {
      const character = source[end];
      if (character === "{") depth += 1;
      else if (character === "}") depth -= 1;
      else if (character === ">" && depth === 0) break;
    }
    return source.slice(match.index, end);
  });
}

it("every raw field for literal text turns the keyboard's corrections off", () => {
  const missing = readdirSync(ROOT, { recursive: true, encoding: "utf8" })
    .filter((file) => file.endsWith(".tsx") && !file.includes(".test."))
    .flatMap((file) => {
      const source = readFileSync(join(ROOT, file), "utf8");
      return rawFields(source)
        .filter(
          (tag) => tag.includes("spellCheck={false}") || /type="(search|url|email)"/.test(tag),
        )
        .filter((tag) => !tag.includes("autoCapitalize="))
        .map((tag) => `${relative(ROOT, join(ROOT, file))}: ${tag.replace(/\s+/g, " ")}`);
    });
  expect(missing).toEqual([]);
});
