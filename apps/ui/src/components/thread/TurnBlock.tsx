import "@/styles/threadDetails.css";

import type { TFunction } from "i18next";
import {
  CheckIcon,
  CircleAlertIcon,
  CircleDotIcon,
  CircleIcon,
  ClockIcon,
  CornerDownLeftIcon,
  GitForkIcon,
  GoalIcon,
  InfoIcon,
  MoreHorizontalIcon,
  PauseIcon,
  PencilLineIcon,
} from "lucide-react";
import { memo, type ReactNode, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { HeldButton } from "@/components/ui/tips";
import { Tip } from "@/components/ui/tooltip";
import { MessageAttachments } from "@/features/attachments/MessageAttachments";
import { ChangeSetCard } from "@/features/changes/ChangeSetCard";
import { goalPromptKind, isGoalPromptItem } from "@/features/goals/goalItems";
import { McpAppSlot } from "@/features/mcpApps/McpAppSlot";
import { SecretCard } from "@/features/secrets/SecretCard";
import { placeSubagentLines } from "@/features/subagents/subagentRows";
import { useRevealedTool } from "@/features/threadFind/store";
import { ReadAloudButton } from "@/features/voice/ReadAloudButton";
import type { AgentState, PlanStep, ProviderRetry, ThreadSummary } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { useSmoothText } from "@/hooks/use-smooth-text";
import { agentStateIsActive, glyphForAgentState } from "@/lib/agentGlyph";
import { harnessLabel } from "@/lib/entities";
import { forkableTurn } from "@/lib/fork";
import { absoluteTime } from "@/lib/format";
import { formatDuration } from "@/lib/i18n/durations";
import { forkThread } from "@/lib/store/appStore";
import type {
  HarnessSwitchItem,
  MessageItem,
  PlanItem,
  StreamTurn,
  ThreadMovedItem,
  ToolItem,
  TurnItem,
} from "@/lib/store/projection";
import { harnessUpdateWait, isLegacyHookNotice } from "@/lib/threadErrors";
import { localizeThreadError } from "@/lib/threadErrorText";
import { useThreadToolCallMode, visibleTurnItems } from "@/lib/toolCallMode";
import { stoppedNotice } from "@/lib/turn";
import { cn } from "@/lib/utils";
import { AnsweredQuestion } from "./AnsweredQuestion";
import { CompactionRow } from "./CompactionRow";
import { Markdown } from "./Markdown";
import { MessageCopyButton, MessageShareButton } from "./MessageActions";
import { MessageThreadContext } from "./MessageMedia";
import { DelegatedLine, NativeSubagentLine } from "./SubagentLine";
import { ToolCard, ToolGroup } from "./ToolCard";

function AssistantMessage({
  item,
  streaming,
  shareTitle,
  threadId,
  workspace,
  fork,
  live = null,
}: {
  item: MessageItem;
  streaming: boolean;
  /** Set on a finished turn's final reply, which may be shared (ADR-118). */
  shareTitle?: string | undefined;
  threadId: string;
  /** The thread's workspace on its host, for the paths the agent names. */
  workspace: string;
  /** Set on the final reply of a turn that can be forked. */
  fork?: TurnFork | undefined;
  /** What the agent is doing now, under the running turn's last words. */
  live?: ReactNode;
}) {
  const text = useSmoothText(item.text, streaming);
  const thread = useMemo(
    () => ({ threadId, workspace, streaming }),
    [threadId, workspace, streaming],
  );
  // `data-cite-source` lets a selection here be quoted into the composer;
  // `data-find-item` lets find in thread highlight inside it (ADR-110).
  return (
    <div className="q-msg" data-cite-source="" data-find-item={item.itemId}>
      <MessageThreadContext.Provider value={thread}>
        <Markdown text={text} interceptHtmlLinks streaming={streaming} math />
      </MessageThreadContext.Provider>
      {/* There from the first word, with the live line in it: the actions
          that come when the reply ends must not push the words up. */}
      <div className="q-msg-foot">
        {live}
        {streaming ? null : (
          <>
            <MessageCopyButton text={item.text} />
            <ReadAloudButton threadId={threadId} itemId={item.itemId} text={item.text} />
            {shareTitle !== undefined ? (
              <MessageShareButton text={item.text} title={shareTitle || undefined} />
            ) : null}
            {fork ? <TurnMenu {...fork} className="q-msg-act" /> : null}
          </>
        )}
      </div>
    </div>
  );
}

type TurnFork = { threadId: string; turnId: string; label: string };

function TurnMenu({
  threadId,
  turnId,
  label,
  className = "q-turn-menu",
}: TurnFork & { className?: string }) {
  const { t } = useTranslation("thread");
  return (
    <Menu>
      <Tip lazy label={label}>
        <MenuTrigger className={className} aria-label={label}>
          <MoreHorizontalIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </MenuTrigger>
      </Tip>
      <MenuContent align="end" className="w-44">
        <MenuItem icon={<GitForkIcon />} onSelect={() => void forkThread(threadId, turnId)}>
          {t("turn.forkFromHere")}
        </MenuItem>
      </MenuContent>
    </Menu>
  );
}

/**
 * A prompt rein wrote to keep the agent on the thread's goal (ADR-144). It
 * is rein's, not the person's: one quiet line that says what it is ("Goal
 * set", "Goal · turn 3 of 20"), so the turn number fits a phone's width, with
 * the prompt itself behind a toggle and no Edit from here, since the person
 * never wrote it.
 */
function GoalPromptRow({ item, at }: { item: MessageItem; at: string }) {
  const { t } = useTranslation("thread");
  const [open, setOpen] = useState(false);
  const prompt = goalPromptKind(item.text);
  const label =
    prompt.kind === "turn"
      ? t("turn.goalPrompt.turn", { turn: prompt.turn, cap: prompt.cap })
      : t(`turn.goalPrompt.${prompt.kind}`);
  const more = item.text.trim();
  return (
    <div className="q-turn q-goal-prompt" data-find-item={item.itemId}>
      <div className="q-goal-prompt-line">
        <GoalIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        <span className="who">{t("turn.goalPrompt.by")}</span>
        <span className="what">{label}</span>
        {more ? (
          <button
            type="button"
            className="q-btn ghost q-goal-prompt-toggle"
            aria-expanded={open}
            onClick={() => setOpen((value) => !value)}
          >
            <SwapLabel labels={[t("turn.goalPrompt.show"), t("turn.goalPrompt.hide")]} on={open} />
          </button>
        ) : null}
        <span className="when">{absoluteTime(at)}</span>
      </div>
      {open && more ? (
        <div className="q-goal-prompt-more" dir="auto">
          {more}
        </div>
      ) : null}
    </div>
  );
}

/** Memoised: a running turn redraws on every flush, its sent prompts never change. */
const UserMessage = memo(function UserMessage({
  item,
  at,
  onEdit,
  editDisabledReason = null,
  fork,
}: {
  item: MessageItem;
  at: string;
  onEdit?: ((item: MessageItem) => void) | undefined;
  editDisabledReason?: string | null | undefined;
  fork?: TurnFork | undefined;
}) {
  const { t } = useTranslation("thread");
  if (isGoalPromptItem(item.itemId)) return <GoalPromptRow item={item} at={at} />;
  return (
    <div className="q-turn q-you-msg">
      {item.text ? (
        <div className="q-bubble" dir="auto" data-find-item={item.itemId}>
          {item.text}
        </div>
      ) : null}
      <MessageAttachments attachments={item.attachments} align="end" />
      <div className="q-you-meta">
        {/* First, so the hover-only menu takes its room on the free side and
            the row's right edge stays on the bubble's whether or not it shows. */}
        {fork ? <TurnMenu {...fork} /> : null}
        {item.text ? <MessageCopyButton text={item.text} /> : null}
        <span>{absoluteTime(at)}</span>
        {onEdit ? (
          <HeldButton
            className="q-btn ghost q-edit-here q-inline-end"
            reason={editDisabledReason ?? null}
            tip={t("turn.editHint")}
            onClick={() => onEdit(item)}
          >
            <PencilLineIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("turn.editFromHere")}
          </HeldButton>
        ) : null}
      </div>
    </div>
  );
});

