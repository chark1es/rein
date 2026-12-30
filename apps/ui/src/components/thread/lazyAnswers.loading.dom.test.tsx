// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

// The code that draws a plan or a question is on its way, and stays there.
vi.mock("./ApprovalAnswer", () => new Promise(() => undefined));

import { ensureNamespaces } from "@/lib/i18n";
import type { ApprovalItem } from "@/lib/store/projection";
import { PlanBody, QuestionFields } from "./lazyAnswers";
import type { QuestionDraft } from "./questionDraft";

await ensureNamespaces(["thread"]);

afterEach(cleanup);

it("shows the plan as it was written while the code that draws it still loads", () => {
  const plan = { prompt: "1. Delete the old table", options: [] } as unknown as ApprovalItem;
  render(<PlanBody approval={plan} />);
  const text = screen.getByText("1. Delete the old table");
  // In the drawn one's own box, and counted as what is asked.
  expect(text.classList.contains("q-ask-plan")).toBe(true);
  expect(text.hasAttribute("data-approval-asks")).toBe(true);
});

it("shows what is asked while the code that answers it still loads", () => {
  const draft = {
    questions: [{ id: "q", header: null, question: "Drop it?", options: [], multi_select: false }],
  } as unknown as QuestionDraft;
  render(<QuestionFields draft={draft} disabled={false} about="q" onSend={() => undefined} />);
  expect(screen.getByText("Drop it?")).toBeTruthy();
});
