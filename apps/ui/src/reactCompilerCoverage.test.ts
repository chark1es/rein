import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { transform } from "oxc-transform-react";
import ts from "typescript";
import { describe, expect, it } from "vitest";
import { reactCompiler } from "../vite.config";

/**
 * React Compiler coverage (ADR-215).
 *
 * The compiler runs in annotation mode: it compiles only the components and
 * hooks that open with a `"use memo"` directive. One it cannot compile is
 * left as written, which still works, just without memoisation, so nothing in
 * the build says it happened. This test fails when, in a covered file:
 *
 * - the compiler bails out of an annotated function (a Rules-of-React
 *   violation, or syntax it cannot analyse),
 * - an annotated function was not compiled, or
 * - a component or hook has no directive, so a new one is compiled too. A
 *   function the compiler must not touch says `"use no memo"` and why.
 */
const uiRoot = join(dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Files compiled in full: the thread view, the composer and the sidebar, where
 * a keystroke or a streamed token lands. Widen it a file at a time: add
 * `"use memo"` to each component and hook, fix what this test reports, and
 * check the file reads nothing mutable during render (module-level maps,
 * `getState()`, `Date.now()`, a helper that reads a cache), which the
 * compiler would cache on the call's arguments.
 */
const covered = [
  "src/components/inbox/PhoneInbox.tsx",
  "src/components/inbox/ThreadGroupBlock.tsx",
  "src/components/inbox/ThreadSections.tsx",
  "src/components/shell/Sidebar.tsx",
  "src/components/thread/Composer.tsx",
  "src/components/thread/ThreadControls.tsx",
  "src/components/thread/ThreadHeader.tsx",
  "src/components/thread/ThreadPane.tsx",
];

type Directive = "use memo" | "use no memo" | null;

/** A component or hook by its name: `Capitalized` or `useSomething`. */
const isComponentOrHook = (name: string) => /^[A-Z]/.test(name) || /^use[A-Z0-9]/.test(name);

/** Every top-level component and hook in `source`, with its directive. */
function componentsAndHooks(file: string, source: string): Array<[string, Directive]> {
  const tree = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const found: Array<[string, Directive]> = [];
  const directive = (body: ts.ConciseBody | undefined): Directive => {
    if (!body || !ts.isBlock(body)) return null;
    for (const statement of body.statements) {
      if (!ts.isExpressionStatement(statement) || !ts.isStringLiteral(statement.expression)) break;
      const text = statement.expression.text;
      if (text === "use memo" || text === "use no memo") return text;
    }
    return null;
  };
  const visit = (name: string, node: ts.Node | undefined) => {
    if (!node) return;
    if (ts.isArrowFunction(node) || ts.isFunctionExpression(node)) {
      found.push([name, directive(node.body)]);
    } else if (
      ts.isCallExpression(node) &&
      /(^|\.)(memo|forwardRef)$/.test(node.expression.getText())
    ) {
      visit(name, node.arguments[0]);
    } else if (ts.isAsExpression(node) || ts.isParenthesizedExpression(node)) {
      visit(name, node.expression);
    }
  };
  for (const statement of tree.statements) {
    if (
      ts.isFunctionDeclaration(statement) &&
      statement.name &&
      isComponentOrHook(statement.name.text)
    ) {
      found.push([statement.name.text, directive(statement.body)]);
    } else if (ts.isVariableStatement(statement)) {
      for (const declaration of statement.declarationList.declarations) {
        if (ts.isIdentifier(declaration.name) && isComponentOrHook(declaration.name.text)) {
          visit(declaration.name.text, declaration.initializer);
        }
      }
    }
  }
  return found;
}

describe("React Compiler coverage", () => {
  it("runs in annotation mode, so code without the directive is left alone", () => {
    expect(reactCompiler.compilationMode).toBe("annotation");
  });

  it.each(covered)("compiles every component and hook in %s", async (file) => {
    const absolute = join(uiRoot, file);
    const source = readFileSync(absolute, "utf8");
    const functions = componentsAndHooks(absolute, source);
    expect(functions.length).toBeGreaterThan(0);
    expect(functions.filter(([, found]) => found === null).map(([name]) => name)).toEqual([]);

    const compile = (mode: "annotation" | "infer") =>
      transform(absolute, source, {
        jsx: { runtime: "automatic", development: false, refresh: false },
        reactCompiler: { ...reactCompiler, compilationMode: mode, reportDiagnostics: true },
      });
    const annotated = await compile("annotation");
    expect(annotated.errors.map((error) => `${error.message}\n${error.codeframe ?? ""}`)).toEqual(
      [],
    );
    // Each compiled function with anything to cache opens with one memo cache,
    // `_c(n)`. Infer mode compiles every component and hook without
    // `"use no memo"`; annotation mode must have compiled as many.
    const caches = (code: string) => code.match(/\b_c\(\d+\)/g)?.length ?? 0;
    expect(caches(annotated.code)).toBe(caches((await compile("infer")).code));
  });
});
