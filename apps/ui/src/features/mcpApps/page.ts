/**
 * A page the thread's own agent showed with rein's `html_render` (ADR-270).
 *
 * It uses the MCP App frame, with less behind it: the computer declares no
 * origins and no device features for it, and refuses it every tool, because
 * it belongs to no server.
 */
import type { McpAppRef } from "@/gen";

/** The `server_id` of such a page (`BUILT_IN_ID` in `rein-mcp/src/apps.rs`). */
const BUILT_IN_ID = "rein";

/** The page's title, `""` when it has none, or `null` for a server's app. */
export function pageTitle(app: McpAppRef): string | null {
  if (app.server_id !== BUILT_IN_ID) return null;
  const result = app.result as { structuredContent?: { title?: unknown } } | null;
  const title = result?.structuredContent?.title;
  return typeof title === "string" ? title : "";
}
