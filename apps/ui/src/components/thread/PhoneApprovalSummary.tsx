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

/** Whether a hand is prose (a plan or a question) rather than a command or a path. */
function plainHand(approval: ApprovalItem): boolean {
  return approval.approvalKind === "plan" || approval.approvalKind === "question";
}

/**
 * A plan's Markdown as one line of plain text: headings, list markers,
 * emphasis and code ticks dropped, each line or step after a " · ".
 */
export function planPreview(markdown: string): string {
  return markdown
    .split("\n")
    .map((line) =>
      line
        .replace(/^\s*#{1,6}\s+/, "")
        .replace(/^\s*>\s?/, "")
        .replace(/^\s*(?:[-*+]|\d+[.)])\s+(?:\[[ xX]\]\s+)?/, "")
        .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
        .replace(/(\*\*|\*|`)(\S(?:.*?\S)?)\1/g, "$2")
        .replace(/`/g, "")
        .trim(),
    )
    .filter((line) => line.length > 0 && !/^(?:-{3,}|\*{3,}|_{3,}|```.*)$/.test(line))
    .join(" · ");
}

/** The one line the phone's approval summary previews. */
export function approvalPreview(approval: ApprovalItem): string {
  if (approval.approvalKind === "question" && (approval.questions?.length ?? 0) > 0) {
    return (approval.questions ?? []).map((question) => question.question).join(" · ");
  }
  const text = approvalPromptText(approval);
  return approval.approvalKind === "plan" ? planPreview(text) : text;
}

/** Compact approval summary for the phone dock; opens the review sheet. */
export function PhoneApprovalSummary({
  thread,
  hostName,
  approval,
  unclear = false,
  onReview,
}: {
  thread: ThreadSummary;
  hostName: string;
  approval: ApprovalItem;
  /** An answer went out but its reply was lost (ADR-210). */
  unclear?: boolean;
  onReview: () => void;
}) {
  const { t } = useTranslation("threadShell");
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
      {/* A command keeps the code font; a plan or a question reads as text. */}
      <div className={plainHand(approval) ? "q-ph-ask-cmd q-ph-ask-text" : "q-ph-ask-cmd"}>
        {approvalPreview(approval)}
      </div>
      {unclear ? (
        <div className="q-faint" style={{ fontSize: 12 }} data-approval-unclear>
          {t("approval.mayNotHaveSent")}
        </div>
      ) : null}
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
