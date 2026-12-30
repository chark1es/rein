import { useTranslation } from "react-i18next";

import {
  approvalPromptText,
  useApprovalAskerLine,
  useApprovalPlaceText,
  useApprovalUnreachable,
} from "@/features/subagents/subagentStore";
import type { ThreadSummary } from "@/gen";
import { usePress } from "@/hooks/use-press";
import { answerApproval } from "@/lib/answerApproval";
import { useApp } from "@/lib/store/appStore";
import type { ApprovalItem } from "@/lib/store/projection";

import { PlainQuestionFields, RetryRow } from "./lazyAnswers";
import { useQuestionDraft } from "./questionDraft";

/**
 * The phone approval sheet's stand-in when its code did not load or it
 * failed to draw. It ships with the thread view, not the sheet's chunk, so a
 * pending approval can always be answered: the request as text, a plain form
 * for a question, and the same decisions the sheet offers, plus Retry.
 */
export function PlainApprovalAnswer({
  thread,
  approval,
  retry,
  onDone,
}: {
  thread: ThreadSummary;
  approval: ApprovalItem;
  retry: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation("threadShell");
  const place = useApprovalPlaceText(thread, approval, thread.thread_id);
  const asker = useApprovalAskerLine(thread.thread_id, approval);
  const unreachable = useApprovalUnreachable(thread.thread_id, approval);
  const draft = useQuestionDraft(approval, thread.thread_id);
  // A copy saved on this device: no answer is taken until the thread is read.
  const saved = useApp((state) => state.logs[thread.thread_id]?.cached === true);
  const sending = useApp(
    (state) => state.logs[thread.thread_id]?.approvals?.[approval.approvalId]?.status === "sending",
  );
  const press = usePress();
  const about = (what: string) =>
    JSON.stringify([
      [approval.approvalId, what, approvalPromptText(approval)],
      [saved, sending],
      draft.answers,
    ]);
  const answer = (decision: "approve" | "deny", optionId?: string) => {
    void answerApproval(thread.thread_id, approval.approvalId, decision, optionId);
    onDone();
  };
  const isQuestion = approval.approvalKind === "question";
  const isPlan = approval.approvalKind === "plan";
  return (
    <div className="flex flex-col gap-3 wrap-anywhere" data-plain-approval>
      <div>
        {asker ? <div data-approval-asker>{asker}</div> : null}
        <div>
          {place.harness} · {place.host}
        </div>
        {place.workspace ? (
          <div className="q-mono">
            {t("approval.phone.folder")} · {place.workspace}
          </div>
        ) : null}
        {unreachable ? <div>{unreachable}</div> : null}
      </div>
      {isQuestion ? (
        <PlainQuestionFields
          draft={draft}
          disabled={saved}
          about={about("answer")}
          onSend={(optionId) => answer("approve", optionId)}
          retry={retry}
        />
      ) : (
        <>
          <RetryRow retry={retry} />
          <div
            className={isPlan ? "q-ask-plan" : "q-cmd q-ph-sheet-cmd"}
            style={{ whiteSpace: "pre-wrap" }}
          >
            {approvalPromptText(approval)}
          </div>
        </>
      )}
      {saved ? <div role="status">{t("approval.savedCopy")}</div> : null}
      <div className="flex flex-wrap justify-end gap-2">
        <button
          type="button"
          className="q-btn secondary"
          disabled={saved}
          {...press.button(about("deny"), { onClick: () => answer("deny") })}
        >
          {isQuestion
            ? t("approval.skip")
            : isPlan
              ? t("approval.keepPlanning")
              : t("approval.deny")}
        </button>
        {isQuestion && !draft.showSend ? null : (
          <button
            type="button"
            className="q-btn primary"
            disabled={saved || (isQuestion && !draft.complete)}
            {...press.button(about("approve"), {
              onClick: () => {
                if (!isQuestion) return answer("approve");
                const optionId = draft.optionId();
                if (optionId !== null) answer("approve", optionId);
              },
            })}
          >
            {isQuestion
              ? t("approval.sendAnswer")
              : isPlan
                ? t("approval.approvePlan")
                : t("approval.approve")}
          </button>
        )}
      </div>
    </div>
  );
}
