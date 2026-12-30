// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import "@/lib/i18n";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => ({
  continued: [] as Array<[string, string]>,
  supported: true,
  pending: undefined as string | undefined,
  answered: [] as unknown[][],
  answer: "accepted" as "accepted" | "refused" | "unclear",
  logs: {} as Record<string, unknown>,
}));

vi.mock("@/lib/store/appStore", () => ({
  continueThread: async (threadId: string, turnId: string) => {
    mock.continued.push([threadId, turnId]);
    return true;
  },
  answerInterruptedQuestion: async (...args: unknown[]) => {
    mock.answered.push(args);
    return mock.answer;
  },
  restartContinueSupported: () => mock.supported,
  threadTarget: () => ({ client: { restartQuestions: true } }),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({
      logs: mock.logs,
      threads: { th_cut: { host: "atlas" } },
      connection: { status: "online" },
      pendingActions: { th_cut: mock.pending },
    }),
}));

import { approvalDrafts } from "@/lib/sideDrafts";
import { RestartContinueBar } from "./RestartContinueBar";

await ensureNamespaces(["thread", "threadShell"]);

function thread(patch: Record<string, unknown> = {}): ThreadSummary {
  return {
    thread_id: "th_cut",
    restart_interrupted: {
      turn_id: "turn_cut",
      at: "2026-12-08T10:00:00Z",
      native_resume: true,
    },
    continue_after_restart: true,
    active_turn_id: undefined,
    ...patch,
    // Only the fields the strip reads; the rest of a summary is irrelevant.
  } as unknown as ThreadSummary;
}

beforeEach(() => {
  mock.continued = [];
  mock.supported = true;
  mock.pending = undefined;
  mock.answered = [];
  mock.answer = "accepted";
  mock.logs = {};
  approvalDrafts.write(["atlas", "th_cut", "q1"], null);
});

afterEach(cleanup);

describe("RestartContinueBar", () => {
  it("says what happened and continues the turn it names", () => {
    render(<RestartContinueBar summary={thread()} />);
    expect(screen.getByText("rein restarted while this turn was running.")).toBeTruthy();
    expect(screen.queryByText(/can’t resume its conversation/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(mock.continued).toEqual([["th_cut", "turn_cut"]]);
  });

  it("says what Continue does for an agent that cannot resume", () => {
    render(
      <RestartContinueBar
        summary={thread({
          restart_interrupted: {
            turn_id: "turn_cut",
            at: "2026-12-08T10:00:00Z",
            native_resume: false,
          },
        })}
      />,
    );
    expect(
      screen.getByText(
        "This agent can’t resume its conversation, so Continue sends it the thread so far.",
      ),
    ).toBeTruthy();
  });

  it("stays out of the way when nothing waits or a turn already runs", () => {
    const { container, rerender } = render(
      <RestartContinueBar summary={thread({ restart_interrupted: undefined })} />,
    );
    expect(container.textContent).toBe("");
    rerender(<RestartContinueBar summary={thread({ active_turn_id: "turn_next" })} />);
    expect(container.textContent).toBe("");
    mock.supported = false;
    rerender(<RestartContinueBar summary={thread()} />);
    expect(container.textContent).toBe("");
  });

  it("waits for the question card before offering Continue", () => {
    render(
      <RestartContinueBar
        summary={thread({
          restart_interrupted: {
            turn_id: "turn_cut",
            at: "2026-12-08T10:00:00Z",
            native_resume: true,
            question_id: "q1",
          },
        })}
      />,
    );
    expect(screen.queryByRole("button", { name: "Continue" })).toBeNull();
  });

  it("disables Continue while it is being sent", () => {
    mock.pending = "continue";
    render(<RestartContinueBar summary={thread()} />);
    const button = screen.getByRole("button", { name: "Continuing…" }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
  });

  describe("a question from before the restart (ADR-325)", () => {
    const key = ["atlas", "th_cut", "q1"];
    const cut = thread({
      host: "atlas",
      restart_interrupted: {
        turn_id: "turn_cut",
        at: "2026-12-08T10:00:00Z",
        native_resume: true,
        question_id: "q1",
      },
    });
    const show = () => {
      const question = (id: string, multi_select: boolean) => ({
        id,
        header: null,
        question: `Which ${id}?`,
        options: [
          { id: `${id}.o1`, label: "One", description: null },
          { id: `${id}.o2`, label: "Two", description: null },
        ],
        multi_select,
      });
      const approval = {
        kind: "approval",
        approvalKind: "question",
        approvalId: "q1",
        prompt: "",
        options: [],
        questions: [question("a", true), question("b", false)],
      };
      mock.logs = { th_cut: { turns: [{ id: "turn_cut", items: [approval] }], approvals: {} } };
      approvalDrafts.write(key, {
        answers: [
          { picked: ["a.o1", "a.o2"], text: "and a note" },
          { picked: [], text: "typed" },
        ],
        feedback: "",
      });
      render(<RestartContinueBar summary={cut} />);
    };
    const send = () => screen.getByRole("button", { name: "Send answer" }) as HTMLButtonElement;
    const press = () => act(async () => void fireEvent.click(send()));

    it("is answered with the picks and notes, once", async () => {
      show();
      await press();
      expect(mock.answered).toEqual([
        [
          "th_cut",
          "turn_cut",
          "q1",
          [
            [["a.o1", "a.o2"], "and a note"],
            [[], "typed"],
          ],
        ],
      ]);
      // Taken: until the thread says so, there is nothing to press again.
      expect(send().disabled).toBe(true);
      await press();
      expect(mock.answered).toHaveLength(1);
      // What went does not come back to the composer.
      expect(approvalDrafts.read(key)?.carried?.answers).toEqual(["and a note", "typed"]);
    });

    it("stays with its words when it is refused, and when no answer comes", async () => {
      show();
      mock.answer = "refused";
      await press();
      expect(send().disabled).toBe(false);
      const kept = approvalDrafts.read(key);
      expect(kept?.answers[1]?.text).toBe("typed");
      expect(kept?.carried).toBeUndefined();
      // It may have arrived: the words are noted as sent, and still here.
      mock.answer = "unclear";
      await press();
      expect(send().disabled).toBe(false);
      expect(approvalDrafts.read(key)).toMatchObject({ left: true, answers: kept?.answers });
    });

    it("counts only the try that may have arrived as sent, not one refused after it", async () => {
      show();
      mock.answer = "unclear";
      await press();
      const first = approvalDrafts.read(key);
      if (!first) throw new Error("the words are gone");
      const [picks] = first.answers;
      if (!picks) throw new Error("the picks are gone");
      act(() =>
        approvalDrafts.write(key, {
          ...first,
          answers: [picks, { picked: [], text: "something else" }],
        }),
      );
      // The first one was taken: this one is refused, and nobody has its words.
      mock.answer = "refused";
      await press();
      const now = approvalDrafts.read(key);
      expect(now?.answers[1]?.text).toBe("something else");
      expect(now?.carried?.answers).toEqual(["and a note", "typed"]);
    });
  });
});
