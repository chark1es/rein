/**
 * Goal prompts in a transcript (ADR-144). Kept apart from `goals.ts`, which
 * reaches the store, so the transcript and prompt recall can import it.
 */

/**
 * Whether a transcript item is a prompt rein wrote for a goal (ADR-144): the
 * daemon names each one `item_goal_<goal>_<id>`, so it is shown as rein's,
 * not as the person's message.
 */
export function isGoalPromptItem(itemId: string | undefined): boolean {
  return itemId?.startsWith("item_goal_") === true;
}
