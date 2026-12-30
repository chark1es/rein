import { BotIcon, ShieldCheckIcon } from "lucide-react";
import { useEffect, useLayoutEffect } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { ShortcutCaps } from "@/components/ui/kbd";
import { HeldButton } from "@/components/ui/tips";
import { giveFocusBack } from "@/features/composer/autofocus";
import {
  approvalPromptText,
  useApprovalAskerLine,
  useApprovalPlaceText,
  useApprovalUnreachable,
} from "@/features/subagents/subagentStore";
import type { ApprovalDecision } from "@/gen";
import { offerAnswer } from "@/hooks/approvalShortcut";
import { usePress } from "@/hooks/use-press";
import { answerApproval } from "@/lib/answerApproval";
import { optionDecision } from "@/lib/approvalOptions";
import { tildePath } from "@/lib/format";
import { useApp } from "@/lib/store/appStore";
import { useLinkDown } from "@/lib/store/linkDown";
import type { ApprovalItem } from "@/lib/store/projection";

import { PlanBody, PlanFeedback, QuestionFields } from "./lazyAnswers";
import { useQuestionDraft } from "./questionDraft";

/**
 * The pending approval or question of `threadId`. `shortcuts` shows the
 * approve and deny chords, which act on the open thread's card only.
 */
export function ApprovalCard({
  threadId,
  shortcuts = true,
}: {
  threadId: string;
  shortcuts?: boolean;
}) {
  const log = useApp((state) => state.logs[threadId]);
  const pending = (log?.turns ?? [])
    .flatMap((turn) => turn.items)
    .filter((item) => item.kind === "approval")
    .filter((item) => {
      const status = log?.approvals?.[item.approvalId]?.status ?? "pending";
      return (
        status === "pending" || status === "sending" || status === "error" || status === "unclear"
      );
    });

  const first = pending[0];
  if (first?.kind !== "approval") return null;
  // Keyed by the approval: a question's typed answers belong to that question.
  return (
    <ApprovalCardBody
      key={first.approvalId}
      threadId={threadId}
      approval={first}
      more={pending.length - 1}
      shortcuts={shortcuts}
    />
  );
}

