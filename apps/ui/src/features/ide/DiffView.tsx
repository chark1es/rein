import type { TFunction } from "i18next";
import {
  FileDiffIcon,
  FileTextIcon,
  MessageSquareIcon,
  PilcrowIcon,
  RefreshCwIcon,
  TriangleAlertIcon,
} from "lucide-react";
import {
  type KeyboardEvent,
  memo,
  type ReactNode,
  type RefObject,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Trans, useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { HeldButton, Tip } from "@/components/ui/tooltip";
import type {
  FsDiff,
  FsDiffCommitList,
  FsDiffFile,
  FsDiffFiles,
  FsTurnChanges,
  GitFileStatus,
  HarnessKind,
  HostId,
  ProtoError,
  ThreadId,
} from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { useIsPhone } from "@/hooks/use-media-query";
import { harnessLabel, harnessSeed } from "@/lib/entities";
import { absoluteTime } from "@/lib/format";
import { formatNumber, i18n } from "@/lib/i18n";
import { isImeKey } from "@/lib/softwareKeyboard";
import { mayHoldSecret } from "@/lib/store/cache/secretWork";
import { cn } from "@/lib/utils";
import {
  collapseDiff,
  computeDiff,
  type DiffLine,
  type DiffRow as DiffRowData,
  diffStats,
  sideLines,
} from "./diff";
import { diffBaseline, diffSummary } from "./diffNotes";
import { LINE_PAGE } from "./diffPages";
import { renderTokens, type Token, useDiffTokens } from "./highlight";
import {
  addReviewComment,
  commentRange,
  deleteReviewComment,
  editReviewComment,
  followQuote,
  lineIndex,
  moveReviewComments,
  type ReviewComment,
  type ReviewPlace,
  type ReviewQuote,
  readReviewDraft,
  updateReviewComment,
  useReviewComments,
  useReviewDraft,
  useReviewDraftText,
  useReviewEdit,
} from "./reviewComments";
import { type DiffSource, describeSource, diffScopeKey, resolvedAgainst } from "./sources";
import { setHideWhitespace, useHideWhitespace } from "./whitespace";

type DiffViewProps = {
  path: string | null;
  source: DiffSource;
  diff: FsDiff | null;
  loading: boolean;
  error: ProtoError | null;
  changes: FsTurnChanges | null;
  /** The branch or commit range's file list; null for HEAD and turn scopes. */
  files: FsDiffFiles | null;
  filesLoading: boolean;
  filesError: ProtoError | null;
  commits: FsDiffCommitList | null;
  host: HostId | null;
  harness: HarnessKind | null;
  threadId: ThreadId | null;
  /** The computer the thread is on, as its review comments are filed (`ReviewComment.computer`). */
  computer?: string | null;
  /**
   * The daemon's label for the diff on screen ("vs main", "Commit 1a2b3c4"),
   * stored with a new comment so it can name its diff later.
   */
  scopeLabel: string | null;
  changeTitle: string | null;
  changeAt?: string | null;
  onSelectFile: (path: string) => void;
  onOpenFile: (path: string) => void;
  /** Puts the file back to the earlier side of the diff on screen. */
  onRevert: (diff: FsDiff) => void;
  onSendComments: (comments: ReviewComment[]) => void;
  /** A branch review has no base; the fallback is the uncommitted source. */
  onCompareHead: () => void;
  /** Re-read the branch or commit lists. */
  onRefresh: () => void;
};

const STATUS: Record<GitFileStatus, { letter: string; tone: string }> = {
  added: { letter: "A", tone: "q-add" },
  modified: { letter: "M", tone: "q-warn" },
  deleted: { letter: "D", tone: "q-del" },
  renamed: { letter: "R", tone: "q-warn" },
  untracked: { letter: "U", tone: "q-faint" },
  conflicted: { letter: "!", tone: "q-del" },
  type_changed: { letter: "T", tone: "q-warn" },
};

/** `+18 −4`, with each count written the active language's way. */
function counts(added: number, removed: number): string {
  return `+${formatNumber(added)} −${formatNumber(removed)}`;
}

/** A line number in prose ("Comment on line 1204"), without grouping. */
function lineNumber(value: number): string {
  return formatNumber(value, { useGrouping: false });
}

function splitPath(path: string): { dir: string; name: string } {
  const slash = path.lastIndexOf("/");
  return slash < 0
    ? { dir: "", name: path }
    : { dir: path.slice(0, slash + 1), name: path.slice(slash + 1) };
}

function fileTitle(file: FsDiffFile): string {
  const known = file.status in STATUS;
  const word = known ? i18n.t(`ide:files.status.${file.status}`) : file.status;
  const status = file.old_path
    ? i18n.t("ide:files.statusWas", { status: word, path: file.old_path })
    : word;
  const note = file.binary
    ? i18n.t("ide:files.binary")
    : file.counts_omitted
      ? i18n.t("ide:files.noCountsLong")
      : null;
  return [file.path, status, note].filter(Boolean).join(" · ");
}

/** A row of the diff with the index it is drawn at; `at` is the line it belongs to. */
type DrawnRow = { key: string; row: DiffRowData; visibleIndex: number | null; at: number };
type PlanItem = { type: "row"; entry: DrawnRow } | { type: "gap"; start: number; end: number };

type LineSelection = { anchor: number; focus: number };

/** Lines kept mounted either side of a commented or focused line past the pages. */
const MOUNT_WINDOW = 20;

/** The new comment's heading: "New lines 3–5 · branch vs main". */
function draftLabel(quote: ReviewQuote, source: string): string {
  const lines =
    quote.endLine === quote.startLine
      ? lineNumber(quote.startLine)
      : `${lineNumber(quote.startLine)}–${lineNumber(quote.endLine)}`;
  return quote.side === "new"
    ? i18n.t("ide:comments.newLines", { lines, source })
    : i18n.t("ide:comments.oldLines", { lines, source });
}

/** The box a comment is written in. It alone draws again for a letter typed. */
function CommentEditor({
  label,
  place,
  field,
  onText,
  onSubmit,
  onCancel,
}: {
  label: string;
  place: ReviewPlace;
  field: RefObject<HTMLTextAreaElement | null>;
  onText: (text: string) => void;
  onSubmit: () => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation(["ide", "common"]);
  const text = useReviewDraftText(place);
  const submit = () => {
    if (text.trim().length > 0) onSubmit();
  };
  return (
    <form
      className="q-review-note editing"
      aria-label={t("comments.newOn", { label })}
      onSubmit={(event) => {
        event.preventDefault();
        submit();
      }}
    >
      <div className="q-review-meta">{label}</div>
      <textarea
        ref={field}
        value={text}
        rows={2}
        aria-label={t("comments.field")}
        placeholder={t("comments.placeholder")}
        onChange={(event) => onText(event.target.value)}
        onKeyDown={(event) => {
          // An input method's own Enter or Escape neither adds nor drops a comment.
          if (isImeKey(event)) return;
          if (event.key === "Escape") {
            event.stopPropagation();
            onCancel();
          }
          if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
            event.preventDefault();
            submit();
          }
        }}
      />
      <div className="q-review-actions">
        <button type="button" className="q-btn ghost" onClick={onCancel}>
          {t("common:cancel")}
        </button>
        <button
          type="button"
          className="q-btn secondary"
          disabled={text.trim().length === 0}
          onClick={submit}
        >
          {t("comments.add")}
        </button>
      </div>
    </form>
  );
}

function CommentNote({
  comment,
  onEdit,
  onUpdate,
  onDelete,
}: {
  comment: ReviewComment;
  /** Changes the text being edited; null ends the edit. */
  onEdit: (text: string | null) => void;
  onUpdate: (text: string) => void;
  onDelete: () => void;
}) {
  const { t } = useTranslation(["ide", "common"]);
  // Held by the store, so it outlives a move of the note.
  const edit = useReviewEdit(comment.id);
  const editing = edit !== undefined;
  const text = edit ?? comment.text;
  const range =
    comment.startLine === comment.endLine
      ? t("comments.line", { line: lineNumber(comment.startLine) })
      : t("comments.range", {
          start: lineNumber(comment.startLine),
          end: lineNumber(comment.endLine),
        });
  return (
    <div className="q-review-note" role="note" aria-label={t("comments.on", { range })}>
      <div className="q-review-meta">
        <MessageSquareIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {range} · {describeSource(comment.source, comment.sourceLabel)}
      </div>
      {editing ? (
        <>
          <textarea
            value={text}
            rows={2}
            aria-label={t("comments.editField")}
            onChange={(event) => onEdit(event.target.value)}
            onKeyDown={(event) => {
              if (isImeKey(event)) return;
              if (event.key === "Escape") {
                event.stopPropagation();
                onEdit(null);
              }
              if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
                event.preventDefault();
                if (text.trim()) onUpdate(text);
                onEdit(null);
              }
            }}
          />
          <div className="q-review-actions">
            <button type="button" className="q-btn ghost" onClick={() => onEdit(null)}>
              {t("common:cancel")}
            </button>
            <button
              type="button"
              className="q-btn secondary"
              disabled={text.trim().length === 0}
              onClick={() => {
                onUpdate(text);
                onEdit(null);
              }}
            >
              {t("common:save")}
            </button>
          </div>
        </>
      ) : (
        <>
          <p className="q-review-text">{comment.text}</p>
          <div className="q-review-actions">
            <button type="button" className="q-btn ghost" onClick={onDelete}>
              {t("common:delete")}
            </button>
            <button type="button" className="q-btn ghost" onClick={() => onEdit(comment.text)}>
              {t("common:edit")}
            </button>
          </div>
        </>
      )}
    </div>
  );
}

