import { ShieldCheckIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import {
  unfoldMcpApprovals,
  useMcpApprovalCards,
  usePendingMcpApprovals,
} from "@/features/mcp/approvals";
import { useApp } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

/**
 * The way back to a shared tool's request that was put away: one line in the
 * sidebar, or in the notices where there is no sidebar. It says how many wait.
 */
export function McpApprovalsAway({ className }: { className?: string }) {
  const { t } = useTranslation("shell");
  const { away } = useMcpApprovalCards();
  if (away.length === 0) return null;
  return (
    <div className={cn("q-upd", className)}>
      <button type="button" className="q-upd-tx q-upd-notes" onClick={unfoldMcpApprovals}>
        <span className="q-upd-ic q-accent" style={{ marginRight: 6 }}>
          <ShieldCheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </span>
        {t("mcp.approvalsAway", { count: away.length })}
      </button>
    </div>
  );
}

/** Long enough for a screen reader to see the line empty before its next words. */
const ANNOUNCE_MS = 100;

/**
 * Says a shared tool's request as it arrives, once and without taking the focus.
 * The line is there from the start: a live region announces what changes in it,
 * and often misses one that arrives with its words.
 */
export function McpApprovalAnnouncer() {
  const { t } = useTranslation("shell");
  const pending = usePendingMcpApprovals();
  const hosts = useApp((state) => state.hosts);
  const said = useRef(new Set<string>());
  const timer = useRef<number | undefined>(undefined);
  const [words, setWords] = useState("");
  const waiting = pending.map((approval) => approval.approval_id).join("\u0000");
  // biome-ignore lint/correctness/useExhaustiveDependencies: once per request, in the words of its arrival
  useEffect(() => {
    const newest = pending.filter((approval) => !said.current.has(approval.approval_id)).at(-1);
    for (const approval of pending) said.current.add(approval.approval_id);
    if (!newest) return;
    const text = t("mcp.approvalArrived", {
      machine: hosts[newest.machine]?.name ?? newest.machine,
      tool: `${newest.server}__${newest.tool}`,
    });
    // Two calls of one tool read the same: emptied first, the second is a change too.
    setWords("");
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setWords(text), ANNOUNCE_MS);
  }, [waiting]);
  return (
    <span className="sr-only" aria-live="polite" data-mcp-approval-live>
      {pending.length > 0 ? words : ""}
    </span>
  );
}
