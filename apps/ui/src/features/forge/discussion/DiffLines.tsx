import { Fragment, memo, useCallback, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import type { ForgeFileDiff } from "@/gen";
import type { PatchRow } from "../store";
import { useReturnFocus } from "../useReturnFocus";
import { type DraftComment, type DraftLines, isAt } from "./draftReview";
import { LINE_PAGE, type LineRange, mountedRanges } from "./linePages";
import "./discussion.css";

const focusOnMount = (element: HTMLElement | null) => element?.focus();

function LineEditor({
  label,
  body,
  held = false,
  onSave,
  onClose,
}: {
  label: string;
  body: string;
  /** The lines are being replaced, so nothing can be written on one now. */
  held?: boolean;
  onSave: (body: string) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const [draft, setDraft] = useState(body);
  const save = () => {
    if (held || draft.trim() === "") return;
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
          disabled={held || draft.trim() === ""}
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

function DraftedComment({ draft, comment }: { draft: DraftLines; comment: DraftComment }) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const [editing, setEditing] = useState(false);
  const opener = useReturnFocus(editing);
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
        <button ref={opener} type="button" className="q-btn ghost" onClick={() => setEditing(true)}>
          {t("common:edit")}
        </button>
        <button type="button" className="q-btn ghost" onClick={() => draft.remove(comment.id)}>
          {t("common:remove")}
        </button>
      </div>
    </div>
  );
}

const lineKey = (row: PatchRow) => `${row.oldLine ?? ""}:${row.newLine ?? ""}`;

/** One line of code. It redraws only when its own editor opens or closes. */
const Line = memo(function Line({
  row,
  writable,
  writing,
  onWrite,
}: {
  row: PatchRow;
  /** Its number opens a comment. */
  writable: boolean;
  writing: boolean;
  onWrite: (key: string) => void;
}) {
  const { t } = useTranslation("pullRequests");
  const line = row.newLine ?? row.oldLine;
  const key = lineKey(row);
  return (
    <div className={row.kind === "add" ? "q-ln a" : row.kind === "del" ? "q-ln d" : "q-ln"}>
      {writable ? (
        <button
          type="button"
          className="n q-dsc-line"
          data-line={key}
          aria-label={t("discussion.commentOnLine", { line })}
          aria-expanded={writing}
          onClick={() => onWrite(key)}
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
  );
});

/**
 * One file's diff. With a `head`, its lines take comments for the review. A
 * long one mounts a page of lines at a time; a drafted comment past it is
 * always there, with the lines around it.
 */
export function DiffLines({
  file,
  rows,
  drafted,
  draft,
  head,
  held = false,
}: {
  file: ForgeFileDiff;
  rows: PatchRow[];
  /** The comments drafted on this file. */
  drafted: readonly DraftComment[];
  draft: DraftLines;
  /** The commit on screen, or null where no review can be submitted. */
  head: string | null;
  /** The lines of a newer commit are on their way: no comment is added until then. */
  held?: boolean;
}) {
  const { t } = useTranslation("pullRequests");
  const [writing, setWriting] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<LineRange[]>([]);
  const box = useRef<HTMLDivElement>(null);
  const write = useCallback((key: string) => setWriting(key), []);

  const at = (index: number) => rows[index] as PatchRow;
  const pinned = rows.flatMap((row, index) =>
    index >= LINE_PAGE &&
    row.kind !== "hunk" &&
    (lineKey(row) === writing || drafted.some((comment) => isAt(comment, row)))
      ? [index]
      : [],
  );
  const ranges = mountedRanges(rows.length, expanded, pinned);

  const closeEditor = (key: string) => {
    setWriting(null);
    // The editor goes away with the focus in it: back to the line it was for.
    box.current?.querySelector<HTMLElement>(`[data-line="${key}"]`)?.focus({ preventScroll: true });
  };
  const more = (start: number, end: number) => (
    // Named by its end: it stays the same button, and keeps the focus, while
    // the lines it adds come in above it.
    <div key={`more:${end}`} className="q-dsc-more">
      <button
        type="button"
        className="q-btn ghost"
        onClick={(event) => {
          // The last press takes the button away.
          if (end - start <= LINE_PAGE && document.activeElement === event.currentTarget) {
            box.current?.focus({ preventScroll: true });
          }
          setExpanded((current) => [...current, [start, Math.min(end, start + LINE_PAGE)]]);
        }}
      >
        {t("files.showMore", { count: end - start })}
      </button>
    </div>
  );

  const line = (index: number) => {
    const row = at(index);
    if (row.kind === "hunk") {
      return (
        <div className="hh" key={`hunk:${index}`}>
          {row.text}
        </div>
      );
    }
    const key = lineKey(row);
    const here = drafted.filter((comment) => isAt(comment, row));
    return (
      <Fragment key={key}>
        <Line row={row} writable={head !== null} writing={writing === key} onWrite={write} />
        {here.length > 0 || writing === key ? (
          <div className="q-dsc-at-line">
            {here.map((comment) => (
              <DraftedComment key={comment.id} draft={draft} comment={comment} />
            ))}
            {writing === key ? (
              <LineEditor
                label={t("discussion.commentOnLine", { line: row.newLine ?? row.oldLine })}
                body=""
                held={held || head === null}
                onSave={(body) => {
                  if (!head) return;
                  draft.add({
                    path: file.path,
                    previousPath: file.previous_path,
                    oldLine: row.oldLine,
                    newLine: row.newLine,
                    line: row.text,
                    head,
                    body,
                  });
                }}
                onClose={() => closeEditor(key)}
              />
            ) : null}
          </div>
        ) : null}
      </Fragment>
    );
  };

  let shown = 0;
  return (
    <div
      ref={box}
      className="q-hunk q-dsc-lines"
      tabIndex={-1}
      style={{ font: "12px/18px var(--mono)", background: "var(--bg-sunk)" }}
    >
      {ranges.flatMap(([start, end]) => {
        const gap = start > shown ? [more(shown, start)] : [];
        shown = end;
        return [...gap, ...Array.from({ length: end - start }, (_, index) => line(start + index))];
      })}
      {shown < rows.length ? more(shown, rows.length) : null}
    </div>
  );
}
