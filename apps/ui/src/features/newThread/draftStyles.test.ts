import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * The draft composer's layout rules (ADR-139) that a DOM test cannot see:
 * jsdom does no layout, so these read the stylesheet.
 */
const quiet = readFileSync(new URL("../../styles/quiet.css", import.meta.url), "utf8").replace(
  /\/\*[\s\S]*?\*\//g,
  "",
);

/** The declarations of the first rule for `selector`. */
function rule(selector: string): string {
  const start = quiet.indexOf(`${selector} {`);
  expect(start, `${selector} is missing`).toBeGreaterThan(-1);
  return quiet.slice(start, quiet.indexOf("}", start));
}

describe("the draft composer's footer", () => {
  it("never squeezes Start", () => {
    expect(rule(".q-draft-comp .q-send")).toMatch(/flex-shrink: 0/);
  });

  it("wraps the trailing group to a second row instead of shrinking it", () => {
    expect(rule(".q-draft-comp .q-comp-f")).toMatch(/flex-wrap: wrap/);
    expect(rule(".q-comp-r")).toMatch(/margin-left: auto/);
    expect(rule(".q-comp-r > *")).toMatch(/flex-shrink: 0/);
    // Only the model's name gives way, and not below a readable width.
    expect(rule(".q-comp-r > .q-tctrls")).toMatch(/min-width: 96px/);
  });

  it("drops the stash's word in a narrow box", () => {
    const at = quiet.indexOf("@container q-draft-comp (max-width: 520px)");
    expect(at).toBeGreaterThan(-1);
    expect(quiet.slice(at, at + 200)).toMatch(/\.q-stash-label/);
  });
});

describe("the draft's retired strings", () => {
  it("are gone from every language", () => {
    for (const language of ["en", "zh-CN", "es", "ja"]) {
      const catalogue = JSON.parse(
        readFileSync(
          new URL(`../../lib/i18n/locales/${language}/dialogs.json`, import.meta.url),
          "utf8",
        ),
      );
      // The header's "Change project" button and the old one-tag heading.
      expect(catalogue.newThread.changeProject, language).toBeUndefined();
      expect(catalogue.newThread.hero.project, language).toBeUndefined();
    }
  });
});
