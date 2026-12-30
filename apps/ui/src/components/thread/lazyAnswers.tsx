import { RefreshCwIcon } from "lucide-react";
import { type ComponentProps, Suspense } from "react";
import { useTranslation } from "react-i18next";

import { approvalPromptText } from "@/features/subagents/subagentStore";
import { usePress } from "@/hooks/use-press";
import { ensureNamespaces } from "@/lib/i18n";
import type { ApprovalItem } from "@/lib/store/projection";

import { AnswerField } from "./AnswerField";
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

/**
 * The Markdown in a question or a plan takes its labels ("Copy") from the open
 * thread's texts, which the phone's sheet may be the first to need. They are
 * asked for along with the code and never waited for: an answer does not
 * depend on them, and the labels are drawn again once they are in.
 */
const answers = () => {
  void ensureNamespaces(["thread"]).catch(() => undefined);
  return import("./ApprovalAnswer");
};
const questionFields = lazyChunk(() => answers().then((module) => module?.QuestionFields));
const planBody = lazyChunk(() => answers().then((module) => module?.PlanBody));

type QuestionProps = {
  draft: QuestionDraft;
  disabled: boolean;
  /** The request, for what a press is about: one tap can be the answer. */
  about: string;
  onSend: (optionId: string) => void;
};

export function QuestionFields(props: QuestionProps) {
  return (
    <ChunkBoundary
      reset={questionFields.reset}
      fallback={(retry) => <PlainQuestionFields {...props} retry={retry} />}
    >
      <Suspense fallback={<QuestionText draft={props.draft} />}>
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
      <Suspense fallback={<PlanText approval={props.approval} />}>
        <planBody.Component {...props} />
      </Suspense>
    </ChunkBoundary>
  );
}

export function RetryRow({ retry }: { retry: () => void }) {
  const { t } = useTranslation(["threadShell", "common"]);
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
 * full form does. Send is the card's own button, as with the full form.
 */
export function PlainQuestionFields({
  draft,
  disabled,
  about,
  onSend,
  retry,
}: QuestionProps & { retry: () => void }) {
  const { t } = useTranslation("threadShell");
  const press = usePress({ asks: true });
  return (
    <div className="q-ask-qs" data-approval-asks="">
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
                      {...press.button(`${about} ${index} ${key}`, {
                        onClick: () => {
                          if (draft.oneTap) {
                            const optionId = draft.optionId({ index, key });
                            if (optionId !== null) onSend(optionId);
                            return;
                          }
                          draft.pick(index, key);
                        },
                      })}
                    >
                      <span className="l">{option.label}</span>
                    </button>
                  );
                })}
              </div>
            ) : null}
            <AnswerField
              value={answer.text}
              disabled={disabled}
              placeholder={
                question.options.length > 0 ? t("approval.ownAnswer") : t("approval.typeAnswer")
              }
              label={t("approval.answerTo", { question: question.question })}
              onChange={(text) => draft.write(index, text)}
              onSend={() => {
                const optionId = draft.optionId();
                if (optionId !== null) onSend(optionId);
              }}
            />
          </div>
        );
      })}
    </div>
  );
}

/**
 * The plan as the text it was written in, in the drawn one's own box. It is there
 * from the first moment: Approve works while the code that draws it still loads,
 * and nobody approves a plan they cannot read (ADR-322).
 */
function PlanText({ approval }: { approval: ApprovalItem }) {
  return (
    <div
      className="q-ask-plan"
      data-approval-plan
      data-approval-asks=""
      style={{ whiteSpace: "pre-wrap" }}
    >
      {approvalPromptText(approval)}
    </div>
  );
}

/** What is asked, while the code that answers it still loads: Skip works by then. */
function QuestionText({ draft }: { draft: QuestionDraft }) {
  return (
    <div className="q-ask-qs" data-approval-asks="">
      {draft.questions.map((question, index) => (
        <div key={question.id || index} className="q-ask-q">
          <div className="q-ask-q-t">
            {question.header ? <span className="q-ask-q-h">{question.header}</span> : null}
            <span>{question.question}</span>
          </div>
        </div>
      ))}
    </div>
  );
}

/** The same with a way to get the drawn one, when its code did not come. */
function PlainPlanBody({ approval, retry }: { approval: ApprovalItem; retry: () => void }) {
  return (
    <>
      <RetryRow retry={retry} />
      <PlanText approval={approval} />
    </>
  );
}
