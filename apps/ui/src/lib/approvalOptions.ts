import type { ApprovalDecision, ApprovalOption } from "@/gen";

/**
 * The option ids harnesses use for a denial or a cancel: Codex's `decline`
 * and `cancel` (and the older `denied` and `abort`), OpenCode's `reject`,
 * and ACP's usual `deny` and `reject_*` ids.
 */
const DENY_IDS = new Set(["decline", "denied", "deny", "reject", "reject_once", "reject_always"]);
const CANCEL_IDS = new Set(["cancel", "abort"]);

/**
 * The decision choosing a command or file option sends. The option's own
 * decision when the daemon names one; an older daemon names none, so its
 * Deny and Cancel options are read by id and never sent as an approval. Not
 * for a question's options, which are answers and always approve.
 */
export function optionDecision(option: ApprovalOption): ApprovalDecision {
  if (option.decision) return option.decision;
  const id = option.id.toLowerCase();
  if (DENY_IDS.has(id)) return "deny";
  if (CANCEL_IDS.has(id)) return "cancel";
  return "approve";
}
