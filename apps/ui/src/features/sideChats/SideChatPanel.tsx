import {
  CornerDownLeftIcon,
  MessageSquarePlusIcon,
  QuoteIcon,
  SquareArrowOutUpRightIcon,
} from "lucide-react";
import {
  type FormEvent,
  type KeyboardEvent,
  type ReactNode,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { ApprovalCard } from "@/components/thread/ApprovalCard";
import { Markdown } from "@/components/thread/Markdown";
import { useTypedAnswersBack } from "@/components/thread/questionDraft";
import { StreamFollow } from "@/components/thread/streamFollow";
import { ToolGroup } from "@/components/thread/ToolCard";
import { LimitItemView, SystemNotice } from "@/components/thread/TurnBlock";
import { VisitWhileViewed } from "@/components/thread/VisitWhileViewed";
import { Textarea } from "@/components/ui/textarea";
import { Tip } from "@/components/ui/tooltip";
import { focusIfNowhere, focusOnOpen } from "@/features/composer/autofocus";
import { citeIntoComposer } from "@/features/composer/cite";
import { startSideChat, useThreadExtras } from "@/features/threads/extras";
import type { ThreadSummary } from "@/gen";
import { useFormDraft } from "@/hooks/use-form-draft";
import { glyphForThread, isTurnRunning } from "@/lib/agent";
import { useMultilineEnter } from "@/lib/chatSettings";
import { belowDraft } from "@/lib/drafts";
import { isUnread } from "@/lib/inbox";
import { isImeKey, isSoftwareKeyboardEnter } from "@/lib/softwareKeyboard";
import { ensureThread, getState, openThread, sendMessage, useApp } from "@/lib/store/appStore";
import { stableThreadId } from "@/lib/store/machines";
import type { StreamTurn, ToolItem } from "@/lib/store/projection";
import { isLegacyHookNotice } from "@/lib/threadErrors";
import { pushToast } from "@/lib/toast";
import { type ToolCallMode, useThreadToolCallMode, visibleTurnItems } from "@/lib/toolCallMode";
import { selectSideChat, useSelectedSideChat } from "./sideChatStore";
import {
  lastReplyText,
  parseSideChatCommand,
  shownSideChat,
  sideChatStart,
  sideChatsOf,
  sideChatTurns,
  sideQuestion,
} from "./sideChats";

const NO_TURNS: StreamTurn[] = [];

/** Like the composer, a side chat's box does not light up while typing. */
const QUIET_FOCUS = "focus-visible:border-input focus-visible:ring-0";

/**
 * The right panel's Side chat tab: the thread's side chats, the selected
 * one's question and answers, and a field to ask another (ADR-112).
 */
export function SideChatPanel({ thread }: { thread: ThreadSummary }) {
  const { t } = useTranslation("thread");
  const supported = useThreadExtras();
  const threads = useApp((state) => state.threads);
  const sideChats = useMemo(
    () => sideChatsOf(threads, thread.thread_id),
    [threads, thread.thread_id],
  );
  const chosen = useSelectedSideChat(thread.thread_id);
  // Until the person picks, one waiting for them shows, else the newest;
  // none shows the form.
  const selected = shownSideChat(threads, thread.thread_id, chosen) ?? undefined;
  const selectedId = selected?.thread_id ?? null;
  /** The side chat a question typed here just started: the typing goes on in it. */
  const [asked, setAsked] = useState<string | null>(null);

  const options = sideChats.map((side) => ({ value: side.thread_id, label: side.title }));

  return (
    <>
      <div className="q-rp-bar">
        {sideChats.length > 0 ? (
          <ChipSelect<string>
            size="chip"
            label={t("sideChat.pick")}
            value={selectedId ?? ""}
            placeholder={t("sideChat.newQuestion")}
            options={options}
            onChange={(value) => selectSideChat(thread.thread_id, value)}
            className="min-w-0"
          />
        ) : (
          <span className="q-faint" style={{ fontSize: 12 }}>
            {t("sideChat.none")}
          </span>
        )}
        <span className="grow" />
        {selected ? (
          <Tip label={t("sideChat.openAsThread")}>
            <button
              type="button"
              className="q-ibtn"
              aria-label={t("sideChat.openAsThread")}
              onClick={() => openThread(selected.thread_id)}
            >
              <SquareArrowOutUpRightIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        ) : null}
        {selectedId ? (
          <button
            type="button"
            className="q-btn ghost q-inline-end"
            onClick={() => selectSideChat(thread.thread_id, null)}
          >
            <MessageSquarePlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("sideChat.new")}
          </button>
        ) : null}
      </div>
      {selected ? (
        <SideChatView
          key={selected.thread_id}
          parent={thread}
          side={selected}
          asked={asked === selected.thread_id}
        />
      ) : (
        <AskForm parent={thread} supported={supported} onAsked={setAsked} />
      )}
    </>
  );
}

