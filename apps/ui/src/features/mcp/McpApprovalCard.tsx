import "@/styles/viewParts.css";

/**
 * A shared MCP tool call waiting for this machine's decision (ADR-037).
 *
 * The card mirrors the in-thread `ApprovalCard` so an owner recognises the
 * interaction: the same `.q-ask` shape, a plain-language action line and one
 * primary button. It is global because the call belongs to no local thread;
 * it can arrive while the owner is anywhere in the app.
 */

import { ShieldCheckIcon } from "lucide-react";
import { useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";

import { foldMcpApproval, useMcpApprovalCards } from "@/features/mcp/approvals";
import { hubNow, respondMcpApproval } from "@/features/mcp/inventory";
import type { McpShareApproval } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { usePress } from "@/hooks/use-press";
import { formatRelativeTime } from "@/lib/i18n/durations";
import { hasLocalDaemon } from "@/lib/platform/phoneStart";
import { sshAvailable } from "@/lib/platform/sshShell";
import { ADD_COMPUTER_ROUTE, type Route } from "@/lib/router";
import { navigate, pushToast, untouchedMark, useApp } from "@/lib/store/appStore";

/** The app owns pairing and account administration. An approval never
 * supplies a device id, code, or credential to the agent. */
export function machineApprovalRoute(server: string, tool: string, canAdd: boolean): Route | null {
  if (server !== "rein") return null;
  if (tool === "machine_pair_request" && canAdd) return ADD_COMPUTER_ROUTE;
  if (tool === "machine_pair_request" || tool === "machine_unlink") {
    return { kind: "placeholder", surface: "settings", path: "/settings/hosts" };
  }
  return null;
}

export function McpApprovalCard() {
  const { shown } = useMcpApprovalCards();
  const first = shown[0];
  if (!first) return null;
  // Keyed by the request: its buttons, and the focus on one, are never the next
  // request's. An Enter meant for this call must not approve another.
  return <Card key={first.approval_id} approval={first} more={shown.length - 1} />;
}

function Card({ approval: first, more }: { approval: McpShareApproval; more: number }) {
  const hosts = useApp((state) => state.hosts);
  const connection = useApp((state) => state.connection.status);
  const [sending, setSending] = useState(false);
  const { t } = useTranslation(["library", "common", "shell"]);
  const now = hubNow(useNow(10_000));

  const machineName = hosts[first.machine]?.name ?? first.machine;
  const blocked = connection !== "online" || sending;
  const expiresAt = Date.parse(first.expires_at);
  const expiring = !(expiresAt - now > 0);

  const press = usePress({ asks: true });
  const about = (what: string) =>
    JSON.stringify([
      [first.approval_id, what],
      [first.machine, first.server, first.tool, first.arguments_preview],
    ]);
  const answer = (decision: "approve" | "deny") => {
    if (blocked) return;
    setSending(true);
    const mark = untouchedMark();
    void respondMcpApproval(first.approval_id, decision)
      .then((sent) => {
        if (!sent || decision !== "approve" || expiring) return;
        const route = machineApprovalRoute(
          first.server,
          first.tool,
          !hasLocalDaemon() || sshAvailable(),
        );
        if (!route) return;
        if (untouchedMark() === mark) {
          navigate(route);
          return;
        }
        // Somewhere else by now, perhaps in a form that leaving would empty.
        pushToast({
          title: t("shell:mcp.approvedNext"),
          variant: "success",
          action: { label: t("shell:mcp.openNext"), onClick: () => navigate(route) },
        });
      })
      .finally(() => setSending(false));
  };

  return (
    <section className="q-ask q-ask-app" aria-label={t("mcp.approval.label")}>
      <div className="q-ask-h">
        <ShieldCheckIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        <span className="t">
          <Trans
            t={t}
            i18nKey="mcp.approval.wantsToRun"
            values={{ machine: machineName, tool: `${first.server}__${first.tool}` }}
            components={{ tool: <span className="q-mono" /> }}
          />
        </span>
        <span className="q-faint" style={{ fontSize: 12 }}>
          {more > 0 ? t("mcp.approval.more", { count: more }) : t("mcp.approval.needsYou")}
        </span>
      </div>
      <div className="q-ask-sub">
        <span>
          {expiring
            ? t("mcp.approval.expiring")
            : t("mcp.approval.expires", { when: formatRelativeTime(expiresAt, now) })}
        </span>
      </div>
      <div className="q-cmd">{first.arguments_preview.trim() || t("mcp.approval.noArgs")}</div>
      <div className="q-ask-f">
        {blocked ? (
          <span className="q-faint" style={{ fontSize: 12 }}>
            {t("mcp.approval.reconnect")}
          </span>
        ) : null}
        <span className="grow" />
        {/* Works offline too: the card, and the browser page it covers, need no answer. */}
        <button
          type="button"
          className="q-btn ghost"
          {...press.button(about("later"), {
            onClick: () => foldMcpApproval(first.approval_id),
          })}
        >
          {t("shell:mcp.later")}
        </button>
        <button
          type="button"
          className="q-btn secondary"
          disabled={blocked}
          {...press.button(about("deny"), { onClick: () => answer("deny") })}
        >
          {t("mcp.approval.deny")}
        </button>
        <button
          type="button"
          className="q-btn primary"
          data-approval-action="approve"
          disabled={blocked}
          {...press.button(about("approve"), { onClick: () => answer("approve") })}
        >
          <SwapLabel
            labels={[t("mcp.approval.approveOnce"), t("mcp.approval.answering")]}
            on={sending}
          />
        </button>
      </div>
    </section>
  );
}
