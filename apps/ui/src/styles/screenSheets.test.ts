import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { describe, expect, it } from "vitest";

import { SCREEN_SHEETS } from "@/test/sheets";

/**
 * The shared styles of screens that load on first use are in sheets of their
 * own (docs/performance.md, "Keeping the startup bundle small"). A sheet comes
 * with whatever imports it, so each screen, dialog or panel loaded with
 * `import()` has to reach every sheet that styles it, or it opens unstyled when
 * it is the first one opened. Nothing at startup may need one at all.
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

/** The classes each selector of a sheet needs, `:not()`, `:is()` and their like left out. */
function selectors(sheet: string): string[][] {
  const css = readFileSync(join(root, "styles", `${sheet}.css`), "utf8").replace(
    /\/\*[\s\S]*?\*\//g,
    "",
  );
  const lists = [...css.matchAll(/([^{};]+)\{/g)]
    .map((match) => (match[1] as string).trim())
    .filter((prelude) => !prelude.startsWith("@"));
  return lists.flatMap((list) => {
    let plain = list;
    while (/:[\w-]+\([^()]*\)/.test(plain)) plain = plain.replace(/:[\w-]+\([^()]*\)/g, "");
    return plain
      .split(",")
      .map((selector) => [...selector.matchAll(/\.([A-Za-z_][\w-]*)/g)].map((m) => m[1] as string))
      .filter((classes) => classes.some((name) => name.startsWith("q-")));
  });
}

const startup = graph("main.tsx");
const startupWords = words(startup);
const sheets = SCREEN_SHEETS.map((name) => ({
  file: `styles/${name}.css`,
  // One that startup can match too is held to its place by the tests of the shell.
  selectors: selectors(name).filter((all) => all.some((name) => !startupWords.has(name))),
}));

describe("the sheets of screens that load on first use", () => {
  it("are not needed, or loaded, at startup", () => {
    for (const { file, selectors: rules } of sheets) {
      expect(rules.length, file).toBeGreaterThan(10);
      expect(startup.has(file), file).toBe(false);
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
    const missing: string[] = [];
    for (const screen of screens) {
      if (startup.has(screen)) continue;
      const files = graph(screen);
      const own = words([...files].filter((file) => !startup.has(file)));
      for (const { file, selectors: rules } of sheets) {
        if (files.has(file)) continue;
        const used = rules.find((all) =>
          all.every((name) => own.has(name) || (startupWords.has(name) && all.length > 1)),
        );
        if (used) missing.push(`${screen} needs ${file} for .${used.join(" .")}`);
      }
    }
    expect(missing).toEqual([]);
  });
});
