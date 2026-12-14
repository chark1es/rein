import { BotIcon, ShieldCheckIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  approvalPromptText,
  useApprovalAskerLine,
  useApprovalPlaceText,
  useApprovalUnreachable,
} from "@/features/subagents/subagentStore";
import type { ThreadSummary } from "@/gen";
import type { ApprovalItem } from "@/lib/store/projection";

/**
 * Names the subagent that asks, when one does (ADR-155), and the computer it
 * runs on when that is another (ADR-157).
 */
export function AskerLine({
  asker,
  unreachable,
  sheet = false,
}: {
  asker: string;
  unreachable: string | null;
  sheet?: boolean;
}) {
  return (
    <div className={sheet ? "q-ask-who q-ph-sheet-who" : "q-ask-who"} data-approval-asker>
      <BotIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      <span className="truncate">{asker}</span>
      {unreachable ? (
        <span className="q-faint" data-approval-unreachable>
          · {unreachable}
        </span>
      ) : null}
    </div>
  );
}

/** Compact approval summary for the phone dock; opens the review sheet. */
export function PhoneApprovalSummary({
  thread,
  hostName,
  approval,
  onReview,
}: {
  thread: ThreadSummary;
  hostName: string;
  approval: ApprovalItem;
  onReview: () => void;
}) {
  const { t } = useTranslation("thread");
  const place = useApprovalPlaceText(thread, approval, thread.thread_id);
  const harness = place.harness;
  const asker = useApprovalAskerLine(thread.thread_id, approval);
  const unreachable = useApprovalUnreachable(thread.thread_id, approval);
  const host = asker === undefined ? hostName : place.host;
  return (
    <section className="q-ph-ask" aria-label={t("approval.label")}>
      <div className="q-ph-ask-h">
        <ShieldCheckIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        <span className="t">
          {t(
            approval.approvalKind === "command"
              ? "approval.wants.commandShort"
              : `approval.wants.${approval.approvalKind}`,
            { harness, host },
          )}
        </span>
      </div>
      {asker !== undefined ? <AskerLine asker={asker} unreachable={unreachable} /> : null}
      <div className="q-ph-ask-cmd">
        {approval.approvalKind === "question" && (approval.questions?.length ?? 0) > 0
          ? approval.questions?.map((question) => question.question).join("\n")
          : approvalPromptText(approval)}
      </div>
      <div className="q-ph-ask-f">
        <button type="button" className="q-btn secondary sm" onClick={onReview}>
          {t("approval.phone.details")}
        </button>
        <button type="button" className="q-btn primary sm" onClick={onReview}>
          {t("approval.phone.review")}
        </button>
      </div>
    </section>
  );
}
