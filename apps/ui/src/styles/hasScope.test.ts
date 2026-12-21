import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * A `:has()` on the app's root (`.q-app`, the phone's `.q-ph`, `#root`,
 * `body`, `html`, `:root`) makes the root a `:has()` subject for every element
 * in the app: Blink re-checks it on each insertion and, unable to tell which
 * rule changed, restyles every element any `:has()` rule's right-hand side
 * names. A streamed reply inserts many times a second, so that cost recurs
 * for the whole turn (WP32, streamRestyle.sweep.test.ts measures it). Mark
 * the state with an attribute from React instead (`.q-app[data-sidebar]`,
 * `[data-panel]`).
 */
const dir = new URL("./", import.meta.url);
const sheets = readdirSync(dir)
  .filter((name) => name.endsWith(".css"))
  .map((name) => ({
    name,
    css: readFileSync(new URL(name, dir), "utf8").replace(/\/\*[\s\S]*?\*\//g, ""),
  }));

/** A root selector followed, in the same compound, by `:has(` or `:not(:has(`. */
const ROOT_HAS =
  /(?:\.q-app(?![-\w])|\.q-ph(?![-\w])|#root(?![-\w])|(?<![-\w.#])(?:html|body)(?![-\w])|:root)[^\s{,>+~]*:has\(/g;

/** Every `.q-pane-host…:has(…)` in the sheets, up to its closing paren (one level of nesting). */
const PANE_HAS = /\.q-pane-host(?![-\w])[^\s{,>+~]*:has\((?:[^()]|\([^()]*\))*\)/g;

/**
 * The pane host's `:has()` rules, each measured by streamRestyle.sweep.test.ts:
 * the drag strip over a headerless page (ADR-131) costs nothing per block.
 */
const PANE_HAS_ALLOWED = [
  ".q-pane-host:has(> .q-main > :is(.q-page, .q-center-empty, .q-home-empty):first-child)",
];

describe("`:has()` scope", () => {
  it("never hangs a :has() on the app's root", () => {
    expect(sheets.length).toBeGreaterThan(3);
    const found = sheets.flatMap(({ name, css }) =>
      [...css.matchAll(ROOT_HAS)].map((match) => `${name}: ${match[0]}`),
    );
    expect(found).toEqual([]);
  });

  /**
   * `.q-pane-host` holds the thread, so a `:has()` there is re-checked as a
   * reply streams too. #356's rules for the new-device card
   * (`.q-pane-host:has(.q-ebar)`, `:has(> .q-rp-max)`, …) took a streamed
   * block from 2 elements restyled to 5, child-only ones included. Use an
   * attribute; a new rule here must first pass the sweep with room to spare.
   */
  it("adds no :has() to the pane that holds the thread", () => {
    const found = sheets.flatMap(({ css }) =>
      [...css.matchAll(PANE_HAS)].map((match) => match[0].replace(/\s+/g, " ")),
    );
    expect(found).toEqual(PANE_HAS_ALLOWED);
  });

  it("catches the forms it guards against", () => {
    for (const selector of [
      ".q-app:has(.q-side) .x {",
      ".q-app:not(:has(.q-side)) .x {",
      "body:has(dialog[open]) {",
      ":root:has(.x) {",
      ".q-ph:has(.x) .y {",
      ".q-app.q-ph:not(:has(.x)) .y {",
      "#root:has(.x) {",
    ]) {
      expect(selector.match(ROOT_HAS), selector).not.toBeNull();
    }
    for (const selector of [
      ".q-app[data-sidebar] .x {",
      ".q-app-bar:has(.x) {",
      ".q-pane-host:has(> .q-main) {",
      ".q-ph-bar:has(.x) {",
      "#rooted:has(.x) {",
    ]) {
      expect(selector.match(ROOT_HAS), selector).toBeNull();
    }
  });
});
