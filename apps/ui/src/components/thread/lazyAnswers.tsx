import { RefreshCwIcon } from "lucide-react";
import { type ComponentProps, Suspense } from "react";
import { useTranslation } from "react-i18next";

import { approvalPromptText } from "@/features/subagents/subagentStore";
import type { ApprovalItem } from "@/lib/store/projection";

import { ChunkBoundary } from "./ChunkBoundary";
import { lazyChunk } from "./lazyChunk";
import { optionKey, type QuestionDraft } from "./questionDraft";

export { PlanFeedback } from "./PlanFeedback";

/*
 * A question's fields and a plan's body load with the first card that asks
 * one, not at startup (ADR-114): most approvals are commands and edits.
 *
 * If their code does not arrive (offline, or a deploy renamed it), the card
 * must still be answerable: a question falls back to one plain field per
 * question, and a plan to its text, each with Retry.
 */

const questionFields = lazyChunk(() =>
  import("./ApprovalAnswer").then((module) => module?.QuestionFields),
);
const planBody = lazyChunk(() => import("./ApprovalAnswer").then((module) => module?.PlanBody));

type QuestionProps = {
  draft: QuestionDraft;
  disabled: boolean;
  onSend: (optionId: string) => void;
};

export function QuestionFields(props: QuestionProps) {
  return (
    <ChunkBoundary
      reset={questionFields.reset}
      fallback={(retry) => <PlainQuestionFields {...props} retry={retry} />}
    >
      <Suspense fallback={null}>
        <questionFields.Component {...props} />
      </Suspense>
    </ChunkBoundary>
  );
}

export function PlanBody(props: ComponentProps<typeof planBody.Component>) {
  return (
    <ChunkBoundary
      reset={planBody.reset}
      fallback={(retry) => <PlainPlanBody approval={props.approval} retry={retry} />}
    >
      <Suspense fallback={null}>
        <planBody.Component {...props} />
      </Suspense>
    </ChunkBoundary>
  );
}

export function RetryRow({ retry }: { retry: () => void }) {
  const { t } = useTranslation(["thread", "common"]);
  return (
    <div className="flex items-center justify-between gap-2" data-answer-fallback>
      <span className="q-faint" style={{ fontSize: 12 }}>
        {t("approval.plainForm")}
      </span>
      <button type="button" className="q-btn ghost" style={{ height: 24 }} onClick={retry}>
        <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("common:retry")}
      </button>
    </div>
  );
}

/**
 * Each question with its suggestions and a field for the answer: enough to
 * answer without the full form. A suggestion is sent by its own id, as the
 * full form does. A lone single-choice question has no Send on the card (a
 * suggestion answers it at once), so this form brings its own for the field.
 */
export function PlainQuestionFields({
  draft,
  disabled,
  onSend,
  retry,
}: QuestionProps & { retry: () => void }) {
  const { t } = useTranslation("thread");
  const send = () => {
    const optionId = draft.optionId();
    if (optionId !== null && !disabled) onSend(optionId);
  };
  return (
    <div className="q-ask-qs">
      <RetryRow retry={retry} />
      {draft.questions.map((question, index) => {
        const answer = draft.answers[index] ?? { picked: [], text: "" };
        return (
          <div key={question.id || index} className="q-ask-q">
            <span className="q-ask-q-t">
              {question.header ? <span className="q-ask-q-h">{question.header}</span> : null}
              <span>{question.question}</span>
            </span>
            {question.options.length > 0 ? (
              <div className="q-ask-q-opts">
                {question.options.map((option) => {
                  const key = optionKey(option);
                  return (
                    <button
                      key={key}
                      type="button"
                      className="q-btn secondary q-ask-opt"
                      aria-pressed={answer.picked.includes(key)}
                      disabled={disabled}
                      onClick={() => {
                        if (draft.oneTap) {
                          const optionId = draft.optionId({ index, key });
                          if (optionId !== null) onSend(optionId);
                          return;
                        }
                        draft.pick(index, key);
                      }}
                    >
                      <span className="l">{option.label}</span>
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
                send();
              }}
            />
          </div>
        );
      })}
      {draft.oneTap ? (
        <div className="flex justify-end">
          <button
            type="button"
            className="q-btn primary"
            disabled={disabled || !draft.complete}
            onClick={send}
          >
            {t("approval.sendAnswer")}
          </button>
        </div>
      ) : null}
    </div>
  );
}

/** The plan as the text it was written in. */
function PlainPlanBody({ approval, retry }: { approval: ApprovalItem; retry: () => void }) {
  return (
    <>
      <RetryRow retry={retry} />
      <div className="q-ask-plan" data-approval-plan style={{ whiteSpace: "pre-wrap" }}>
        {approvalPromptText(approval)}
      </div>
    </>
  );
}
