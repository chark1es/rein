/**
 * The host half of the MCP Apps bridge (ADR-149, MCP Apps 2026-01-26).
 *
 * An app runs in a sandboxed frame and talks to rein with JSON-RPC 2.0 over
 * `postMessage`. Everything the frame sends is untrusted: it is checked here
 * (shape, size, method) before any of it reaches the daemon, and every tool
 * call still goes through the hub under the thread's scope, which checks it
 * again. Nothing in this file touches the DOM, so it is tested directly.
 */

import { APP_DEFAULT_HEIGHT } from "./heights";

export { APP_DEFAULT_HEIGHT };

export const MCP_APP_PROTOCOL_VERSION = "2026-01-26";

/** Largest message accepted from an app, serialized. */
export const MAX_APP_MESSAGE_BYTES = 1024 * 1024;
/** Tool calls and resource reads an app may have waiting at once. */
export const MAX_APP_CALLS_IN_FLIGHT = 4;
export const APP_MIN_HEIGHT = 80;
export const APP_MAX_HEIGHT = 2000;

const MAX_METHOD_LENGTH = 128;
const MAX_TEXT_LENGTH = 16 * 1024;

export const RPC_INVALID_REQUEST = -32600;
export const RPC_METHOD_NOT_FOUND = -32601;
export const RPC_INVALID_PARAMS = -32602;
/** The host refused: the person said no, or the request is not allowed. */
export const RPC_REFUSED = -32000;

export type JsonRpcId = string | number;

export type AppToolResult = {
  content: unknown[];
  structuredContent?: unknown;
  isError?: boolean;
  _meta?: unknown;
};

export type AppHostContext = {
  theme: "light" | "dark";
  styles?: { variables: Record<string, string> };
  displayMode: "inline";
  availableDisplayModes: ["inline"];
  containerDimensions: { width: number; maxHeight: number };
  locale: string;
  timeZone: string;
  platform: "web" | "desktop" | "mobile";
  userAgent: string;
  deviceCapabilities: { touch: boolean; hover: boolean };
  safeAreaInsets: { top: number; right: number; bottom: number; left: number };
  /** Only a complete MCP `Tool` (with `inputSchema`); the SDK rejects less. */
  toolInfo?: { tool: Record<string, unknown> };
};

/** A refusal the app gets as a JSON-RPC error. */
export class AppRefusal extends Error {
  constructor(
    message: string,
    readonly code: number = RPC_REFUSED,
  ) {
    super(message);
  }
}

export type AppHost = {
  /** Posts one message into the frame. */
  post(message: unknown): void;
  hostContext(): AppHostContext;
  hostVersion: string;
  /** The call that rendered the app: sent once the app says it is ready. */
  toolInput: unknown;
  toolResult: unknown;
  callTool(name: string, args: Record<string, unknown>): Promise<AppToolResult>;
  readResource(uri: string): Promise<{ contents: unknown[] }>;
  openLink(url: string): Promise<void>;
  sendMessage(text: string): Promise<void>;
  onSize(height: number): void;
};

