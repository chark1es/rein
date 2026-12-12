import {
  GitMergeIcon,
  GitPullRequestClosedIcon,
  GitPullRequestDraftIcon,
  GitPullRequestIcon,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { HarnessIcon } from "@/components/thread/HarnessIcon";
import type { HarnessKind, ThreadPullRequestBrief } from "@/gen";
import { harnessLabel } from "@/lib/entities";
import { formatList, i18n } from "@/lib/i18n";
import { cn } from "@/lib/utils";

/** Most earlier providers a row draws behind the current one. */
export const MAX_PREVIOUS_HARNESSES = 2;

/**
 * The words for a row's pull request chip: "#12", and for the tooltip and
 * screen readers "Pull request #12 · Open · Checks passing". Pure, so it is
 * tested without rendering.
 */
export function pullRequestWords(brief: ThreadPullRequestBrief): { short: string; label: string } {
  const parts = [i18n.t("sidebar:row.pr.label", { number: brief.number, repo: brief.repo })];
  if (brief.state) parts.push(i18n.t(`sidebar:row.pr.state.${brief.state}`));
  if (brief.checks && brief.checks !== "unknown") {
    parts.push(i18n.t(`sidebar:row.pr.checks.${brief.checks}`));
  }
  return {
    short: i18n.t("sidebar:row.pr.short", { number: brief.number }),
    label: parts.reduce((first, rest) => i18n.t("sidebar:row.pr.joined", { first, rest })),
  };
}

/** A thread row's linked pull request, with its last read state and checks. */
export function RowPullRequest({ brief }: { brief: ThreadPullRequestBrief }) {
  // Re-render when the language changes; the words come from `i18n`.
  useTranslation("sidebar");
  const { short, label } = pullRequestWords(brief);
  const Icon =
    brief.state === "merged"
      ? GitMergeIcon
      : brief.state === "closed"
        ? GitPullRequestClosedIcon
        : brief.state === "draft"
          ? GitPullRequestDraftIcon
          : GitPullRequestIcon;
  return (
    <span
      className={cn("q-row-pr", brief.state && `is-${brief.state}`)}
      role="img"
      aria-label={label}
      title={label}
    >
      <Icon className="q-icon s12" strokeWidth={1.5} aria-hidden />
      <span className="q-num">{short}</span>
      {brief.checks && brief.checks !== "unknown" ? (
        <span className={cn("q-row-ci", `is-${brief.checks}`)} aria-hidden />
      ) : null}
    </span>
  );
}

/**
 * Name the harness in text. For threads that switched providers, show
 * their history as a small stack with the newest provider in front.
 */
export function RowHarnesses({
  harness,
  previous,
  showHistory,
}: {
  harness: HarnessKind;
  previous: readonly HarnessKind[];
  showHistory: boolean;
}) {
  const { t } = useTranslation("sidebar");
  const earlier = showHistory ? previous.slice(-MAX_PREVIOUS_HARNESSES) : [];
  const current = harnessLabel(harness);
  if (!earlier.length) {
    return (
      <span role="img" aria-label={current} title={current} className="q-row-provider">
        {current}
      </span>
    );
  }
  const label = t("row.harnessHistory", {
    harness: current,
    earlier: formatList(earlier.map((kind) => harnessLabel(kind))),
  });
  return (
    <span className="q-row-harness-stack" role="img" aria-label={label} title={label}>
      {earlier.map((kind) => (
        <span key={kind} className="q-row-harness is-earlier" aria-hidden>
          <HarnessIcon harness={kind} className="size-full" />
        </span>
      ))}
      <span className="q-row-harness" aria-hidden>
        <HarnessIcon harness={harness} className="size-full" />
      </span>
    </span>
  );
}
