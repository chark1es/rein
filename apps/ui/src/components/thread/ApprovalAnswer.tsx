import "@/styles/viewParts.css";

import { useId } from "react";
import { useTranslation } from "react-i18next";

import { approvalPromptText } from "@/features/subagents/subagentStore";
import { usePress } from "@/hooks/use-press";
import type { ApprovalItem } from "@/lib/store/projection";

import { AnswerField } from "./AnswerField";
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
  about,
  onSend,
}: {
  draft: QuestionDraft;
  disabled: boolean;
  /** The request, for what a press is about: one tap can be the answer. */
  about: string;
  onSend: (optionId: string) => void;
}) {
  const { t } = useTranslation("threadShell");
  const press = usePress({ asks: true });
  const baseId = useId();
  return (
    <div className="q-ask-qs" data-approval-asks="">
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
                      {option.description ? <span className="d">{option.description}</span> : null}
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
          </fieldset>
        );
      })}
    </div>
  );
}

/** The plan Claude finished, as the Markdown it wrote (ADR-156). */
export function PlanBody({ approval }: { approval: ApprovalItem }) {
  return (
    <div className="q-ask-plan" data-approval-plan data-approval-asks="">
      <Markdown text={approvalPromptText(approval)} />
    </div>
  );
}

// The plan's feedback field is small and has no fallback of its own to need:
// it ships with the card (`PlanFeedback.tsx`), and is re-exported here so this
// module still offers every answer part.
export { PlanFeedback } from "./PlanFeedback";
