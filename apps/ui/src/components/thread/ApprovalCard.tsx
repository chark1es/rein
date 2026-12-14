import { BotIcon, ChevronDownIcon, ShieldCheckIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ShortcutCaps } from "@/components/ui/kbd";
import { Tip } from "@/components/ui/tooltip";
import { approvalPromptText, useApprovalAsker } from "@/features/subagents/subagentStore";
import { harnessLabel } from "@/lib/entities";
import { tildePath } from "@/lib/format";
import { respondApproval, useApp } from "@/lib/store/appStore";

/**
 * The pending approval or question of `threadId`. `shortcuts` shows the
 * approve and deny chords, which act on the open thread's card only.
 */
export function ApprovalCard({
  threadId,
  shortcuts = true,
}: {
  threadId: string;
  shortcuts?: boolean;
}) {
  const { t } = useTranslation("thread");
  const log = useApp((state) => state.logs[threadId]);
  const summary = useApp((state) => state.threads[threadId]);
  const hosts = useApp((state) => state.hosts);
  const connection = useApp((state) => state.connection.status);
  const pending = (log?.turns ?? [])
    .flatMap((turn) => turn.items)
    .filter((item) => item.kind === "approval")
    .filter((item) => {
      const status = log?.approvals?.[item.approvalId]?.status ?? "pending";
      return status === "pending" || status === "sending" || status === "error";
    });

  const first = pending[0];
  const asker = useApprovalAsker(threadId, first?.kind === "approval" ? first : undefined);
  if (first?.kind !== "approval") return null;

  const status = log?.approvals?.[first.approvalId]?.status ?? "pending";
  const more = pending.length - 1;
  const hostName = hosts[summary?.host ?? ""]?.name ?? summary?.host ?? t("approval.theHost");
  const harness = summary ? harnessLabel(summary.harness) : t("approval.agent");
  const hostOnline = hosts[summary?.host ?? ""]?.online ?? false;
  const blocked = connection !== "online" || !hostOnline;
  const sending = status === "sending";
  const waiting = blocked || sending;

  const respond = (kind: "approve" | "deny", optionId?: string) => {
    if (waiting) return;
    void respondApproval(threadId, first.approvalId, kind, optionId);
  };

  return (
    <section className="q-ask" aria-label={t("approval.label")}>
      <div className="q-ask-h">
        <ShieldCheckIcon className="q-icon" strokeWidth={1.5} aria-hidden />
        <span className="t">
          {t(`approval.wants.${first.approvalKind}`, { harness, host: hostName })}
        </span>
        <span className="q-faint" style={{ fontSize: 12 }}>
          {more > 0 ? t("approval.more", { count: more }) : t("approval.now")}
        </span>
      </div>
      {asker !== undefined ? (
        <div className="q-ask-who" data-approval-asker>
          <BotIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <span>
            {asker
              ? t("approval.fromSubagent", { name: asker })
              : t("approval.fromSubagentUnnamed")}
          </span>
        </div>
      ) : null}
      {summary?.workspace_path ? (
        <div className="q-ask-sub">
          <span className="q-mono" style={{ fontSize: 12 }}>
            {tildePath(summary.workspace_path)}
          </span>
        </div>
      ) : null}
      <div className="q-cmd">{approvalPromptText(first)}</div>
      {first.options.length > 0 ? (
        <div className="q-ask-f" style={{ marginTop: 8 }}>
          {first.options.map((option) => (
            <button
              key={option.id}
              type="button"
              className="q-btn secondary"
              disabled={blocked}
              aria-disabled={waiting || undefined}
              onClick={() => respond("approve", option.id)}
            >
              {option.label}
            </button>
          ))}
        </div>
      ) : null}
      <div className="q-ask-f">
        {blocked ? (
          <span className="q-faint" style={{ fontSize: 12 }}>
            {t("approval.reconnect")}
          </span>
        ) : (
          <Tip label={t("approval.notAvailable")}>
            <button
              type="button"
              className="q-btn ghost q-inline-start"
              aria-disabled="true"
              onClick={(event) => event.preventDefault()}
            >
              {t("approval.alwaysAllow")}{" "}
              <ChevronDownIcon className="q-icon s14" strokeWidth={1.75} aria-hidden />
            </button>
          </Tip>
        )}
        <span className="grow" />
        <button
          type="button"
          className="q-btn secondary"
          disabled={blocked}
          aria-disabled={waiting || undefined}
          onClick={() => respond("deny")}
        >
          {t("approval.deny")} {shortcuts ? <ShortcutCaps command="approval.deny" /> : null}
        </button>
        <button
          type="button"
          className="q-btn primary"
          data-approval-action="approve"
          disabled={blocked}
          aria-disabled={waiting || undefined}
          onClick={() => respond("approve")}
        >
          {sending ? (
            t("approval.approving")
          ) : (
            <>
              {t("approval.approve")}{" "}
              {shortcuts ? <ShortcutCaps command="approval.approve" /> : null}
            </>
          )}
        </button>
      </div>
    </section>
  );
}
