import { PencilIcon, SmilePlusIcon } from "lucide-react";
import { type CSSProperties, type ReactNode, useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { ForgeMarkdown } from "@/components/thread/ForgeMarkdown";
import { Menu, MenuCheckboxItem, MenuContent, MenuTrigger } from "@/components/ui/menu";
import type { ForgePrSubject, ForgePrWrite, ForgeReaction, ForgeTextEdit } from "@/gen";
import { useFormDraft } from "@/hooks/use-form-draft";
import { useLatest } from "@/hooks/use-latest";
import { formatNumber } from "@/lib/i18n";
import { pushToast } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { ActButton, SwapLabel } from "../SwapLabel";
import { useReturnFocus } from "../useReturnFocus";
import { wasRefused } from "../writeOnce";
import { editDraft } from "./keptText";
import { EditedMeanwhile, errorText, type PrDiscussion, type WriteKind } from "./usePrDiscussion";
import "./discussion.css";

const EMOJI: Record<ForgeReaction, string> = {
  thumbs_up: "👍",
  thumbs_down: "👎",
  laugh: "😄",
  hooray: "🎉",
  confused: "😕",
  heart: "❤️",
  rocket: "🚀",
  eyes: "👀",
};
const REACTIONS = Object.keys(EMOJI) as ForgeReaction[];

const PULL_REQUEST: ForgePrSubject = { type: "pull_request" };
/** A text area turns CRLF into LF, which is no change anyone made. */
const asField = (text: string) => text.replaceAll("\r\n", "\n");
const focusOnMount = (element: HTMLElement | null) => element?.focus();

/**
 * An editor in place of the text it changes.
 *
 * It saves over the text it was opened with. When the forge has another one by
 * then, nothing is saved: that text is shown, and only a second save, made
 * after seeing it, replaces it. What was typed is kept until it is saved.
 */
function TextEditor({
  parts,
  focus,
  label,
  text,
  line = false,
  mayBeEmpty = false,
  held,
  save,
  onClose,
}: {
  /** Where the typed text is kept until it is saved or cancelled. */
  parts: readonly string[];
  /** The person opened it. One that comes back with its text takes no focus. */
  focus: boolean;
  label: string;
  text: string;
  /** One line, for a title. */
  line?: boolean;
  mayBeEmpty?: boolean;
  /** It may not be saved now; typing goes on. */
  held: boolean;
  save: (edit: ForgeTextEdit) => Promise<unknown>;
  onClose: () => void;
}) {
  const { t } = useTranslation(["pullRequests", "common"]);
  const kept = useFormDraft(parts);
  const [opened] = useState(text);
  const before = kept.typed.before ?? opened;
  const draft = kept.typed.text ?? opened;
  const setDraft = (next: string) => {
    if (next === opened && before === opened) kept.clear();
    else kept.type({ text: next, before });
  };
  const close = () => {
    kept.clear();
    onClose();
  };
  const [theirs, setTheirs] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const errorId = useId();
  const filled = mayBeEmpty || draft.trim() !== "";
  const ready = !busy && !held && filled;

  const submit = async () => {
    if (!ready) return;
    if (draft === asField(before)) {
      close();
      return;
    }
    const sent = kept.read();
    setBusy(true);
    setError(null);
    try {
      await save({ before, after: draft });
      kept.clear(sent);
      onClose();
    } catch (cause) {
      if (cause instanceof EditedMeanwhile && cause.theirs !== before) {
        // Only what the edit is made from changes, and only while the words are
        // the ones that were sent. Newer ones, or none any more, are left alone.
        if (kept.read() === sent) kept.type({ before: cause.theirs });
        setTheirs(cause.theirs);
        setError(t("discussion.changedMeanwhile"));
      } else {
        setError(errorText(cause));
      }
      setBusy(false);
    }
  };

  const field = {
    className: "q-input",
    ref: focus ? focusOnMount : undefined,
    "aria-label": label,
    "aria-invalid": error !== null || undefined,
    "aria-describedby": error ? errorId : undefined,
    value: draft,
    readOnly: busy,
  };
  return (
    <div className="q-cmt-reply q-dsc-edit">
      {line ? (
        <input
          {...field}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing) return;
            if (event.key === "Enter") {
              event.preventDefault();
              void submit();
            } else if (event.key === "Escape" && !busy) {
              close();
            }
          }}
        />
      ) : (
        <textarea
          {...field}
          rows={Math.min(16, Math.max(4, draft.split("\n").length + 1))}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (
              event.key === "Enter" &&
              (event.metaKey || event.ctrlKey) &&
              !event.nativeEvent.isComposing
            ) {
              event.preventDefault();
              void submit();
            }
          }}
        />
      )}
      {error ? (
        <p id={errorId} className="q-field-error q-danger" role="alert">
          {error}
        </p>
      ) : null}
      {theirs !== null ? (
        <blockquote className="q-dsc-theirs">
          {theirs === "" ? t("conversation.noDescription") : theirs}
        </blockquote>
      ) : null}
      <div className="q-cmt-a">
        <ActButton
          className="q-btn primary"
          busy={busy}
          disabled={held || !filled}
          onClick={() => void submit()}
        >
          <SwapLabel
            on={busy ? 1 : 0}
            labels={[
              theirs === null ? t("common:save") : t("discussion.replace"),
              t("discussion.saving"),
            ]}
          />
        </ActButton>
        <ActButton className="q-btn ghost" disabled={busy} onClick={close}>
          {t("common:cancel")}
        </ActButton>
      </div>
    </div>
  );
}