/** The form that asks a new side question about `parent`. */
function AskForm({
  parent,
  supported,
  onAsked,
}: {
  parent: ThreadSummary;
  supported: boolean;
  onAsked: (sideChatId: string) => void;
}) {
  const { t } = useTranslation("thread");
  const field = useRef<HTMLTextAreaElement | null>(null);
  useEffect(() => focusOnOpen(() => field.current, { beside: true }), []);
  const turns = useApp((state) => state.logs[parent.thread_id]?.turns);
  // Before the transcript loads, the daemon picks the latest finished turn.
  const start = sideChatStart(turns);
  const written = useFormDraft(sideQuestion(parent));
  const question = written.typed.text ?? "";
  const [busy, setBusy] = useState(false);
  const reason = !supported
    ? t("sideChat.unsupported")
    : start === "none"
      ? t("sideChat.noFinishedTurn")
      : null;

  const submit = async (event?: FormEvent) => {
    event?.preventDefault();
    if (reason !== null || start === "none" || busy || !question.trim()) return;
    const sent = written.read();
    // The thread as every computer knows it: another may be in front by then.
    const own = stableThreadId(parent.thread_id, getState().focus);
    setBusy(true);
    const id = await startSideChat(parent.thread_id, start, question);
    setBusy(false);
    if (id) {
      written.clear(sent);
      onAsked(id);
      selectSideChat(own, id);
    } else {
      // Unavailable while it asked, the field had lost the focus.
      requestAnimationFrame(() => focusIfNowhere(field.current));
    }
  };

  return (
    <form className="q-rp-body q-scroll q-side-ask" onSubmit={(event) => void submit(event)}>
      <p className="q-faint q-side-ask-note">{t("sideChat.lead")}</p>
      <Textarea
        ref={field}
        aria-label={t("sideChat.ask")}
        placeholder={t("sideChat.placeholder")}
        value={question}
        className={QUIET_FOCUS}
        disabled={reason !== null || busy}
        onChange={(event) => written.type({ text: event.currentTarget.value })}
        onKeyDown={(event: KeyboardEvent<HTMLTextAreaElement>) => {
          if (event.key === "Backspace" && (event.metaKey || event.ctrlKey)) {
            event.stopPropagation();
            return;
          }
          // An IME's confirming Enter never submits.
          if (isImeKey(event)) return;
          if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            void submit();
          }
        }}
      />
      {reason ? <p className="q-faint q-side-ask-note">{reason}</p> : null}
      <div className="q-side-actions">
        <button
          type="submit"
          className="q-btn primary"
          disabled={reason !== null || busy || !question.trim()}
        >
          {t("sideChat.ask")}
        </button>
      </div>
    </form>
  );
}

/**
 * Keeps a side chat's end in sight the way the thread does (`streamFollow.ts`):
 * from the first paint, through every size change of the scroller or its
 * content, until the reader scrolls up; back at the end, it follows again.
 * Only this scroller moves, never the panel or the page around it.
 */