/** What a line of the diff can ask for; one stable set serves every line. */
type LineActions = {
  mount: (at: number, node: HTMLButtonElement | null) => void;
  click: (at: number, extend: boolean) => void;
  focus: (at: number) => void;
  key: (at: number, event: KeyboardEvent) => void;
};

/**
 * One line of the diff. Memoised, with its place and flags as plain values:
 * moving between lines draws the two that changed, not the thousands mounted.
 */
const DiffRow = memo(function DiffRow({
  row,
  at,
  selected,
  reachable,
  wrap,
  tokens,
  t,
  actions,
}: {
  row: DiffLine;
  /** The line's index among the drawn ones. */
  at: number;
  selected: boolean;
  /** The one line Tab stops at. */
  reachable: boolean;
  /** A phone wraps long lines. */
  wrap: boolean;
  tokens: Token[] | undefined;
  /** The pane's own: a subscription in each of thousands of rows is not free. */
  t: TFunction<["ide", "common"]>;
  actions: LineActions;
}) {
  const number = row.newLine ?? row.oldLine ?? "";
  return (
    <button
      type="button"
      ref={(node) => actions.mount(at, node)}
      aria-pressed={selected}
      aria-label={
        row.text ? t("diff.line", { number, text: row.text }) : t("diff.blankLine", { number })
      }
      tabIndex={reachable ? 0 : -1}
      className={cn(
        "q-ln",
        row.kind === "added" && "a",
        row.kind === "removed" && "d",
        selected && "sel",
      )}
      onClick={(event) => actions.click(at, event.shiftKey)}
      onFocus={() => actions.focus(at)}
      onKeyDown={(event) => actions.key(at, event)}
    >
      {/* Both sides' numbers, as git and every review tool show them: one
          column would read 54, 47, 55 across a change. */}
      <span className="n" aria-hidden>
        {row.oldLine ?? ""}
      </span>
      <span className="n" aria-hidden>
        {row.newLine ?? ""}
      </span>
      <span className="sg" aria-hidden>
        {row.kind === "added" ? "+" : row.kind === "removed" ? "−" : " "}
      </span>
      <span
        className="q-cx"
        style={
          wrap ? { whiteSpace: "pre-wrap", wordBreak: "break-word", paddingRight: 16 } : undefined
        }
      >
        {row.text ? renderTokens(row.text, tokens) : " "}
        {row.noNewline ? <span className="q-nonl">{t("diff.noNewline")}</span> : null}
      </span>
    </button>
  );
});