function ApprovalCardBody({
  threadId,
  approval: first,
  more,
  shortcuts,
}: {
  threadId: string;
  approval: ApprovalItem;
  more: number;
  shortcuts: boolean;
}) {
  const { t } = useTranslation("threadShell");
  const log = useApp((state) => state.logs[threadId]);
  const summary = useApp((state) => state.threads[threadId]);
  const hosts = useApp((state) => state.hosts);
  const linkDown = useLinkDown();
  // Before the first answer the card is this device's saved copy.
  const firstConnect = useApp(
    ({ connection }) =>
      connection.status === "connecting" && (connection.downSince ?? null) === null,
  );
  const asker = useApprovalAskerLine(threadId, first);
  const unreachable = useApprovalUnreachable(threadId, first);
  const draft = useQuestionDraft(first, threadId);
  const { feedback, setFeedback } = draft;

  const status = log?.approvals?.[first.approvalId]?.status ?? "pending";
  // The asker's harness, computer and folder, not the parent's.
  const place = useApprovalPlaceText(summary, first, threadId);
  const hostName = place.host;
  const harness = place.harness;
  const hostOnline = hosts[summary?.host ?? ""]?.online ?? false;
  const away = linkDown || firstConnect || !hostOnline;
  // A copy saved on this device may be out of date, and can leave the command
  // out. No answer is taken for it until the thread is read (`answerApproval`).
  const saved = log?.cached === true;
  const blocked = away || saved;
  /** Why the buttons do nothing though the computer is there; null otherwise. */
  const held = saved && !away ? t("approval.savedCopy") : null;
  const sending = status === "sending";
  const waiting = blocked || sending;
  // An answer that went out may have arrived: "Nothing runs until you do"
  // would not be true, offline or not (ADR-210).
  const uncertain = status === "unclear" || (blocked && sending);

  const respond = (kind: ApprovalDecision, optionId?: string) => {
    if (waiting) return;
    void answerApproval(threadId, first.approvalId, kind, optionId);
  };
  useLayoutEffect(() => {
    if (!shortcuts || waiting) return;
    return offerAnswer(first.approvalId, (decision) => {
      void answerApproval(threadId, first.approvalId, decision);
    });
  }, [shortcuts, waiting, threadId, first.approvalId]);
  // It came while the caret was in the message box only because rein had put it
  // there: the shortcuts are for whoever reads this now.
  useEffect(() => {
    if (shortcuts) giveFocusBack();
  }, [shortcuts]);
  const isQuestion = first.approvalKind === "question";
  const isPlan = first.approvalKind === "plan";
  const keepPlanning = () => respond("deny", feedback.trim() || undefined);
  const press = usePress({ asks: true });
  /**
   * What a press is a yes to: this answer to this request, as both read now, and
   * whether it could be given. One begun while another answer was on its way is
   * not for the card that comes back when that one failed.
   */
  const about = (what: string) =>
    JSON.stringify([
      [first.approvalId, what, approvalPromptText(first)],
      [saved, waiting],
      [draft.answers, feedback],
    ]);

  return (
    <section
      className="q-ask"
      aria-label={t("approval.label")}
      // What the approve and deny shortcuts may answer (`approvalShortcut.ts`).
      data-approval-answerable={shortcuts && !waiting ? first.approvalId : undefined}
    >
      <div className="q-ask-h">
        <ShieldCheckIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        <span className="t">
          {t(`approval.wants.${first.approvalKind}`, { harness, host: hostName })}
        </span>
        <span className="q-faint" style={{ fontSize: 12 }}>
          {more > 0 ? t("approval.more", { count: more }) : t("approval.now")}
        </span>
      </div>
      {asker !== undefined ? (
        <div className="q-ask-who" data-approval-asker>
          <BotIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <span>{asker}</span>
          {unreachable ? (
            <span className="q-faint" data-approval-unreachable>
              · {unreachable}
            </span>
          ) : null}
        </div>
      ) : null}
      {place.workspace ? (
        <div className="q-ask-sub">
          <span className="q-mono" style={{ fontSize: 12 }}>
            {tildePath(place.workspace)}
          </span>
        </div>
      ) : null}
      {isQuestion ? (
        <QuestionFields
          draft={draft}
          disabled={blocked}
          about={about("answer")}
          onSend={(optionId) => respond("approve", optionId)}
        />
      ) : isPlan ? (
        <>
          <PlanBody approval={first} />
          <PlanFeedback
            value={feedback}
            onChange={setFeedback}
            disabled={blocked}
            onKeepPlanning={keepPlanning}
          />
        </>
      ) : (
        <>
          <div className="q-cmd" data-approval-asks="">
            {approvalPromptText(first)}
          </div>
          {first.options.length > 0 ? (
            // New buttons once the thread was read: nothing pressed, and no focus,
            // on the saved copy goes over to them.
            <div key={`${saved}`} className="q-ask-f" style={{ marginTop: 8 }}>
              {first.options.map((option) => (
                <HeldButton
                  key={option.id}
                  reason={held}
                  className="q-btn secondary"
                  disabled={blocked}
                  aria-disabled={waiting || undefined}
                  // Each option sends its own decision: a harness's Deny
                  // and Cancel options deny and cancel, from an older daemon too.
                  {...press.button(about(`option ${option.id}`), {
                    onClick: () => respond(optionDecision(option), option.id),
                  })}
                >
                  {option.label}
                </HeldButton>
              ))}
            </div>
          ) : null}
        </>
      )}
      <div className="q-ask-f">
        {uncertain ? (
          // The answer was written, but the connection dropped before the
          // reply: it may already have reached the agent, offline too. The
          // card clears itself if it arrived (ADR-210).
          // Its own row, so Deny and Approve stay side by side below it.
          <span
            className="q-faint"
            style={{ fontSize: 12, flexBasis: "100%" }}
            data-approval-unclear
          >
            {t("approval.mayNotHaveSent")}
          </span>
        ) : blocked ? (
          <span className="q-faint" style={{ fontSize: 12 }}>
            {held ?? t("approval.reconnect")}
          </span>
        ) : null}
        <span className="grow" />
        <HeldButton
          key={`deny ${saved}`}
          reason={held}
          className="q-btn secondary"
          disabled={blocked}
          aria-disabled={waiting || undefined}
          {...press.button(about("deny"), {
            onClick: () => (isPlan ? keepPlanning() : respond("deny")),
          })}
        >
          {isQuestion
            ? t("approval.skip")
            : isPlan
              ? t("approval.keepPlanning")
              : t("approval.deny")}{" "}
          {shortcuts && !isQuestion ? (
            <ShortcutCaps
              command="approval.deny"
              className={isPlan && feedback ? "invisible" : undefined}
            />
          ) : null}
        </HeldButton>
        {isQuestion && !draft.showSend ? null : (
          <HeldButton
            key={`approve ${saved}`}
            reason={held}
            className="q-btn primary"
            data-approval-action="approve"
            disabled={blocked || (isQuestion && !draft.complete)}
            aria-disabled={waiting || undefined}
            {...press.button(about("approve"), {
              onClick: () => {
                if (!isQuestion) return respond("approve");
                const optionId = draft.optionId();
                if (optionId !== null) respond("approve", optionId);
              },
            })}
          >
            <SwapLabel
              labels={[
                isQuestion
                  ? t("approval.sendAnswer")
                  : isPlan
                    ? t("approval.approvePlan")
                    : t("approval.approve"),
                t("approval.approving"),
              ]}
              on={sending}
            />
            {/* The keys keep their room while they do nothing, so Deny stays put. */}
            {shortcuts && !isQuestion ? (
              <ShortcutCaps
                command="approval.approve"
                className={sending || (isPlan && feedback) ? "invisible" : undefined}
              />
            ) : null}
          </HeldButton>
        )}
      </div>
    </section>
  );
}
