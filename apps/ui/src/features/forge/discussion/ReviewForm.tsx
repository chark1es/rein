import { MessageSquareDiffIcon } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { buttonVariants } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Radio, RadioGroup } from "@/components/ui/radio-group";
import type { ForgeDraftReviewVerdict, ForgeFileDiff } from "@/gen";
import { usePress } from "@/hooks/use-press";
import { trimMessage } from "@/lib/messageText";
import { pushToast } from "@/lib/store/appStore";
import { ActButton, SwapLabel } from "../SwapLabel";
import { forgeLabel, shortSha } from "../store";
import { asLineComment, missingFrom, placeOf, type ReviewDraft } from "./draftReview";
import { errorText, type PrDiscussion } from "./usePrDiscussion";
import "./discussion.css";

type FormProps = {
  discussion: PrDiscussion;
  draft: ReviewDraft;
  /** The commit on screen. */
  head: string | null;
  /** Its files are not on screen yet: no review of it starts, and an open one stays. */
  held?: boolean;
  files: ForgeFileDiff[];
  /** The diff has files that are not loaded. */
  more: boolean;
  onOpenFile: (path: string) => void;
};

/** Opens the review; it counts the line comments waiting for it. */
export function ReviewButton(props: FormProps) {
  const { t } = useTranslation("pullRequests");
  const [open, setOpen] = useState(false);
  const { discussion, draft, head, held = false } = props;
  const count = draft.review.comments.length;
  if (!head || !discussion.tools || discussion.tools.verdicts.length === 0) return null;
  return (
    <>
      <ActButton className="q-btn secondary" disabled={held} onClick={() => setOpen(true)}>
        <MessageSquareDiffIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        <SwapLabel
          labels={[
            t("discussion.review"),
            t("discussion.reviewCount", { count: Math.max(count, 1) }),
          ]}
          on={count > 0 ? 1 : 0}
        />
      </ActButton>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent>
          {open ? <ReviewForm {...props} head={head} onClose={() => setOpen(false)} /> : null}
        </DialogContent>
      </Dialog>
    </>
  );
}

function ReviewForm({
  discussion,
  draft,
  head,
  held = false,
  files,
  more,
  onOpenFile,
  onClose,
}: FormProps & { head: string; onClose: () => void }) {
  const { t } = useTranslation(["pullRequests", "common"]);
  // The commit this review is of. A push while the form is open must be
  // refused, not reviewed unread.
  const [reviewed] = useState(head);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const errorId = useId();
  const { review } = draft;
  const tools = discussion.tools;
  const verdicts = tools?.verdicts ?? [];
  // Not kept with the draft: an approval is chosen each time.
  const [picked, setPicked] = useState<ForgeDraftReviewVerdict | null>(null);
  const verdict = picked && verdicts.includes(picked) ? picked : (verdicts[0] ?? null);

  const places = review.comments.map((comment) => placeOf(comment, reviewed, files, more));
  const moved = places.filter((place) => place === "moved").length;
  const unknown = places.filter((place) => place === "unknown").length;
  const missing = verdict ? missingFrom(verdict, review.summary, review.comments.length) : null;
  const pushed = head !== reviewed;
  const complete = !held && !pushed && verdict !== null && !missing && moved + unknown === 0;
  const ready = !busy && complete;

  const press = usePress();
  const submit = async () => {
    if (!ready || !verdict) return;
    setBusy(true);
    setError(null);
    const sent = review;
    try {
      const { problem } = await discussion.write({
        type: "submit_review",
        verdict,
        body: trimMessage(review.summary),
        comments: review.comments.map(asLineComment),
        expected_head: reviewed,
      });
      // Also with a `problem`: that is about the verdict, and the words are there.
      draft.submitted(sent);
      onClose();
      pushToast(
        problem
          ? { title: t("discussion.partly"), description: problem, variant: "error" }
          : { title: t(`discussion.submitted.${verdict}`), variant: "success" },
      );
    } catch (cause) {
      // The draft stays: whatever stopped it, nothing written is lost.
      setError(errorText(cause));
      setBusy(false);
    }
  };

  const notice = pushed
    ? t("discussion.pushed")
    : moved > 0
      ? t("discussion.moved", { count: moved })
      : unknown > 0
        ? t("discussion.unchecked", { count: unknown })
        : missing
          ? t(`discussion.missing.${missing}`)
          : null;

  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("discussion.review")}</DialogTitle>
        <DialogDescription>
          {t("discussion.reviewOf", {
            commit: shortSha(reviewed),
            forge: tools ? forgeLabel(tools.repo.forge) : "",
          })}
        </DialogDescription>
      </DialogHeader>
      <DialogBody>
        <RadioGroup
          aria-label={t("discussion.verdict")}
          value={verdict}
          disabled={busy}
          onValueChange={(value) => {
            const choice = verdicts.find((item) => item === value);
            if (choice) setPicked(choice);
          }}
        >
          {verdicts.map((item) => (
            <div key={item} className="q-dsc-verdict">
              <Radio id={`${errorId}-${item}`} value={item} />
              <label htmlFor={`${errorId}-${item}`}>{t(`discussion.verdicts.${item}`)}</label>
            </div>
          ))}
        </RadioGroup>
        <textarea
          className="q-input q-dsc-summary"
          rows={5}
          data-autofocus
          aria-label={t("discussion.summary")}
          placeholder={t("discussion.summary")}
          value={review.summary}
          readOnly={busy}
          onChange={(event) => draft.setSummary(event.target.value)}
        />
        {review.comments.length > 0 ? (
          <ul className="q-dsc-drafts" aria-label={t("discussion.lineComments")}>
            {review.comments.map((comment, index) => (
              <li key={comment.id}>
                <div className="q-dsc-where">
                  <button
                    type="button"
                    className="q-link q-mono truncate"
                    onClick={() => {
                      onClose();
                      onOpenFile(comment.path);
                    }}
                  >
                    {comment.path}:{comment.newLine ?? comment.oldLine}
                  </button>
                  {places[index] === "moved" ? (
                    <span className="q-warn">{t("discussion.lineChanged")}</span>
                  ) : null}
                  <span className="grow" />
                  <button
                    type="button"
                    className="q-btn ghost"
                    disabled={busy}
                    onClick={() => draft.remove(comment.id)}
                  >
                    {t("common:remove")}
                  </button>
                </div>
                <p>{comment.body}</p>
              </li>
            ))}
          </ul>
        ) : null}
        {notice ? (
          <p className="q-muted q-dsc-note" role="status">
            {notice}
          </p>
        ) : null}
        {error ? (
          <p id={errorId} className="q-field-error q-danger" role="alert">
            {error}
          </p>
        ) : null}
      </DialogBody>
      <DialogFooter>
        <ActButton
          className={buttonVariants({ variant: "ghost" })}
          disabled={busy}
          onClick={onClose}
        >
          {t("common:cancel")}
        </ActButton>
        <ActButton
          className={buttonVariants()}
          busy={busy}
          disabled={!complete}
          aria-describedby={error ? errorId : undefined}
          {...press.button(JSON.stringify([reviewed, verdict, review]), {
            onClick: () => void submit(),
          })}
        >
          <SwapLabel
            on={busy ? 1 : 0}
            labels={[t("discussion.submit"), t("discussion.submitting")]}
          />
        </ActButton>
      </DialogFooter>
    </>
  );
}
