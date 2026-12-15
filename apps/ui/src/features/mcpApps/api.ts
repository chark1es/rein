/**
 * MCP App requests to the thread's own computer (ADR-149).
 *
 * The daemon reads the app's `ui://` document and runs its tool calls; the
 * client only asks, through the same connection as everything else, so an
 * app works the same through the relay.
 */
import type { McpAppCsp, McpAppPermissions, McpAppToolInfo, McpRequest } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import { threadTarget } from "@/lib/store/appStore";

import type { AppToolResult } from "./bridge";

/** Largest document the client puts together (the daemon caps it too). */
const MAX_DOCUMENT_BYTES = 5 * 1024 * 1024;
const MAX_PARTS = 64;

export type AppDocument = {
  html: string;
  csp: McpAppCsp;
  permissions: McpAppPermissions;
  prefersBorder: boolean;
  /**
   * The rendering tool's full MCP definition, for the app's `toolInfo`;
   * `null` when the daemon could not name it (the frame then sends none).
   */
  tool: Record<string, unknown> | null;
};

/** Which app a request is for: the thread and its journaled tool call. */
export type AppTarget = { threadId: string; toolCallId: string };

/** Why an app request failed, in the words the frame shows. */
export class AppRequestError extends Error {
  constructor(
    message: string,
    /**
     * `outdated`: the computer's rein predates MCP Apps. `off`: the app's
     * server has its apps turned off on that computer. `gone`: the server
     * that showed the app was removed or replaced. `cancelled`: the frame
     * stopped wanting the answer (turned off, closed).
     */
    readonly kind: "outdated" | "offline" | "refused" | "off" | "gone" | "cancelled",
  ) {
    super(message);
  }
}

/** A refusal from a daemon that does not know the request at all. */
export function isOutdatedRefusal(error: unknown): boolean {
  if (!(error instanceof ReinRequestError)) return false;
  const proto = error.proto as { code?: string; message?: string };
  return (
    proto.code === "invalid_request" && /unknown variant|unknown field/i.test(proto.message ?? "")
  );
}

/**
 * The daemon's refusal for an app whose server has apps turned off: code
 * `conflict`, message "MCP Apps are off ..." (ADR-149).
 */
export function isAppsOffRefusal(error: unknown): boolean {
  if (!(error instanceof ReinRequestError)) return false;
  const proto = error.proto as { code?: string; message?: string };
  return proto.code === "conflict" && /^MCP Apps are off\b/.test(proto.message ?? "");
}

/**
 * The daemon's refusal for an app whose server is gone or was replaced
 * (removed, given another endpoint, or shared again as another server):
 * code `conflict`, message "... is not the server that showed this app ..."
 * (ADR-149).
 */
export function isAppGoneRefusal(error: unknown): boolean {
  if (!(error instanceof ReinRequestError)) return false;
  const proto = error.proto as { code?: string; message?: string };
  return (
    proto.code === "conflict" &&
    /is not the server that showed this app any more/.test(proto.message ?? "")
  );
}

/** Test seam: replace the request path with a deterministic responder. */
type Sender = (threadId: string, request: McpRequest) => Promise<{ type: string } & object>;
let sender: Sender | null = null;

export function setAppSenderForTests(next: Sender | null): void {
  sender = next;
}

async function send(threadId: string, build: (own: string) => McpRequest) {
  const { threadId: own, client } = threadTarget(threadId);
  const request = build(own);
  if (sender) return sender(threadId, request);
  // i18n-ignore-next-line: the frame shows its own words for an offline computer
  if (!client) throw new AppRequestError("not connected", "offline");
  try {
    return await client.request({ type: "mcp", request });
  } catch (error) {
    // i18n-ignore-next-line: the frame shows its own words for an outdated computer
    if (isOutdatedRefusal(error)) throw new AppRequestError("outdated", "outdated");
    // i18n-ignore-next-line: the frame shows its own words for apps that are off
    if (isAppsOffRefusal(error)) throw new AppRequestError("off", "off");
    // i18n-ignore-next-line: the frame shows its own words for a replaced server
    if (isAppGoneRefusal(error)) throw new AppRequestError("gone", "gone");
    const message =
      error instanceof ReinRequestError
        ? ((error.proto as { message?: string }).message ?? error.message)
        : error instanceof Error
          ? error.message
          : String(error);
    // i18n-ignore-next-line: only a daemon bug answers this way; the frame shows it under its own failure words
    throw new AppRequestError(message, "refused");
  }
}

/**
 * Reads the whole document, a part at a time. Once `signal` is aborted (the
 * frame was turned off or closed) no further part is asked for and the load
 * fails as `cancelled`, whatever arrives later.
 */
