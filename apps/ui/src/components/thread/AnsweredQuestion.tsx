import { ChevronRightIcon, MessageCircleQuestionIcon } from "lucide-react";
import { useId } from "react";
import { useTranslation } from "react-i18next";

import { approvalPromptText } from "@/features/subagents/subagentStore";
import type { ApprovalItem } from "@/lib/store/projection";

import { useOpenRow } from "./ToolCard";

/**
 * A question that was answered, where it was asked (ADR-315): the answer and
 * the question on one line, which opens to all of them. It only reads: the
 * card that took the answer is gone.
 */
export function AnsweredQuestion({
  item,
  answers,
  scope,
}: {
  item: ApprovalItem;
  answers: readonly (readonly string[])[];
  /** The thread and turn it was asked in, so its open state is its own. */
  scope: string;
}) {
  const { t } = useTranslation("threadShell");
  const [open, toggle] = useOpenRow(`${scope}|question|${item.approvalId}`);
  const detailId = useId();
  const structured = item.questions ?? [];
  const asked =
    structured.length > 0 ? structured.map(({ question }) => question) : [approvalPromptText(item)];
  const given = answers.flat().join(" · ");
  const fallback =
    item.publicAnswer === false ? t("approval.hiddenAnswer") : t("approval.noAnswer");
  return (
    <div className="q-tools">
      <button
        type="button"
        className="q-tool q-answered"
        aria-expanded={open}
        aria-controls={open ? detailId : undefined}
        onClick={toggle}
      >
        <span className="st">
          <MessageCircleQuestionIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </span>
        <span className="lbl">
          <span className="sr-only">{t("approval.answered")}</span>
          <bdi className="verb">{given || fallback}</bdi>
          <bdi className="tgt">{asked.join(" · ")}</bdi>
        </span>
        <ChevronRightIcon className="q-icon s14 chev" strokeWidth={1.5} aria-hidden />
      </button>
      {open ? (
        <dl id={detailId} className="q-answered-all">
          {asked.map((question, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: the questions of one card never change
            <div key={index}>
              <dt dir="auto">{question}</dt>
              {(answers[index]?.length ?? 0) > 0 ? (
                answers[index]?.map((answer) => (
                  <dd key={answer} dir="auto">
                    {answer}
                  </dd>
                ))
              ) : (
                <dd className="q-faint">{fallback}</dd>
              )}
            </div>
          ))}
        </dl>
      ) : null}
    </div>
  );
}
