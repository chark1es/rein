import { useTranslation } from "react-i18next";

import { useProjects } from "@/features/projects/store";
import type { ThreadSummary } from "@/gen";
import { projectName } from "@/lib/grouping";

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
