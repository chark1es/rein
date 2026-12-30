import { readdirSync, readFileSync } from "node:fs";
import ts from "typescript";
import { describe, expect, it } from "vitest";

/**
 * What every control and screen keeps to (ADR-299, ADR-318), checked in the source.
 *
 * - A button says more about itself with `Tip`, not the browser's `title`:
 *   that one comes late, unstyled, and never to someone on the keyboard.
 * - Enter that confirms a Japanese or Chinese word never submits, saves or
 *   opens anything: a handler that acts on Enter asks `isImeKey` first.
 */
const root = new URL("../../", import.meta.url);
const files = readdirSync(root, { recursive: true, encoding: "utf8" })
  .map((file) => file.replace(/\\/g, "/"))
  .filter((file) => file.endsWith(".tsx") && !file.endsWith(".test.tsx"));

/** Buttons that keep the browser's own, each with its reason. */
const TITLES_ALLOWED = [
  // One per row of a list with hundreds of models: a tooltip each is not worth it.
  "features/models/ModelSelector.tsx",
];
const ENTER_ALLOWED = [
  // Not a field: Enter presses the focused row, option, swatch or line.
  "components/common/twoStep.tsx",
  "components/inbox/ThreadGroupBlock.tsx",
  "components/inbox/ThreadRow.tsx",
  "features/models/ModelPicker.tsx",
  "components/thread/useComposerEditor.tsx",
  "features/attachments/ImageAnnotator.tsx",
  "features/browser/PageFindBar.tsx",
  "features/forge/PullRequestsPage.tsx",
  "features/forge/discussion/",
  "features/ide/",
  "features/issues/NewIssueDialog.tsx",
  "features/subagents/",
  "features/terminal/TerminalPanel.tsx",
  "features/threadFind/ThreadFindBar.tsx",
];
const allowed = (list: readonly string[], file: string) =>
  list.some((entry) => (entry.endsWith("/") ? file.startsWith(entry) : file === entry));

const parse = (name: string, text: string) =>
  ts.createSourceFile(name, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
const read = (file: string) => readFileSync(new URL(file, root), "utf8");

/** Lines with a `title` on a button. */
function nativeTitles(source: ts.SourceFile): number[] {
  const lines: number[] = [];
  const visit = (node: ts.Node): void => {
    if (
      (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) &&
      /^(?:button|Button|(?:Menu|Popover)Trigger|TabsList|TabsTab)$/.test(
        node.tagName.getText(source),
      ) &&
      node.attributes.properties.some(
        (attribute) => ts.isJsxAttribute(attribute) && attribute.name.getText(source) === "title",
      )
    ) {
      lines.push(source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1);
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  return lines;
}

/** Lines that act on Enter in a handler that never asks `isImeKey`. */
function bareEnters(source: ts.SourceFile): number[] {
  const lines: number[] = [];
  const visit = (node: ts.Node, handler: ts.Node | null): void => {
    const inside = ts.isArrowFunction(node) || ts.isFunctionLike(node) ? node : handler;
    if (
      ts.isBinaryExpression(node) &&
      node.operatorToken.kind === ts.SyntaxKind.EqualsEqualsEqualsToken &&
      /\.key$/.test(node.left.getText(source)) &&
      node.right.getText(source) === '"Enter"' &&
      !(inside ?? source).getText(source).includes("isImeKey(")
    ) {
      lines.push(source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1);
    }
    ts.forEachChild(node, (child) => visit(child, inside));
  };
  visit(source, null);
  return lines;
}

const offences = (list: readonly string[], find: (source: ts.SourceFile) => number[]) =>
  files
    .filter((file) => !allowed(list, file))
    .flatMap((file) => find(parse(file, read(file))).map((line) => `${file}:${line}`));

describe("what every control does", () => {
  it("explains a button with a Tip, not the browser's title", () => {
    expect(files.length).toBeGreaterThan(200);
    expect(offences(TITLES_ALLOWED, nativeTitles)).toEqual([]);
  });

  it("leaves the Enter of an input method alone", () => {
    expect(offences(ENTER_ALLOWED, bareEnters)).toEqual([]);
  });

  it("dims what cannot be used by one amount", () => {
    const own = readdirSync(root, { recursive: true, encoding: "utf8" })
      .map((file) => file.replace(/\\/g, "/"))
      .filter((file) => file.endsWith(".css"))
      .flatMap((file) =>
        [
          ...read(file)
            .replace(/\/\*[\s\S]*?\*\//g, "")
            .matchAll(/([^{};]*disabled[^{};]*)\{[^{}]*?\bopacity:\s*([^;}]+)/g),
        ]
          // 1: said by a colour of its own instead.
          .filter(([, , amount]) => !/^(?:1|var\(--disabled-opacity\))$/.test(amount?.trim() ?? ""))
          .map(([, selector]) => `${file}: ${selector?.trim()}`),
      );
    expect(own).toEqual([]);
    const classes = files.filter((file) => /disabled:opacity-(?:\d|\[)/.test(read(file)));
    expect(classes.filter((file) => !/disabled:opacity-100/.test(read(file)))).toEqual([]);
  });

  it("does not make a tab bolder once it is chosen, which would widen it", () => {
    const css = read("styles/quiet.css").replace(/\/\*[\s\S]*?\*\//g, "");
    const chosen = [...css.matchAll(/\.q-etab\[aria-selected="true"\]\s*\{([^}]*)\}/g)];
    expect(chosen.length).toBeGreaterThan(0);
    for (const [, body] of chosen) expect(body).not.toContain("font-weight");
  });

  it("draws a screen with nothing on it as an EmptyState", () => {
    /** Those that do not, and why. */
    const others = [
      "components/common/EmptyState.tsx",
      // Its looks by hand: the code that failed may be the block's.
      "components/shell/ErrorBoundaries.tsx",
      // Not empty: the first run's choices, a request to answer, a pane on its way.
      "features/newThread/InboxStart.tsx",
      "features/remote/DeviceApprovals.tsx",
      "components/shell/lazyPanes.tsx",
    ];
    const byHand = files.filter((file) => read(file).includes("q-center-empty"));
    expect(byHand.filter((file) => !others.includes(file))).toEqual([]);
  });

  it("finds the forms it guards against", () => {
    const titles = (body: string) => nativeTitles(parse("a.tsx", `const a = ${body};`)).length;
    expect(titles('<button title="x">a</button>')).toBe(1);
    expect(titles("<Button title={t('x')} />")).toBe(1);
    expect(titles('<span title="x">a</span>')).toBe(0);
    const enters = (body: string) =>
      bareEnters(parse("a.tsx", `const a = (event) => { ${body} };`)).length;
    expect(enters('if (event.key === "Enter") save();')).toBe(1);
    expect(enters('if (event.key === "Enter" && !isImeKey(event)) save();')).toBe(0);
    expect(enters('if (isImeKey(event)) return; if (event.key === "Enter") save();')).toBe(0);
  });
});
