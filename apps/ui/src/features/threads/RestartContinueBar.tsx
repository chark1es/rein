import { RotateCcwIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { QuestionFields } from "@/components/thread/lazyAnswers";
import { useQuestionDraft } from "@/components/thread/questionDraft";
import type { ThreadSummary } from "@/gen";
import { usePress } from "@/hooks/use-press";
import { approvalDrafts } from "@/lib/sideDrafts";
import {
  answerInterruptedQuestion,
  continueThread,
  restartContinueSupported,
  threadTarget,
  useApp,
} from "@/lib/store/appStore";
import { useLinkDown } from "@/lib/store/linkDown";
import type { ApprovalItem } from "@/lib/store/projection";

/**
 * The strip above the composer while a turn a restart of rein cut short waits
 * to continue (ADR-117): what happened, and Continue. It shares the slim
 * usage-limit strip's shape, on a neutral surface, since nothing failed. A
 * harness that cannot resume its conversation says what Continue does
 * instead.
 */
export function RestartContinueBar({ summary }: { summary: ThreadSummary }) {
  const { t } = useTranslation("thread");
  const supported = useApp((state) => restartContinueSupported(state));
  const continuing = useApp((state) => state.pendingActions[summary.thread_id] === "continue");
  const interrupted = summary.restart_interrupted;
  const question = useApp((state) => {
    if (
      !interrupted?.question_id ||
      !threadTarget(summary.thread_id, state).client?.restartQuestions
    )
      return;
    const turn = state.logs[summary.thread_id]?.turns.find((row) => row.id === interrupted.turn_id);
    return turn?.items.find(
      (item): item is ApprovalItem =>
        item.kind === "approval" &&
        item.approvalKind === "question" &&
        item.approvalId === interrupted.question_id,
    );
  });
  if (!supported || !interrupted || summary.active_turn_id) return null;
  // The summary can arrive before the interrupted question's transcript.
  // Generic Continue would consume the question without displaying it.
  if (interrupted.question_id && !question) return null;
  if (question) {
    return (
      <InterruptedQuestion
        key={question.approvalId}
        summary={summary}
        turnId={interrupted.turn_id}
        approval={question}
        pending={continuing}
      />
    );
  }
  return (
    <div className="q-resume-bar q-restart-bar" role="status" aria-live="polite">
      <RotateCcwIcon className="q-icon s14 q-restart-ic" strokeWidth={1.75} aria-hidden />
      <div className="q-resume-text">
        <span className="q-resume-ttl">{t("restart.cutShort")}</span>
        {interrupted.native_resume ? null : (
          <span className="q-restart-note">{t("restart.noResume")}</span>
        )}
      </div>
      <div className="q-resume-acts">
        <button
          type="button"
          className="q-resume-act primary"
          disabled={continuing}
          onClick={() => void continueThread(summary.thread_id, interrupted.turn_id)}
        >
          <SwapLabel labels={[t("restart.continue"), t("restart.continuing")]} on={continuing} />
        </button>
      </div>
    </div>
  );
}

function InterruptedQuestion({
  summary,
  turnId,
  approval,
  pending,
}: {
  summary: ThreadSummary;
  turnId: string;
  approval: ApprovalItem;
  pending: boolean;
}) {
  const { t } = useTranslation("thread");
  const threadId = summary.thread_id;
  const draft = useQuestionDraft(approval, threadId);
  const press = usePress();
  const offline = useLinkDown();
  const cached = useApp((state) => state.logs[threadId]?.cached);
  // Taken: the summary that ends the question is on its way, and nothing goes twice. It
  // names another question if one comes, which has a card of its own.
  const [taken, setTaken] = useState(false);
  const blocked = pending || taken || offline || !!cached;
  const about = JSON.stringify([threadId, turnId, approval.approvalId, draft.answers, blocked]);
  const submit = async (dismiss: boolean) => {
    if (blocked || (!dismiss && !draft.complete)) return;
    const answers: Array<[string[], string]> = dismiss
      ? []
      : draft.answers.map(({ picked, text }) => [picked, text]);
    const key = [summary.host, threadId, approval.approvalId];
    const saved = approvalDrafts.read(key);
    // Noted before it goes: the thread can say that it was taken ahead of the answer,
    // and the words that went must not come back to the composer then. Any hidden
    // under a single selection still do.
    const carried = { answers: answers.map(([, text]) => text.trim()), feedback: "" };
    if (saved && !dismiss) approvalDrafts.write(key, { ...saved, left: true, carried });
    const answer = await answerInterruptedQuestion(threadId, turnId, approval.approvalId, answers);
    if (answer === "accepted") setTaken(true);
    // Another device was first, or an earlier try of this one: these words went nowhere and
    // are the person's. What that try noted is noted again, as its words may have arrived.
    const now = answer === "refused" && !dismiss ? approvalDrafts.read(key) : null;
    if (now && JSON.stringify(now.carried) === JSON.stringify(carried)) {
      const { left: _left, carried: _carried, ...open } = now;
      approvalDrafts.write(key, {
        ...open,
        ...(saved?.left ? { left: true } : {}),
        ...(saved?.carried ? { carried: saved.carried } : {}),
      });
    }
  };
  return (
    <section className="q-ask q-restart-question" aria-label={t("restart.question")}>
      <div className="q-ask-h">
        <span className="t">{t("restart.question")}</span>
      </div>
      <QuestionFields
        draft={{ ...draft, oneTap: false }}
        disabled={blocked}
        about={about}
        onSend={() => void submit(false)}
      />
      <div className="q-ask-f">
        <span className="grow" />
        <button
          type="button"
          className="q-btn secondary"
          disabled={blocked}
          {...press.button(about, { onClick: () => void submit(true) })}
        >
          {t("restart.dismiss")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          disabled={blocked || !draft.complete}
          {...press.button(about, { onClick: () => void submit(false) })}
        >
          {t("restart.sendAnswer")}
        </button>
      </div>
    </section>
  );
}
