/**
 * What the Delegate dialog lets a person choose about a child beyond its task
 * and target: its title and role, how much it may do, and the configured ACP
 * agent that runs it.
 *
 * The daemon decides (`subagents/launch.rs`): a child never does more than
 * its parent. These helpers are the dialog's half, so it does not offer a
 * choice the daemon refuses.
 */

import type { HarnessKind, RuntimeMode, SubagentLaunch } from "@/gen";
import { threadModeChoices } from "@/lib/threadControls";

/** The longest title or role the daemon takes. */
export const LABEL_MAX = 200;

/** The choices sent with a delegation; the action adds the request id. */
export type LaunchChoices = Omit<SubagentLaunch, "request_id">;

/** The parent's own mode, a stricter one, or plan mode. */
export type DelegatePermission = "inherit" | "auto_accept_edits" | "approval_required" | "plan";

export type PermissionChoice = {
  value: DelegatePermission;
  /** The mode the child then runs in. */
  mode: RuntimeMode;
  /** Whether what runs the child has that mode. */
  available: boolean;
};

/** How much a mode lets a child do, in the daemon's order. */
const REACH: Record<RuntimeMode, number> = {
  plan: 0,
  approval_required: 1,
  auto_accept_edits: 2,
  full_access: 3,
};

/**
 * The modes a child's harness can run it in, or `null` when only the daemon
 * can tell. An agent is asked for its modes when it is checked; until then
 * nothing is known. One that was checked and names none only runs supervised.
 */
export function offeredModes(
  harness: HarnessKind,
  agent: { modeIds: readonly string[]; checked: boolean } | null,
): RuntimeMode[] | null {
  if (harness !== "acp") return threadModeChoices(harness).map((choice) => choice.value);
  if (!agent) return null;
  if (agent.modeIds.length === 0) return agent.checked ? ["approval_required"] : null;
  return threadModeChoices("acp", agent.modeIds).map((choice) => choice.value);
}

/** The parent's mode, then each stricter one, widest first. Never a wider one. */
export function permissionChoices(
  parent: RuntimeMode,
  offered: readonly RuntimeMode[] | null,
): PermissionChoice[] {
  const available = (mode: RuntimeMode) => offered === null || offered.includes(mode);
  const stricter = (["auto_accept_edits", "approval_required", "plan"] as const).filter(
    (mode) => REACH[mode] < REACH[parent],
  );
  return [
    { value: "inherit", mode: parent, available: available(parent) },
    ...stricter.map((mode) => ({ value: mode, mode, available: available(mode) })),
  ];
}

/**
 * The choice in force: the person's, or when this harness or a changed parent
 * rules it out, the widest one left that does no more than they picked.
 * `null` when there is none, and then the person has to choose.
 */
export function permissionInForce(
  picked: DelegatePermission,
  parent: RuntimeMode,
  choices: readonly PermissionChoice[],
): DelegatePermission | null {
  const limit = REACH[picked === "inherit" ? parent : picked];
  const possible = choices.filter((choice) => choice.available && REACH[choice.mode] <= limit);
  return (possible.find((choice) => choice.value === picked) ?? possible[0])?.value ?? null;
}

/** Only what was chosen: a blank or inherited value is left out. */
export function launchChoices(input: {
  title: string;
  role: string;
  permission: DelegatePermission;
  agentId: string | null;
}): LaunchChoices {
  const title = input.title.trim();
  const role = input.role.trim();
  return {
    ...(title ? { title } : {}),
    ...(role ? { role } : {}),
    ...(input.permission === "plan"
      ? { plan: true }
      : input.permission === "inherit"
        ? {}
        : { mode: input.permission }),
    ...(input.agentId ? { agent_id: input.agentId } : {}),
  };
}
