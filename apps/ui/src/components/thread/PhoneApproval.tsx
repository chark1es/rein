import "@/styles/conversation.css";
import "@/styles/viewParts.css";

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { buttonVariants } from "@/components/ui/button";
import {
  Sheet,
  SheetBody,
  SheetClose,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import {
  approvalPromptText,
  useApprovalAskerLine,
  useApprovalAskerPlace,
  useApprovalPlaceText,
  useApprovalUnreachable,
} from "@/features/subagents/subagentStore";
import type { ApprovalDecision, ThreadSummary } from "@/gen";
import { answerApproval } from "@/lib/answerApproval";
import { optionDecision } from "@/lib/approvalOptions";
import { harnessSeed } from "@/lib/entities";
import type { ApprovalItem } from "@/lib/store/projection";
import { cn } from "@/lib/utils";
import { PlanBody, PlanFeedback, QuestionFields } from "./lazyAnswers";
import { AskerLine } from "./PhoneApprovalSummary";
import { useQuestionDraft } from "./questionDraft";

function shortPath(path: string): string {
  return path.replace(/^\/(?:home|Users)\/[^/]+/, "~");
}

export { PhoneApprovalSummary } from "./PhoneApprovalSummary";

/** Phone review sheet with the real deny/approve actions. */
export function PhoneApprovalSheet({
  thread,
  hostName,
  approval,
  onClose,
}: {
  thread: ThreadSummary;
  hostName: string;
  approval: ApprovalItem;
  onClose: () => void;
}) {
  const { t } = useTranslation("threadShell");
  // The asker's harness, computer and folder, not the parent's.
  const place = useApprovalPlaceText(thread, approval, thread.thread_id);
  const harness = place.harness;
  const asker = useApprovalAskerLine(thread.thread_id, approval);
  const unreachable = useApprovalUnreachable(thread.thread_id, approval);
  const askerHost = asker === undefined ? hostName : place.host;
  const askerSeed = useApprovalAskerPlace(thread.thread_id, approval);
  const draft = useQuestionDraft(approval, thread.thread_id);
  const { feedback, setFeedback } = draft;
  const [open, setOpen] = useState(true);
  const respond = (decision: ApprovalDecision, optionId?: string) => () => {
    void answerApproval(thread.thread_id, approval.approvalId, decision, optionId);
  };
  // A question or a plan is answered in the sheet, then the sheet closes.
  const answer = (decision: "approve" | "deny", optionId?: string) => {
    // A second tap or Enter while the sheet slides away answers nothing.
    if (!open) return;
    void answerApproval(thread.thread_id, approval.approvalId, decision, optionId);
    setOpen(false);
  };
  const isQuestion = approval.approvalKind === "question";
  const isPlan = approval.approvalKind === "plan";
  return (
    <Sheet
      open={open}
      onOpenChange={setOpen}
      onOpenChangeComplete={(next) => (next ? undefined : onClose())}
    >
      {/* On the sheet, not its first button: that is an answer. */}
      <SheetContent initialFocus="content">
        <SheetHeader className="items-center gap-2.5">
          <EntityAvatar
            seed={harnessSeed(askerSeed?.host ?? thread.host, askerSeed?.harness ?? thread.harness)}
            kind="harness"
            label={harness}
            size={24}
          />
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <SheetTitle>
              {approval.approvalKind === "command"
                ? t("approval.phone.runCommandOn", { host: askerHost })
                : t("approval.phone.reviewRequestOn", { host: askerHost })}
            </SheetTitle>
            <SheetDescription className="truncate">
              {harness} · <bdi>{thread.title}</bdi>
            </SheetDescription>
          </div>
        </SheetHeader>
        <SheetBody className="gap-4 px-0 pt-1">
          {asker !== undefined ? <AskerLine asker={asker} unreachable={unreachable} sheet /> : null}
          {isQuestion ? (
            <QuestionFields
              draft={draft}
              disabled={false}
              onSend={(optionId) => answer("approve", optionId)}
            />
          ) : isPlan ? (
            <>
              <PlanBody approval={approval} />
              <PlanFeedback
                value={feedback}
                onChange={setFeedback}
                disabled={false}
                onKeepPlanning={() => answer("deny", feedback.trim() || undefined)}
              />
            </>
          ) : (
            <>
              <div className="q-cmd q-ph-sheet-cmd">{approvalPromptText(approval)}</div>
              {approval.options.length > 0 ? (
                <div className="mx-4 flex flex-col gap-2">
                  {approval.options.map((option) => (
                    <SheetClose
                      key={option.id}
                      className={cn(
                        buttonVariants({ variant: "secondary" }),
                        "h-auto min-h-11 whitespace-normal wrap-anywhere",
                      )}
                      action={respond(optionDecision(option), option.id)}
                    >
                      {option.label}
                    </SheetClose>
                  ))}
                </div>
              ) : null}
            </>
          )}
          <div className="q-ph-group">
            {place.workspace ? (
              <div className="q-ph-li">
                <span className="grow q-muted">{t("approval.phone.folder")}</span>
                <span className="q-mono max-w-2/3 text-end wrap-anywhere">
                  {shortPath(place.workspace)}
                </span>
              </div>
            ) : null}
            <div className="q-ph-li">
              <span className="grow q-muted">{t("approval.phone.asked")}</span>
              <span>{t("approval.now")}</span>
            </div>
          </div>
        </SheetBody>
        {isQuestion ? (
          <SheetFooter>
            <button
              type="button"
              className={buttonVariants({ variant: "secondary" })}
              onClick={() => answer("deny")}
            >
              {t("approval.skip")}
            </button>
            {draft.showSend ? (
              <button
                type="button"
                className={buttonVariants()}
                disabled={!draft.complete}
                onClick={() => {
                  const optionId = draft.optionId();
                  if (optionId !== null) answer("approve", optionId);
                }}
              >
                {t("approval.sendAnswer")}
              </button>
            ) : null}
          </SheetFooter>
        ) : isPlan ? (
          <SheetFooter>
            <button
              type="button"
              className={buttonVariants({ variant: "secondary" })}
              onClick={() => answer("deny", feedback.trim() || undefined)}
            >
              {t("approval.keepPlanning")}
            </button>
            <button type="button" className={buttonVariants()} onClick={() => answer("approve")}>
              {t("approval.approvePlan")}
            </button>
          </SheetFooter>
        ) : (
          <SheetFooter>
            <SheetClose
              className={buttonVariants({ variant: "secondary" })}
              action={respond("deny")}
            >
              {t("approval.deny")}
            </SheetClose>
            <SheetClose className={buttonVariants()} action={respond("approve")}>
              {t("approval.approve")}
            </SheetClose>
          </SheetFooter>
        )}
      </SheetContent>
    </Sheet>
  );
}
