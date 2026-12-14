import { useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { approvalPromptText } from "@/features/subagents/subagentStore";
import type { ApprovalQuestion } from "@/gen";
import type { ApprovalItem } from "@/lib/store/projection";

import { Markdown } from "./Markdown";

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

type Answer = { picked: string[]; text: string };

/** How Claude Code joins a multiple choice into one answer (not shown text). */
const ANSWER_SEPARATOR = ", ";

/** What the person has answered so far, and the answer the card sends. */
export type QuestionDraft = {
  questions: ApprovalQuestion[];
  answers: Answer[];
  pick: (index: number, label: string) => void;
  write: (index: number, text: string) => void;
  /** Every question has an answer. */
  complete: boolean;
  /**
   * The `option_id` the answer rides in: JSON from each question's id to its
   * answer for structured questions, plain text otherwise. `null` while a
   * question is still open.
   */
  optionId: (override?: { index: number; label: string }) => string | null;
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
  const pick = (index: number, label: string) => {
    setAnswers((current) => {
      const next = questions.map((_, i) => current[i] ?? { picked: [], text: "" });
      const answer = next[index];
      if (!answer) return current;
      const multi = questions[index]?.multi_select ?? false;
      const picked = multi
        ? answer.picked.includes(label)
          ? answer.picked.filter((value) => value !== label)
          : [...answer.picked, label]
        : answer.picked[0] === label
          ? []
          : [label];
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
  const resolved = (override?: { index: number; label: string }) =>
    questions.map((question, index) =>
      override?.index === index ? override.label : answerOf(question, at(index)),
    );
  const complete = resolved().every((answer) => answer !== null);
  const optionId = (override?: { index: number; label: string }) => {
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

/**
 * Each question with its suggestions and a field for the person's own words.
 * `onSend` fires for a lone single-choice question as soon as a suggestion is
 * picked, and for Enter in a field once every question has an answer.
 */
export function QuestionFields({
  draft,
  disabled,
  onSend,
}: {
  draft: QuestionDraft;
  disabled: boolean;
  onSend: (optionId: string) => void;
}) {
  const { t } = useTranslation("thread");
  const baseId = useId();
  return (
    <div className="q-ask-qs">
      {draft.questions.map((question, index) => {
        const answer = draft.answers[index] ?? { picked: [], text: "" };
        const labelId = `${baseId}-q${index}`;
        return (
          <fieldset key={question.id || index} className="q-ask-q" aria-labelledby={labelId}>
            <div id={labelId} className="q-ask-q-t">
              {question.header ? <span className="q-ask-q-h">{question.header}</span> : null}
              <span>{question.question}</span>
            </div>
            {question.options.length > 0 ? (
              <div className="q-ask-q-opts">
                {question.options.map((option) => {
                  const picked = answer.picked.includes(option.label);
                  return (
                    <button
                      key={option.label}
                      type="button"
                      className="q-btn secondary q-ask-opt"
                      aria-pressed={picked}
                      disabled={disabled}
                      title={option.description ?? undefined}
                      onClick={() => {
                        if (draft.oneTap) {
                          const optionId = draft.optionId({ index, label: option.label });
                          if (optionId !== null) onSend(optionId);
                          return;
                        }
                        draft.pick(index, option.label);
                      }}
                    >
                      <span className="l">{option.label}</span>
                      {option.description ? <span className="d">{option.description}</span> : null}
                    </button>
                  );
                })}
              </div>
            ) : null}
            <input
              className="q-input q-ask-q-in"
              value={answer.text}
              disabled={disabled}
              placeholder={
                question.options.length > 0 ? t("approval.ownAnswer") : t("approval.typeAnswer")
              }
              aria-label={t("approval.answerTo", { question: question.question })}
              onChange={(event) => draft.write(index, event.target.value)}
              onKeyDown={(event) => {
                if (event.key !== "Enter" || event.nativeEvent.isComposing) return;
                event.preventDefault();
                const optionId = draft.optionId();
                if (optionId !== null && !disabled) onSend(optionId);
              }}
            />
          </fieldset>
        );
      })}
    </div>
  );
}

/** The plan Claude finished, as the Markdown it wrote (ADR-156). */
export function PlanBody({ approval }: { approval: ApprovalItem }) {
  return (
    <div className="q-ask-plan" data-approval-plan>
      <Markdown text={approvalPromptText(approval)} />
    </div>
  );
}

/** What the person wants changed before the plan is approved; optional. */
export function PlanFeedback({
  value,
  onChange,
  disabled,
  onKeepPlanning,
}: {
  value: string;
  onChange: (value: string) => void;
  disabled: boolean;
  onKeepPlanning: () => void;
}) {
  const { t } = useTranslation("thread");
  return (
    <input
      className="q-input q-ask-q-in"
      value={value}
      disabled={disabled}
      placeholder={t("approval.planFeedback")}
      aria-label={t("approval.planFeedback")}
      onChange={(event) => onChange(event.target.value)}
      onKeyDown={(event) => {
        if (event.key !== "Enter" || event.nativeEvent.isComposing) return;
        event.preventDefault();
        if (!disabled && value.trim()) onKeepPlanning();
      }}
    />
  );
}
