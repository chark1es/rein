// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// The answer form's chunk never arrives (offline, or renamed by a deploy).
vi.mock("./ApprovalAnswer", () => {
  throw new TypeError("Failed to fetch dynamically imported module");
});

import type { ApprovalItem } from "@/lib/store/projection";

import { PlanBody, QuestionFields } from "./lazyAnswers";
import type { QuestionDraft } from "./questionDraft";

beforeEach(() => {
  vi.spyOn(console, "error").mockImplementation(() => {});
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

async function flush(): Promise<void> {
  for (let i = 0; i < 5; i += 1) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
}

function draft(): QuestionDraft & { written: string[] } {
  const written: string[] = [];
  const answers = [{ picked: [] as string[], text: "" }];
  return {
    written,
    questions: [
      {
        id: "q1",
        header: "Port",
        question: "Which port should the server use?",
        options: [],
        multi_select: false,
      },
    ] as unknown as QuestionDraft["questions"],
    answers,
    pick: () => {},
    write: (_index, text) => {
      written.push(text);
      answers[0] = { picked: [], text };
    },
    complete: true,
    optionId: () => answers[0]?.text || null,
    oneTap: false,
  };
}

describe("approval answers without their chunk", () => {
  it("still lets a pending question be answered", async () => {
    const onSend = vi.fn();
    const questions = draft();
    render(<QuestionFields draft={questions} disabled={false} onSend={onSend} />);
    await flush();
    expect(document.querySelector("[data-answer-fallback]")).not.toBeNull();
    expect(screen.getByText("Which port should the server use?")).toBeTruthy();
    const field = screen.getByPlaceholderText("Type your answer");
    fireEvent.change(field, { target: { value: "8080" } });
    expect(questions.written).toEqual(["8080"]);
    fireEvent.keyDown(field, { key: "Enter" });
    expect(onSend).toHaveBeenCalledWith("8080");
    expect(screen.getByRole("button", { name: /Retry/ })).toBeTruthy();
  });

  it("shows a plan as its text", async () => {
    const approval = {
      approvalKind: "plan",
      prompt: "1. Add the route\n2. Test it",
    } as unknown as ApprovalItem;
    render(<PlanBody approval={approval} />);
    await flush();
    expect(document.querySelector("[data-approval-plan]")?.textContent).toContain(
      "1. Add the route",
    );
  });
});