/** How long until a usage limit resets, or null when the time is unknown or past. */
function untilReset(resetAt: string | null, now = Date.now()): string | null {
  const then = resetAt ? Date.parse(resetAt) : Number.NaN;
  if (!Number.isFinite(then) || then <= now) return null;
  return formatDuration(then - now);
}

export function LimitItemView({
  resetAt,
  autoResume,
}: {
  resetAt: string | null;
  autoResume: boolean;
}) {
  const { t } = useTranslation("thread");
  // Its own minute clock: the memoised turn around it no longer redraws on
  // every summary change, which is what used to move the countdown.
  const then = resetAt ? Date.parse(resetAt) : Number.NaN;
  const now = useNow(Number.isFinite(then) && then > Date.now() ? 60_000 : null);
  const time = untilReset(resetAt, Math.max(now, Date.now()));
  return (
    <div className="q-banner" style={{ margin: "0 0 12px" }}>
      <span className="ic q-warn">
        <ClockIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </span>
      <span className="grow">
        <b>{t("turn.limit.title")}</b>{" "}
        {autoResume
          ? time
            ? t("turn.limit.armedIn", { time })
            : t("turn.limit.armed")
          : time
            ? t("turn.limit.offAfter", { time })
            : t("turn.limit.off")}
      </span>
    </div>
  );
}

