import { Fragment, memo, useCallback, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import type { ForgeFileDiff } from "@/gen";
import { useFormDraft } from "@/hooks/use-form-draft";
import type { FormDraft } from "@/lib/sideDrafts";
import type { PatchRow } from "../store";
import { useReturnFocus } from "../useReturnFocus";
import { type DraftComment, type DraftLines, sitsOn } from "./draftReview";
import { aboutLine, isOnRow, type KeptLine, type LineAt, lineDraft, NEW } from "./keptText";
import { LINE_PAGE, type LineRange, mountedRanges } from "./linePages";
import "./discussion.css";

const focusOnMount = (element: HTMLElement | null) => element?.focus();

function LineEditor({
  parts,
  about,
  focus,
  label,
  body,
  held = false,
  onFocus,
  onSave,
  onClose,
}: {
  /** Where the typed text is kept until it is saved or cancelled. */
  parts: readonly string[];
  /** What finds its line again. */
  about: FormDraft;
  /** The person opened it. One that comes back with its text takes no focus. */
  focus: boolean;
  label: string;
  body: string;
  /** The lines are being replaced, so nothing can be written on one now. */
  held?: boolean;
  onFocus?: () => void;
  /** False when this device could not store it, and `forNow` did not say to go on. */
  onSave: (body: string, forNow: boolean) => boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const kept = useFormDraft(parts);
  const [refused, setRefused] = useState(false);
  const refusedId = useId();
  const draft = kept.typed.text ?? body;
  const setDraft = (next: string) => {
    if (next === body) kept.clear();
    else kept.type({ ...about, text: next });
  };
  const save = (forNow = false) => {
    if (held || draft.trim() === "") return;
    // In the review first: the words are never in neither place.
    const sent = kept.read();
    if (!onSave(draft, forNow)) {
      setRefused(true);
      return;
    }
    kept.clear(sent);
    onClose();
  };
  return (
    <div className="q-cmt-reply">
      <textarea
        className="q-input"
        rows={3}
        ref={focus ? focusOnMount : undefined}
        onFocus={onFocus}
        aria-label={label}
        aria-describedby={refused ? refusedId : undefined}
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
      {refused ? (
        <p id={refusedId} className="q-field-error q-dsc-note" role="alert">
          {t("discussion.notStored")}
        </p>
      ) : null}
      <div className="q-cmt-a">
        <button
          type="button"
          className="q-btn primary"
          disabled={held || draft.trim() === ""}
          onClick={() => save()}
        >
          {t(body === "" ? "discussion.addToReview" : "common:save")}
        </button>
        {refused ? (
          <button
            type="button"
            className="q-btn secondary"
            disabled={held || draft.trim() === ""}
            onClick={() => save(true)}
          >
            {t("discussion.keepForNow")}
          </button>
        ) : null}
        <button
          type="button"
          className="q-btn ghost"
          onClick={() => {
            kept.clear();
            onClose();
          }}
        >
          {t("common:cancel")}
        </button>
      </div>
    </div>
  );
}

function DraftedComment({
  scope,
  draft,
  comment,
  at,
  line,
  kept,
}: {
  scope: readonly string[];
  draft: DraftLines;
  comment: DraftComment;
  /** The row it is shown on, which may be of a later commit than the comment. */
  at: LineAt;
  line: string;
  /** A change to it that was typed on this very row and not saved. */
  kept: KeptLine | undefined;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const [pressed, setEditing] = useState(false);
  const editing = pressed || kept !== undefined;
  const opener = useReturnFocus(editing);
  if (editing) {
    return (
      <LineEditor
        parts={kept?.parts ?? lineDraft(scope, at, comment.id)}
        about={aboutLine(at, line)}
        focus={pressed}
        label={t("discussion.commentText")}
        body={comment.body}
        onSave={(body, forNow) => draft.edit(comment.id, body, forNow)}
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
  scope,
  unfinished,
  head,
  writable,
  held = false,
}: {
  file: ForgeFileDiff;
  rows: PatchRow[];
  /** The comments drafted on this file. */
  drafted: readonly DraftComment[];
  draft: DraftLines;
  /** The pull request and the account, for what is typed here. */
  scope: readonly string[];
  /** Comments typed on this file and not finished; each shows on its own line only. */
  unfinished: readonly KeptLine[];
  /** The commit these lines are of. */
  head: string | null;
  /** The account can submit a review here. */
  writable: boolean;
  /** The lines of a newer commit are on their way: no comment is added until then. */
  held?: boolean;
}) {
  const { t } = useTranslation("pullRequests");
  const [writing, setWriting] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<LineRange[]>([]);
  const box = useRef<HTMLDivElement>(null);
  const write = useCallback((key: string) => setWriting(key), []);

  const at = (index: number) => rows[index] as PatchRow;
  const keptOn = (row: PatchRow, what: string = NEW) =>
    unfinished.find((line) => line.what === what && isOnRow(line, row));
  const pinned = rows.flatMap((row, index) =>
    index >= LINE_PAGE &&
    row.kind !== "hunk" &&
    (lineKey(row) === writing ||
      drafted.some((comment) => sitsOn(comment, row, head)) ||
      keptOn(row) !== undefined)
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
    const here = drafted.filter((comment) => sitsOn(comment, row, head));
    const kept = keptOn(row);
    const spot = { path: file.path, head: head ?? "", oldLine: row.oldLine, newLine: row.newLine };
    const open = kept !== undefined || (writing === key && head !== null);
    return (
      <Fragment key={key}>
        <Line row={row} writable={writable && head !== null} writing={open} onWrite={write} />
        {here.length > 0 || open ? (
          <div className="q-dsc-at-line">
            {here.map((comment) => (
              <DraftedComment
                key={comment.id}
                scope={scope}
                draft={draft}
                comment={comment}
                at={spot}
                line={row.text}
                kept={keptOn(row, comment.id)}
              />
            ))}
            {open ? (
              <LineEditor
                parts={kept?.parts ?? lineDraft(scope, spot)}
                about={aboutLine(spot, row.text)}
                focus={writing === key}
                // From here on it is the open one, also when it is emptied.
                onFocus={() => write(key)}
                label={t("discussion.commentOnLine", { line: row.newLine ?? row.oldLine })}
                body=""
                held={held || !writable || head === null}
                onSave={(body, forNow) =>
                  head !== null &&
                  draft.add(
                    {
                      path: file.path,
                      previousPath: file.previous_path,
                      oldLine: row.oldLine,
                      newLine: row.newLine,
                      line: row.text,
                      head,
                      body,
                    },
                    forNow,
                  )
                }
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