function useFollowEnd(turns: StreamTurn[]) {
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const contentRef = useRef<HTMLDivElement | null>(null);
  const [follow] = useState(
    () =>
      new StreamFollow(true, {
        pin: () => {
          const scroller = scrollRef.current;
          if (scroller) scroller.scrollTop = scroller.scrollHeight;
        },
        // A pin lands at once: none is ever left settling.
        cancel: () => undefined,
        onChange: () => undefined,
      }),
  );

  useLayoutEffect(() => {
    const scroller = scrollRef.current;
    const content = contentRef.current;
    if (!scroller || !content) return;
    const detach = follow.attach(scroller, [content]);
    follow.follow();
    return detach;
  }, [follow]);

  // New words pin in the frame that paints them; sizes alone report a frame late.
  // biome-ignore lint/correctness/useExhaustiveDependencies: the turns are the trigger.
  useLayoutEffect(() => {
    follow.request();
  }, [turns, follow]);

  return { follow, scrollRef, contentRef };
}

/** One side chat: its own turns (not the history it copied) and a follow-up field. */
function SideChatView({
  parent,
  side,
  asked,
}: {
  parent: ThreadSummary;
  side: ThreadSummary;
  /** Its first question was just asked here. */
  asked: boolean;
}) {
  const field = useRef<HTMLTextAreaElement | null>(null);
  const justAsked = useRef(asked);
  useEffect(() => {
    // The form it was typed in, and the focus in it, went while it started.
    if (justAsked.current) focusIfNowhere(field.current);
    else return focusOnOpen(() => field.current, { beside: true });
  }, []);
  const multiline = useMultilineEnter();
  const { t } = useTranslation("thread");
  const turns = useApp((state) => state.logs[side.thread_id]?.turns ?? NO_TURNS);
  const online = useApp((state) => state.hosts[side.host]?.online ?? false);
  const own = sideChatTurns(turns, side.forked_from?.turn_id ?? null);
  // The side chat's own tool-call mode on this device (its header's choice
  // when opened as a thread), else the device setting, like any thread.
  const toolCallMode = useThreadToolCallMode(side.thread_id);
  const written = useFormDraft(["side-reply", side.host, side.thread_id]);
  const reply = written.typed.text ?? "";
  // What was typed for a question that ended unanswered comes back here, where
  // it was typed (ADR-260).
  useTypedAnswersBack(side.host, side.thread_id, (words) => {
    const now = written.read().text ?? "";
    if (!now.includes(words)) written.type({ text: belowDraft(now, words, "\n") });
  });
  const { follow, scrollRef, contentRef } = useFollowEnd(turns);

  useEffect(() => {
    ensureThread(side.thread_id);
  }, [side.thread_id]);

  // A side chat on screen is seen, like an open thread: an answer that lands
  // while the panel shows it (in a shown, focused window) is recorded as
  // visited, not left unread (`VisitWhileViewed`).
  const unread = isUnread(side);

  const running = isTurnRunning(side);
  const send = async () => {
    const text = reply.trim();
    if (!text) return;
    // `/btw` here cannot start another side chat; keep it rather than send
    // the command to the agent as words.
    if (parseSideChatCommand(text) !== null) {
      pushToast({ variant: "error", title: t("sideChat.notInSideChat") });
      return;
    }
    written.clear();
    // Whoever sends wants to see the answer, wherever they had scrolled.
    follow.follow();
    const result = await sendMessage(side.thread_id, text);
    // Not sent, or maybe not: it comes back before what was typed since.
    if (result === "failed" || result === "unclear") {
      const now = written.read().text ?? "";
      written.type({ text: now.trim() ? belowDraft(text, now) : text });
    }
  };

  return (
    <>
      <VisitWhileViewed threadId={side.thread_id} unread={unread} />
      <div ref={scrollRef} className="q-rp-body q-scroll q-side-chat">
        {/* One element around it all, whose size says when the end moved. */}
        <div ref={contentRef}>
          {own.map((turn) => {
            const answer = turn.status !== "running" ? lastReplyText(turn) : null;
            return (
              <div key={turn.id} className="q-side-turn">
                {sideTurnContent(turn, side.thread_id, toolCallMode)}
                {answer ? (
                  <div className="q-side-actions">
                    <button
                      type="button"
                      className="q-btn ghost"
                      onClick={() => citeIntoComposer(parent.thread_id, answer)}
                    >
                      <QuoteIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                      {t("sideChat.addToChat")}
                    </button>
                  </div>
                ) : null}
              </div>
            );
          })}
          {/* Side chats inherit the thread's approval mode, so a command or a
              question can wait on the person here. The approve chords belong
              to the open thread's own card. */}
          <ApprovalCard threadId={side.thread_id} shortcuts={false} />
          {running ? (
            <div className="q-live-line q-live-state">
              <span>{glyphForThread(side, online).label}</span>
            </div>
          ) : null}
          {/* Keeps the rule under the newest turn (`.q-side-turn:last-of-type`). */}
          <div />
        </div>
      </div>
      <form
        className="q-side-reply"
        onSubmit={(event) => {
          event.preventDefault();
          void send();
        }}
      >
        <Textarea
          ref={field}
          aria-label={t("sideChat.followUp")}
          placeholder={t("sideChat.followUp")}
          value={reply}
          className={`min-h-10 ${QUIET_FOCUS}`}
          onChange={(event) => written.type({ text: event.currentTarget.value })}
          onKeyDown={(event: KeyboardEvent<HTMLTextAreaElement>) => {
            if (event.key === "Backspace" && (event.metaKey || event.ctrlKey)) {
              event.stopPropagation();
              return;
            }
            // An IME's confirming Enter and an on-screen keyboard's plain
            // Enter never send; the button does. Cmd/Ctrl+Enter always sends,
            // so it never reaches the page's approve shortcut.
            if (
              event.key === "Enter" &&
              !event.shiftKey &&
              !isImeKey(event) &&
              (event.metaKey || event.ctrlKey || (!multiline && !isSoftwareKeyboardEnter(event)))
            ) {
              event.preventDefault();
              void send();
            }
          }}
        />
        <Tip label={t("sideChat.send")}>
          <button
            type="submit"
            className="q-ibtn"
            aria-label={t("sideChat.send")}
            aria-disabled={!reply.trim()}
          >
            <CornerDownLeftIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      </form>
    </>
  );
}

