import { CheckIcon, GitBranchIcon } from "lucide-react";
import type * as React from "react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { Tip, Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { ThreadMemory } from "@/features/memory/ThreadMemory";
import { useProjects } from "@/features/projects/store";
import { ContextMeter, UsageStats, useThreadUsage } from "@/features/usage/UsageFooter";
import type { HostSummary, ThreadSummary } from "@/gen";
import { useHostSeed } from "@/hooks/use-host-seed";
import { harnessSeed, threadHarnessLabel } from "@/lib/entities";
import { projectName } from "@/lib/grouping";
import { HarnessSwitch } from "./HarnessSwitch";

/**
 * The name the sidebar gives a thread's project: the saved project's name,
 * else its folder. A chat has no project, so it reads as the Chats group.
 */
export function useThreadProject(
  summary: Pick<ThreadSummary, "host" | "workspace_path" | "project_path" | "chat">,
): string {
  const { t } = useTranslation("sidebar");
  const path = summary.project_path ?? summary.workspace_path;
  const saved = useProjects(
    (state) =>
      state.projects.find((project) => project.host === summary.host && project.path === path)
        ?.name ?? null,
  );
  if (summary.chat) return t("chats.title");
  return saved || projectName(path);
}

/**
 * The one row under the composer: where the thread runs on the left (the
 * computer and harness) and the branch on the right, as T3 Code places its
 * environment and branch, with the thread's stats between them and the
 * context meter beside the branch.
 *
 * The row never wraps. As it narrows, the stats give way one by one (see
 * UsageStats), then the meter's label, then the computer's name, leaving its
 * face (quiet.css `.q-ctx-foot`); each stays a hover or a focus away.
 */
export function ThreadContextBar({
  summary,
  host,
}: {
  summary: ThreadSummary;
  host: HostSummary | undefined;
}) {
  const { t } = useTranslation(["thread", "common"]);
  const hostName = host?.name ?? summary.host;
  const hostFace = useHostSeed(host, summary.host);
  const usage = useThreadUsage(summary.thread_id);
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    },
    [],
  );
  const copyBranch = () => {
    if (!summary.branch) return;
    void navigator.clipboard?.writeText(summary.branch).then(() => {
      setCopied(true);
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => setCopied(false), 2000);
    });
  };
  return (
    <div className="q-ctx-foot">
      <HostName name={hostName}>
        <EntityAvatar seed={hostFace} kind="machine" label={hostName} size={18} />
      </HostName>
      <span className="q-sep" aria-hidden>
        /
      </span>
      <span className="hn">
        <EntityAvatar
          seed={harnessSeed(summary.host, summary.harness, summary.agent_id)}
          kind="harness"
          label={threadHarnessLabel(summary.harness, summary.agent_id)}
          size={14}
        />
        <HarnessSwitch summary={summary} />
      </span>
      {/* The stats grow into the free space; without them a spacer does. */}
      {usage ? <UsageStats usage={usage} /> : <span className="grow" />}
      <ThreadMemory threadId={summary.thread_id} />
      {usage?.context ? <ContextMeter context={usage.context} /> : null}
      {summary.branch ? (
        <Tip label={copied ? t("common:copied") : t("context.copyBranch")}>
          <button
            type="button"
            className="br -mx-1 rounded-sm px-1 transition-colors hover:bg-hover hover:text-foreground"
            aria-label={t("context.copyBranch")}
            onClick={copyBranch}
          >
            {copied ? (
              <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            ) : (
              <GitBranchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            )}
            <span className="q-mono truncate">{summary.branch}</span>
          </button>
        </Tip>
      ) : null}
    </div>
  );
}

/**
 * The computer's face and name. The name ellipsizes, and a narrow row hides
 * it; the tooltip gives the full name only while it is cut off or hidden.
 */
function HostName({ name, children }: { name: string; children: React.ReactNode }) {
  const ref = useRef<HTMLElement | null>(null);
  return (
    <Tooltip
      type="label"
      onOpenChange={(open, details) => {
        const text = ref.current?.querySelector<HTMLElement>(".nm");
        const shown = text && text.getBoundingClientRect().width > 1;
        if (open && shown && text.scrollWidth <= text.clientWidth) details.cancel();
      }}
    >
      <TooltipTrigger ref={ref as React.Ref<HTMLButtonElement>} render={<span className="hst" />}>
        {children}
        <span className="nm truncate">{name}</span>
      </TooltipTrigger>
      <TooltipContent side="top" align="start">
        {name}
      </TooltipContent>
    </Tooltip>
  );
}
