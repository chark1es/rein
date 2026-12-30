import { type ReactNode, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { TwoStepNote, useTwoStep } from "@/components/common/twoStep";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { ActButton, SwapLabel } from "@/features/forge/SwapLabel";
import { blockReason, forgeLabel, mergeBlock, mergeMethodLabel } from "@/features/forge/store";
import type {
  ForgeActionBlock,
  ForgeActionSupport,
  ForgeChecks,
  ForgeMergeMethod,
  ForgePrAction,
  ForgePrActions,
  ForgePrSummary,
} from "@/gen";
import { usePress } from "@/hooks/use-press";

/** The action a page is sending: its type, with a review thread's own id. */
export type ActingOn = string | null;

/** One name per action, so only the pressed button says it is working. */
export function actingName(action: ForgePrAction): string {
  if (action.type === "review") return action.verdict;
  return action.type === "resolve_thread" ? `thread:${action.thread_id}` : action.type;
}

/** The reasons of what cannot be done now, each said once. */
export function BlockReasons({
  id,
  blocks,
  pr,
  hint,
}: {
  id?: string;
  blocks: (ForgeActionBlock | null)[];
  pr: ForgePrSummary;
  /** What the person still has to do first, in words. */
  hint?: string | null;
}) {
  const words = { forge: forgeLabel(pr.repo.forge), base: pr.base_branch };
  const reasons = [...new Set([...blocks.map((block) => blockReason(block, words)), hint])].filter(
    (reason) => reason != null,
  );
  if (reasons.length === 0) return null;
  return (
    <p id={id} className="q-pr-why">
      {reasons.join(" ")}
    </p>
  );
}

/** That not every review could be read, what follows from it, and reading them again. */
export function PartialReviews({
  id,
  className = "q-pr-why",
  words,
  reading,
  retry,
}: {
  id?: string;
  className?: string;
  /** `held` beside what waits for it, `unknown` beside the reviews. */
  words: "held" | "unknown";
  reading: boolean;
  retry: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  return (
    <p id={id} className={className} role="status">
      {t(`reviewsPartial.${words}`)}{" "}
      <ActButton className="q-link" busy={reading} onClick={retry}>
        {t("common:retry")}
      </ActButton>
    </p>
  );
}

/**
 * Merge, mark ready, close and reopen, at the top of the side column.
 *
 * A merge takes a second press in the same place, which says what it does; so
 * does a close that the forge cannot undo (`useTwoStep`). What is unavailable stays visible,
 * disabled, with its reason in words (a phone has no tooltip).
 */
export function PrActionsPanel({
  pr,
  actions,
  checks,
  error,
  settling = false,
  reviews = null,
  moved,
  doubt,
  acting,
  onAct,
  onReload,
  onRetry,
}: {
  pr: ForgePrSummary;
  /** `null` while they load. */
  actions: ForgePrActions | null;
  checks: ForgeChecks | null;
  error: string | null;
  /** The page is on its way to newer commits: the buttons stay, and wait. */
  settling?: boolean;
  /** Not every review could be read, so a merge waits until this has. */
  reviews?: { reading: boolean; retry: () => void } | null;
  /** The pull request has commits this page does not show. */
  moved: boolean;
  /** An action may have changed the pull request, and it was not read since. */
  doubt: "reading" | "failed" | null;
  acting: ActingOn;
  onAct: (action: ForgePrAction) => void;
  onReload: () => void;
  onRetry: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const why = useId();
  const whyReviews = useId();
  const [picked, setPicked] = useState<ForgeMergeMethod | null>(null);
  const block = actions ? mergeBlock(actions, checks) : null;
  const method =
    picked && actions?.merge_methods.includes(picked) ? picked : actions?.merge_methods[0];
  // Declining on Bitbucket is final, and the forge says so beforehand.
  const closeIsFinal = actions?.reopen.block === "unsupported";
  // A second press confirms what the first one showed, never something that
  // changed in between. A hold takes the first press back as well: what is there
  // once it ends was read again, and may have changed twice (ADR-322).
  const step = useTwoStep<"merge" | "close">(
    JSON.stringify([
      [pr.head_sha, pr.state, pr.base_branch, moved, doubt],
      [actions !== null, method, block, closeIsFinal, reviews !== null],
      [settling, acting, error !== null],
    ]),
  );

  const press = usePress();
  const about = (what: string) =>
    JSON.stringify([what, pr.number, pr.head_sha, pr.state, pr.base_branch]);

  // Nothing is offered for a state nobody has read; the page says when that failed.
  if (doubt) {
    return doubt === "reading" ? (
      <p className="q-pr-why" role="status">
        {t("actions.reading")}
      </p>
    ) : null;
  }
  if (pr.state === "merged") return null;
  if (error) {
    return (
      <p className="q-pr-why">
        {t("actions.failed")}{" "}
        <button type="button" className="q-link" onClick={onRetry}>
          {t("common:retry")}
        </button>
      </p>
    );
  }
  if (!actions) {
    return (
      <LoadingState label={t("actions.loading")}>
        <Skeleton shape="block" height={28} />
      </LoadingState>
    );
  }
  if (moved) {
    return (
      <p className="q-pr-why" role="status">
        {t("actions.moved")}{" "}
        <button type="button" className="q-link" onClick={onReload}>
          {t("actions.reload")}
        </button>
      </p>
    );
  }

  const busy = settling || acting !== null;
  const cancel = (
    <button type="button" className="q-btn ghost" {...step.cancel}>
      {t("common:cancel")}
    </button>
  );
  const button = (
    support: ForgeActionSupport,
    action: ForgePrAction,
    words: [idle: string, working: string],
  ): ReactNode =>
    support.block === "not_applicable" ? null : (
      <ActButton
        className="q-btn secondary"
        busy={acting === actingName(action)}
        disabled={busy || !support.available}
        aria-describedby={support.available ? undefined : why}
        {...press.button(about(action.type), { onClick: () => onAct(action) })}
      >
        <SwapLabel on={acting === actingName(action) ? 1 : 0} labels={words} />
      </ActButton>
    );

  const canMerge = block !== "not_applicable";
  return (
    <div className="q-pr-acts">
      {canMerge ? (
        <>
          {actions.merge_methods.length > 1 && method ? (
            <ChipSelect
              block
              label={t("actions.methodLabel")}
              value={method}
              options={actions.merge_methods.map((value) => ({
                value,
                label: mergeMethodLabel(value),
              }))}
              onChange={(value) => setPicked(value as ForgeMergeMethod)}
            />
          ) : null}
          <div className="q-pr-act-row">
            <ActButton
              className="q-btn primary"
              busy={acting === "merge"}
              disabled={busy || block !== null || reviews !== null || !method}
              {...press.button(
                // Not whether it asks: `useTwoStep` ignores a press from before
                // that by itself, and nothing changed that has to be said.
                about(`merge ${method}`),
                step.button("merge", () => method && onAct({ type: "merge", method })),
              )}
              {...(reviews ? { "aria-describedby": whyReviews } : {})}
              {...(block === null ? {} : { "aria-describedby": why })}
            >
              <SwapLabel
                on={acting === "merge" ? 2 : step.armed === "merge" ? 1 : 0}
                labels={[
                  method ? mergeMethodLabel(method) : t("side.merge"),
                  t("actions.confirmMerge"),
                  t("actions.merging"),
                ]}
              />
            </ActButton>
            {step.armed === "merge" ? cancel : null}
          </div>
          <TwoStepNote id={step.noteId("merge")} className="q-pr-why">
            {step.armed === "merge" && method
              ? t(`actions.confirm.${method}`, { number: pr.number, base: pr.base_branch })
              : null}
          </TwoStepNote>
          {reviews ? <PartialReviews id={whyReviews} words="held" {...reviews} /> : null}
        </>
      ) : null}
      <div className="q-pr-act-row">
        {button(actions.mark_ready, { type: "mark_ready" }, [
          t("actions.markReady"),
          t("actions.markingReady"),
        ])}
        {pr.state === "closed"
          ? button(actions.reopen, { type: "reopen" }, [
              t("actions.reopen"),
              t("actions.reopening"),
            ])
          : null}
        {actions.close.block === "not_applicable" ? null : (
          <ActButton
            className={step.armed === "close" ? "q-btn danger" : "q-btn ghost"}
            busy={acting === "close"}
            disabled={busy || !actions.close.available}
            {...press.button(
              about("close"),
              closeIsFinal
                ? step.button("close", () => onAct({ type: "close" }))
                : { onClick: () => onAct({ type: "close" }) },
            )}
            {...(actions.close.available ? {} : { "aria-describedby": why })}
          >
            <SwapLabel
              on={acting === "close" ? 1 : step.armed === "close" ? 2 : 0}
              labels={[
                t("actions.close"),
                t("actions.closing"),
                ...(closeIsFinal ? [t("actions.confirmClose")] : []),
              ]}
            />
          </ActButton>
        )}
        {step.armed === "close" ? cancel : null}
      </div>
      <TwoStepNote id={step.noteId("close")} className="q-pr-why">
        {step.armed === "close"
          ? t("actions.closeIsFinal", { forge: forgeLabel(pr.repo.forge) })
          : null}
      </TwoStepNote>
      <BlockReasons
        id={why}
        pr={pr}
        blocks={[
          canMerge ? block : null,
          actions.mark_ready.block,
          pr.state === "closed" ? actions.reopen.block : null,
          actions.close.block,
        ]}
      />
    </div>
  );
}

/** Approve and Request changes, in the comment box's footer. */
export function ReviewButtons({
  actions,
  acting,
  disabled,
  head,
  body,
  why,
  onAct,
}: {
  actions: ForgePrActions;
  acting: ActingOn;
  disabled: boolean;
  /** The commit on screen, which the review is of. */
  head: string | null;
  /** The comment box's text, sent as the review's. */
  body: string;
  /** The id of the line that says why one is unavailable. */
  why: string;
  onAct: (action: ForgePrAction) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const press = usePress();
  const about = JSON.stringify([head, body]);
  const { approve, request_changes: request } = actions;
  if (approve.block === "not_applicable") return null;
  const needsBody = request.available && body === "";
  return (
    <>
      <ActButton
        className="q-btn ghost"
        busy={acting === "request_changes"}
        disabled={disabled || acting !== null || !request.available || needsBody}
        aria-describedby={request.available && !needsBody ? undefined : why}
        {...press.button(about, {
          onClick: () => onAct({ type: "review", verdict: "request_changes", body }),
        })}
      >
        <SwapLabel
          on={acting === "request_changes" ? 1 : 0}
          labels={[t("actions.requestChanges"), t("actions.requesting")]}
        />
      </ActButton>
      <ActButton
        className="q-btn secondary"
        busy={acting === "approve"}
        disabled={disabled || acting !== null || !approve.available}
        aria-describedby={approve.available ? undefined : why}
        {...press.button(about, {
          onClick: () => onAct({ type: "review", verdict: "approve", body }),
        })}
      >
        <SwapLabel
          on={acting === "approve" ? 1 : 0}
          labels={[t("actions.approve"), t("actions.approving")]}
        />
      </ActButton>
    </>
  );
}