/**
 * One side-chat turn as the mode shows it: questions, replies, errors and
 * limits, with runs of tool calls folded into one group as in the thread.
 */
function sideTurnContent(turn: StreamTurn, threadId: string, mode: ToolCallMode): ReactNode[] {
  const content: ReactNode[] = [];
  let tools: ToolItem[] = [];
  const flush = () => {
    if (tools.length === 0) return;
    const group = tools;
    tools = [];
    content.push(
      <ToolGroup
        key={`tools:${group[0]?.itemId}`}
        calls={group.map((item) => item.toolCall)}
        scope={`${threadId}/${turn.id}`}
      />,
    );
  };
  for (const item of visibleTurnItems(turn.items, mode, turn.status)) {
    if (item.kind === "tool") {
      tools.push(item);
      continue;
    }
    if (item.kind === "message") {
      if (item.role === "assistant" && item.text.trim() === "") continue;
      flush();
      content.push(
        item.role === "user" ? (
          <p key={item.itemId} className="q-side-q">
            {item.text}
          </p>
        ) : (
          <Markdown
            key={item.itemId}
            text={item.text}
            className="q-side-a"
            streaming={item.streaming}
            math
          />
        ),
      );
    } else if (
      item.kind === "system_notice" ||
      (item.kind === "error" && isLegacyHookNotice(item))
    ) {
      flush();
      content.push(<SystemNotice key={item.itemId} message={item.message} />);
    } else if (item.kind === "error") {
      flush();
      content.push(
        <p key={item.itemId} className="q-side-err">
          {item.message}
        </p>,
      );
    } else if (item.kind === "limit") {
      flush();
      content.push(
        <LimitItemView key={item.itemId} resetAt={item.resetAt} autoResume={item.autoResume} />,
      );
    }
  }
  flush();
  return content;
}
