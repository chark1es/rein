import "@/styles/conversation.css";
import "@/styles/viewParts.css";

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { buttonVariants } from "@/components/ui/button";
import {
  Sheet,
  SheetBody,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { HeldButton } from "@/components/ui/tips";
import {
  approvalPromptText,
  useApprovalAskerLine,
  useApprovalAskerPlace,
  useApprovalPlaceText,
  useApprovalUnreachable,
} from "@/features/subagents/subagentStore";
import type { ApprovalDecision, ThreadSummary } from "@/gen";
import { usePress } from "@/hooks/use-press";
import { answerApproval } from "@/lib/answerApproval";
import { optionDecision } from "@/lib/approvalOptions";
import { harnessSeed } from "@/lib/entities";
import { useApp } from "@/lib/store/appStore";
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
  // A copy saved on this device: no answer is taken until the thread is read.
  const saved = useApp((state) => state.logs[thread.thread_id]?.cached === true);
  const held = saved ? t("approval.savedCopy") : null;
  const press = usePress();
  const sending = useApp(
    (state) => state.logs[thread.thread_id]?.approvals?.[approval.approvalId]?.status === "sending",
  );
  /** What a press is a yes to, as on the desktop's card (`ApprovalCard.tsx`). */
  const about = (what: string) =>
    JSON.stringify([
      [approval.approvalId, what, approvalPromptText(approval)],
      [saved, sending],
      [draft.answers, feedback],
    ]);
  // Every answer is given in the sheet, then the sheet closes.
  const answer = (decision: ApprovalDecision, optionId?: string) => {
    // A second tap or Enter while the sheet slides away answers nothing.
    if (!open || saved) return;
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
          {held ? (
            // A phone shows no tooltip.
            <p className="mx-4 my-0 text-small text-fg-2" role="status">
              {held}
            </p>
          ) : null}
          {isQuestion ? (
            <QuestionFields
              draft={draft}
              disabled={saved}
              about={about("answer")}
              onSend={(optionId) => answer("approve", optionId)}
            />
          ) : isPlan ? (
            <>
              <PlanBody approval={approval} />
              <PlanFeedback
                value={feedback}
                onChange={setFeedback}
                disabled={saved}
                onKeepPlanning={() => answer("deny", feedback.trim() || undefined)}
              />
            </>
          ) : (
            <>
              <div className="q-cmd q-ph-sheet-cmd">{approvalPromptText(approval)}</div>
              {approval.options.length > 0 ? (
                <div className="mx-4 flex flex-col gap-2">
                  {approval.options.map((option) => (
                    <HeldButton
                      key={`${option.id} ${saved}`}
                      reason={held}
                      className={cn(
                        buttonVariants({ variant: "secondary" }),
                        "h-auto min-h-11 whitespace-normal wrap-anywhere",
                      )}
                      {...press.button(about(`option ${option.id}`), {
                        onClick: () => answer(optionDecision(option), option.id),
                      })}
                    >
                      {option.label}
                    </HeldButton>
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
          // New buttons once the thread was read, as on the card.
          <SheetFooter key={`${saved}`}>
            <HeldButton
              reason={held}
              className={buttonVariants({ variant: "secondary" })}
              {...press.button(about("deny"), { onClick: () => answer("deny") })}
            >
              {t("approval.skip")}
            </HeldButton>
            {draft.showSend ? (
              <HeldButton
                reason={held}
                className={buttonVariants()}
                disabled={!draft.complete}
                {...press.button(about("approve"), {
                  onClick: () => {
                    const optionId = draft.optionId();
                    if (optionId !== null) answer("approve", optionId);
                  },
                })}
              >
                {t("approval.sendAnswer")}
              </HeldButton>
            ) : null}
          </SheetFooter>
        ) : isPlan ? (
          <SheetFooter key={`${saved}`}>
            <HeldButton
              reason={held}
              className={buttonVariants({ variant: "secondary" })}
              {...press.button(about("deny"), {
                onClick: () => answer("deny", feedback.trim() || undefined),
              })}
            >
              {t("approval.keepPlanning")}
            </HeldButton>
            <HeldButton
              reason={held}
              className={buttonVariants()}
              {...press.button(about("approve"), { onClick: () => answer("approve") })}
            >
              {t("approval.approvePlan")}
            </HeldButton>
          </SheetFooter>
        ) : (
          <SheetFooter key={`${saved}`}>
            <HeldButton
              reason={held}
              className={buttonVariants({ variant: "secondary" })}
              {...press.button(about("deny"), { onClick: () => answer("deny") })}
            >
              {t("approval.deny")}
            </HeldButton>
            <HeldButton
              reason={held}
              className={buttonVariants()}
              {...press.button(about("approve"), { onClick: () => answer("approve") })}
            >
              {t("approval.approve")}
            </HeldButton>
          </SheetFooter>
        )}
      </SheetContent>
    </Sheet>
  );
}
