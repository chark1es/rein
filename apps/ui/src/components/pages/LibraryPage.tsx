import { McpPage } from "@/features/mcp/McpPage";
import { SkillsPage } from "@/features/skills/SkillsPage";
import { WorkflowsPane } from "@/features/workflows/WorkflowsPane";

/**
 * Settings → Tools.
 *
 * MCP servers, Skills and Workflows are separate feature surfaces with their
 * own stores; this page only chooses between them from the route. Workflows
 * load on first open, with their strings (ADR-152).
 */
export function LibraryPage({ path }: { path?: string }) {
  const clean = path?.replace(/\/+$/, "") ?? "";
  if (clean === "/library/workflows" || clean.startsWith("/library/workflows/")) {
    return <WorkflowsPane path={clean} />;
  }
  const skillsPath = clean.endsWith("/skills");
  return skillsPath ? <SkillsPage /> : <McpPage />;
}