/**
 * Whether an edit of `text` was typed and not saved. One the forge has by now
 * is no edit any more: its save had lost only the answer.
 */
function useKeptEdit(parts: readonly string[], text: string): boolean {
  const kept = useFormDraft(parts);
  const { text: typed, before } = kept.typed;
  const saved =
    typed !== undefined && before !== undefined && before !== text && typed === asField(text);
  const clear = useLatest(kept.clear);
  useEffect(() => {
    if (saved) clear.current();
  }, [saved]);
  return typed !== undefined && !saved;
}

/** The reactions on one subject, and a way to add one. */
function Reactions({ discussion, subject }: { discussion: PrDiscussion; subject: ForgePrSubject }) {
  const { t } = useTranslation("pullRequests");
  const [busy, setBusy] = useState<ForgeReaction | null>(null);
  const tools = discussion.subject(subject);
  if (!tools) return null;

  const mine = (reaction: ForgeReaction) =>
    tools.reactions.some((item) => item.reaction === reaction && item.mine);
  const toggle = async (reaction: ForgeReaction) => {
    if (busy) return;
    setBusy(reaction);
    try {
      await discussion.write({ type: "react", subject, reaction, on: !mine(reaction) });
    } catch (cause) {
      pushToast({
        title: t(wasRefused(cause) ? "discussion.reactFailed" : "discussion.reactUnknown"),
        description: errorText(cause),
        variant: "error",
      });
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      {tools.reactions.map(({ reaction, count, mine }) => (
        <ActButton
          key={reaction}
          className={cn("q-dsc-reaction", mine && "mine")}
          aria-pressed={mine}
          aria-label={t("discussion.reactionCount", {
            name: t(`discussion.reactions.${reaction}`),
            total: formatNumber(count),
          })}
          busy={busy === reaction}
          disabled={
            !tools.can_react || busy !== null || !discussion.can({ type: "react", subject })
          }
          onClick={() => void toggle(reaction)}
        >
          <span aria-hidden>{EMOJI[reaction]}</span>
          <span className="q-num">{formatNumber(count)}</span>
        </ActButton>
      ))}
      {tools.can_react ? (
        <Menu>
          <MenuTrigger
            className="q-ibtn"
            aria-label={t("discussion.addReaction")}
            disabled={busy !== null || !discussion.can({ type: "react", subject })}
          >
            <SmilePlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </MenuTrigger>
          <MenuContent align="start">
            {REACTIONS.map((reaction) => (
              <MenuCheckboxItem
                key={reaction}
                value={reaction}
                checked={mine(reaction)}
                closeOnSelect
                onCheckedChange={() => void toggle(reaction)}
              >
                <span aria-hidden>{EMOJI[reaction]}</span> {t(`discussion.reactions.${reaction}`)}
              </MenuCheckboxItem>
            ))}
          </MenuContent>
        </Menu>
      ) : null}
    </>
  );
}

/** The description or a comment, with what the account can do to it. */
export function SubjectText({
  discussion,
  subject,
  text,
  empty,
}: {
  discussion: PrDiscussion;
  subject: ForgePrSubject;
  text: string;
  /** Shown when there is no text. */
  empty?: ReactNode;
}) {
  const { t } = useTranslation("pullRequests");
  const [pressed, setEditing] = useState(false);
  const pullRequest = subject.type === "pull_request";
  const parts = editDraft(
    discussion.scope,
    subject.type === "pull_request" ? subject.type : `${subject.type}:${subject.comment_id}`,
    "body",
  );
  const edits: WriteKind = pullRequest ? { type: "edit" } : { type: "edit_comment", subject };
  const editing = useKeptEdit(parts, text) || pressed;
  const opener = useReturnFocus(editing);
  const tools = discussion.subject(subject);

  if (editing) {
    const change = (edit: ForgeTextEdit): ForgePrWrite =>
      subject.type === "pull_request"
        ? { type: "edit", title: null, body: edit }
        : { type: "edit_comment", subject, text: edit };
    return (
      <TextEditor
        parts={parts}
        focus={pressed}
        label={t(pullRequest ? "discussion.description" : "discussion.commentText")}
        text={text}
        mayBeEmpty={pullRequest}
        held={!discussion.can(edits)}
        save={(edit) => discussion.write(change(edit))}
        onClose={() => setEditing(false)}
      />
    );
  }
  return (
    <>
      {text ? <ForgeMarkdown text={text} /> : (empty ?? null)}
      {tools && (tools.can_edit || tools.can_react || tools.reactions.length > 0) ? (
        <div className="q-dsc-tools">
          <Reactions discussion={discussion} subject={subject} />
          {tools.can_edit ? (
            <button
              ref={opener}
              type="button"
              className="q-ibtn"
              aria-label={t(pullRequest ? "discussion.editDescription" : "discussion.editComment")}
              onClick={() => setEditing(true)}
            >
              <PencilIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            </button>
          ) : null}
        </div>
      ) : null}
    </>
  );
}

/** The page's heading, which turns into a field when the title is edited. */
export function SubjectTitle({
  discussion,
  title,
  number,
  style,
}: {
  discussion: PrDiscussion;
  title: string;
  number: number;
  style?: CSSProperties | undefined;
}) {
  const { t } = useTranslation("pullRequests");
  const [pressed, setEditing] = useState(false);
  const parts = editDraft(discussion.scope, PULL_REQUEST.type, "title");
  const editing = useKeptEdit(parts, title) || pressed;
  const opener = useReturnFocus(editing);
  if (editing) {
    return (
      <TextEditor
        parts={parts}
        focus={pressed}
        label={t("discussion.title")}
        text={title}
        line
        held={!discussion.can({ type: "edit" })}
        save={(edit) => discussion.write({ type: "edit", title: edit, body: null })}
        onClose={() => setEditing(false)}
      />
    );
  }
  return (
    <div className="q-dsc-title">
      <h1 style={style}>
        {title} <span className="q-faint font-normal">#{number}</span>
      </h1>
      {discussion.subject(PULL_REQUEST)?.can_edit ? (
        <button
          ref={opener}
          type="button"
          className="q-ibtn"
          aria-label={t("discussion.editTitle")}
          onClick={() => setEditing(true)}
        >
          <PencilIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      ) : null}
    </div>
  );
}
