/**
 * The one way an approval is answered (ADR-310): its card, the phone's sheet,
 * the shortcuts and the command palette. What was typed on the card is noted
 * with the answer, so nothing typed is lost however the answer turns out.
 */
import type { ApprovalDecision } from "@/gen";
import { type ApprovalDraft, approvalDrafts } from "@/lib/sideDrafts";
import { respondApproval, sliceFor, threadTarget } from "@/lib/store/appStore";
import type { ApprovalItem, ThreadLog } from "@/lib/store/projection";

function approvalIn(log: ThreadLog | undefined, approvalId: string): ApprovalItem | null {
  for (const turn of log?.turns ?? []) {
    for (const item of turn.items) {
      if (item.kind === "approval" && item.approvalId === approvalId) return item;
    }
  }
  return null;
}

/** The typed words the answer `optionId` carries, one entry for each question. */
function carriedAnswers(
  approval: ApprovalItem,
  draft: ApprovalDraft,
  optionId: string | undefined,
): string[] {
  const questions = approval.questions ?? [];
  let sent: Record<string, unknown> = {};
  if (questions.length > 0 && optionId !== undefined) {
    try {
      sent = (JSON.parse(optionId) as Record<string, unknown> | null) ?? {};
    } catch {
      // Not an answer this card made: nothing typed is in it.
    }
  }
  return draft.answers.map(({ text }, index) => {
    const question = questions[index];
    const answer = question ? sent[question.id] : optionId;
    const words = text.trim();
    // Typed words are always the last of several answers.
    return words === (Array.isArray(answer) ? answer.at(-1) : answer) ? words : "";
  });
}

/**
 * Answers an approval; true once the daemon has taken it (`respondApproval`).
 * One that takes no answer now is refused before anything is written.
 *
 * The typed words stay with the card until the approval is resolved, whatever
 * the reply says: a lost one may still have arrived. Then
 * {@link wordsLeftOut} gives back those the answer did not carry.
 */
export function answerApproval(
  threadId: string,
  approvalId: string,
  decision: ApprovalDecision,
  optionId?: string,
): Promise<boolean> {
  const { key: machine, threadId: own } = threadTarget(threadId);
  const slice = sliceFor(machine);
  const log = slice?.logs[own];
  // A saved copy cannot say what it asks. One being answered, or answered,
  // takes no second answer, and what the first carried stays noted.
  const status = log?.approvals[approvalId]?.status;
  if (log?.cached || status === "sending" || status === "resolved") return Promise.resolve(false);
  const approval = approvalIn(log, approvalId);
  const key = [slice?.threads[own]?.host ?? "", own, approvalId];
  const draft = approval ? approvalDrafts.read(key) : null;
  if (!approval || !draft) return respondApproval(threadId, approvalId, decision, optionId);
  const isPlan = approval.approvalKind === "plan";
  const feedback = draft.feedback.trim();
  // Keep planning takes what is to change along, from the keyboard as well.
  const option = optionId ?? (isPlan && decision === "deny" && feedback ? feedback : undefined);
  // Feedback on a plan goes with the plan, also when that is approved.
  const approvesPlan = isPlan && decision === "approve";
  approvalDrafts.write(key, {
    ...draft,
    carried: { answers: carriedAnswers(approval, draft, option), feedback },
    ...(approvesPlan ? { left: true } : {}),
  });
  const answer = respondApproval(threadId, approvalId, decision, option);
  if (approvesPlan) {
    void answer.then((taken) => {
      const now = taken ? null : approvalDrafts.read(key);
      if (!now?.left) return;
      const { left: _left, ...open } = now;
      approvalDrafts.write(key, open);
    });
  }
  return answer;
}

/**
 * What a person typed for an approval that is resolved, and nobody got.
 * `withdrawn`: it ended with no answer and nobody named as answering (its turn
 * stopped, ADR-196), so nothing was carried. Answered elsewhere, nothing comes
 * back: the person typed for a question somebody settled.
 */
export function wordsLeftOut(draft: ApprovalDraft, withdrawn: boolean): string {
  const { carried } = draft;
  // An approved plan can look withdrawn: its answer has no option to name.
  const none = withdrawn && !draft.left;
  if (!carried && !none) return "";
  const left = (text: string, sent: string | undefined) => {
    const words = text.trim();
    return none || words !== sent ? words : "";
  };
  return [
    ...draft.answers.map((answer, index) => left(answer.text, carried?.answers[index] ?? "")),
    left(draft.feedback, carried?.feedback),
  ]
    .filter(Boolean)
    .join("\n");
}
