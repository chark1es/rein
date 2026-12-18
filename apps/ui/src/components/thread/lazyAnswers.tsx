import { RefreshCwIcon } from "lucide-react";
import { type ComponentProps, Suspense } from "react";
import { useTranslation } from "react-i18next";

import { approvalPromptText } from "@/features/subagents/subagentStore";
import type { ApprovalItem } from "@/lib/store/projection";

import { ChunkBoundary } from "./ChunkBoundary";
import { lazyChunk } from "./lazyChunk";
import type { QuestionDraft } from "./questionDraft";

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

function RetryRow({ retry }: { retry: () => void }) {
  const { t } = useTranslation(["thread", "common"]);
  return (
    <div className="q-ask-sub" data-answer-fallback>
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

/** Each question and a field for the answer: enough to answer without the full form. */
function PlainQuestionFields({
  draft,
  disabled,
  onSend,
  retry,
}: QuestionProps & { retry: () => void }) {
  const { t } = useTranslation("thread");
  return (
    <div className="q-ask-qs">
      <RetryRow retry={retry} />
      {draft.questions.map((question, index) => (
        <label key={question.id || index} className="q-ask-q">
          <span className="q-ask-q-t">
            {question.header ? <span className="q-ask-q-h">{question.header}</span> : null}
            <span>{question.question}</span>
          </span>
          <input
            className="q-input q-ask-q-in"
            value={draft.answers[index]?.text ?? ""}
            disabled={disabled}
            placeholder={t("approval.typeAnswer")}
            onChange={(event) => draft.write(index, event.target.value)}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.nativeEvent.isComposing) return;
              event.preventDefault();
              const optionId = draft.optionId();
              if (optionId !== null && !disabled) onSend(optionId);
            }}
          />
        </label>
      ))}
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