export async function loadAppDocument(
  { threadId, toolCallId }: AppTarget,
  signal?: AbortSignal,
): Promise<AppDocument> {
  const live = () => {
    // i18n-ignore-next-line: never shown; the frame that stopped drops it
    if (signal?.aborted) throw new AppRequestError("cancelled", "cancelled");
  };
  let html = "";
  let offset = 0;
  let digest: string | undefined;
  let first: {
    csp: McpAppCsp;
    permissions: McpAppPermissions;
    prefers_border?: boolean;
    tool?: unknown;
  } | null = null;
  for (let part = 0; part < MAX_PARTS; part += 1) {
    live();
    const response = await send(threadId, (own) => ({
      type: "read_app_document",
      thread_id: own,
      tool_call_id: toolCallId,
      offset,
      ...(digest ? { digest } : {}),
    }));
    live();
    if (response.type !== "mcp_app_document" || !("document" in response)) {
      // i18n-ignore-next-line: only a daemon bug answers this way; the frame shows it under its own failure words
      throw new AppRequestError("unexpected answer", "refused");
    }
    const document = response.document as {
      html: string;
      next_offset: number | null;
      digest: string;
      csp: McpAppCsp;
      permissions: McpAppPermissions;
      prefers_border?: boolean;
      tool?: unknown;
    };
    first ??= document;
    digest = document.digest;
    html += document.html;
    // i18n-ignore-next-line: only a daemon bug answers this way; the frame shows it under its own failure words
    if (html.length > MAX_DOCUMENT_BYTES) throw new AppRequestError("too large", "refused");
    if (document.next_offset === null || document.next_offset === undefined) {
      return {
        html,
        csp: first.csp,
        permissions: first.permissions,
        prefersBorder: first.prefers_border === true,
        tool: completeTool(first.tool),
      };
    }
    // i18n-ignore-next-line: only a daemon bug answers this way; the frame shows it under its own failure words
    if (document.next_offset <= offset) throw new AppRequestError("bad part", "refused");
    offset = Number(document.next_offset);
  }
  // i18n-ignore-next-line: only a daemon bug answers this way; the frame shows it under its own failure words
  throw new AppRequestError("too many parts", "refused");
}

/**
 * A tool definition complete enough for the MCP Apps SDK's `toolInfo.tool`:
 * a name and an `inputSchema` of `type: "object"`, as the SDK's schema
 * requires. Anything less is left out, because the SDK rejects
 * `ui/initialize` with a partial one.
 */
export function completeTool(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  const tool = value as Record<string, unknown>;
  const schema = tool.inputSchema;
  if (typeof tool.name !== "string" || tool.name === "") return null;
  if (typeof schema !== "object" || schema === null || Array.isArray(schema)) return null;
  if ((schema as Record<string, unknown>).type !== "object") return null;
  return tool;
}

export async function appToolInfo(
  { threadId, toolCallId }: AppTarget,
  tool: string,
): Promise<McpAppToolInfo> {
  const response = await send(threadId, (own) => ({
    type: "get_app_tool",
    thread_id: own,
    tool_call_id: toolCallId,
    tool,
  }));
  if (response.type !== "mcp_app_tool" || !("info" in response)) {
    // i18n-ignore-next-line: only a daemon bug answers this way; the frame shows it under its own failure words
    throw new AppRequestError("unexpected answer", "refused");
  }
  return response.info as McpAppToolInfo;
}

export async function callAppTool(
  { threadId, toolCallId }: AppTarget,
  tool: string,
  args: Record<string, unknown>,
): Promise<AppToolResult> {
  const response = await send(threadId, (own) => ({
    type: "call_app_tool",
    thread_id: own,
    tool_call_id: toolCallId,
    tool,
    arguments: args,
  }));
  if (response.type !== "mcp_app_tool_result" || !("result" in response)) {
    // i18n-ignore-next-line: only a daemon bug answers this way; the frame shows it under its own failure words
    throw new AppRequestError("unexpected answer", "refused");
  }
  const result = response.result as AppToolResult;
  return { ...result, content: Array.isArray(result?.content) ? result.content : [] };
}

export async function readAppResource(
  { threadId, toolCallId }: AppTarget,
  uri: string,
): Promise<{ contents: unknown[] }> {
  const response = await send(threadId, (own) => ({
    type: "read_app_resource",
    thread_id: own,
    tool_call_id: toolCallId,
    uri,
  }));
  if (response.type !== "mcp_app_resource" || !("contents" in response)) {
    // i18n-ignore-next-line: only a daemon bug answers this way; the frame shows it under its own failure words
    throw new AppRequestError("unexpected answer", "refused");
  }
  return { contents: response.contents as unknown[] };
}
