import { CheckIcon, GitBranchIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { Tip, TruncatedText } from "@/components/ui/tooltip";
import { ThreadMemory } from "@/features/memory/ThreadMemory";
import { useProjects } from "@/features/projects/store";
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
 * Where the thread runs, under the composer: the host and harness on the left
 * and the branch on the right, as T3 Code places its environment and branch.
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
      <span className="hst">
        <EntityAvatar seed={hostFace} kind="machine" label={hostName} size={18} />
        <TruncatedText>{hostName}</TruncatedText>
      </span>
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
      <span className="grow" />
      <ThreadMemory threadId={summary.thread_id} />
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
