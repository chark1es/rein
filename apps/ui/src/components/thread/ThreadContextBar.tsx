import { GitBranchIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { TruncatedText } from "@/components/ui/tooltip";
import { ThreadMemory } from "@/features/memory/ThreadMemory";
import { useProjects } from "@/features/projects/store";
import type { HostSummary, ThreadSummary } from "@/gen";
import { harnessSeed, machineSeed, threadHarnessLabel } from "@/lib/entities";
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
  const hostName = host?.name ?? summary.host;
  return (
    <div className="q-ctx-foot">
      <span className="hst">
        <EntityAvatar seed={machineSeed(summary.host)} kind="machine" label={hostName} size={14} />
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
        <span className="br">
          <GitBranchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <TruncatedText className="q-mono">{summary.branch}</TruncatedText>
        </span>
      ) : null}
    </div>
  );
}
