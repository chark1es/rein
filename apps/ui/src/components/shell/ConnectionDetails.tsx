import type { TFunction } from "i18next";
import {
  CheckIcon,
  ChevronRightIcon,
  CircleDashedIcon,
  CloudOffIcon,
  KeyRoundIcon,
  MonitorOffIcon,
  WifiOffIcon,
  XIcon,
} from "lucide-react";
import { Fragment, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import type { ConnectionAction, ConnectionProblem } from "@/lib/client/connectionStatus";
import { getClient, navigate } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";
import { connectionFacts, connectionReport, connectionSteps, hopLabel } from "./connectionCopy";

/** The glyph for a problem: where it broke, not how bad it is. */
export function ConnectionIcon({ problem }: { problem: ConnectionProblem }) {
  const Icon =
    problem.reason === "network"
      ? WifiOffIcon
      : problem.reason === "signed_out" ||
          problem.reason === "auth_expired" ||
          problem.reason === "approval_pending"
        ? KeyRoundIcon
        : problem.hop === "relay"
          ? CloudOffIcon
          : MonitorOffIcon;
  return <Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />;
}

/** Runs a problem's one action. */
export function runConnectionAction(action: ConnectionAction): void {
  if (action === "retry") getClient().reconnectNow();
  else if (action === "signIn")
    navigate({ kind: "placeholder", surface: "settings", path: "/settings/account" });
  else if (action === "settings")
    navigate({ kind: "placeholder", surface: "settings", path: "/settings/hosts" });
}

/** The action button's label, or null when the problem has no action. */
export function actionLabel(action: ConnectionAction, t: TFunction<"shell">): string | null {
  if (action === "retry") return t("connection.actions.retry");
  if (action === "signIn") return t("connection.actions.signIn");
  if (action === "settings") return t("connection.actions.settings");
  return null;
}

/**
 * What a "Details" disclosure shows: what to try, the hops in order with
 * where the link stopped, and the facts to copy into a report.
 */
export function ConnectionDetails({
  id,
  problem,
  name,
  className,
}: {
  id: string;
  problem: ConnectionProblem;
  name: string | null;
  className?: string;
}) {
  const { t } = useTranslation("shell");
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1_500);
    return () => clearTimeout(timer);
  }, [copied]);
  const steps = connectionSteps(problem, name, t);
  const facts = connectionFacts(problem, t);

  const copy = () => {
    const text = connectionReport(problem, name, t);
    const clipboard = typeof navigator !== "undefined" ? navigator.clipboard : undefined;
    if (!clipboard) return;
    void clipboard.writeText(text).then(
      () => setCopied(true),
      () => undefined,
    );
  };

  return (
    <section
      id={id}
      className={cn("q-conn-details", className)}
      aria-label={t("connection.detailsLabel")}
      // Inside a banner that drags the window (windowChrome.ts): its text
      // stays selectable.
      data-no-drag
    >
      <ul className="q-conn-steps">
        {steps.map((step) => (
          <li key={step}>{step}</li>
        ))}
      </ul>
      <p className="q-conn-hops">
        <span className="q-conn-k">{t("connection.hops.label")}</span>
        {problem.hops.map((hop, index) => (
          <Fragment key={hop.hop}>
            {index > 0 ? (
              <ChevronRightIcon className="q-icon s12 q-conn-sep" strokeWidth={1.5} aria-hidden />
            ) : null}
            <span className={cn("q-conn-hop", hop.result)}>
              {hop.result === "ok" ? (
                <CheckIcon className="q-icon s12" strokeWidth={2} aria-hidden />
              ) : hop.result === "failed" ? (
                <XIcon className="q-icon s12" strokeWidth={2} aria-hidden />
              ) : (
                <CircleDashedIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
              )}
              {hopLabel(hop.hop, name, t)}
              <span className="sr-only"> ({t(`connection.hops.${hop.result}`)})</span>
            </span>
          </Fragment>
        ))}
      </p>
      <dl className="q-conn-facts">
        {facts.map((fact) => (
          <Fragment key={fact.key}>
            <dt>{fact.label}</dt>
            <dd className={fact.code ? "q-mono" : undefined}>{fact.value}</dd>
          </Fragment>
        ))}
      </dl>
      <div className="q-conn-foot">
        <button type="button" className="q-btn ghost q-offline-action" onClick={copy}>
          <SwapLabel labels={[t("connection.copy"), t("connection.copied")]} on={copied} />
        </button>
      </div>
    </section>
  );
}
