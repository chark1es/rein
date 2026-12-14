import { ShieldCheckIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import type { ThreadSummary } from "@/gen";
import { harnessLabel } from "@/lib/entities";
import type { ApprovalItem } from "@/lib/store/projection";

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
  const harness = harnessLabel(thread.harness);
  return (
    <section className="q-ph-ask" aria-label={t("approval.label")}>
      <div className="q-ph-ask-h">
        <ShieldCheckIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        <span className="t">
          {t(
            approval.approvalKind === "command"
              ? "approval.wants.commandShort"
              : `approval.wants.${approval.approvalKind}`,
            { harness, host: hostName },
          )}
        </span>
      </div>
      <div className="q-ph-ask-cmd">{approval.prompt}</div>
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
