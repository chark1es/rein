/**
 * Where an MCP App goes in a turn (ADR-149): under the tool call that
 * rendered it, outside the fold, so a run of calls folding up never hides or
 * reloads it. The frame, its bridge and its document code are one chunk,
 * loaded only for a call that carries an app.
 */
import { lazy, Suspense } from "react";

import type { ToolCall } from "@/gen";

const McpAppFrame = lazy(() => import("./McpAppFrame"));

export function McpAppSlot({ threadId, toolCall }: { threadId: string; toolCall: ToolCall }) {
  if (!toolCall.mcp_app) return null;
  return (
    <Suspense fallback={<div className="q-mcp-app" aria-hidden />}>
      <McpAppFrame threadId={threadId} toolCall={toolCall} />
    </Suspense>
  );
}