type Incoming = {
  jsonrpc: "2.0";
  id?: JsonRpcId;
  method?: string;
  params?: unknown;
  result?: unknown;
  error?: unknown;
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isId(value: unknown): value is JsonRpcId {
  return (
    (typeof value === "string" && value.length <= 128) ||
    (typeof value === "number" && Number.isFinite(value))
  );
}

/**
 * Reads one message from the frame, or says why it is refused. A message
 * that cannot be serialized, is larger than {@link MAX_APP_MESSAGE_BYTES},
 * is not JSON-RPC 2.0 or names no method is refused.
 */
type Refused = { refused: string; id?: JsonRpcId };

function refused(reason: string, id: JsonRpcId | undefined): Refused {
  return id === undefined ? { refused: reason } : { refused: reason, id };
}

export function readAppMessage(data: unknown): Incoming | Refused {
  let size: number;
  try {
    size = new TextEncoder().encode(JSON.stringify(data) ?? "").length;
  } catch {
    return { refused: "unserializable" };
  }
  const id = isRecord(data) && isId(data.id) ? data.id : undefined;
  if (size > MAX_APP_MESSAGE_BYTES) return refused("too large", id);
  if (!isRecord(data) || data.jsonrpc !== "2.0") return { refused: "not JSON-RPC 2.0" };
  if (data.id !== undefined && !isId(data.id)) return { refused: "bad id" };
  if (data.method !== undefined) {
    if (typeof data.method !== "string" || data.method.length > MAX_METHOD_LENGTH) {
      return refused("bad method", id);
    }
    if (data.params !== undefined && !isRecord(data.params)) {
      return refused("params must be an object", id);
    }
  } else if (data.id === undefined || (!("result" in data) && !("error" in data))) {
    return { refused: "neither a request nor a response" };
  }
  return data as Incoming;
}

export function clampAppHeight(height: number): number {
  if (!Number.isFinite(height)) return APP_DEFAULT_HEIGHT;
  return Math.round(Math.min(APP_MAX_HEIGHT, Math.max(APP_MIN_HEIGHT, height)));
}

/** The text of a `ui/message` request: one or more text blocks, bounded. */
function messageText(params: Record<string, unknown>): string | null {
  const content = Array.isArray(params.content) ? params.content : [params.content];
  const parts: string[] = [];
  for (const block of content) {
    if (!isRecord(block) || block.type !== "text" || typeof block.text !== "string") return null;
    parts.push(block.text);
  }
  const text = parts.join("\n").trim();
  return text && text.length <= MAX_TEXT_LENGTH ? text : null;
}

export type AppBridge = {
  /** Handles one message from the frame. */
  receive(data: unknown): void;
  /** Tells the app the host context changed (theme, width). */
  contextChanged(): void;
  /** Asks the app to wind down, then stops answering it. */
  teardown(reason: string): void;
  /** Whether the app finished `ui/initialize`. */
  initialized(): boolean;
};

/** Builds the bridge for one app document. */
export function createAppBridge(host: AppHost): AppBridge {
  let initialized = false;
  let stopped = false;
  let inFlight = 0;
  let nextId = 1;

  const respond = (id: JsonRpcId, result: unknown) => {
    if (!stopped) host.post({ jsonrpc: "2.0", id, result });
  };
  const fail = (id: JsonRpcId | undefined, code: number, message: string) => {
    if (id !== undefined && !stopped) host.post({ jsonrpc: "2.0", id, error: { code, message } });
  };
  const notify = (method: string, params: unknown) => {
    if (!stopped) host.post({ jsonrpc: "2.0", method, params });
  };

  /** Runs a request that waits on the daemon or the person, bounded. */
  const run = (id: JsonRpcId | undefined, work: () => Promise<unknown>) => {
    if (id === undefined) return;
    if (inFlight >= MAX_APP_CALLS_IN_FLIGHT) {
      fail(id, RPC_REFUSED, "too many requests at once");
      return;
    }
    inFlight += 1;
    void work()
      .then(
        (result) => respond(id, result),
        (error: unknown) => {
          const refusal = error instanceof AppRefusal ? error : null;
          fail(
            id,
            refusal?.code ?? RPC_REFUSED,
            refusal?.message ?? (error instanceof Error ? error.message : "request failed"),
          );
        },
      )
      .finally(() => {
        inFlight -= 1;
      });
  };

  const handle = (message: Incoming) => {
    const { id, method } = message;
    const params = isRecord(message.params) ? message.params : {};
    switch (method) {
      case "ui/initialize":
        if (id === undefined) return;
        respond(id, {
          protocolVersion: MCP_APP_PROTOCOL_VERSION,
          hostInfo: { name: "rein", version: host.hostVersion },
          hostCapabilities: {
            openLinks: {},
            serverTools: {},
            serverResources: {},
            logging: {},
          },
          hostContext: host.hostContext(),
        });
        return;
      case "ui/notifications/initialized":
        if (initialized) return;
        initialized = true;
        notify("ui/notifications/tool-input", {
          arguments: isRecord(host.toolInput) ? host.toolInput : {},
        });
        if (host.toolResult !== undefined && host.toolResult !== null) {
          notify("ui/notifications/tool-result", host.toolResult);
        }
        return;
      case "ping":
        if (id !== undefined) respond(id, {});
        return;
      case "tools/call": {
        const name = params.name;
        const args = params.arguments ?? {};
        if (typeof name !== "string" || name === "" || name.length > 256 || !isRecord(args)) {
          fail(id, RPC_INVALID_PARAMS, "tools/call needs a name and object arguments");
          return;
        }
        run(id, () => host.callTool(name, args));
        return;
      }
      case "resources/read": {
        const uri = params.uri;
        if (typeof uri !== "string" || uri === "" || uri.length > 4096) {
          fail(id, RPC_INVALID_PARAMS, "resources/read needs a uri");
          return;
        }
        run(id, () => host.readResource(uri));
        return;
      }
      case "ui/open-link": {
        const url = params.url;
        if (typeof url !== "string" || !/^https?:\/\//i.test(url) || url.length > 4096) {
          fail(id, RPC_INVALID_PARAMS, "only http and https links open");
          return;
        }
        run(id, async () => {
          await host.openLink(url);
          return {};
        });
        return;
      }
      case "ui/message": {
        const text = messageText(params);
        if (text === null || (params.role !== undefined && params.role !== "user")) {
          fail(id, RPC_INVALID_PARAMS, "ui/message takes user text");
          return;
        }
        run(id, async () => {
          await host.sendMessage(text);
          return {};
        });
        return;
      }
      case "ui/request-display-mode":
        // Apps stay inline in the thread; the answer says so.
        if (id !== undefined) respond(id, { mode: "inline" });
        return;
      case "ui/notifications/size-changed":
        if (typeof params.height === "number") host.onSize(clampAppHeight(params.height));
        return;
      case "notifications/message":
        return;
      default:
        if (method?.startsWith("notifications/") || method?.startsWith("ui/notifications/")) return;
        fail(id, RPC_METHOD_NOT_FOUND, `rein does not offer ${method ?? "that"} to apps`);
    }
  };

  return {
    receive(data) {
      if (stopped) return;
      const message = readAppMessage(data);
      if ("refused" in message) {
        fail(message.id, RPC_INVALID_REQUEST, `refused: ${message.refused}`);
        return;
      }
      // A response to one of our requests (teardown); nothing waits on it.
      if (message.method === undefined) return;
      handle(message);
    },
    contextChanged() {
      if (initialized) notify("ui/notifications/host-context-changed", host.hostContext());
    },
    teardown(reason) {
      if (stopped) return;
      if (initialized) {
        host.post({
          jsonrpc: "2.0",
          id: `rein-teardown-${nextId++}`,
          method: "ui/resource-teardown",
          params: { reason },
        });
      }
      stopped = true;
    },
    initialized: () => initialized,
  };
}

/** What deciding one app tool call needs (`McpAppFrame` passes the real ones). */
export type AppToolGate = {
  info(name: string): Promise<{ callable: boolean; read_only: boolean; title: string | null }>;
  /** Asks the person, showing the real tool name, its title and all arguments. */
  confirm(tool: string, title: string | null, args: Record<string, unknown>): Promise<boolean>;
  call(name: string, args: Record<string, unknown>): Promise<AppToolResult>;
  /**
   * Whether the frame that asked is still the live one. Checked after every
   * wait: a lookup answered after the app was turned off or closed never
   * raises an approval or runs the tool.
   */
  live?(): boolean;
};

/**
 * Runs one tool call an app asked for: only a tool the daemon says this app
 * may call, and one that is not read-only only after the person said yes.
 * The daemon checks the thread's scope again when it runs the call.
 */
export async function runAppTool(
  gate: AppToolGate,
  name: string,
  args: Record<string, unknown>,
): Promise<AppToolResult> {
  const stopped = () => gate.live !== undefined && !gate.live();
  const info = await gate.info(name);
  if (stopped()) throw new AppRefusal("the app has stopped");
  if (!info.callable) throw new AppRefusal("this app cannot call that tool");
  if (!info.read_only && !(await gate.confirm(name, info.title, args))) {
    throw new AppRefusal("declined by the person");
  }
  if (stopped()) throw new AppRefusal("the app has stopped");
  return gate.call(name, args);
}
