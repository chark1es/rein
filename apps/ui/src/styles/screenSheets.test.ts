import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { describe, expect, it } from "vitest";

import { SCREEN_SHEETS } from "@/test/sheets";

/**
 * The styles of screens that load on first use are in sheets of their own
 * (docs/performance.md, "Keeping the startup bundle small"). A sheet comes with
 * whatever imports it, so each screen, dialog or panel loaded with `import()` has
 * to reach every sheet that styles it, or it opens unstyled when it is the first
 * one opened. Nothing at startup may need one of the shared ones at all.
 *
 * Every sheet counts, a feature's own too: a component that is drawn on a second
 * screen takes its classes there, and not the sheet of the first one.
 */
const root = resolve(__dirname, "..").replace(/\\/g, "/");

const sources = new Map(
  readdirSync(root, { recursive: true, encoding: "utf8" })
    .map((file) => file.replace(/\\/g, "/"))
    .filter((file) => /\.tsx?$/.test(file) && !/\.(?:test|d)\.tsx?$/.test(file))
    .filter((file) => !file.startsWith("test/") && !file.startsWith("gen/"))
    .map((file) => [
      file,
      readFileSync(join(root, file), "utf8")
        .replace(/\/\*[\s\S]*?\*\//g, "")
        .replace(/^\s*\/\/.*$/gm, ""),
    ]),
);

/** The source file an import names, a stylesheet included; null for a package. */
function target(from: string, spec: string): string | null {
  const path = spec.startsWith("@/")
    ? spec.slice(2)
    : spec.startsWith(".")
      ? join(dirname(from), spec).replace(/\\/g, "/")
      : null;
  if (path === null) return null;
  if (path.endsWith(".css")) return path;
  const names = [path, `${path}.ts`, `${path}.tsx`, `${path}/index.ts`, `${path}/index.tsx`];
  return names.find((name) => sources.has(name)) ?? null;
}

function imports(file: string, form: RegExp): string[] {
  return [...(sources.get(file) ?? "").matchAll(form)]
    .map((match) => target(file, match[1] as string))
    .filter((path) => path !== null);
}

/** `entry` and everything it imports statically. */
function graph(entry: string): Set<string> {
  const seen = new Set([entry]);
  for (const file of seen) {
    const found = imports(
      file,
      /^\s*(?:import|export)\s+(?!type\b)(?:[\w*\s{},$]+?\s+from\s+)?["']([^"']+)["']/gm,
    );
    for (const next of found) seen.add(next);
  }
  return seen;
}

const wordsOf = new Map<string, Set<string>>();
/** Every word the components among `files` contain: class names, and more. */
function words(files: Iterable<string>): Set<string> {
  const all = new Set<string>();
  for (const file of files) {
    if (!file.endsWith(".tsx")) continue;
    let own = wordsOf.get(file);
    if (!own) {
      own = new Set(sources.get(file)?.match(/[A-Za-z_][\w-]*/g));
      wordsOf.set(file, own);
    }
    for (const word of own) all.add(word);
  }
  return all;
}

/** A selector: the classes it needs, and those that `:not()` keeps it from. */
type Selector = { classes: string[]; without: string[] };

const classesIn = (text: string): string[] =>
  [...text.matchAll(/\.([A-Za-z_][\w-]*)/g)].map((match) => match[1] as string);

/** What each selector of a sheet needs; `:is()` and its like are left out. */
function selectors(file: string): Selector[] {
  const css = readFileSync(join(root, file), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  const lists = [...css.matchAll(/([^{};]+)\{/g)]
    .map((match) => (match[1] as string).trim())
    .filter((prelude) => !prelude.startsWith("@"));
  return lists.flatMap((list) => {
    const without = [...list.matchAll(/:not\(([^()]*)\)/g)].flatMap((not) =>
      classesIn(not[1] as string),
    );
    let plain = list;
    while (/:[\w-]+\([^()]*\)/.test(plain)) plain = plain.replace(/:[\w-]+\([^()]*\)/g, "");
    return plain
      .split(",")
      .map((selector) => ({ classes: classesIn(selector), without }))
      .filter(({ classes }) => classes.some((name) => name.startsWith("q-")));
  });
}

const startup = graph("main.tsx");
const startupWords = words(startup);
/** The app's own sheet, and what it imports: there before anything is drawn. */
const first = new Set([
  "styles/globals.css",
  ...[
    ...readFileSync(join(root, "styles/globals.css"), "utf8").matchAll(/@import "\.\/([^"]+)"/g),
  ].map((match) => `styles/${match[1]}`),
]);
const sheets = readdirSync(root, { recursive: true, encoding: "utf8" })
  .map((file) => file.replace(/\\/g, "/"))
  .filter((file) => file.endsWith(".css") && !first.has(file) && !startup.has(file))
  .map((file) => ({
    file,
    // One that startup can match too is held to its place by the tests of the shell.
    selectors: selectors(file).filter(({ classes }) =>
      classes.some((name) => !startupWords.has(name)),
    ),
  }));

/** A page's own column. All that startup draws in it is the skeleton of Settings. */
const PAGE_COLUMNS = new Set(["q-form"]);

/** What only looks like a gap, with the reason. */
const NOT_DRAWN = new Map([
  [
    "components/pages/SettingsPage.tsx needs features/issues/issues.css for .q-issues-actions",
    "Settings only calls forgetIssueEdits, which is beside the component that draws it",
  ],
]);

describe("the sheets of screens that load on first use", () => {
  it("are not needed, or loaded, at startup", () => {
    for (const name of SCREEN_SHEETS) {
      const file = `styles/${name}.css`;
      const sheet = sheets.find((each) => each.file === file);
      expect(sheet, `${file} is loaded at startup`).toBeDefined();
      expect(sheet?.selectors.length, file).toBeGreaterThan(10);
    }
  });

  it("come with every screen, dialog and panel they style", () => {
    const screens = new Set(
      [...sources.keys()].flatMap((file) =>
        imports(file, /\bimport\(\s*["']([^"']+)["']\s*\)/g).filter((path) =>
          path.endsWith(".tsx"),
        ),
      ),
    );
    expect(screens.size).toBeGreaterThan(40);
    expect(sheets.length).toBeGreaterThan(40);
    const missing: string[] = [];
    for (const screen of screens) {
      if (startup.has(screen)) continue;
      const files = graph(screen);
      const own = words([...files].filter((file) => !startup.has(file)));
      for (const { file, selectors: rules } of sheets) {
        if (files.has(file)) continue;
        const isAround = (name: string, all: string[]) =>
          startupWords.has(name) && all.length > 1 && !PAGE_COLUMNS.has(name);
        const used = rules.find(
          ({ classes, without }) =>
            classes.every((name) => own.has(name) || isAround(name, classes)) &&
            !without.some((name) => own.has(name)),
        );
        if (used) missing.push(`${screen} needs ${file} for .${used.classes.join(" .")}`);
      }
    }
    expect(missing.filter((gap) => !NOT_DRAWN.has(gap))).toEqual([]);
    // An exception nothing needs any more goes.
    expect([...NOT_DRAWN.keys()].filter((gap) => !missing.includes(gap))).toEqual([]);
  });
});
