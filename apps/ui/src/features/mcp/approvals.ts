import { useEffect, useState, useSyncExternalStore } from "react";
import { hubNow, pendingMcpApprovals, useMcp } from "@/features/mcp/inventory";
import type { McpShareApproval } from "@/gen";

/** The longest delay `setTimeout` keeps; a longer one fires at once. */
const MAX_TIMEOUT_MS = 2_147_483_647;

/**
 * The shared tool calls still waiting for an answer. One that runs out leaves on
 * its own time: the daemon withdraws it, but not to an app it cannot reach.
 */
export function usePendingMcpApprovals(): McpShareApproval[] {
  const approvals = useMcp((state) => state.approvals);
  const [checked, setChecked] = useState(0);
  const pending = pendingMcpApprovals(approvals);
  const next = pending.reduce<number | null>((soonest, approval) => {
    const expires = Date.parse(approval.expires_at);
    if (Number.isNaN(expires)) return soonest;
    return soonest === null ? expires : Math.min(soonest, expires);
  }, null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: `checked` arms the timer again when it came early or was capped
  useEffect(() => {
    if (next === null) return;
    const wait = Math.min(Math.max(0, next - hubNow()), MAX_TIMEOUT_MS);
    const timer = window.setTimeout(() => setChecked((count) => count + 1), wait);
    return () => window.clearTimeout(timer);
  }, [next, checked]);
  return pending;
}

let folded: ReadonlySet<string> = new Set();
const listeners = new Set<() => void>();

function setFolded(next: ReadonlySet<string>): void {
  folded = next;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Puts one request away unanswered. It keeps waiting, and keeps counting. */
export function foldMcpApproval(approvalId: string): void {
  setFolded(new Set([...folded, approvalId]));
}

/** Shows the requests that were put away again. */
export function unfoldMcpApprovals(): void {
  if (folded.size > 0) setFolded(new Set());
}

/**
 * The waiting requests, apart: those the card shows, the first of them now, and
 * those the person put away. A new request is never among the latter.
 */
export function useMcpApprovalCards(): { shown: McpShareApproval[]; away: McpShareApproval[] } {
  const pending = usePendingMcpApprovals();
  const put = useSyncExternalStore(
    subscribe,
    () => folded,
    () => folded,
  );
  return {
    shown: pending.filter((approval) => !put.has(approval.approval_id)),
    away: pending.filter((approval) => put.has(approval.approval_id)),
  };
}
