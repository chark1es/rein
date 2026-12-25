import { type KeyboardEvent, type ReactNode, useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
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
}: {
  id?: string;
  blocks: (ForgeActionBlock | null)[];
  pr: ForgePrSummary;
}) {
  const words = { forge: forgeLabel(pr.repo.forge), base: pr.base_branch };
  const reasons = [...new Set(blocks.map((block) => blockReason(block, words)))].filter(
    (reason) => reason !== null,
  );
  if (reasons.length === 0) return null;
  return (
    <p id={id} className="q-pr-why">
      {reasons.join(" ")}
    </p>
  );
}

/**
 * Merge, mark ready, close and reopen, at the top of the side column.
 *
 * A merge takes a second click in the same place, which says what it does; so
 * does a close that the forge cannot undo. What is unavailable stays visible,
 * disabled, with its reason in words (a phone has no tooltip).
 */
export function PrActionsPanel({
  pr,
  actions,
  checks,
  error,
  moved,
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
  /** The pull request has commits this page does not show. */
  moved: boolean;
  acting: ActingOn;
  onAct: (action: ForgePrAction) => void;
  onReload: () => void;
  onRetry: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const why = useId();
  const [picked, setPicked] = useState<ForgeMergeMethod | null>(null);
  const [armed, setArmed] = useState<"merge" | "close" | null>(null);
  const block = actions ? mergeBlock(actions, checks) : null;
  const method =
    picked && actions?.merge_methods.includes(picked) ? picked : actions?.merge_methods[0];
  // A second click confirms what the first one showed, never something that
  // changed in between.
  const shown = JSON.stringify([pr.head_sha, pr.state, method, block, moved]);
  useEffect(() => {
    void shown;
    setArmed(null);
  }, [shown]);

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

  const busy = acting !== null;
  const disarm = (event: KeyboardEvent) => {
    if (event.key !== "Escape" || armed === null) return;
    event.stopPropagation();
    setArmed(null);
  };
  /** The first click asks, the second sends; a double click is one click. */
  const press = (kind: "merge" | "close", clicks: number, send: () => void) => {
    if (clicks > 1) return;
    if (armed !== kind) {
      setArmed(kind);
      return;
    }
    setArmed(null);
    send();
  };
  const cancel = (
    <button type="button" className="q-btn ghost" onClick={() => setArmed(null)}>
      {t("common:cancel")}
    </button>
  );
  const button = (
    support: ForgeActionSupport,
    action: ForgePrAction,
    words: [idle: string, working: string],
  ): ReactNode =>
    support.block === "not_applicable" ? null : (
      <button
        type="button"
        className="q-btn secondary"
        disabled={busy || !support.available}
        aria-describedby={support.available ? undefined : why}
        onClick={() => onAct(action)}
      >
        {acting === actingName(action) ? words[1] : words[0]}
      </button>
    );

  const canMerge = block !== "not_applicable";
  // Declining on Bitbucket is final, and the forge says so beforehand.
  const closeIsFinal = actions.reopen.block === "unsupported";
  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: Escape takes back the first click of the buttons inside.
    <div className="q-pr-acts" onKeyDown={disarm}>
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
            <button
              type="button"
              className="q-btn primary"
              disabled={busy || block !== null || !method}
              aria-describedby={block === null ? undefined : why}
              onClick={(event) =>
                method && press("merge", event.detail, () => onAct({ type: "merge", method }))
              }
            >
              {acting === "merge"
                ? t("actions.merging")
                : armed === "merge"
                  ? t("actions.confirmMerge")
                  : method
                    ? mergeMethodLabel(method)
                    : t("side.merge")}
            </button>
            {armed === "merge" ? cancel : null}
          </div>
          {armed === "merge" && method ? (
            <p className="q-pr-why" role="status">
              {t(`actions.confirm.${method}`, { number: pr.number, base: pr.base_branch })}
            </p>
          ) : null}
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
          <button
            type="button"
            className={armed === "close" ? "q-btn danger" : "q-btn ghost"}
            disabled={busy || !actions.close.available}
            aria-describedby={actions.close.available ? undefined : why}
            onClick={(event) =>
              closeIsFinal
                ? press("close", event.detail, () => onAct({ type: "close" }))
                : onAct({ type: "close" })
            }
          >
            {acting === "close"
              ? t("actions.closing")
              : armed === "close"
                ? t("actions.confirmClose")
                : t("actions.close")}
          </button>
        )}
        {armed === "close" ? cancel : null}
      </div>
      {armed === "close" ? (
        <p className="q-pr-why" role="status">
          {t("actions.closeIsFinal", { forge: forgeLabel(pr.repo.forge) })}
        </p>
      ) : null}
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
  body,
  why,
  onAct,
}: {
  actions: ForgePrActions;
  acting: ActingOn;
  disabled: boolean;
  /** The comment box's text, sent as the review's. */
  body: string;
  /** The id of the line that says why one is unavailable. */
  why: string;
  onAct: (action: ForgePrAction) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const { approve, request_changes: request } = actions;
  if (approve.block === "not_applicable") return null;
  const needsBody = request.available && body === "";
  return (
    <>
      <button
        type="button"
        className="q-btn ghost"
        disabled={disabled || acting !== null || !request.available || needsBody}
        title={needsBody ? t("actions.requestNeedsBody") : undefined}
        aria-describedby={request.available ? undefined : why}
        onClick={() => onAct({ type: "review", verdict: "request_changes", body })}
      >
        {acting === "request_changes" ? t("actions.requesting") : t("actions.requestChanges")}
      </button>
      <button
        type="button"
        className="q-btn secondary"
        disabled={disabled || acting !== null || !approve.available}
        aria-describedby={approve.available ? undefined : why}
        onClick={() => onAct({ type: "review", verdict: "approve", body })}
      >
        {acting === "approve" ? t("actions.approving") : t("actions.approve")}
      </button>
    </>
  );
}
