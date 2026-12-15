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

/**
 * Whether `command` stops a running turn (T3 Code's rule, as the daemon
 * applies it): a new goal or a resume always does; a clear or a pause only
 * while the goal is the work under way; showing never does.
 */
export function goalStopsTurn(command: GoalCommand, goal: ThreadGoal | null | undefined): boolean {
  switch (command.kind) {
    case "set":
    case "resume":
      return true;
    case "clear":
    case "pause":
      return goal?.status === "active";
    case "show":
      return false;
  }
}

/** What sending `command` does, in a few words, for the send button. */
export function goalActionLabel(command: GoalCommand): string {
  switch (command.kind) {
    case "set":
      return i18n.t("composer:goal.send.set");
    case "show":
      return i18n.t("composer:goal.send.show");
    case "pause":
      return i18n.t("composer:goal.pause");
    case "resume":
      return i18n.t("composer:goal.resume");
    case "clear":
      return i18n.t("composer:goal.clear");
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
 * applied it (clear the box), `"kept"` when it refused or could not be asked
 * (keep the text).
 */
export type GoalSend = "none" | "done" | "kept";

/**
 * Applies `/goal …` from the composer. `support` asks the thread's own
 * computer whether its harness takes goals there.
 *
 * A thread that already has a goal is on a computer that takes goals, so its
 * controls go straight to it, whatever a command list says. A lookup that
 * fails keeps the draft and says so: a control is never sent to the agent as
 * words. Where the computer answers that goals do not work, a new goal goes
 * to the agent as before (Claude Code runs its own `/goal`), and so do
 * `/goal` and `/goal clear` on Claude Code; pause and resume are refused.
 */
export async function sendAsGoal(
  thread: ThreadSummary,
  text: string,
  support: () => Promise<GoalSupport | null>,
): Promise<GoalSend> {
  const command = parseGoalCommand(text);
  if (command === null) return "none";
  if (!thread.goal) {
    let goals: GoalSupport | null;
    try {
      goals = await support();
    } catch (error) {
      const proto = toProtoError(error);
      pushToast({
        variant: "error",
        title: i18n.t("composer:goal.lookupFailed"),
        description: joinSentences([proto.message, proto.hint]),
      });
      return "kept";
    }
    if (!goals) {
      const native =
        thread.harness === "claude_code" &&
        (command.kind === "set" || command.kind === "show" || command.kind === "clear");
      if (command.kind === "set" || native) return "none";
      pushToast({ variant: "error", title: i18n.t("composer:goal.unsupported") });
      return "kept";
    }
  }
  const goal = await sendGoalCommand(thread.thread_id, command);
  if (goal === undefined) return "kept";
  if (command.kind === "show") {
    pushToast({ variant: "info", title: describeGoal(goal) });
  }
  return "done";
}
