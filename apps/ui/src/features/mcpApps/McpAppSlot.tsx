/**
 * Where an MCP App goes in a turn (ADR-149): under the tool call that
 * rendered it, outside the fold, so a run of calls folding up never hides or
 * reloads it. The frame, its bridge and its document code are one chunk,
 * loaded only for a call that carries an app.
 *
 * If that chunk does not arrive, only the app's place says so, with Retry:
 * the tool call's row and output above it, and the rest of the thread
 * (pending approvals included), keep drawing (ADR-222).
 */
import { RefreshCwIcon } from "lucide-react";
import { Suspense } from "react";
import { useTranslation } from "react-i18next";

import { ChunkBoundary } from "@/components/thread/ChunkBoundary";
import { lazyChunk } from "@/components/thread/lazyChunk";
import type { ToolCall } from "@/gen";
import { appHeight } from "./heights";

const mcpAppFrame = lazyChunk(() => import("./McpAppFrame").then((module) => module?.default));

export function McpAppSlot({ threadId, toolCall }: { threadId: string; toolCall: ToolCall }) {
  if (!toolCall.mcp_app) return null;
  return (
    <ChunkBoundary reset={mcpAppFrame.reset} fallback={(retry) => <AppLoadFailed retry={retry} />}>
      <Suspense
        fallback={
          // As the frame's own box (mcpApps.css, which comes with it).
          <div
            aria-hidden
            style={{
              height: appHeight(threadId, toolCall.tool_call_id),
              margin: "4px 0 14px",
            }}
          />
        }
      >
        <mcpAppFrame.Component threadId={threadId} toolCall={toolCall} />
      </Suspense>
    </ChunkBoundary>
  );
}

function AppLoadFailed({ retry }: { retry: () => void }) {
  const { t } = useTranslation("common");
  return (
    <div className="q-ask-sub" data-mcp-app-failed>
      <span className="q-faint" style={{ fontSize: 12 }}>
        {t("crash.partLoadFailed")}
      </span>
      <button type="button" className="q-btn ghost" style={{ height: 24 }} onClick={retry}>
        <RefreshCwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("retry")}
      </button>
    </div>
  );
}