const SKELETON_FILES = ["62%", "48%", "70%", "54%", "40%"];
const SKELETON_LINES = ["46%", "72%", "58%", "80%", "38%", "64%", "52%", "76%", "34%", "60%"];

/**
 * The review pane while a diff or its file list is read: the scope bar, the
 * file list (when there is one) and hunk lines with both number columns, in
 * the loaded pane's own geometry, so nothing moves when the diff arrives.
 */
function DiffSkeleton({ label, files }: { label: string; files: boolean }) {
  return (
    <LoadingState
      label={label}
      className="flex min-h-0 flex-1 flex-col"
      bodyClassName="flex min-h-0 flex-1 flex-col"
    >
      <div className="q-diff-bar">
        <Skeleton width={180} height={10} />
      </div>
      <div className="q-diff-body">
        {files ? (
          <div className="q-diff-files">
            <div className="q-diff-files-head">
              <Skeleton width={56} height={9} className="my-[3px]" />
            </div>
            {SKELETON_FILES.map((width) => (
              <div key={width} className="q-diff-file" style={{ cursor: "default" }}>
                <Skeleton width={10} height={9} />
                <Skeleton width={width} height={9} />
                <Skeleton width={34} height={8} className="ms-auto" />
              </div>
            ))}
          </div>
        ) : null}
        <div className="q-hunk-skel min-w-0 flex-1">
          {SKELETON_LINES.map((width) => (
            <div key={width} className="q-hunk-skel-line">
              <Skeleton width={22} height={8} />
              <Skeleton width={22} height={8} />
              <Skeleton width={width} height={8} />
            </div>
          ))}
        </div>
      </div>
    </LoadingState>
  );
}

