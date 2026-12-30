import { ShieldCheckIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { unfoldMcpApprovals, useMcpApprovalCards } from "@/features/mcp/approvals";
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
 * Says the shared tool's request that the card shows, the one that can be
 * answered, and the next one when it takes that place. It never takes the focus.
 * The line is there from the start: a live region announces what changes in it,
 * and often misses one that arrives with its words.
 */
export function McpApprovalAnnouncer() {
  const { t } = useTranslation("shell");
  const first = useMcpApprovalCards().shown[0];
  const hosts = useApp((state) => state.hosts);
  const [words, setWords] = useState("");
  // biome-ignore lint/correctness/useExhaustiveDependencies: once per request, in the words of the moment it can be answered
  useEffect(() => {
    // Two calls of one tool read the same: emptied first, the second is a change too.
    setWords("");
    if (!first) return;
    const text = t("mcp.approvalArrived", {
      machine: hosts[first.machine]?.name ?? first.machine,
      tool: `${first.server}__${first.tool}`,
    });
    const timer = window.setTimeout(() => setWords(text), ANNOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [first?.approval_id]);
  return (
    <span className="sr-only" aria-live="polite" data-mcp-approval-live>
      {first ? words : ""}
    </span>
  );
}
