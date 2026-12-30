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
 * Files that still do, each with its own screen and its own round of work.
 * Take a file off once its buttons use `SwapLabel`; never add one for a new
 * button.
 */
const ALLOWED = new Set([
  // The shell's error screen and the connection's details, one button each.
  "components/shell/ConnectionDetails.tsx",
  "components/shell/ErrorBoundaries.tsx",
  // The thread's stream, cards and composer.
  "components/thread/ApprovalCard.tsx",
  "components/thread/Markdown.tsx",
  "components/thread/PlainApprovalAnswer.tsx",
  "components/thread/QueuedTurn.tsx",
  "components/thread/RenameThreadDialog.tsx",
  "components/thread/RewindDialog.tsx",
  "components/thread/ThreadStream.tsx",
  "components/thread/ToolCard.tsx",
  "components/thread/TurnBlock.tsx",
  "features/guest/GuestShareDialog.tsx",
  "features/instructions/ThreadInstructions.tsx",
  "features/instructions/TryPrompt.tsx",
  "features/mcpApps/McpAppFrame.tsx",
  "features/memory/ThreadMemory.tsx",
  "features/newThread/NewThreadView.tsx",
  "features/threads/RestartContinueBar.tsx",
  // The right panel, the browser and the IDE.
  "features/browser/ServerBrowserPane.tsx",
  "features/ide/DiffView.tsx",
  "features/ide/IdePane.tsx",
  "features/servers/ServersList.tsx",
  // Pull requests and issues.
  "features/forge/ForgeSettings.tsx",
  "features/forge/PrActions.tsx",
  "features/forge/PullRequestsPage.tsx",
  "features/forge/discussion/ChoicePicker.tsx",
  "features/forge/discussion/ReviewForm.tsx",
  "features/forge/discussion/SubjectText.tsx",
  "features/forge/list/PrListTools.tsx",
  "features/forge/review/GuidePanel.tsx",
  "features/forge/stack/StackDialog.tsx",
  "features/issues/IssuesPage.tsx",
  "features/issues/JiraIssueDetail.tsx",
  "features/issues/JiraSettings.tsx",
  "features/issues/LinearSettings.tsx",
  "features/issues/NewIssueDialog.tsx",
  "features/issues/SavedFilters.tsx",
  // Memory, usage, projects, workflows and first run.
  "features/hostLoad/LoadNotice.tsx",
  "features/memory/MemoryDetail.tsx",
  "features/memory/MemoryEditor.tsx",
  "features/memory/MemoryTransfer.tsx",
  "features/memory/ProjectIdentity.tsx",
  "features/projects/AddProjectDialog.tsx",
  "features/projects/ImportPanel.tsx",
  "features/schedules/SchedulesSettings.tsx",
  "features/usage/MergeModels.tsx",
  "features/usage/UsagePage.tsx",
  "features/usage/UsagePrices.tsx",
  "features/usage/recap/RecapFigure.tsx",
  "features/usage/recap/RecapShare.tsx",
  "features/usage/recap/YearReviewDialog.tsx",
  "features/welcome/WelcomePage.tsx",
  "features/workflows/WorkflowsPage.tsx",
]);

/** `button`, `Button`, `MenuTrigger`, `DialogClose` and the like. */
const BUTTON = /^(?:button|\w*Button|\w*Close|\w*Trigger)$/;

function bare(node: ts.Expression): ts.Expression {
  return ts.isParenthesizedExpression(node) ? bare(node.expression) : node;
}

/** Whether a translated string is made anywhere in `node`. */
function translates(node: ts.Node): boolean {
  if (ts.isCallExpression(node)) {
    const callee = node.expression;
    if (ts.isIdentifier(callee) && callee.text === "t") return true;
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

/** The lines of `text` where a button swaps its words by itself. */
function offences(name: string, text: string): number[] {
  const source = ts.createSourceFile(name, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const lines: number[] = [];
  const visit = (node: ts.Node, inButton: boolean): void => {
    const button =
      inButton ||
      (ts.isJsxElement(node) && BUTTON.test(node.openingElement.tagName.getText(source)));
    if (
      button &&
      ts.isJsxExpression(node) &&
      node.expression &&
      (ts.isJsxElement(node.parent) || ts.isJsxFragment(node.parent)) &&
      swapsWords(node.expression)
    ) {
      lines.push(source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1);
    }
    ts.forEachChild(node, (child) => visit(child, button));
  };
  visit(source, false);
  return lines;
}

describe("button labels that change", () => {
  it("keep their room with SwapLabel", () => {
    const files = readdirSync(root, { recursive: true, encoding: "utf8" })
      .map((file) => file.replace(/\\/g, "/"))
      .filter((file) => file.endsWith(".tsx") && !file.endsWith(".test.tsx"));
    expect(files.length).toBeGreaterThan(200);
    const found = files
      .filter((file) => !ALLOWED.has(file))
      .flatMap((file) =>
        offences(file, readFileSync(new URL(file, root), "utf8")).map((line) => `${file}:${line}`),
      );
    expect(found).toEqual([]);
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
});
