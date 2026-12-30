import { useEffect, useSyncExternalStore } from "react";

import { approvalPromptText } from "@/features/subagents/subagentStore";
import type { ApprovalQuestion, ApprovalQuestionOption } from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { wordsLeftOut } from "@/lib/answerApproval";
import { type ApprovalDraft, approvalDrafts, type QuestionAnswer } from "@/lib/sideDrafts";
import { useApp } from "@/lib/store/appStore";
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

/** How Claude Code joins a multiple choice into one answer (not shown text). */
const ANSWER_SEPARATOR = ", ";

/** What the person has answered so far, and the answer the card sends. */
export type QuestionDraft = {
  questions: ApprovalQuestion[];
  answers: QuestionAnswer[];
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
  /**
   * The card shows Send: always, but for a one-tap question only once words
   * are typed, since its suggestions need no second tap.
   */
  showSend: boolean;
  /** What to change in a plan before it is approved. */
  feedback: string;
  setFeedback: (text: string) => void;
};

const NO_ANSWER: QuestionAnswer = { picked: [], text: "" };
const EMPTY: ApprovalDraft = { answers: [], feedback: "" };

function answerOf(question: ApprovalQuestion, answer: QuestionAnswer): string | string[] | null {
  const text = answer.text.trim();
  if (question.multi_select) {
    const all = text ? [...answer.picked, text] : answer.picked;
    return all.length > 0 ? all : null;
  }
  return answer.picked[0] ?? (text || null);
}

/**
 * The answer being written for `approval`, on the card of `threadId`. It is
 * kept on this device until the approval ends (`approvalDrafts`), so closing
 * the phone's sheet, opening another thread or a reload loses nothing.
 */
export function useQuestionDraft(approval: ApprovalItem, threadId: string): QuestionDraft {
  const { questions, structured } = approvalQuestions(approval);
  const host = useApp((state) => state.threads[threadId]?.host ?? "");
  const key = [host, threadId, approval.approvalId];
  const saved =
    useSyncExternalStore(
      approvalDrafts.subscribe,
      () => approvalDrafts.read(key),
      () => null,
    ) ?? EMPTY;
  const save = (next: Pick<ApprovalDraft, "answers" | "feedback">) => {
    const empty =
      next.feedback === "" &&
      next.answers.every((answer) => answer.text === "" && answer.picked.length === 0);
    // What an answer on its way carried stays noted: it may have arrived.
    approvalDrafts.write(key, empty ? null : { ...approvalDrafts.read(key), ...next });
  };
  const change = (
    index: number,
    edit: (answer: QuestionAnswer, multi: boolean) => QuestionAnswer,
  ) => {
    // Read now, not at render: two changes can come before the next one.
    const current = approvalDrafts.read(key) ?? EMPTY;
    save({
      answers: questions.map((question, i) => {
        const answer = current.answers[i] ?? NO_ANSWER;
        return i === index ? edit(answer, question.multi_select) : answer;
      }),
      feedback: current.feedback,
    });
  };
  const pick = (index: number, option: string) =>
    change(index, ({ picked, text }, multi) => ({
      picked: picked.includes(option)
        ? picked.filter((value) => value !== option)
        : multi
          ? [...picked, option]
          : [option],
      // Typed words wait under a single choice, and come back if it is unpicked.
      text,
    }));
  const write = (index: number, text: string) =>
    change(index, ({ picked }, multi) => ({ picked: multi ? picked : [], text }));
  const answers = questions.map((question, index) => {
    const answer = saved.answers[index] ?? NO_ANSWER;
    return !question.multi_select && answer.picked.length > 0 ? { ...answer, text: "" } : answer;
  });
  const resolved = (override?: { index: number; key: string }) =>
    questions.map((question, index) =>
      override?.index === index
        ? override.key
        : answerOf(question, saved.answers[index] ?? NO_ANSWER),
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
  const oneTap = !!only && !only.multi_select && only.options.length > 0;
  return {
    questions,
    answers,
    pick,
    write,
    complete,
    optionId,
    oneTap,
    showSend: !oneTap || complete,
    feedback: saved.feedback,
    setFeedback: (feedback) =>
      save({ answers: (approvalDrafts.read(key) ?? EMPTY).answers, feedback }),
  };
}

/**
 * Forgets what was typed for `threadId`'s approvals once they are answered,
 * here or on another device. One that ended with nobody answering it (its turn
 * stopped, ADR-196) hands its words to `onWords` instead, as T3 Code does, and
 * one answered here without them hands over what it left out (ADR-310).
 */
export function useTypedAnswersBack(
  host: string,
  threadId: string,
  onWords: (words: string) => void,
): void {
  const approvals = useApp((state) => state.logs[threadId]?.approvals);
  const recovering = useApp((state) => state.threads[threadId]?.restart_interrupted?.question_id);
  const sending = useApp((state) => state.pendingActions?.[threadId] === "continue");
  const latest = useLatest(onWords);
  useEffect(() => {
    if (!approvals || sending) return;
    for (const { rest, value } of approvalDrafts.list([host, threadId])) {
      const approvalId = rest[0] ?? "";
      // The dead request was withdrawn, but its replacement still uses
      // the same draft, including every selected option.
      if (approvalId === recovering) continue;
      const state = approvals[approvalId];
      if (state?.status !== "resolved") continue;
      approvalDrafts.write([host, threadId, approvalId], null);
      const words = wordsLeftOut(value, state.withdrawn === true);
      if (words) latest.current(words);
    }
  }, [approvals, host, threadId, recovering, sending]);
}
