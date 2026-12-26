import { Fragment, useState } from "react";
import { useTranslation } from "react-i18next";

import type { ForgeFileDiff } from "@/gen";
import type { PatchRow } from "../store";
import { type DraftComment, isAt, type ReviewDraft } from "./draftReview";
import "./discussion.css";

const focusOnMount = (element: HTMLElement | null) => element?.focus();

function LineEditor({
  label,
  body,
  onSave,
  onClose,
}: {
  label: string;
  body: string;
  onSave: (body: string) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const [draft, setDraft] = useState(body);
  const save = () => {
    if (draft.trim() === "") return;
    onSave(draft);
    onClose();
  };
  return (
    <div className="q-cmt-reply">
      <textarea
        className="q-input"
        rows={3}
        ref={focusOnMount}
        aria-label={label}
        placeholder={label}
        value={draft}
        onChange={(event) => setDraft(event.target.value)}
        onKeyDown={(event) => {
          if (
            event.key === "Enter" &&
            (event.metaKey || event.ctrlKey) &&
            !event.nativeEvent.isComposing
          ) {
            event.preventDefault();
            save();
          }
        }}
      />
      <div className="q-cmt-a">
        <button
          type="button"
          className="q-btn primary"
          disabled={draft.trim() === ""}
          onClick={save}
        >
          {t(body === "" ? "discussion.addToReview" : "common:save")}
        </button>
        <button type="button" className="q-btn ghost" onClick={onClose}>
          {t("common:cancel")}
        </button>
      </div>
    </div>
  );
}

function DraftedComment({ draft, comment }: { draft: ReviewDraft; comment: DraftComment }) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const [editing, setEditing] = useState(false);
  if (editing) {
    return (
      <LineEditor
        label={t("discussion.commentText")}
        body={comment.body}
        onSave={(body) => draft.edit(comment.id, body)}
        onClose={() => setEditing(false)}
      />
    );
  }
  return (
    <div className="q-dsc-drafted">
      <span className="q-faint">{t("discussion.draft")}</span>
      <p>{comment.body}</p>
      <div className="q-cmt-a">
        <button type="button" className="q-btn ghost" onClick={() => setEditing(true)}>
          {t("common:edit")}
        </button>
        <button type="button" className="q-btn ghost" onClick={() => draft.remove(comment.id)}>
          {t("common:remove")}
        </button>
      </div>
    </div>
  );
}

/** One file's diff. With a `head`, its lines take comments for the review. */
export function DiffLines({
  file,
  rows,
  draft,
  head,
}: {
  file: ForgeFileDiff;
  rows: PatchRow[];
  draft: ReviewDraft;
  /** The commit on screen, or null where no review can be submitted. */
  head: string | null;
}) {
  const { t } = useTranslation("pullRequests");
  const [writing, setWriting] = useState<string | null>(null);
  const drafted = draft.review.comments.filter((comment) => comment.path === file.path);
  return (
    <div className="q-hunk" style={{ font: "12px/18px var(--mono)", background: "var(--bg-sunk)" }}>
      {rows.map((row) => {
        if (row.kind === "hunk") {
          return (
            <div className="hh" key={`hunk:${row.text}`}>
              {row.text}
            </div>
          );
        }
        const key = `${row.oldLine ?? ""}:${row.newLine ?? ""}`;
        const line = row.newLine ?? row.oldLine;
        const label = t("discussion.commentOnLine", { line });
        const here = drafted.filter((comment) => isAt(comment, row));
        return (
          <Fragment key={key}>
            <div className={row.kind === "add" ? "q-ln a" : row.kind === "del" ? "q-ln d" : "q-ln"}>
              {head ? (
                <button
                  type="button"
                  className="n q-dsc-line"
                  aria-label={label}
                  aria-expanded={writing === key}
                  onClick={() => setWriting(key)}
                >
                  {line}
                </button>
              ) : (
                <span className="n">{line}</span>
              )}
              <span className="sg" aria-hidden>
                {row.kind === "add" ? "+" : row.kind === "del" ? "−" : " "}
              </span>
              <span className="q-cx">{row.text || " "}</span>
            </div>
            {here.length > 0 || writing === key ? (
              <div className="q-dsc-at-line">
                {here.map((comment) => (
                  <DraftedComment key={comment.id} draft={draft} comment={comment} />
                ))}
                {writing === key && head ? (
                  <LineEditor
                    label={label}
                    body=""
                    onSave={(body) =>
                      draft.add({
                        path: file.path,
                        previousPath: file.previous_path,
                        oldLine: row.oldLine,
                        newLine: row.newLine,
                        line: row.text,
                        head,
                        body,
                      })
                    }
                    onClose={() => setWriting(null)}
                  />
                ) : null}
              </div>
            ) : null}
          </Fragment>
        );
      })}
    </div>
  );
}
