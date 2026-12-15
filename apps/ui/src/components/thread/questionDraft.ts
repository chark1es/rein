import { useState } from "react";

import { approvalPromptText } from "@/features/subagents/subagentStore";
import type { ApprovalQuestion, ApprovalQuestionOption } from "@/gen";
import type { ApprovalItem } from "@/lib/store/projection";

/**
 * The questions an approval asks (ADR-156). Claude's `AskUserQuestion`
 * names them; any other question hand (Codex's request for input) is one
 * question made from its prompt and buttons, answered with plain text.
 */
export function approvalQuestions(approval: ApprovalItem): {
  questions: ApprovalQuestion[];
  structured: boolean;
} {
  const questions = approval.questions ?? [];
  if (questions.length > 0) return { questions, structured: true };
  return {
    questions: [
      {
        id: "",
        header: null,
        question: approvalPromptText(approval),
        options: approval.options.map((option) => ({ label: option.label, description: null })),
        multi_select: false,
      },
    ],
    structured: false,
  };
}

/**
 * What a picked suggestion is sent as: its opaque id (`q1.o1`) when the
 * adapter gave one, so a label masked on the card still answers with the
 * agent's own text (the adapter maps it back); its label otherwise.
 */
export function optionKey(option: ApprovalQuestionOption): string {
  return option.id ?? option.label;
}

/** The suggestions picked (by {@link optionKey}) and the words typed. */
type Answer = { picked: string[]; text: string };

/** How Claude Code joins a multiple choice into one answer (not shown text). */
const ANSWER_SEPARATOR = ", ";

/** What the person has answered so far, and the answer the card sends. */
export type QuestionDraft = {
  questions: ApprovalQuestion[];
  answers: Answer[];
  /** Picks or unpicks the suggestion with this {@link optionKey}. */
  pick: (index: number, key: string) => void;
  write: (index: number, text: string) => void;
  /** Every question has an answer. */
  complete: boolean;
  /**
   * The `option_id` the answer rides in: JSON from each question's id to its
   * answer for structured questions, plain text otherwise. `null` while a
   * question is still open.
   */
  optionId: (override?: { index: number; key: string }) => string | null;
  /** A lone single-choice question: a button answers it at once. */
  oneTap: boolean;
};

function answerOf(question: ApprovalQuestion, answer: Answer): string | string[] | null {
  const text = answer.text.trim();
  if (question.multi_select) {
    const all = text ? [...answer.picked, text] : answer.picked;
    return all.length > 0 ? all : null;
  }
  if (text) return text;
  return answer.picked[0] ?? null;
}

export function useQuestionDraft(approval: ApprovalItem): QuestionDraft {
  const { questions, structured } = approvalQuestions(approval);
  const [answers, setAnswers] = useState<Answer[]>(() =>
    questions.map(() => ({ picked: [], text: "" })),
  );
  const at = (index: number): Answer => answers[index] ?? { picked: [], text: "" };
  const pick = (index: number, key: string) => {
    setAnswers((current) => {
      const next = questions.map((_, i) => current[i] ?? { picked: [], text: "" });
      const answer = next[index];
      if (!answer) return current;
      const multi = questions[index]?.multi_select ?? false;
      const picked = multi
        ? answer.picked.includes(key)
          ? answer.picked.filter((value) => value !== key)
          : [...answer.picked, key]
        : answer.picked[0] === key
          ? []
          : [key];
      // Picking a suggestion replaces typed words for a single choice.
      next[index] = { picked, text: multi ? answer.text : "" };
      return next;
    });
  };
  const write = (index: number, text: string) => {
    setAnswers((current) => {
      const next = questions.map((_, i) => current[i] ?? { picked: [], text: "" });
      const answer = next[index];
      if (!answer) return current;
      const multi = questions[index]?.multi_select ?? false;
      next[index] = { picked: multi ? answer.picked : [], text };
      return next;
    });
  };
  const resolved = (override?: { index: number; key: string }) =>
    questions.map((question, index) =>
      override?.index === index ? override.key : answerOf(question, at(index)),
    );
  const complete = resolved().every((answer) => answer !== null);
  const optionId = (override?: { index: number; key: string }) => {
    const all = resolved(override);
    if (all.some((answer) => answer === null)) return null;
    if (!structured) {
      const only = all[0];
      return Array.isArray(only) ? only.join(ANSWER_SEPARATOR) : (only ?? null);
    }
    return JSON.stringify(
      Object.fromEntries(questions.map((question, index) => [question.id, all[index]])),
    );
  };
  const only = questions.length === 1 ? questions[0] : undefined;
  return {
    questions,
    answers,
    pick,
    write,
    complete,
    optionId,
    oneTap: !!only && !only.multi_select && only.options.length > 0,
  };
}