/** A session diagnostic stays in the transcript after the turn finishes. */
export function SystemNotice({ message }: { message: string }) {
  return (
    <div className="q-system-notice" role="status">
      <InfoIcon className="q-icon s14" aria-hidden />
      <span>{message}</span>
    </div>
  );
}

function ErrorItemView({
  message,
  hint,
  retryable,
}: {
  message: string;
  hint: string | null;
  retryable: boolean;
}) {
  const { t } = useTranslation("thread");
  const localized = localizeThreadError(message, hint, t);
  // A turn waiting for its CLI's update (ADR-227) is not failing: a quiet
  // line, like the other notices in the stream.
  if (harnessUpdateWait(message) !== null) {
    return (
      <div className="q-switch-line" role="status">
        <span className="q-switch-rule" aria-hidden />
        <span>{localized.message}</span>
        <span className="q-switch-rule" aria-hidden />
      </div>
    );
  }
  return (
    <div className="q-banner err" style={{ margin: "0 0 12px" }}>
      <span className="ic">
        <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      </span>
      <span className="grow">
        <b>{localized.message}</b>
        {localized.hint ? ` ${localized.hint}` : ""}
        {retryable ? ` ${t("turn.retryable")}` : ""}
      </span>
    </div>
  );
}

function PlanItemView({ item }: { item: PlanItem }) {
  const { t } = useTranslation("thread");
  return (
    <div className="q-plan" data-cite-source="" data-find-item={item.itemId}>
      <ul aria-label={t("turn.plan")}>
        {item.entries.map((step: PlanStep, index) => {
          const status =
            step.status === "completed"
              ? "completed"
              : step.status === "in_progress"
                ? "in_progress"
                : "pending";
          return (
            // biome-ignore lint/suspicious/noArrayIndexKey: a plan is an ordered list without ids
            <li key={`${index}:${step.content}`} data-status={status} className="q-plan-step">
              <span className="q-plan-mark" aria-hidden>
                {status === "completed" ? (
                  <CheckIcon className="q-icon s14" strokeWidth={2} />
                ) : status === "in_progress" ? (
                  <CircleDotIcon className="q-icon s14" strokeWidth={1.75} />
                ) : (
                  <CircleIcon className="q-icon s14" strokeWidth={1.5} />
                )}
              </span>
              <span className="q-plan-text">{step.content}</span>
              {status === "completed" ? (
                <span className="sr-only">{t("turn.planDone")}</span>
              ) : null}
              {status === "in_progress" ? (
                <span className="sr-only">{t("turn.planInProgress")}</span>
              ) : null}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

function ContextRecoveryLine() {
  const { t } = useTranslation("thread");
  return (
    <div className="q-switch-line">
      <span className="q-switch-rule" aria-hidden />
      <span>{t("turn.contextRecovered")}</span>
      <span className="q-switch-rule" aria-hidden />
    </div>
  );
}

function HarnessSwitchLine({ item }: { item: HarnessSwitchItem }) {
  const { t } = useTranslation("thread");
  return (
    <div className="q-switch-line">
      <span className="q-switch-rule" aria-hidden />
      <span>
        {t("turn.switched", { from: harnessLabel(item.from), to: harnessLabel(item.to) })}
      </span>
      <span className="q-switch-rule" aria-hidden />
    </div>
  );
}

function folderName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

/** The divider where a thread moved to another project (ADR-112). */
function ThreadMovedLine({ item }: { item: ThreadMovedItem }) {
  const { t } = useTranslation("thread");
  return (
    <div className="q-switch-line" title={t("turn.movedDetail", { from: item.from, to: item.to })}>
      <span className="q-switch-rule" aria-hidden />
      <span>{t("turn.moved", { from: folderName(item.from), to: folderName(item.to) })}</span>
      <span className="q-switch-rule" aria-hidden />
    </div>
  );
}

/** Where a turn's rows remember being opened: harnesses reuse call ids across threads. */
const toolScope = (threadId: string, turnId: string) => `${threadId}/${turnId}`;

/**
 * One item of a turn. Memoised: the fold keeps an item's identity until an
 * event touches it, so a flush into a long running turn redraws only the item
 * it changed, not each earlier reply and tool call (T3 Code #27419).
 */
const Item = memo(function Item({
  item,
  threadId,
  workspace,
  turnId,
  shareTitle,
  fork,
  live,
}: {
  item: TurnItem;
  threadId: string;
  workspace: string;
  turnId: string;
  shareTitle?: string | undefined;
  fork?: TurnFork | undefined;
  /** For the running turn's last reply: the live line, in its foot. */
  live?: ReactNode;
}) {
  switch (item.kind) {
    case "message":
      if (item.role === "system" && item.itemId.startsWith("context_recovery_")) {
        return <ContextRecoveryLine />;
      }
      return (
        <AssistantMessage
          item={item}
          streaming={item.streaming}
          shareTitle={shareTitle}
          threadId={threadId}
          workspace={workspace}
          fork={fork}
          live={live}
        />
      );
    case "tool":
      return <ToolCard toolCall={item.toolCall} scope={toolScope(threadId, turnId)} />;
    case "approval":
      return item.answers ? (
        <AnsweredQuestion item={item} answers={item.answers} scope={toolScope(threadId, turnId)} />
      ) : null;
    case "limit":
      return <LimitItemView resetAt={item.resetAt} autoResume={item.autoResume} />;
    case "delegated":
      return <DelegatedLine item={item} threadId={threadId} />;
    case "native_subagent":
      return <NativeSubagentLine item={item} threadId={threadId} />;
    case "plan":
      return <PlanItemView item={item} />;
    case "system_notice":
      return <SystemNotice message={item.message} />;
    case "error":
      if (isLegacyHookNotice(item)) return <SystemNotice message={item.message} />;
      return <ErrorItemView message={item.message} hint={item.hint} retryable={item.retryable} />;
    case "harness_switch":
      return <HarnessSwitchLine item={item} />;
    case "thread_moved":
      return <ThreadMovedLine item={item} />;
    case "secret_request":
      return <SecretCard item={item} threadId={threadId} />;
    case "compaction":
      return <CompactionRow record={item.record} />;
  }
});

function TurnBlockView({
  turn,
  turns,
  threadId,
  host,
  workspace,
  title,
  agentState,
  providerRetry,
  onReply,
  onEditFromHere,
  editDisabledReason = null,
  staleAt = null,
}: {
  turn: StreamTurn;
  /** Every row in the stream, so a cue can look up the turn it belongs to. */
  turns: StreamTurn[];
  threadId: string;
  /** The thread's computer and workspace there, for its paths and diffs. */
  host: string;
  workspace: string;
  /** The thread's title, which a shared final reply carries. */
  title: string;
  /**
   * What the agent is doing, and the provider's retry, for the live line.
   * Given only to a running turn, so a state change redraws no finished one.
   */
  agentState?: AgentState | undefined;
  providerRetry?: ProviderRetry | undefined;
  /** Focus the composer so the person can reply to a stopped or failed turn. */
  onReply: () => void;
  /** Rewind to before one of this turn's sent prompts. */
  onEditFromHere?: ((item: MessageItem) => void) | undefined;
  /** Why the action is unavailable right now, if it is. */
  editDisabledReason?: string | null | undefined;
  staleAt?: number | null;
}) {
  const { t } = useTranslation("thread");
  const toolCallMode = useThreadToolCallMode(threadId);
  // Find in thread shows the call holding its current match, even when the
  // tool-call mode hides it.
  const revealedTool = useRevealedTool(threadId);
  const userItems = turn.items.filter(
    (item): item is MessageItem => item.kind === "message" && item.role === "user",
  );
  // Only a turn's first user item is its cue. A steer is journaled as another
  // user item inside the running turn, and editing it would also drop the cue
  // before it, so the action is offered on the cue alone.
  const cueItemId = userItems[0]?.itemId;
  const isUserTurn = turn.items.length > 0 && userItems.length === turn.items.length;
  const toolName = runningToolName(turn.items);
  const glyph = glyphForAgentState(agentState ?? "idle", toolName);
  // The provider is retrying a failed request by itself (ADR-201): said on
  // the live line instead of what the agent was doing.
  const retry = turn.status === "running" && !turn.imported ? providerRetry : undefined;
  const live =
    turn.status === "running" &&
    !turn.imported &&
    ((agentState !== undefined && agentStateIsActive(agentState)) || retry !== undefined);
  const stopped = stoppedNotice(turn.status);
  const failed = turn.status === "failed" || turn.status === "interrupted";
  const forkTurnId = forkableTurn(turn, turns);
  // A finished turn's last words are its answer, the one reply worth sharing.
  const finalReplyId = turn.status === "running" ? null : finalReplyOf(turn.items);
  // Kept while nothing in them changes, so the memoised rows below keep too.
  const actionsLabel = t("turn.actions");
  const forkLabel = t("turn.forkFromTurn");
  const fork = useMemo<TurnFork | undefined>(
    () => (forkTurnId ? { threadId, turnId: forkTurnId, label: actionsLabel } : undefined),
    [threadId, forkTurnId, actionsLabel],
  );
  const cueFork = useMemo<TurnFork | undefined>(
    () => (forkTurnId ? { threadId, turnId: forkTurnId, label: forkLabel } : undefined),
    [threadId, forkTurnId, forkLabel],
  );
  const diffTarget = useMemo(
    () => ({ thread_id: threadId, host, workspace_path: workspace }),
    [threadId, host, workspace],
  );

  // Just what the agent is doing ("Thinking"): the composer already shows
  // that the turn is running. One node while it says the same, so the reply
  // it sits under keeps too.
  const pausedAt = staleAt !== null && turn.status === "running" && !turn.imported ? staleAt : null;
  const liveLabel = live ? glyph.label : null;
  const liveLine = useMemo<ReactNode>(() => {
    if (pausedAt !== null) {
      return (
        <div className="q-live-line">
          <PauseIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <span>{t("turn.paused", { time: absoluteTime(new Date(pausedAt).toISOString()) })}</span>
        </div>
      );
    }
    if (liveLabel === null) return null;
    if (retry) return <RetryLine retry={retry} />;
    return (
      <div className="q-live-line q-live-state">
        <span>{liveLabel}</span>
      </div>
    );
  }, [pausedAt, liveLabel, retry, t]);

  if (turn.divider) {
    return (
      <div className="q-turn q-turn-divider">
        {turn.items.map((item) => (
          <Item
            key={`${turn.id}:${item.itemId}`}
            item={item}
            threadId={threadId}
            workspace={workspace}
            turnId={turn.id}
          />
        ))}
      </div>
    );
  }

  if (isUserTurn) {
    return (
      <>
        {userItems.map((item) => (
          <UserMessage
            key={item.itemId}
            item={item}
            at={turn.startedAt}
            onEdit={item.itemId === cueItemId ? onEditFromHere : undefined}
            editDisabledReason={editDisabledReason}
            fork={cueFork}
          />
        ))}
        {retry ? (
          // Nothing has come back yet, so a retry is the only news (ADR-201).
          <RetryLine retry={retry} />
        ) : null}
        {stopped !== null ? (
          <div className={cn("q-live-line", "q-warn")}>
            <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            <span>{stopped}</span>
            <button type="button" className="q-btn ghost" style={{ height: 24 }} onClick={onReply}>
              <CornerDownLeftIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("turn.reply")}
            </button>
          </div>
        ) : null}
      </>
    );
  }

  const content: ReactNode[] = [];
  const hasChanges = (turn.changes?.files.length ?? 0) > 0;
  /** The reply the turn ends in so far, if it ends in one: the live line's place. */
  let lastReply: { at: number; item: MessageItem } | null = null;
  const replyRow = (item: TurnItem, live?: ReactNode) => (
    <Item
      key={`${turn.id}:${item.itemId}`}
      item={item}
      threadId={threadId}
      workspace={workspace}
      turnId={turn.id}
      shareTitle={item.itemId === finalReplyId ? title : undefined}
      fork={item.itemId === finalReplyId ? fork : undefined}
      live={live}
    />
  );
  let toolGroup: ToolItem[] = [];
  const flushTools = () => {
    if (toolGroup.length === 0) return;
    const group = toolGroup;
    toolGroup = [];
    content.push(
      <ToolGroup
        key={`tools:${group[0]?.itemId ?? content.length}`}
        calls={group.map((item) => item.toolCall)}
        scope={toolScope(threadId, turn.id)}
        reveal={revealedTool}
      />,
    );
    // An MCP App shows under its run of calls, outside the fold (ADR-149).
    for (const item of group) pushApp(item);
  };
  const pushApp = (item: ToolItem) => {
    if (!item.toolCall.mcp_app) return;
    content.push(
      <McpAppSlot
        key={`app:${item.toolCall.tool_call_id}`}
        threadId={threadId}
        toolCall={item.toolCall}
      />,
    );
  };
  // Hidden calls leave the agent's messages next to each other; the live line
  // still names the tool that is running (lib/toolCallMode.ts).
  const visible = new Set<TurnItem>(visibleTurnItems(turn.items, toolCallMode, turn.status));
  for (const item of placeSubagentLines(turn.items)) {
    const revealed = item.kind === "tool" && item.toolCall.tool_call_id === revealedTool;
    if (!visible.has(item) && !revealed) {
      // A hidden call's app still shows: it is part of the reply.
      if (item.kind === "tool" && item.toolCall.mcp_app) {
        flushTools();
        pushApp(item);
      }
      continue;
    }
    if (item.kind === "tool") {
      toolGroup.push(item);
      continue;
    }
    // An approval renders nothing here (it has its own card) until it is a
    // question with an answer, and neither does a reply with no words (a blank
    // line a harness sent between two tool calls), so neither splits one run
    // of calls into two folds.
    if (item.kind === "approval" && !item.answers) continue;
    if (item.kind === "message" && item.role === "assistant" && item.text.trim() === "") continue;
    // The wait for an update is over once its turn has ended (ADR-227).
    if (item.kind === "error" && turn.status !== "running" && harnessUpdateWait(item.message)) {
      continue;
    }
    flushTools();
    content.push(
      item.kind === "message" && item.role === "user" ? (
        <UserMessage
          key={`${turn.id}:${item.itemId}`}
          item={item}
          at={turn.startedAt}
          onEdit={item.itemId === cueItemId ? onEditFromHere : undefined}
          editDisabledReason={editDisabledReason}
        />
      ) : (
        replyRow(item)
      ),
    );
    if (item.kind === "message" && item.role === "assistant") {
      lastReply = { at: content.length - 1, item };
    }
  }
  flushTools();
  const liveInReply =
    liveLine !== null && !hasChanges && lastReply !== null && lastReply.at === content.length - 1;
  if (liveInReply && lastReply) content[lastReply.at] = replyRow(lastReply.item, liveLine);

  return (
    <div className="q-turn">
      {/* No per-turn header: the reply speaks for itself. Fork sits with
          Copy under the final reply, or alone when the turn has no words. */}

      {content}
      {fork && finalReplyId === null ? (
        <div className="q-msg">
          <div className="q-msg-foot">
            <TurnMenu {...fork} className="q-msg-act" />
          </div>
        </div>
      ) : null}

      {hasChanges ? <ChangeSetCard turn={turn} summary={diffTarget} /> : null}

      {/* Under tool calls it takes the row a reply's actions would. */}
      {liveLine !== null && !liveInReply ? <div className="q-msg-foot">{liveLine}</div> : null}

      {stopped !== null ? (
        <div className={cn("q-live-line", "q-warn")}>
          <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <span>{stopped}</span>
          <button type="button" className="q-btn ghost" style={{ height: 24 }} onClick={onReply}>
            <CornerDownLeftIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("turn.reply")}
          </button>
        </div>
      ) : failed ? (
        <div className={cn("q-live-line", "q-danger")}>
          <CircleAlertIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <span>{turn.status === "failed" ? t("turn.failed") : t("turn.interrupted")}</span>
          <button type="button" className="q-btn ghost" style={{ height: 24 }} onClick={onReply}>
            <CornerDownLeftIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("turn.reply")}
          </button>
        </div>
      ) : null}
    </div>
  );
}

/** The newest running tool's name, read from the end where it is. */
function runningToolName(items: readonly TurnItem[]): string | undefined {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (item?.kind === "tool" && item.toolCall.status === "running") return item.toolCall.name;
  }
  return undefined;
}

/** A finished turn's last words, the one reply worth sharing. */
function finalReplyOf(items: readonly TurnItem[]): string | null {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (item?.kind === "message" && item.role === "assistant" && item.text.trim() !== "") {
      return item.itemId;
    }
  }
  return null;
}

/**
 * The live line while the provider retries (ADR-201). Its words are behind a
 * tap as well as a hover, since a phone has no hover.
 */
function RetryLine({ retry }: { retry: ProviderRetry }) {
  const { t } = useTranslation("thread");
  const [open, setOpen] = useState(false);
  return (
    <div className="q-live-line q-live-state q-retry-line" title={retry.message}>
      <button
        type="button"
        className="q-retry-toggle"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        {retryLabel(retry, t)}
      </button>
      {open ? <span className="q-retry-words">{retry.message}</span> : null}
    </div>
  );
}

/** "Retrying (2/5)", with as much of the count as the provider gave. */
function retryLabel(retry: ProviderRetry, t: TFunction<"thread">): string {
  if (retry.attempt !== undefined && retry.max_attempts !== undefined) {
    return t("turn.retrying", { attempt: retry.attempt, max: retry.max_attempts });
  }
  if (retry.attempt !== undefined) return t("turn.retryingAttempt", { attempt: retry.attempt });
  return t("turn.retryingPlain");
}

type TurnBlockProps = Parameters<typeof TurnBlockView>[0];

/**
 * What a turn draws from its thread's summary, as `TurnBlock` props. The
 * live state goes only to a running turn (or to any, with no `turn`), so an
 * agent state change redraws no finished one.
 */
export function turnSummaryProps(
  summary: ThreadSummary,
  turn?: StreamTurn,
): Pick<TurnBlockProps, "host" | "workspace" | "title" | "agentState" | "providerRetry"> {
  const live = turn === undefined || (turn.status === "running" && !turn.imported);
  return {
    host: summary.host,
    workspace: summary.workspace_path,
    title: summary.title,
    ...(live ? { agentState: summary.agent_state, providerRetry: summary.provider_retry } : {}),
  };
}

/**
 * Props are equal for a row when nothing it draws can differ. `turns` is read
 * only to tell whether the row can be forked from, so a new `turns` array
 * (every streamed token makes one) redraws a row only when that answer
 * changes (ADR-114).
 */
function sameTurnBlock(previous: TurnBlockProps, next: TurnBlockProps): boolean {
  for (const key of Object.keys(next) as Array<keyof TurnBlockProps>) {
    if (key === "turns") continue;
    if (!Object.is(previous[key], next[key])) return false;
  }
  if (Object.keys(previous).length !== Object.keys(next).length) return false;
  return (
    previous.turns === next.turns ||
    forkableTurn(previous.turn, previous.turns) === forkableTurn(next.turn, next.turns)
  );
}

/**
 * One row of the stream. Memoised: the fold keeps a turn's identity until an
 * event touches it, so a streamed token redraws its own turn and no other.
 */
export const TurnBlock = memo(TurnBlockView, sameTurnBlock);
