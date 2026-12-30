import {
  ChevronDownIcon,
  ChevronUpIcon,
  CornerDownRightIcon,
  PencilIcon,
  XIcon,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { Tip } from "@/components/ui/tooltip";
import { MessageAttachments } from "@/features/attachments/MessageAttachments";
import type { QueuedMessage, ThreadSummary } from "@/gen";
import { usePress } from "@/hooks/use-press";
import { isTurnRunning } from "@/lib/agent";
import { i18n } from "@/lib/i18n";
import { moveQueuedMessage, removeQueuedMessage, sendQueuedNow } from "@/lib/store/appStore";

/**
 * The copy for what Send now will really do with this row right now.
 *
 * The daemon publishes `steerable` per row: a message with its own permission
 * ceiling, or one that may already have been delivered, is moved to the front
 * instead. The hint says exactly that instead of promising a steer.
 */
export function sendNowHint(summary: ThreadSummary, message: QueuedMessage): string {
  if (message.delivery_unknown) return i18n.t("composer:queue.hint.maybeDelivered");
  if (isTurnRunning(summary)) {
    return message.steerable && summary.turn_controls?.steer_ready !== false
      ? i18n.t(
          summary.turn_controls?.steer_mode === "restart"
            ? "composer:queue.restartHint"
            : "composer:queue.hint.steers",
        )
      : i18n.t("composer:queue.hint.waits");
  }
  return i18n.t("composer:queue.hint.next");
}

/** One queued message under the composer, with Send now, Edit, Remove and order. */
export function QueuedTurn({
  threadId,
  summary,
  message,
  index,
  total,
  editing,
}: {
  threadId: string;
  summary: ThreadSummary;
  message: QueuedMessage;
  index: number;
  /**
   * How many messages wait in total.
   *
   * The rows are a bounded page, so the last visible row is not necessarily the
   * queue's last; the caller knows the full count.
   */
  total: number;
  editing: boolean;
}) {
  const { t } = useTranslation(["composer", "common"]);
  const press = usePress();
  const running = isTurnRunning(summary);
  const steers = running && message.steerable && summary.turn_controls?.steer_ready !== false;
  // All of the message and its version, which another device can change while a button
  // is down: what is done is done to the version on screen (ADR-325); and
  // for Send now the turn it goes to, which `sendQueuedNow` reads as it sends, and
  // how it gets there.
  const { revision } = message;
  const words = [message.text, message.attachments, message.delivery_unknown, revision];
  const about = {
    remove: JSON.stringify([message.message_id, words]),
    // From the place it has: another device may move it meanwhile.
    move: JSON.stringify([message.message_id, words, index]),
    send: JSON.stringify([
      [message.message_id, words],
      [running, summary.active_turn_id],
      [steers, steers && summary.turn_controls?.steer_mode],
    ]),
  };
  const sendTip = message.delivery_unknown
    ? t("queue.sendAgainTitle")
    : steers
      ? t(summary.turn_controls?.steer_mode === "restart" ? "queue.restart" : "queue.steerTitle")
      : isTurnRunning(summary)
        ? t("queue.frontTitle")
        : t("queue.sendNow");
  return (
    <div className="q-queued" data-editing={editing || undefined}>
      <div className="q-queued-h">
        <span className="q-queued-label">
          {message.delivery_unknown
            ? t("queue.maybeDelivered")
            : summary.turn_controls?.queue_held
              ? t("queue.held")
              : t("queue.queued")}
        </span>
        <span className="q-faint">{sendNowHint(summary, message)}</span>
      </div>
      <div className="q-queued-text" dir="auto">
        {message.text}
      </div>
      {message.attachments.length > 0 ? (
        <MessageAttachments attachments={message.attachments} align="start" />
      ) : null}
      <div className="q-queued-a">
        <Tip lazy label={sendTip}>
          <button
            type="button"
            className="q-btn ghost"
            {...press.button(about.send, {
              onClick: () => void sendQueuedNow(threadId, message.message_id, revision),
            })}
          >
            <CornerDownRightIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            <SwapLabel
              labels={[t("queue.sendNow"), t("queue.front"), t("queue.sendAgain")]}
              on={message.delivery_unknown ? 2 : isTurnRunning(summary) && !steers}
            />
          </button>
        </Tip>
        <Tip lazy label={t("queue.editTitle")}>
          <button
            type="button"
            className="q-btn ghost"
            onClick={() =>
              window.dispatchEvent(
                new CustomEvent("rein:edit-queued", {
                  detail: { threadId, message },
                }),
              )
            }
          >
            <PencilIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("common:edit")}
          </button>
        </Tip>
        <Tip
          lazy
          label={message.delivery_unknown ? t("queue.discardTitle") : t("queue.removeTitle")}
        >
          <button
            type="button"
            className="q-btn ghost"
            {...press.button(about.remove, {
              onClick: () => void removeQueuedMessage(threadId, message.message_id, revision),
            })}
          >
            <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            <SwapLabel
              labels={[t("common:remove"), t("queue.discard")]}
              on={message.delivery_unknown}
            />
          </button>
        </Tip>
        <span className="grow" />
        <Tip label={t("queue.moveUp")}>
          <button
            type="button"
            className="q-ibtn"
            disabled={index === 0}
            aria-label={t("queue.moveUp")}
            {...press.button(about.move, {
              onClick: () => void moveQueuedMessage(threadId, message.message_id, "up", revision),
            })}
          >
            <ChevronUpIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
        <Tip label={t("queue.moveDown")}>
          <button
            type="button"
            className="q-ibtn"
            disabled={index === total - 1}
            aria-label={t("queue.moveDown")}
            {...press.button(about.move, {
              onClick: () => void moveQueuedMessage(threadId, message.message_id, "down", revision),
            })}
          >
            <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      </div>
    </div>
  );
}
