/**
 * The thread's goal, on one line at the top of the composer (ADR-144): its
 * state, the objective, the turns rein ran toward it, and Pause or Resume
 * and Clear. Graphite like everything the agent does on its own; the state
 * goes blue only when a stopped goal is waiting for the person.
 */

import { CheckIcon, GoalIcon, PauseIcon, PlayIcon, XIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import type { GoalCommand, ThreadGoal, ThreadId } from "@/gen";
import { goalCanPause, goalHaltLabel, goalStateLabel, sendGoalCommand } from "./goals";

export function GoalChip({
  threadId,
  goal,
  disabled = false,
  running = false,
}: {
  threadId: ThreadId;
  goal: ThreadGoal;
  /** The composer cannot reach the computer now. */
  disabled?: boolean;
  /** A turn runs on the thread now: for an active goal, it is one of the goal's. */
  running?: boolean;
}) {
  const { t } = useTranslation("composer");
  const [busy, setBusy] = useState(false);
  const run = async (command: GoalCommand) => {
    if (busy) return;
    setBusy(true);
    try {
      await sendGoalCommand(threadId, command);
    } finally {
      setBusy(false);
    }
  };
  const halt = goalHaltLabel(goal.halt);
  // "Goal paused" already says the person paused it.
  const why = goal.halt === "paused" ? null : halt;
  const pausable = goalCanPause(goal);
  const needsYou = goal.status === "stopped";
  // While one of the goal's turns runs, the chip names it ("turn 4 of 20"),
  // so it agrees with that turn's line in the thread; otherwise it counts
  // the turns finished.
  const turns =
    goal.driver === "rein" && goal.turn_cap != null && goal.status !== "met"
      ? running && goal.status === "active"
        ? t("goal.turnRunning", {
            turn: Math.min(goal.turns + 1, goal.turn_cap),
            cap: goal.turn_cap,
          })
        : t("goal.turns", { turns: goal.turns, cap: goal.turn_cap })
      : null;
  const detail = [halt, goal.note].filter(Boolean).join(" · ");
  const off = disabled || busy;
  return (
    <section className="q-goal" data-status={goal.status} aria-label={t("goal.label")}>
      {goal.status === "met" ? (
        <CheckIcon className="q-icon s14 ok" strokeWidth={1.75} aria-hidden />
      ) : (
        <GoalIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      )}
      <span className={needsYou ? "st you" : "st"}>{goalStateLabel(goal)}</span>
      <span className="obj" title={detail ? `${goal.objective}\n${detail}` : goal.objective}>
        {goal.objective}
      </span>
      {why ? <span className="why">{why}</span> : null}
      {turns ? <span className="turns">{turns}</span> : null}
      {pausable && goal.status === "active" ? (
        <Tip lazy label={t("goal.pause")}>
          <button
            type="button"
            className="q-ibtn q-goal-btn"
            disabled={off}
            onClick={() => void run({ kind: "pause" })}
            aria-label={t("goal.pause")}
          >
            <PauseIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      ) : null}
      {pausable && (goal.status === "paused" || goal.status === "stopped") ? (
        <Tip lazy label={t("goal.resume")}>
          <button
            type="button"
            className="q-ibtn q-goal-btn"
            disabled={off}
            onClick={() => void run({ kind: "resume" })}
            aria-label={t("goal.resume")}
          >
            <PlayIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      ) : null}
      <Tip lazy label={t("goal.clear")}>
        <button
          type="button"
          className="q-ibtn q-goal-btn"
          disabled={off}
          onClick={() => void run({ kind: "clear" })}
          aria-label={t("goal.clear")}
        >
          <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
    </section>
  );
}
