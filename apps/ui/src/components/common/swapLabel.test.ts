import { readdirSync, readFileSync } from "node:fs";
import ts from "typescript";
import { describe, expect, it } from "vitest";

/**
 * A button whose words depend on state (`{busy ? t("saving") : t("save")}`)
 * changes width with them, and what stands beside it moves: a pointer resting
 * on Cancel can end up on Save. `SwapLabel` keeps the room of every label
 * (ADR-299). This fails on a button that swaps its words without it.
 */
const root = new URL("../../", import.meta.url);

/**
 * Buttons that choose between words once and then keep them: the file, what the
 * choice depends on, and why it cannot change while the button is on screen.
 * Room for the other words would only make these wider. A label that does
 * change never goes here.
 */
const FIXED: Record<string, Record<string, string>> = {
  "components/thread/ApprovalCard.tsx": {
    isQuestion: "what is asked; the card is keyed by its request",
  },
  "components/thread/PlainApprovalAnswer.tsx": {
    isQuestion: "what is asked; each request has a sheet of its own",
  },
  "features/forge/ForgeSettings.tsx": {
    'forge === "cursor_origin"': "a list of forges, one button each",
  },
  "features/mcpApps/McpAppFrame.tsx": {
    "title === null": "a page or a server's app, for as long as it is shown",
    'ask.kind === "link"': "what the app asks, one card per request",
  },
  "features/memory/MemoryDetail.tsx": {
    'proposal?.kind === "forget"': "what is suggested, one block per suggestion",
  },
  "features/memory/MemoryEditor.tsx": {
    review: "what the dialog was opened for",
  },
  "features/newThread/NewThreadView.tsx": {
    onStartScreen: "the screen it goes back to, which leaves with it",
  },
  "features/projectConfig/ReviewDialog.tsx": {
    runAfter: "what the dialog was opened for",
  },
  "features/remote/AddComputerPage.tsx": {
    primary: "names the sign-in provider, which nobody knows before the relay answers",
  },
  "features/remote/ConnectSignIn.tsx": {
    primary: "names the sign-in provider, which nobody knows before the relay answers",
  },
  "features/remote/LocalMachineAction.tsx": {
    mobile: "the kind of device rein runs on",
  },
  "features/servers/ServersList.tsx": {
    phone: "the width of the screen",
  },
  "features/usage/UsageFooter.tsx": {
    "usage.estimated": "a count that grows, at the end of its line's words",
  },
  "features/usage/recap/RecapShare.tsx": {
    "route === null": "what this device can share with",
  },
};

/** `button`, `Button`, `MenuTrigger`, `DialogClose` and the like. */
const BUTTON = /^(?:button|\w*Button|\w*Close|\w*Trigger)$/;

/** What `useTranslation` returns goes by `t`, or by a name of the file's own. */
let translators = new Set(["t"]);

function bare(node: ts.Expression): ts.Expression {
  return ts.isParenthesizedExpression(node) ? bare(node.expression) : node;
}

/** Whether a translated string is made anywhere in `node`. */
function translates(node: ts.Node): boolean {
  if (ts.isCallExpression(node)) {
    const callee = node.expression;
    if (ts.isIdentifier(callee) && translators.has(callee.text)) return true;
    if (ts.isPropertyAccessExpression(callee) && callee.name.text === "t") return true;
  }
  return ts.forEachChild(node, translates) ?? false;
}

/** `a ? t("x") : t("y")`, nested or not: words either way, no elements. */
function swapsWords(node: ts.Expression): boolean {
  const choice = bare(node);
  if (!ts.isConditionalExpression(choice)) return false;
  return [choice.whenTrue, choice.whenFalse].every((side) => {
    const words = bare(side);
    if (ts.isConditionalExpression(words)) return swapsWords(words);
    if (ts.isJsxElement(words) || ts.isJsxSelfClosingElement(words) || ts.isJsxFragment(words)) {
      return false;
    }
    return translates(words);
  });
}

/** A mark for work that is only there while it works: `{busy ? <BusyIcon /> : null}`. */
function addsSpinner(node: ts.Expression): boolean {
  const choice = bare(node);
  if (!ts.isConditionalExpression(choice)) return false;
  const [one, other] = [bare(choice.whenTrue), bare(choice.whenFalse)];
  const nothing = (side: ts.Expression) => side.kind === ts.SyntaxKind.NullKeyword;
  if (nothing(one) === nothing(other)) return false;
  return /<BusyIcon|q-spin|animate-spin/.test(choice.getText());
}

