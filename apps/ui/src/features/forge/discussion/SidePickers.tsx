import { UsersIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EntityAvatar } from "@/components/agent/EntityAvatar";
import type { ForgeLabel, ForgePrWrite, ForgeRepoRef, ForgeReview, ForgeReviewer } from "@/gen";
import { userSeed } from "@/lib/entities";
import { pushToast } from "@/lib/store/appStore";
import { usePrApi } from "../route/usePrRoute";
import { type Choice, ChoicePicker } from "./ChoicePicker";
import type { PrDiscussion } from "./usePrDiscussion";
import "./discussion.css";

type Target = {
  discussion: PrDiscussion;
  repo: ForgeRepoRef;
  number: number;
  accountId: string | null;
};

/** Sends a picker's change and says what the forge left out of it. */
function useApply(discussion: PrDiscussion) {
  const { t } = useTranslation("pullRequests");
  return async (write: ForgePrWrite) => {
    const { problem } = await discussion.write(write);
    if (problem) {
      pushToast({ title: t("discussion.partly"), description: problem, variant: "error" });
    }
  };
}

const reviewerKey = ({ kind, id }: ForgeReviewer) => `${kind}:${id.toLowerCase()}`;

const reviewerMark = (reviewer: ForgeReviewer) =>
  reviewer.kind === "team" ? (
    <UsersIcon className="q-icon s14 q-faint" strokeWidth={1.5} aria-hidden />
  ) : (
    <EntityAvatar seed={userSeed(reviewer.id)} kind="user" label={reviewer.id} size={14} />
  );

const reviewerChoice = (reviewer: ForgeReviewer): Choice => ({
  key: reviewerKey(reviewer),
  label: reviewer.id,
  detail: reviewer.name,
  mark: reviewerMark(reviewer),
  reviewer,
});

/** Says that the controls are missing because their read failed. */
export function DiscussionError({ discussion }: { discussion: PrDiscussion }) {
  const { t } = useTranslation(["pullRequests", "common"]);
  if (discussion.error === null) return null;
  return (
    <p className="q-faint q-dsc-note" role="status">
      {t("discussion.toolsFailed")} {discussion.error}{" "}
      <button type="button" className="q-link" onClick={discussion.reload}>
        {t("common:retry")}
      </button>
    </p>
  );
}

/** Who was asked and has not answered, and a picker to ask or stop asking. */
export function ReviewerPicker({
  discussion,
  repo,
  number,
  accountId,
  reviews,
}: Target & { reviews: ForgeReview[] }) {
  const { t } = useTranslation("pullRequests");
  const api = usePrApi();
  const send = useApply(discussion);
  const tools = discussion.tools;
  if (!tools) return null;

  const listed = new Set(reviews.map((review) => review.author.toLowerCase()));
  const waiting = tools.requested_reviewers.filter(
    (reviewer) => reviewer.kind === "team" || !listed.has(reviewer.id.toLowerCase()),
  );
  const named = (choices: Choice[]) => choices.flatMap((choice) => choice.reviewer ?? []);

  return (
    <>
      {waiting.map((reviewer) => (
        <div className="q-chk" key={reviewerKey(reviewer)}>
          {reviewerMark(reviewer)}
          <span className="grow">{reviewer.name ?? reviewer.id}</span>
          <span className="q-faint" style={{ fontSize: 12 }}>
            {t("discussion.requested")}
          </span>
        </div>
      ))}
      {tools.can_request_reviewers ? (
        <ChoicePicker
          title={t("discussion.reviewers")}
          trigger={t("discussion.changeReviewers")}
          current={tools.requested_reviewers.map(reviewerChoice)}
          searches
          held={!discussion.can({ type: "set_reviewers" })}
          load={async (query) => {
            const found = await api().prChoices(repo, number, accountId, "reviewers", query);
            return {
              choices: found.reviewers.map(reviewerChoice),
              note: found.teams_hidden
                ? t("discussion.teamsHidden")
                : found.truncated
                  ? t("discussion.moreMatches")
                  : null,
            };
          }}
          apply={(add, remove) =>
            send({ type: "set_reviewers", add: named(add), remove: named(remove) })
          }
        />
      ) : null}
    </>
  );
}

const labelChoice = ({ name, color }: ForgeLabel): Choice => ({
  key: name,
  label: name,
  mark: (
    <span
      className="q-dsc-dot"
      style={color ? { background: `#${color}` } : undefined}
      aria-hidden
    />
  ),
});

export function LabelPicker({
  discussion,
  repo,
  number,
  accountId,
  labels,
}: Target & { labels: ForgeLabel[] }) {
  const { t } = useTranslation("pullRequests");
  const api = usePrApi();
  const send = useApply(discussion);
  if (!discussion.tools?.can_label) return null;
  return (
    <ChoicePicker
      title={t("discussion.labels")}
      trigger={t("discussion.changeLabels")}
      current={labels.map(labelChoice)}
      searches={repo.forge === "gitlab"}
      held={!discussion.can({ type: "set_labels" })}
      load={async (query) => {
        const found = await api().prChoices(repo, number, accountId, "labels", query);
        return {
          choices: found.labels.map(labelChoice),
          note: found.truncated ? t("discussion.moreMatches") : null,
        };
      }}
      apply={(add, remove) =>
        send({
          type: "set_labels",
          add: add.map((choice) => choice.key),
          remove: remove.map((choice) => choice.key),
        })
      }
    />
  );
}