export function DiffView({
  path,
  source,
  diff,
  loading,
  error,
  changes,
  files,
  filesLoading,
  filesError,
  commits,
  host,
  harness,
  threadId,
  computer = null,
  scopeLabel,
  changeTitle,
  changeAt = null,
  onSelectFile,
  onOpenFile,
  onRevert,
  onSendComments,
  onCompareHead,
  onRefresh,
}: DiffViewProps) {
  const { t } = useTranslation(["ide", "common"]);
  const isPhone = useIsPhone();
  const context = source === "agent" ? 10 : 3;
  const sourceText = describeSource(source, scopeLabel);
  // With no earlier side to compare (a turn that started before snapshots),
  // there is no diff: drawing the file as all added would claim an addition
  // nothing confirms. No rows and no counts; the body says why.
  const unknownBaseline = diff !== null && diffBaseline(diff) === "unavailable";
  const hideWhitespace = useHideWhitespace();
  const flat = useMemo(
    () =>
      unknownBaseline
        ? []
        : computeDiff(diff?.before ?? "", diff?.after ?? "", { ignoreWhitespace: hideWhitespace }),
    [diff, unknownBaseline, hideWhitespace],
  );
  const rows = useMemo(() => {
    let index = 0;
    return collapseDiff(flat, context).map((row, offset) => {
      // `at` is the line a row belongs to: its own, or for a hunk header the
      // first line under it, so a header is mounted only with its lines.
      const at = index;
      const visibleIndex = row.kind === "hunk" ? null : index++;
      return { key: `${row.kind}-${offset}`, row, visibleIndex, at };
    });
  }, [flat, context]);
  const visible = useMemo(
    () => rows.flatMap(({ row }) => (row.kind === "hunk" ? [] : [row])),
    [rows],
  );
  const stats = useMemo(() => diffStats(flat), [flat]);
  const tokens = useDiffTokens(path, diff?.before ?? null, diff?.after ?? null);
  // A removed line is coloured from the old side's parse, every other line
  // from the new side's, so a line keeps the colour its own file gives it.
  const lineTokens = (row: DiffLine) =>
    row.kind === "removed"
      ? tokens.before?.[(row.oldLine ?? 0) - 1]
      : tokens.after?.[(row.newLine ?? 0) - 1];
  const comments = useReviewComments(threadId, computer);
  const commentsForPath = useMemo(
    () => comments.filter((comment) => comment.path === path),
    [comments, path],
  );
  // The identity of the diff on screen. The label above it is text a person
  // reads, so comments are matched on the request instead. A branch request
  // for the default base is keyed by the branch that default resolved to, so
  // picking that branch by name is the same comparison.
  const scopeKey = diffScopeKey(resolvedAgainst(diff?.against ?? null, files?.base ?? null));
  const [selection, setSelection] = useState<LineSelection | null>(null);
  // The comment being written stays with the file and scope it is about: it is
  // there again when the person comes back to them.
  const place: ReviewPlace = { computer, threadId, path, scope: scopeKey };
  const [quoted, setDraft] = useReviewDraft(place);
  /** Counts the times a comment box was opened here, each of which takes the focus. */
  const [draftOpened, setDraftOpened] = useState(0);
  // A long diff arrives a page at a time (`diffPages.ts`). These are the line
  // ranges "Show more" clicks mounted, one page per click from the start of the
  // gap clicked; the first page is always mounted.
  const [expanded, setExpanded] = useState<Array<[number, number]>>([]);
  const rowRefs = useRef(new Map<number, HTMLButtonElement>());
  const scopeRows = files?.files ?? [];
  const fileChange =
    source === "agent" ? (changes?.files ?? []).find((file) => file.path === path) : undefined;
  // The file list describes one comparison. A Branch list kept in state after
  // switching to Uncommitted or Turn must not lend its rename or counts to a
  // diff of another source, so its metadata is used only when the two match.
  const listMatches =
    files !== null &&
    diff !== null &&
    diffScopeKey(resolvedAgainst(files.against, files.base)) === scopeKey;
  const activeFile = listMatches ? scopeRows.find((file) => file.path === path) : undefined;
  // The counts beside a diff describe the lines under them. A list's counts
  // were read earlier (a turn's when the turn was listed) and may be stale by
  // the time the file is opened, so they stand in only when there is no text
  // diff to count: a binary or an oversized file.
  const textDiff = diff !== null && !diff.binary && !diff.too_large;
  const listedCounts =
    activeFile && !activeFile.binary && !activeFile.counts_omitted
      ? activeFile
      : diff?.too_large
        ? (fileChange ?? null)
        : null;
  const shownCounts = unknownBaseline ? null : textDiff ? stats : listedCounts;

  // Both sides' lines, to find a comment's lines again after the file changed.
  // Nothing is looked up while `diff` is still the previous file's.
  const sides = useMemo(
    () =>
      diff && !loading && diff.path === path && textDiff && !unknownBaseline
        ? { old: sideLines(diff.before), new: sideLines(diff.after) }
        : null,
    [diff, loading, path, textDiff, unknownBaseline],
  );
  const follow = <T extends ReviewQuote>(quote: T): T | null =>
    sides ? followQuote(quote, sides[quote.side]) : quote;

  // A new file or scope is a new set of lines: nothing selected on the old one
  // belongs to it. The same file read again keeps the selection.
  const diffKey = `${path ?? ""}\u0000${source}\u0000${scopeKey}`;
  const shown = useRef({ key: diffKey, visible });
  // biome-ignore lint/correctness/useExhaustiveDependencies: a new key or new lines are the triggers.
  useLayoutEffect(() => {
    const before = shown.current;
    shown.current = { key: diffKey, visible };
    if (before.key !== diffKey) {
      setSelection(null);
      setExpanded([]);
      return;
    }
    if (before.visible === visible) return;
    setSelection((current) => {
      const quote = current && commentRange(before.visible, current.anchor, current.focus);
      const now = quote && follow(quote);
      if (!now) return null;
      const start = lineIndex(visible, now.side, now.startLine);
      const end = lineIndex(visible, now.side, now.endLine);
      if (start < 0 || end < 0) return null;
      return current.anchor <= current.focus
        ? { anchor: start, focus: end }
        : { anchor: end, focus: start };
    });
  }, [diffKey, visible]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `follow` reads only `sides`.
  const lineComments = useMemo(() => {
    const byLine = new Map<number, ReviewComment[]>();
    const hidden: ReviewComment[] = [];
    const elsewhere: ReviewComment[] = [];
    const moved: ReviewComment[] = [];
    for (const comment of commentsForPath) {
      // A comment belongs to the diff it was written on. Showing it under a
      // line of another scope would move the note to a place it never meant,
      // even when the scope's display label happens to read the same.
      if (comment.scope !== scopeKey) {
        elsewhere.push(comment);
        continue;
      }
      const now = follow(comment);
      if (now && now !== comment) moved.push(now);
      const anchor = now ? lineIndex(visible, now.side, now.endLine) : -1;
      if (!now || anchor < 0) {
        hidden.push(now ?? comment);
        continue;
      }
      byLine.set(anchor, [...(byLine.get(anchor) ?? []), now]);
    }
    return { byLine, hidden, elsewhere, moved };
  }, [commentsForPath, scopeKey, visible, sides]);
  // The numbers a comment is sent with are the ones it is shown under.
  useEffect(() => moveReviewComments(lineComments.moved), [lineComments]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `follow` reads only `sides`.
  const draftQuote = useMemo(() => (quoted ? follow(quoted) : null), [quoted, sides]);
  const draftIndex = draftQuote ? lineIndex(visible, draftQuote.side, draftQuote.endLine) : -1;
  useEffect(() => {
    if (draftQuote) {
      setDraft((current) =>
        current && current.quote !== draftQuote ? { ...current, quote: draftQuote } : current,
      );
    }
  }, [draftQuote, setDraft]);
  const draftField = useRef<HTMLTextAreaElement | null>(null);
  useEffect(() => {
    if (draftOpened > 0) draftField.current?.focus();
  }, [draftOpened]);
  // Lines that vanish under the draft move it to the list below, and with it
  // the focus its box had.
  const draftHidden = quoted !== null && draftIndex < 0;
  // biome-ignore lint/correctness/useExhaustiveDependencies: the move is the trigger.
  useEffect(() => {
    if (document.activeElement === document.body) draftField.current?.focus();
  }, [draftHidden]);

  const addComment = () => {
    const draft = readReviewDraft(place);
    if (!threadId || !path || !draft) return;
    addReviewComment({
      computer,
      threadId,
      path,
      ...(draftQuote ?? draft.quote),
      text: draft.text,
      scope: scopeKey,
      source,
      sourceLabel: scopeLabel,
      ...(draft.secret ? { secret: true } : {}),
    });
    setDraft(() => null);
  };

  // Which lines are in the DOM: the first pages, plus a window around every
  // commented line and the keyboard's line. A comment near the end of a huge
  // file mounts its neighbourhood, not everything above it; each stretch left
  // out is one "Show more" row.
  const mountedRanges = (() => {
    const ranges: Array<[number, number]> = [[0, LINE_PAGE], ...expanded];
    const pinned = [...lineComments.byLine.keys(), selection?.focus, draftIndex];
    for (const line of pinned) {
      if (line === undefined || line < LINE_PAGE) continue;
      ranges.push([Math.max(0, line - MOUNT_WINDOW), line + MOUNT_WINDOW + 1]);
    }
    ranges.sort((a, b) => a[0] - b[0]);
    const merged: Array<[number, number]> = [];
    for (const [start, end] of ranges) {
      const last = merged.at(-1);
      if (last && start <= last[1]) last[1] = Math.max(last[1], end);
      else merged.push([start, Math.min(end, visible.length)]);
    }
    return merged;
  })();
  // The same ranges give the same plan, so moving between lines builds none.
  const rangesKey = mountedRanges.join(";");
  // biome-ignore lint/correctness/useExhaustiveDependencies: the key stands for the ranges.
  const plan = useMemo(() => {
    const items: PlanItem[] = [];
    let range = 0;
    let gapStart: number | null = null;
    for (const entry of rows) {
      while (range < mountedRanges.length && entry.at >= (mountedRanges[range]?.[1] ?? 0)) {
        range += 1;
      }
      const mounted = range < mountedRanges.length && entry.at >= (mountedRanges[range]?.[0] ?? 0);
      if (!mounted) {
        gapStart ??= entry.at;
        continue;
      }
      if (gapStart !== null) {
        items.push({ type: "gap", start: gapStart, end: entry.at });
        gapStart = null;
      }
      items.push({ type: "row", entry });
    }
    if (gapStart !== null) items.push({ type: "gap", start: gapStart, end: visible.length });
    return items;
  }, [rows, rangesKey, visible.length]);

  const moveSelection = (from: number, delta: number, extend: boolean) => {
    const next = Math.max(0, Math.min(from + delta, visible.length - 1));
    if (next === from) return;
    if (extend && selection) setSelection({ anchor: selection.anchor, focus: next });
    else setSelection({ anchor: next, focus: next });
    requestAnimationFrame(() => rowRefs.current.get(next)?.focus());
  };

  const openDraft = (index: number) => {
    const range = selection ?? { anchor: index, focus: index };
    const quote = commentRange(visible, range.anchor, range.focus);
    if (!quote) return;
    setSelection(range);
    // A key is one under its new name too, and any line quoted from it is part of it.
    const secret = diff !== null && mayHoldSecret([path, diff.old_path], [diff.before, diff.after]);
    setDraft((current) => ({ quote, text: current?.text ?? "", secret }));
    setDraftOpened((count) => count + 1);
  };

  const act = useLatest({
    click: (at: number, extend: boolean) => {
      setSelection((current) =>
        extend && current ? { anchor: current.anchor, focus: at } : { anchor: at, focus: at },
      );
      rowRefs.current.get(at)?.focus();
    },
    focus: (at: number) => setSelection((current) => current ?? { anchor: at, focus: at }),
    key: (at: number, event: KeyboardEvent) => {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        moveSelection(at, event.key === "ArrowDown" ? 1 : -1, event.shiftKey);
        return;
      }
      if (event.key === "Enter" || event.key === "c") {
        event.preventDefault();
        openDraft(at);
        return;
      }
      if (event.key === "Escape") {
        // Text is given up in its own box, never from a line.
        setDraft((current) => (current?.text.trim() ? current : null));
        setSelection(null);
      }
    },
  });
  const [actions] = useState<LineActions>(() => ({
    mount: (at, node) => {
      if (node) rowRefs.current.set(at, node);
      else rowRefs.current.delete(at);
    },
    click: (at, extend) => act.current.click(at, extend),
    focus: (at) => act.current.focus(at),
    key: (at, event) => act.current.key(at, event),
  }));

  if (loading) {
    return (
      <DiffSkeleton
        label={t("diff.loading")}
        files={!isPhone && (source === "branch" || source === "commit")}
      />
    );
  }
  if (error) {
    return (
      <div className="q-scroll" style={{ flex: 1, padding: 16 }}>
        <div style={{ fontSize: 12, color: "var(--fg-2)" }}>
          <p
            style={{
              margin: 0,
              fontWeight: 500,
              color: "var(--fg)",
              display: "flex",
              alignItems: "center",
              gap: 6,
            }}
          >
            <TriangleAlertIcon
              className="q-icon s14"
              style={{ color: "var(--danger)" }}
              aria-hidden
            />
            {t("diff.failed")}
          </p>
          <p style={{ margin: "4px 0 0" }}>{error.message}</p>
          {error.hint ? (
            <p style={{ margin: "4px 0 0", color: "var(--fg-3)" }}>{error.hint}</p>
          ) : null}
          {source === "branch" ? (
            <button
              type="button"
              className="q-btn secondary"
              style={{ marginTop: 12, height: 26 }}
              onClick={onCompareHead}
            >
              {t("diff.compareHead")}
            </button>
          ) : null}
        </div>
      </div>
    );
  }
  if (!diff) {
    const emptyBranch = source === "branch" && files && files.files.length === 0;
    const emptyCommit = source === "commit" && files && files.files.length === 0;
    const emptyRange = source === "commit" && commits && commits.commits.length === 0;
    if (filesLoading) {
      return <DiffSkeleton label={t("diff.listing")} files={!isPhone} />;
    }
    if (filesError) {
      return (
        <div className="q-scroll" style={{ flex: 1, padding: 16, fontSize: 12 }}>
          <p style={{ margin: 0, fontWeight: 500, color: "var(--fg)" }}>{t("diff.listFailed")}</p>
          <p style={{ margin: "4px 0 0", color: "var(--fg-2)" }}>{filesError.message}</p>
          {source === "branch" ? (
            <button
              type="button"
              className="q-btn secondary"
              style={{ marginTop: 12, height: 26 }}
              onClick={onCompareHead}
            >
              {t("diff.compareHead")}
            </button>
          ) : null}
        </div>
      );
    }
    return (
      <div className="q-center-empty" style={{ flex: 1 }}>
        <div className="q-empty" style={{ padding: 0 }}>
          <FileTextIcon className="q-icon s18 q-faint" aria-hidden />
          <h3 style={{ fontSize: 14 }}>
            {emptyBranch
              ? files?.base
                ? t("diff.noBranchChanges", { base: files.base })
                : t("diff.noBranchChangesDefault")
              : emptyCommit
                ? t("diff.emptyCommit")
                : emptyRange
                  ? commits?.base
                    ? t("diff.noCommits", { base: commits.base })
                    : t("diff.noCommitsDefault")
                  : t("diff.openFile")}
          </h3>
        </div>
      </div>
    );
  }
  // A binary or oversized file says so in the diff body. The file list, the
  // source bar and the comment bar stay: another file or source is one click
  // away, and comments already written for this file remain reachable.
  // No earlier side says so first, ahead of the binary and size checks, and
  // only once: the daemon's own note for it is not repeated.
  const blocked = unknownBaseline
    ? t("diff.noBaseline")
    : diff.too_large
      ? t("diff.tooLarge")
      : diff.binary
        ? t("diff.binary")
        : null;
  // Nothing to draw: the body says why (no changes, only the line endings, an
  // empty file added or deleted, a rename that kept its lines). The ending
  // note above the lines is for a diff that also has lines; it is never said
  // twice.
  // The diff names its own rename (every source, Uncommitted included); a
  // matching file list is the fallback for a daemon that does not.
  // A daemon that sends `baseline` resolved the rename itself, and its answer
  // is newer than any list on screen (the move may have been undone since).
  // Only an older daemon's diff falls back to the list's rename.
  const renamedFrom =
    diff.old_path ?? (diff.baseline !== undefined ? null : (activeFile?.old_path ?? null));
  const summary = blocked ? null : diffSummary(diff, flat, renamedFrom);
  const emptyFacts = summary?.empty ?? null;
  const endingNote = summary?.endings ?? null;
  const countsNode = shownCounts ? (
    <span className="q-num">
      <span className="q-add">+{formatNumber(shownCounts.added)}</span>{" "}
      <span className="q-del">−{formatNumber(shownCounts.removed)}</span>
    </span>
  ) : null;

  const range = selection ? commentRange(visible, selection.anchor, selection.focus) : null;
  const note = (comment: ReviewComment) => (
    <div key={comment.id} className="q-review-row">
      <CommentNote
        comment={comment}
        onEdit={(text) => editReviewComment(comment.id, text)}
        onUpdate={(text) => updateReviewComment(comment.id, text)}
        onDelete={() => deleteReviewComment(comment.id)}
      />
    </div>
  );
  const draftNode = quoted ? (
    <div key="draft" className="q-review-row">
      <CommentEditor
        label={draftLabel(draftQuote ?? quoted, sourceText)}
        place={place}
        field={draftField}
        onText={(text) => setDraft((current) => (current ? { ...current, text } : current))}
        onSubmit={addComment}
        onCancel={() => setDraft(() => null)}
      />
    </div>
  ) : null;
  const showFileList = source === "branch" || source === "commit";

  const fileList = (
    <aside className="q-diff-files" aria-label={t("files.label")}>
      <div className="q-diff-files-head">
        <span>{t("files.count", { count: scopeRows.length })}</span>
        {files?.truncated ? (
          <span className="q-faint">{t("files.first", { count: scopeRows.length })}</span>
        ) : null}
      </div>
      {scopeRows.map((file) => {
        const status = STATUS[file.status] ?? STATUS.modified;
        const { dir, name } = splitPath(file.path);
        return (
          <Tip lazy key={`${file.path}-${file.old_path ?? ""}`} label={fileTitle(file)}>
            <button
              type="button"
              className={cn("q-diff-file", file.path === path && "sel")}
              aria-label={fileTitle(file)}
              aria-current={file.path === path ? "true" : undefined}
              onClick={() => onSelectFile(file.path)}
            >
              <span className={cn("badge", status.tone)} aria-hidden>
                {status.letter}
              </span>
              <span className="p">
                <span className="dir">{dir}</span>
                <span className="name">{name}</span>
                {file.old_path ? <span className="was"> ← {file.old_path}</span> : null}
              </span>
              <span className="counts">
                {file.binary ? (
                  <span className="q-faint">{t("files.binary")}</span>
                ) : file.counts_omitted ? (
                  <span className="q-faint">{t("files.noCounts")}</span>
                ) : (
                  <>
                    <span className="q-add">+{formatNumber(file.added)}</span>{" "}
                    <span className="q-del">−{formatNumber(file.removed)}</span>
                  </>
                )}
              </span>
            </button>
          </Tip>
        );
      })}
      {files?.truncated ? (
        <p className="q-diff-files-note">{t("files.truncated", { count: scopeRows.length })}</p>
      ) : null}
    </aside>
  );

  return (
    <section aria-label={t("diff.label")} className="q-main" style={{ flex: 1, minHeight: 0 }}>
      {isPhone && showFileList && scopeRows.length > 0 ? (
        <div
          style={{
            display: "flex",
            alignItems: "center",
            gap: 8,
            padding: "0 16px",
            height: 40,
            borderBottom: "1px solid var(--line)",
            fontSize: 12,
            color: "var(--fg-2)",
          }}
        >
          <FileDiffIcon className="q-icon s14 q-faint" aria-hidden />
          <ChipSelect
            label={t("diff.file")}
            block
            className="q-mono"
            value={path ?? ""}
            options={scopeRows.map((file) => ({
              value: file.path,
              label: file.path,
              hint: file.binary
                ? t("files.binary")
                : file.counts_omitted
                  ? t("files.noCounts")
                  : counts(file.added, file.removed),
            }))}
            onChange={onSelectFile}
          />
        </div>
      ) : null}
      {isPhone && source === "agent" && (changes?.files.length ?? 0) > 0 ? (
        <div
          style={{
            display: "flex",
            alignItems: "center",
            gap: 8,
            padding: "0 16px",
            height: 40,
            borderBottom: "1px solid var(--line)",
            fontSize: 12,
            color: "var(--fg-2)",
          }}
        >
          <FileDiffIcon className="q-icon s14 q-faint" aria-hidden />
          <ChipSelect
            label={t("diff.file")}
            block
            className="q-mono"
            value={path ?? ""}
            options={(changes?.files ?? []).map((file) => ({
              value: file.path,
              label: file.path,
              hint: counts(file.added, file.removed),
            }))}
            onChange={onSelectFile}
          />
        </div>
      ) : null}
      {diff.note && !unknownBaseline ? (
        <p
          style={{
            margin: 0,
            flex: "none",
            borderBottom: "1px solid var(--line)",
            background: "var(--accent-soft)",
            color: "var(--accent)",
            padding: "5px 16px",
            fontSize: 12,
          }}
        >
          {diff.note}
        </p>
      ) : null}
      {endingNote ? <p className="q-diff-note">{endingNote}</p> : null}
      {source === "agent" && harness && host ? (
        <div className="q-change-banner">
          <EntityAvatar
            seed={harnessSeed(host, harness)}
            kind="harness"
            label={harnessLabel(harness)}
            size={14}
          />
          <span>
            <Trans
              t={t}
              i18nKey={changeAt ? "diff.bannerSince" : "diff.banner"}
              values={{
                harness: harnessLabel(harness),
                title: changeTitle ?? t("diff.thisTurn"),
                ...(changeAt ? { time: absoluteTime(changeAt) } : {}),
              }}
              components={{ b: <b style={{ fontWeight: 500, color: "var(--fg)" }} /> }}
            />
          </span>
          <span className="grow" />
          {countsNode}
          {diff.before !== null && path ? (
            <HeldButton
              className="q-btn ghost"
              style={{ height: 24 }}
              // Without both sides nobody can tell that the file is still
              // what is on screen, and an edit since would be lost.
              reason={diff.binary || diff.too_large ? t("diff.revertUnavailable") : null}
              onClick={() => onRevert(diff)}
            >
              {t("diff.revertFile")}
            </HeldButton>
          ) : null}
          {path ? (
            <button
              type="button"
              className="q-btn secondary"
              style={{ height: 24 }}
              onClick={() => onOpenFile(path)}
            >
              {t("diff.accept")}
            </button>
          ) : null}
        </div>
      ) : null}
      <div className="q-diff-bar">
        <span className="q-diff-scope">
          {diff.label}
          {renamedFrom ? ` · ${t("diff.was", { path: renamedFrom })}` : ""}
        </span>
        {source === "commit" && commits?.base ? (
          // Commit mode keeps the base picked for Branch (or the repository
          // default): the commit list is everything since that base. Say which
          // one, so the range is never implicit.
          <span className="q-faint" title={t("diff.sinceHint", { base: commits.base })}>
            {t("diff.since", { base: commits.base })}
          </span>
        ) : null}
        {countsNode}
        {countsNode && hideWhitespace && textDiff ? (
          <span className="q-faint">{t("diff.whitespaceHidden")}</span>
        ) : null}
        <span className="grow" />
        <Tip label={t("diff.hideWhitespace")}>
          <button
            type="button"
            aria-pressed={hideWhitespace}
            aria-label={t("diff.hideWhitespace")}
            className={cn("q-ibtn", hideWhitespace && "on")}
            style={{ width: 24, height: 24 }}
            onClick={() => setHideWhitespace(!hideWhitespace)}
          >
            <PilcrowIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
        {source === "branch" || source === "commit" ? (
          <Tip label={t("diff.refreshHint")}>
            <button
              type="button"
              className="q-btn ghost"
              style={{ height: 24 }}
              aria-label={t("diff.refreshLabel")}
              onClick={onRefresh}
            >
              <RefreshCwIcon className="q-icon s14" aria-hidden />
              {isPhone ? null : t("common:refresh")}
            </button>
          </Tip>
        ) : null}
        {range ? (
          <button
            type="button"
            className="q-btn ghost"
            style={{ height: 24 }}
            onClick={() => openDraft(0)}
          >
            {/* As wide for one line as for the range it may grow to. */}
            <SwapLabel
              labels={[
                t("comments.commentOn", { line: lineNumber(range.startLine) }),
                t("comments.commentOnRange", {
                  start: lineNumber(range.startLine),
                  end: lineNumber(range.endLine),
                }),
              ]}
              on={range.endLine !== range.startLine}
            />
          </button>
        ) : null}
        <span className="q-diff-comments">{t("comments.count", { count: comments.length })}</span>
        <Tip lazy label={t("comments.sendHint")}>
          <button
            type="button"
            className="q-btn secondary"
            style={{ height: 24 }}
            disabled={comments.length === 0}
            onClick={() => onSendComments(comments)}
          >
            {t("comments.send")}
          </button>
        </Tip>
      </div>
      <div className="q-diff-body">
        {showFileList && !isPhone ? fileList : null}
        <div className="q-hunk q-diff-scroll">
          {blocked || emptyFacts ? (
            <div style={{ padding: 16, display: "grid", gap: 4 }}>
              {(blocked ? [blocked] : (emptyFacts ?? [])).map((fact) => (
                <p key={fact} className="q-faint" style={{ margin: 0, fontSize: 12 }}>
                  {fact}
                </p>
              ))}
            </div>
          ) : (
            <section className="q-diff-lines" aria-label={t("diff.lines")}>
              {/* Lines, comments and the draft are keyed siblings: one that moves
                  keeps its element, so its caret and focus stay. */}
              {plan.flatMap((item): ReactNode[] => {
                if (item.type === "gap") {
                  return [
                    <div key={`gap-${item.start}`} className="q-diff-more">
                      <button
                        type="button"
                        className="q-btn ghost"
                        onClick={() =>
                          setExpanded((current) => [
                            ...current,
                            [item.start, Math.min(item.end, item.start + LINE_PAGE)],
                          ])
                        }
                      >
                        {t("diff.showMore", { count: item.end - item.start })}
                      </button>
                    </div>,
                  ];
                }
                const { key, row, visibleIndex } = item.entry;
                if (row.kind === "hunk") {
                  return [
                    <div key={key} className="hh">
                      @@ -{row.oldStart},{row.oldCount} +{row.newStart},{row.newCount} @@
                      {row.context ? ` ${row.context}` : ""}
                    </div>,
                  ];
                }
                const at = visibleIndex ?? 0;
                const selected =
                  selection !== null &&
                  at >= Math.min(selection.anchor, selection.focus) &&
                  at <= Math.max(selection.anchor, selection.focus);
                return [
                  <DiffRow
                    key={key}
                    row={row}
                    at={at}
                    selected={selected}
                    reachable={at === (selection ? selection.focus : 0)}
                    wrap={isPhone}
                    tokens={lineTokens(row)}
                    t={t}
                    actions={actions}
                  />,
                  ...(lineComments.byLine.get(at) ?? []).map(note),
                  at === draftIndex ? draftNode : null,
                ];
              })}
            </section>
          )}
          {draftHidden || lineComments.hidden.length + lineComments.elsewhere.length > 0 ? (
            <div className="q-review-hidden">
              {draftHidden ? draftNode : null}
              {lineComments.elsewhere.length > 0 ? (
                <p className="q-review-meta">
                  {t("comments.elsewhere", { count: lineComments.elsewhere.length })}
                </p>
              ) : null}
              {lineComments.elsewhere.map(note)}
              {lineComments.hidden.length > 0 ? (
                <p className="q-review-meta">
                  {t("comments.hidden", { count: lineComments.hidden.length })}
                </p>
              ) : null}
              {lineComments.hidden.map(note)}
            </div>
          ) : null}
        </div>
      </div>
    </section>
  );
}
