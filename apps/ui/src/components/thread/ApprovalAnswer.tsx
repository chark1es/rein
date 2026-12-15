import { useId } from "react";
import { useTranslation } from "react-i18next";

import { approvalPromptText } from "@/features/subagents/subagentStore";
import type { ApprovalItem } from "@/lib/store/projection";

import { Markdown } from "./Markdown";
import { optionKey, type QuestionDraft } from "./questionDraft";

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
                  const key = optionKey(option);
                  const picked = answer.picked.includes(key);
                  return (
                    <button
                      key={key}
                      type="button"
                      className="q-btn secondary q-ask-opt"
                      aria-pressed={picked}
                      disabled={disabled}
                      title={option.description ?? undefined}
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
