import { BotIcon, ShieldCheckIcon } from "lucide-react";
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
import { Switch } from "@/components/ui/switch";
import { Tip } from "@/components/ui/tooltip";
import {
  approvalPromptText,
  useApprovalAskerLine,
  useApprovalAskerPlace,
  useApprovalPlaceText,
  useApprovalUnreachable,
} from "@/features/subagents/subagentStore";
import type { ThreadSummary } from "@/gen";
import { harnessSeed } from "@/lib/entities";
import { respondApproval } from "@/lib/store/appStore";
import type { ApprovalItem } from "@/lib/store/projection";

import { PlanBody, PlanFeedback, QuestionFields } from "./lazyAnswers";
import { useQuestionDraft } from "./questionDraft";

function shortPath(path: string): string {
  return path.replace(/^\/(?:home|Users)\/[^/]+/, "~");
}

/**
 * Names the subagent that asks, when one does (ADR-155), and the computer it
 * runs on when that is another (ADR-157).
 */
function AskerLine({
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
  const { t } = useTranslation("thread");
  // The asker's harness, computer and folder, not the parent's.
  const place = useApprovalPlaceText(thread, approval, thread.thread_id);
  const harness = place.harness;
  const asker = useApprovalAskerLine(thread.thread_id, approval);
  const unreachable = useApprovalUnreachable(thread.thread_id, approval);
  const askerHost = asker === undefined ? hostName : place.host;
  const askerSeed = useApprovalAskerPlace(thread.thread_id, approval);
  const draft = useQuestionDraft(approval);
  const [feedback, setFeedback] = useState("");
  const [open, setOpen] = useState(true);
  const respond = (decision: "approve" | "deny") => () => {
    void respondApproval(thread.thread_id, approval.approvalId, decision);
  };
  // A question or a plan is answered in the sheet, then the sheet closes.
  const answer = (decision: "approve" | "deny", optionId?: string) => {
    void respondApproval(thread.thread_id, approval.approvalId, decision, optionId);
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
      <SheetContent>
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
              {harness} · {thread.title}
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
            <div className="q-cmd q-ph-sheet-cmd">{approvalPromptText(approval)}</div>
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
            {isQuestion || isPlan ? null : (
              <div className="q-ph-li">
                <span className="grow">{t("approval.phone.alwaysAllow")}</span>
                <Tip label={t("approval.notAvailable")}>
                  <Switch checked={false} disabled aria-label={t("approval.phone.alwaysAllow")} />
                </Tip>
              </div>
            )}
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
            {draft.oneTap ? null : (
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
            )}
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
