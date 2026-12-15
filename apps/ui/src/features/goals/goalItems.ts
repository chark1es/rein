/**
 * Goal prompts in a transcript (ADR-144). Kept apart from `goals.ts`, which
 * reaches the store, so the transcript and prompt recall can import it.
 */

/**
 * Whether a transcript item is a prompt rein wrote for a goal (ADR-144): the
 * daemon names each one `item_goal_<goal>_<id>`, and a command it sent to the
 * harness's own goal (Claude Code's `/goal clear`) `item_goalctl_<goal>_<id>`,
 * so it is shown as rein's, not as the person's message.
 */
export function isGoalPromptItem(itemId: string | undefined): boolean {
  return itemId?.startsWith("item_goal_") === true || itemId?.startsWith("item_goalctl_") === true;
}

/** What a goal prompt is, read from the words the daemon wrote. */
export type GoalPromptKind =
  | { kind: "set" }
  | { kind: "turn"; turn: number; cap: number }
  | { kind: "cleared" }
  | { kind: "other" };

/**
 * Reads what a goal prompt is from its text: the daemon's start prompt
 * ("Goal: …"), a continuation ("Continue working toward the goal (turn 3 of
 * 20): …"), or a command to the harness's own goal (`/goal clear`, `/goal
 * <objective>`).
 */
export function goalPromptKind(text: string): GoalPromptKind {
  const trimmed = text.trim();
  const turn = /^Continue working toward the goal \(turn (\d+) of (\d+)\)/u.exec(trimmed);
  if (turn) return { kind: "turn", turn: Number(turn[1]), cap: Number(turn[2]) };
  if (/^\/goal\s+clear$/iu.test(trimmed)) return { kind: "cleared" };
  if (trimmed.startsWith("Goal:") || /^\/goal\s+\S/u.test(trimmed)) return { kind: "set" };
  return { kind: "other" };
}
