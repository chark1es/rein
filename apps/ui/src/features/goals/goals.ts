/**
 * Thread goals in the composer (ADR-144): `/goal <criteria>` keeps the agent
 * working across turns until the goal is met, as in T3 Code.
 *
 * The daemon owns the goal. Sending `/goal …` asks it with `thread_goal`
 * instead of sending the words to the agent, but only where the daemon said
 * goals work on this harness (`goals` on its command list); anywhere else the
 * text goes as an ordinary message, as it always did.
 */

import type {
  GoalCommand,
  GoalHalt,
  GoalSupport,
  HarnessCommand,
  ThreadGoal,
  ThreadId,
  ThreadSummary,
} from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { threadTarget } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";

/**
 * Reads a `/goal` message as T3 Code does: alone (or `edit`) it shows the
 * goal, `clear`, `pause` and `resume` are controls, anything else is a new
 * objective. `null` for any other text.
 */
export function parseGoalCommand(text: string): GoalCommand | null {
  const match = /^\/goal(?:\s+([\s\S]*))?$/u.exec(text.trim());
  if (!match) return null;
  const argument = (match[1] ?? "").trim();
  switch (argument.toLowerCase()) {
    case "":
    case "edit":
      return { kind: "show" };
    case "clear":
      return { kind: "clear" };
    case "pause":
      return { kind: "pause" };
    case "resume":
      return { kind: "resume" };
    default:
      return { kind: "set", objective: argument };
  }
}

/** The `/goal` row the `/` menu lists where goals work. Choosing it inserts `/goal`. */
export function goalCommandRow(): HarnessCommand {
  return {
    name: "goal",
    kind: "command",
    invocation: "/goal",
    description: i18n.t("composer:goal.command.hint"),
    argument_hint: i18n.t("composer:goal.command.argument"),
  };
}

/** Whether a goal's pause and resume apply: only goals rein drives. */
export function goalCanPause(goal: ThreadGoal): boolean {
  return goal.driver === "rein";
}

/** The chip's state word. */
export function goalStateLabel(goal: ThreadGoal): string {
  switch (goal.status) {
    case "active":
      return i18n.t("composer:goal.state.active");
    case "paused":
      return i18n.t("composer:goal.state.paused");
    case "met":
      return i18n.t("composer:goal.state.met");
    case "stopped":
      return i18n.t("composer:goal.state.stopped");
  }
}

/** Why a goal is paused or stopped, in a few words; `null` when it is not. */
export function goalHaltLabel(halt: GoalHalt | undefined): string | null {
  if (!halt) return null;
  return i18n.t(`composer:goal.halt.${halt}`);
}

/** What `/goal` alone says: the goal, or that there is none. */
export function describeGoal(goal: ThreadGoal | null): string {
  if (!goal) return i18n.t("composer:goal.none");
  const halt = goalHaltLabel(goal.halt);
  return joinSentences([
    i18n.t("composer:goal.describe", { state: goalStateLabel(goal), objective: goal.objective }),
    halt,
    goal.note ?? null,
  ]);
}

/**
 * Asks the thread's computer to apply `command` to its goal. Answers the goal
 * afterwards, or `undefined` when the computer refused (a toast says why).
 */
export async function sendGoalCommand(
  threadId: ThreadId,
  command: GoalCommand,
): Promise<ThreadGoal | null | undefined> {
  try {
    const { threadId: own, client } = threadTarget(threadId);
    if (!client) throw new Error(i18n.t("shell:errors.notConnected.message"));
    const response = await client.request({ type: "thread_goal", thread_id: own, command });
    return response.type === "thread_goal" ? (response.goal ?? null) : undefined;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      variant: "error",
      title: i18n.t("composer:goal.failed"),
      description: joinSentences([proto.message, proto.hint]),
    });
    return undefined;
  }
}

/**
 * What a send did with `/goal …`: `"none"` when the text is not a goal command
 * or goals do not work here (send it as usual), `"done"` when the computer
 * applied it (clear the box), `"kept"` when it refused (keep the text).
 */
export type GoalSend = "none" | "done" | "kept";

export async function sendAsGoal(
  thread: ThreadSummary,
  text: string,
  support: () => Promise<GoalSupport | null>,
): Promise<GoalSend> {
  const command = parseGoalCommand(text);
  if (command === null) return "none";
  let goals: GoalSupport | null = null;
  try {
    goals = await support();
  } catch {
    goals = null;
  }
  // An older computer, or a harness without goals: the words go to the agent
  // as they always did (Claude Code still runs its own `/goal`).
  if (!goals) return "none";
  const goal = await sendGoalCommand(thread.thread_id, command);
  if (goal === undefined) return "kept";
  if (command.kind === "show") {
    pushToast({ variant: "info", title: describeGoal(goal) });
  }
  return "done";
}
