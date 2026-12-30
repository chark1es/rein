import type { OrbState, ThinkingOrbProps } from "thinking-orbs";
import type { ThreadSummary } from "@/gen";

export type AgentGlyphSpec =
  | {
      kind: "orb";
      state: OrbState;
      speed?: number;
      paused?: boolean;
      opts?: ThinkingOrbProps["opts"];
      label: string;
    }
  | { kind: "check"; label: string; dim?: boolean }
  | { kind: "strike"; label: string }
  | { kind: "limit"; label: string }
  | { kind: "pause"; label: string }
  | { kind: "waiting"; label: string }
  | { kind: "you"; label: string }
  | { kind: "offline"; label: string };

/**
 * Whether the thread has a turn in flight right now.
 *
 * The daemon's `active_turn_id` is the authority: a turn that a usage limit
 * paused is still running (its agent may be mid-tool), and the agent state on
 * its own would call that `rate_limited` and claim nothing is in flight. The
 * state list stays as the fallback for a daemon too old to report the id.
 */
export function isTurnRunning(summary: ThreadSummary): boolean {
  if (summary.active_turn_id) return true;
  return (
    summary.agent_state === "thinking" ||
    summary.agent_state === "searching" ||
    summary.agent_state === "reading" ||
    summary.agent_state === "editing" ||
    summary.agent_state === "running_tool" ||
    summary.agent_state === "awaiting_approval"
  );
}
