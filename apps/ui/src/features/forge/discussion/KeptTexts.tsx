import { useEffect, useReducer, useState } from "react";
import { useTranslation } from "react-i18next";

import type { ForgeRepoRef } from "@/gen";
import { formDrafts } from "@/lib/sideDrafts";
import { commentDraftsIn, dropCommentDraft, onCommentDrafts } from "../commentDrafts";
import { SwapLabel } from "../SwapLabel";
import { type DraftComment, onReviews, reviewsIn, unclaimedReviews } from "./draftReview";
import { type KeptLine, keptEdits, keptLines, prScope } from "./keptText";
import "./discussion.css";

/** Something typed on a pull request that the forge does not have. */
export type KeptText = {
  key: string;
  text: string;
  discard: () => void;
} & (
  | { kind: "line"; line: KeptLine }
  | { kind: "drafted"; comment: DraftComment }
  | { kind: "reply"; thread: string }
  | { kind: "edit"; subject: string }
  | { kind: "comment" | "summary" }
);

/**
 * Where it belongs: on the page, in a file that is not loaded, in a part that
 * could not be read, or nowhere any more.
 */
export type KeptPlace = "here" | "later" | "unread" | "gone";

function keptIn(account: string | null, repo: ForgeRepoRef, number: number | null): KeptText[] {
  const scope = prScope(account, repo, number);
  const keyed = (parts: readonly string[]) => JSON.stringify(parts);
  return [
    ...keptLines(scope).map(
      ({ line, text }): KeptText => ({
        key: keyed(line.parts),
        kind: "line",
        line,
        text,
        discard: () => formDrafts.write(line.parts, null),
      }),
    ),
    ...reviewsIn(account, repo, number).flatMap(({ key, review, remove, clearSummary }) => [
      ...review.comments.map(
        (comment): KeptText => ({
          key: `${key} ${comment.id}`,
          kind: "drafted",
          comment,
          text: comment.body,
          discard: () => remove(comment.id),
        }),
      ),
      {
        key: `${key} summary`,
        kind: "summary",
        text: review.summary,
        discard: clearSummary,
      } as const,
    ]),
    ...commentDraftsIn(account, repo, number).map(
      ({ parts, thread, text }): KeptText => ({
        key: keyed(parts),
        ...(thread === "" ? { kind: "comment" as const } : { kind: "reply" as const, thread }),
        text,
        discard: () => dropCommentDraft(parts),
      }),
    ),
    ...keptEdits(scope).map(
      ({ parts, subject, text }): KeptText => ({
        key: keyed(parts),
        kind: "edit",
        subject,
        text,
        discard: () => formDrafts.write(parts, null),
      }),
    ),
  ].filter((item) => item.text.trim() !== "");
}

/**
 * Words that have no place on the page: what they were typed for is gone, or
 * may not be read any more. They are shown to copy or discard, and are never
 * put anywhere else by themselves.
 */
export function KeptTexts({
  account,
  repo,
  number,
  placeOf,
  onOpenFile,
}: {
  account: string | null;
  repo: ForgeRepoRef;
  /** Null for everything typed in the repository. */
  number: number | null;
  /**
   * Leaves out what is in its place. Without it everything is listed, and
   * nothing but the words: not even a path, for a page that may not show the
   * repository.
   */
  placeOf?: (item: KeptText) => KeptPlace;
  onOpenFile?: (path: string) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const [, changed] = useReducer((count: number) => count + 1, 0);
  useEffect(() => {
    const stops = [formDrafts.subscribe(changed), onCommentDrafts(changed), onReviews(changed)];
    return () => {
      for (const stop of stops) stop();
    };
  }, []);
  const items = keptIn(account, repo, number)
    .map((item) => ({ item, at: placeOf?.(item) ?? null }))
    .filter(({ at }) => at !== "here");
  const unclaimed = account === null ? [] : unclaimedReviews(repo, number);
  if (items.length === 0 && unclaimed.length === 0) return null;
  return (
    <section className="q-dsc-kept" aria-label={t("kept.title")}>
      <h3>{t("kept.title")}</h3>
      {placeOf ? null : <p className="q-muted">{t("kept.refused")}</p>}
      {unclaimed.length > 0 && account !== null ? (
        // Its words stay out of sight until somebody says whose they are.
        <p>
          {t("kept.unclaimed")}{" "}
          <button
            type="button"
            className="q-link"
            onClick={() => {
              for (const { claim } of unclaimed) claim(account);
            }}
          >
            {t("kept.claim")}
          </button>
        </p>
      ) : null}
      <ul>
        {items.map(({ item, at }) => {
          const spot =
            item.kind === "line" ? item.line : item.kind === "drafted" ? item.comment : null;
          return (
            <li key={item.key}>
              <div className="q-dsc-where">
                <span className={spot && at ? "q-mono" : undefined}>
                  {spot && at
                    ? `${spot.path}:${spot.newLine ?? spot.oldLine ?? ""}`
                    : t(`kept.kind.${item.kind === "drafted" ? "line" : item.kind}`)}
                </span>
                {at && at !== "here" ? <span className="q-faint">{t(`kept.${at}`)}</span> : null}
                {spot && at === "later" && onOpenFile ? (
                  <button type="button" className="q-link" onClick={() => onOpenFile(spot.path)}>
                    {t("kept.open")}
                  </button>
                ) : null}
              </div>
              <p>{item.text}</p>
              <div className="q-cmt-a">
                <CopyText text={item.text} />
                <button type="button" className="q-btn ghost" onClick={item.discard}>
                  {t("kept.discard")}
                </button>
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
}

function CopyText({ text }: { text: string }) {
  const { t } = useTranslation("common");
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      className="q-btn ghost"
      onClick={() => {
        // Without the clipboard the words can still be selected.
        void navigator.clipboard?.writeText(text).then(
          () => setCopied(true),
          () => setCopied(false),
        );
      }}
    >
      <SwapLabel on={copied ? 1 : 0} labels={[t("copy"), t("copied")]} />
    </button>
  );
}
