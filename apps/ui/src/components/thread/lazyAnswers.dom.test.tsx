// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { ComponentProps } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// The answer form's chunk never arrives (offline, or renamed by a deploy).
vi.mock("./ApprovalAnswer", () => {
  throw new TypeError("Failed to fetch dynamically imported module");
});

import { usePress } from "@/hooks/use-press";
import { ensureNamespaces } from "@/lib/i18n";
import type { ApprovalItem } from "@/lib/store/projection";
import { PlanBody, QuestionFields } from "./lazyAnswers";
import type { QuestionDraft } from "./questionDraft";

await ensureNamespaces(["thread"]);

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
    feedback: "",
    setFeedback: () => {},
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
    showSend: true,
  };
}

/** The fields as a card has them. */
function Fields(props: Omit<ComponentProps<typeof QuestionFields>, "press" | "about">) {
  return <QuestionFields {...props} press={usePress()} about="q" />;
}

describe("approval answers without their chunk", () => {
  it("still lets a pending question be answered", async () => {
    const onSend = vi.fn();
    const questions = draft();
    render(<Fields draft={questions} disabled={false} onSend={onSend} />);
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

  it("offers a one-tap question's choices by their ids, and sends typed words", async () => {
    const onSend = vi.fn();
    const answers = [{ picked: [] as string[], text: "" }];
    const oneTap: QuestionDraft = {
      feedback: "",
      setFeedback: () => {},
      questions: [
        {
          id: "q1",
          header: "",
          question: "Deploy now?",
          options: [
            { id: "q1.o1", label: "Yes", description: null },
            { id: "q1.o2", label: "Not yet", description: null },
          ],
          multi_select: false,
        },
      ] as unknown as QuestionDraft["questions"],
      answers,
      pick: () => {},
      write: (_index, text) => {
        answers[0] = { picked: [], text };
      },
      get complete() {
        return (answers[0]?.text ?? "") !== "";
      },
      optionId: (override) => override?.key ?? (answers[0]?.text || null),
      oneTap: true,
      get showSend() {
        return this.complete;
      },
    };
    const { rerender } = render(<Fields draft={oneTap} disabled={false} onSend={onSend} />);
    await flush();
    // The choices are on screen and answer with the agent's own ids.
    fireEvent.click(screen.getByRole("button", { name: "Not yet" }));
    expect(onSend).toHaveBeenLastCalledWith("q1.o2");
    // Send is the card's, so this form shows none of its own beside it.
    fireEvent.change(screen.getByPlaceholderText("Or answer in your own words"), {
      target: { value: "after lunch" },
    });
    rerender(<Fields draft={oneTap} disabled={false} onSend={onSend} />);
    expect(screen.queryByRole("button", { name: "Send answer" })).toBeNull();
    const field = screen.getByPlaceholderText("Or answer in your own words");
    fireEvent.keyDown(field, { key: "Enter", keyCode: 229 });
    expect(onSend).toHaveBeenCalledTimes(1);
    fireEvent.keyDown(field, { key: "Enter" });
    expect(onSend).toHaveBeenLastCalledWith("after lunch");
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