type Found = { line: number; when: string };

/** Where a button of `text` swaps its words by itself or adds a spinner to them. */
function offences(name: string, text: string): Found[] {
  const source = ts.createSourceFile(name, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  translators = new Set([
    "t",
    ...[...text.matchAll(/\{ t: (\w+)/g)].map(([, alias]) => alias ?? "t"),
  ]);
  // `const label = busy ? t("saving") : t("save")`, shown as `{label}` further down.
  const labels = new Map<string, ts.Expression>();
  const collect = (node: ts.Node): void => {
    if (
      ts.isVariableDeclaration(node) &&
      ts.isIdentifier(node.name) &&
      node.initializer &&
      swapsWords(node.initializer)
    ) {
      labels.set(node.name.text, node.initializer);
    }
    ts.forEachChild(node, collect);
  };
  collect(source);
  const found: Found[] = [];
  const visit = (node: ts.Node, inButton: boolean): void => {
    const button =
      inButton ||
      (ts.isJsxElement(node) && BUTTON.test(node.openingElement.tagName.getText(source)));
    if (
      button &&
      ts.isJsxExpression(node) &&
      node.expression &&
      (ts.isJsxElement(node.parent) || ts.isJsxFragment(node.parent))
    ) {
      const shown = bare(node.expression);
      const label = (ts.isIdentifier(shown) && labels.get(shown.text)) || shown;
      if (swapsWords(label) || addsSpinner(label)) {
        const choice = bare(label) as ts.ConditionalExpression;
        found.push({
          line: source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1,
          when: choice.condition.getText(source),
        });
      }
    }
    ts.forEachChild(node, (child) => visit(child, button));
  };
  visit(source, false);
  return found;
}

describe("button labels that change", () => {
  it("keep their room with SwapLabel", () => {
    const files = readdirSync(root, { recursive: true, encoding: "utf8" })
      .map((file) => file.replace(/\\/g, "/"))
      .filter((file) => file.endsWith(".tsx") && !file.endsWith(".test.tsx"));
    expect(files.length).toBeGreaterThan(200);
    const unused = new Set(
      Object.entries(FIXED).flatMap(([file, choices]) =>
        Object.keys(choices).map((when) => `${file}: ${when}`),
      ),
    );
    const found = files.flatMap((file) =>
      offences(file, readFileSync(new URL(file, root), "utf8")).flatMap(({ line, when }) => {
        if (!FIXED[file]?.[when]) return [`${file}:${line}: ${when}`];
        unused.delete(`${file}: ${when}`);
        return [];
      }),
    );
    expect(found).toEqual([]);
    // An entry whose button is gone would let the next one through.
    expect([...unused]).toEqual([]);
  });

  it("are found in the forms they take, and only in buttons", () => {
    const found = (body: string) => offences("a.tsx", `const a = ${body};`).length;
    expect(found('<button>{busy ? t("saving") : t("save")}</button>')).toBe(1);
    expect(found('<Button><Icon />{a ? t("a") : b ? t("b") : t("c")}</Button>')).toBe(1);
    expect(found('<MenuTrigger>{on ? t("a") + "…" : t("b")}</MenuTrigger>')).toBe(1);
    expect(found('<p>{busy ? t("saving") : t("save")}</p>')).toBe(0);
    expect(found('<button aria-label={on ? t("a") : t("b")}>{t("c")}</button>')).toBe(0);
    expect(found("<button>{busy ? <Busy /> : <Icon />}</button>")).toBe(0);
    expect(found('<button><SwapLabel labels={[t("a"), t("b")]} on={on} /></button>')).toBe(0);
  });

  it("are found behind a name, another translator and a spinner", () => {
    const found = (text: string) => offences("a.tsx", text).length;
    expect(found('const l = on ? t("a") : t("b"); const a = <button>{l}</button>;')).toBe(1);
    expect(found('const l = on ? t("a") : t("b"); const a = <p>{l}</p>;')).toBe(0);
    expect(
      found(
        'const { t: tc } = useTranslation("x"); const a = <button>{on ? tc("a") : t("b")}</button>;',
      ),
    ).toBe(1);
    expect(found('const a = <button>{busy ? <BusyIcon /> : null}{t("a")}</button>;')).toBe(1);
    expect(found("const a = <button>{busy ? <BusyIcon /> : <Icon />}</button>;")).toBe(0);
  });
});
