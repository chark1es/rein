/**
 * A subagent that finished before its thread moved to this computer (ADR-265).
 *
 * The record is read-only: its own conversation stayed on the computer it ran
 * on. So this says where its work is and shows the report the thread brought.
 */

import { useTranslation } from "react-i18next";

import type { SubagentResult, SubagentView } from "@/gen";

export type SubagentLanding = {
  state: "in_thread" | "pushed" | "left_behind" | "missing" | "unknown";
  /** The last commit of its branch, when it was found. */
  commit?: string;
  /** The remote branch that holds the commit. */
  remote_ref?: string;
  /** The computer it ran on. */
  computer: string;
};

/** Where a carried subagent's work is; `null` for one that ran for this thread here. */
export function landingOf(view: SubagentView): SubagentLanding | null {
  const result = view.result as (SubagentResult & { landing?: SubagentLanding }) | null;
  return result?.landing ?? null;
}

export function MovedSubagent({ view }: { view: SubagentView }) {
  const { t } = useTranslation("thread");
  const landing = landingOf(view);
  if (!landing) return null;
  const { computer } = landing;
  const place = () => {
    switch (landing.state) {
      case "in_thread":
        return t("subagents.moved.inThread");
      case "pushed":
        return landing.remote_ref
          ? t("subagents.moved.pushed", { ref: landing.remote_ref })
          : t("subagents.moved.pushedSomewhere");
      case "left_behind":
        return t("subagents.moved.leftBehind", { computer });
      case "missing":
        return t("subagents.moved.missing");
      default:
        return t("subagents.moved.unknown", { computer });
    }
  };
  const report = view.result?.error || view.result?.text;
  return (
    <div data-subagent-moved={landing.state}>
      <dl className="q-kv">
        <dt>{t("subagents.moved.work")}</dt>
        <dd>
          {place()}
          {view.branch ? (
            <span className="q-faint q-mono">
              {" "}
              · {view.branch}
              {landing.commit ? ` @ ${landing.commit.slice(0, 12)}` : ""}
            </span>
          ) : null}
        </dd>
      </dl>
      {report ? (
        <details className="q-sub-text" open>
          <summary>{t("subagents.native.report")}</summary>
          <p className="q-sub-body">{report}</p>
        </details>
      ) : null}
      <p className="q-faint q-sub-note">{t("subagents.moved.note", { computer })}</p>
    </div>
  );
}
