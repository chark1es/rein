import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { completeTool } from "./api";
import {
  APP_MAX_HEIGHT,
  APP_MIN_HEIGHT,
  type AppHost,
  AppRefusal,
  createAppBridge,
  MAX_APP_CALLS_IN_FLIGHT,
  MAX_APP_MESSAGE_BYTES,
  RPC_INVALID_PARAMS,
  RPC_INVALID_REQUEST,
  RPC_METHOD_NOT_FOUND,
  RPC_REFUSED,
  readAppMessage,
  runAppTool,
} from "./bridge";

type Posted = {
  id?: unknown;
  method?: string;
  params?: unknown;
  result?: unknown;
  error?: { code: number; message: string };
};

function host(overrides: Partial<AppHost> = {}): AppHost & { posted: Posted[] } {
  const posted: Posted[] = [];
  return {
    posted,
    post: (message) => posted.push(message as Posted),
    hostContext: () => ({
      theme: "dark",
      displayMode: "inline",
      availableDisplayModes: ["inline"],
      containerDimensions: { width: 600, maxHeight: APP_MAX_HEIGHT },
      locale: "en",
      timeZone: "UTC",
      platform: "desktop",
      userAgent: "rein/test",
      deviceCapabilities: { touch: false, hover: true },
      safeAreaInsets: { top: 0, right: 0, bottom: 0, left: 0 },
    }),
    hostVersion: "9.9.9",
    toolInput: { values: [1, 2] },
    toolResult: { content: [], structuredContent: { ok: true } },
    callTool: vi.fn(async () => ({ content: [{ type: "text", text: "done" }] })),
    readResource: vi.fn(async () => ({ contents: [] })),
    openLink: vi.fn(async () => undefined),
    sendMessage: vi.fn(async () => undefined),
    onSize: vi.fn(),
    ...overrides,
  };
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("readAppMessage", () => {
  it("refuses what is not a JSON-RPC 2.0 message", () => {
    expect(readAppMessage("hello")).toHaveProperty("refused");
    expect(readAppMessage({ jsonrpc: "1.0", method: "x" })).toHaveProperty("refused");
    expect(readAppMessage({ jsonrpc: "2.0" })).toHaveProperty("refused");
    expect(readAppMessage({ jsonrpc: "2.0", id: {}, method: "x" })).toHaveProperty("refused");
    expect(readAppMessage({ jsonrpc: "2.0", id: 1, method: "x", params: [1] })).toHaveProperty(
      "refused",
    );
    expect(readAppMessage({ jsonrpc: "2.0", method: "m".repeat(200) })).toHaveProperty("refused");
    const cyclic: Record<string, unknown> = { jsonrpc: "2.0", method: "x" };
    cyclic.self = cyclic;
    expect(readAppMessage(cyclic)).toHaveProperty("refused", "unserializable");
  });

  it("refuses an oversized message but keeps its id to answer", () => {
    const big = {
      jsonrpc: "2.0",
      id: 7,
      method: "tools/call",
      params: { blob: "x".repeat(MAX_APP_MESSAGE_BYTES) },
    };
    expect(readAppMessage(big)).toEqual({ refused: "too large", id: 7 });
  });

  it("accepts requests, notifications and responses", () => {
    expect(readAppMessage({ jsonrpc: "2.0", id: 1, method: "ping" })).not.toHaveProperty("refused");
    expect(
      readAppMessage({ jsonrpc: "2.0", method: "ui/notifications/initialized" }),
    ).not.toHaveProperty("refused");
    expect(readAppMessage({ jsonrpc: "2.0", id: "a", result: {} })).not.toHaveProperty("refused");
  });
});

describe("createAppBridge", () => {
  it("answers ui/initialize and sends the call once the app is ready", () => {
    const app = host();
    const bridge = createAppBridge(app);
    bridge.receive({ jsonrpc: "2.0", id: 1, method: "ui/initialize", params: {} });
    const answer = app.posted[0];
    expect(answer?.id).toBe(1);
    expect(answer?.result).toMatchObject({
      protocolVersion: "2026-01-26",
      hostInfo: { name: "rein", version: "9.9.9" },
      hostContext: { theme: "dark" },
    });
    expect(bridge.initialized()).toBe(false);
    bridge.receive({ jsonrpc: "2.0", method: "ui/notifications/initialized" });
    expect(app.posted.slice(1).map((message) => message.method)).toEqual([
      "ui/notifications/tool-input",
      "ui/notifications/tool-result",
    ]);
    expect(app.posted[1]?.params).toEqual({ arguments: { values: [1, 2] } });
    // A second "initialized" does not resend the call.
    bridge.receive({ jsonrpc: "2.0", method: "ui/notifications/initialized" });
    expect(app.posted).toHaveLength(3);
    bridge.contextChanged();
    expect(app.posted[3]?.method).toBe("ui/notifications/host-context-changed");
  });

  it("rejects unknown methods and malformed messages with JSON-RPC errors", () => {
    const app = host();
    const bridge = createAppBridge(app);
    bridge.receive({ jsonrpc: "2.0", id: 2, method: "ui/update-model-context", params: {} });
    expect(app.posted[0]?.error?.code).toBe(RPC_METHOD_NOT_FOUND);
    bridge.receive({ jsonrpc: "2.0", id: 3, method: "tools/call", params: [] });
    expect(app.posted[1]?.error?.code).toBe(RPC_INVALID_REQUEST);
    bridge.receive({ jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: 5 } });
    expect(app.posted[2]?.error?.code).toBe(RPC_INVALID_PARAMS);
    bridge.receive({
      jsonrpc: "2.0",
      id: 5,
      method: "ui/open-link",
      params: { url: "javascript:alert(1)" },
    });
    expect(app.posted[3]?.error?.code).toBe(RPC_INVALID_PARAMS);
    expect(app.openLink).not.toHaveBeenCalled();
    // An unknown notification is dropped without an answer.
    bridge.receive({ jsonrpc: "2.0", method: "notifications/whatever" });
    expect(app.posted).toHaveLength(4);
  });

  it("runs tool calls through the host and returns their result", async () => {
    const app = host();
    const bridge = createAppBridge(app);
    bridge.receive({
      jsonrpc: "2.0",
      id: 9,
      method: "tools/call",
      params: { name: "refresh", arguments: { a: 1 } },
    });
    await flush();
    expect(app.callTool).toHaveBeenCalledWith("refresh", { a: 1 });
    expect(app.posted[0]).toMatchObject({
      id: 9,
      result: { content: [{ type: "text", text: "done" }] },
    });
  });

  it("turns a refusal into a JSON-RPC error the app can read", async () => {
    const app = host({
      callTool: vi.fn(async () => {
        throw new AppRefusal("declined by the person");
      }),
    });
    const bridge = createAppBridge(app);
    bridge.receive({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "write" } });
    await flush();
    expect(app.posted[0]?.error).toEqual({ code: RPC_REFUSED, message: "declined by the person" });
  });

  it("bounds the calls an app may have waiting", async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const app = host({
      callTool: vi.fn(async () => {
        await gate;
        return { content: [] };
      }),
    });
    const bridge = createAppBridge(app);
    for (let id = 1; id <= MAX_APP_CALLS_IN_FLIGHT + 1; id += 1) {
      bridge.receive({ jsonrpc: "2.0", id, method: "tools/call", params: { name: "slow" } });
    }
    expect(app.callTool).toHaveBeenCalledTimes(MAX_APP_CALLS_IN_FLIGHT);
    expect(app.posted[0]).toMatchObject({
      id: MAX_APP_CALLS_IN_FLIGHT + 1,
      error: { code: RPC_REFUSED },
    });
    release();
    await flush();
  });

  it("clamps the size the app reports", () => {
    const app = host();
    const bridge = createAppBridge(app);
    bridge.receive({
      jsonrpc: "2.0",
      method: "ui/notifications/size-changed",
      params: { height: 99_999 },
    });
    bridge.receive({
      jsonrpc: "2.0",
      method: "ui/notifications/size-changed",
      params: { height: 3 },
    });
    expect(app.onSize).toHaveBeenNthCalledWith(1, APP_MAX_HEIGHT);
    expect(app.onSize).toHaveBeenNthCalledWith(2, APP_MIN_HEIGHT);
  });

  it("takes only user text as a message", async () => {
    const app = host();
    const bridge = createAppBridge(app);
    bridge.receive({
      jsonrpc: "2.0",
      id: 1,
      method: "ui/message",
      params: { role: "assistant", content: [{ type: "text", text: "hi" }] },
    });
    bridge.receive({
      jsonrpc: "2.0",
      id: 2,
      method: "ui/message",
      params: { role: "user", content: [{ type: "image", data: "x" }] },
    });
    bridge.receive({
      jsonrpc: "2.0",
      id: 3,
      method: "ui/message",
      params: { role: "user", content: [{ type: "text", text: "Plot May too" }] },
    });
    await flush();
    expect(app.posted.filter((message) => message.error).map((message) => message.id)).toEqual([
      1, 2,
    ]);
    expect(app.sendMessage).toHaveBeenCalledExactlyOnceWith("Plot May too");
  });

  it("stops answering after teardown", () => {
    const app = host();
    const bridge = createAppBridge(app);
    bridge.receive({ jsonrpc: "2.0", id: 1, method: "ui/initialize", params: {} });
    bridge.receive({ jsonrpc: "2.0", method: "ui/notifications/initialized" });
    const before = app.posted.length;
    bridge.teardown("closed");
    expect(app.posted[before]?.method).toBe("ui/resource-teardown");
    bridge.receive({ jsonrpc: "2.0", id: 2, method: "ping" });
    bridge.contextChanged();
    expect(app.posted).toHaveLength(before + 1);
  });
});

describe("runAppTool", () => {
  const gate = (info: { callable: boolean; read_only: boolean }, yes: boolean) => ({
    info: vi.fn(async () => ({ ...info, title: "Refresh" })),
    confirm: vi.fn(async () => yes),
    call: vi.fn(async () => ({ content: [] })),
  });

  it("refuses a tool the app may not call without asking", async () => {
    const checks = gate({ callable: false, read_only: true }, true);
    await expect(runAppTool(checks, "x", {})).rejects.toBeInstanceOf(AppRefusal);
    expect(checks.confirm).not.toHaveBeenCalled();
    expect(checks.call).not.toHaveBeenCalled();
  });

  it("runs a read-only tool without asking", async () => {
    const checks = gate({ callable: true, read_only: true }, false);
    await runAppTool(checks, "x", { a: 1 });
    expect(checks.confirm).not.toHaveBeenCalled();
    expect(checks.call).toHaveBeenCalledWith("x", { a: 1 });
  });

  it("asks before a tool that changes things and respects a no", async () => {
    const declined = gate({ callable: true, read_only: false }, false);
    await expect(runAppTool(declined, "x", {})).rejects.toBeInstanceOf(AppRefusal);
    // The question names the real tool, not only the title the server chose.
    expect(declined.confirm).toHaveBeenCalledWith("x", "Refresh", {});
    expect(declined.call).not.toHaveBeenCalled();
    const allowed = gate({ callable: true, read_only: false }, true);
    await runAppTool(allowed, "x", {});
    expect(allowed.call).toHaveBeenCalled();
  });

  it("never asks or runs once the frame stopped while the lookup was on its way", async () => {
    let answer: (info: { callable: boolean; read_only: boolean; title: string | null }) => void =
      () => undefined;
    let live = true;
    const late = {
      info: vi.fn(
        () =>
          new Promise<{ callable: boolean; read_only: boolean; title: string | null }>(
            (resolve) => {
              answer = resolve;
            },
          ),
      ),
      confirm: vi.fn(async () => true),
      call: vi.fn(async () => ({ content: [] })),
      live: () => live,
    };
    const running = runAppTool(late, "x", {});
    // Apps turned off (or the frame closed) before the daemon answered.
    live = false;
    answer({ callable: true, read_only: false, title: null });
    await expect(running).rejects.toBeInstanceOf(AppRefusal);
    expect(late.confirm).not.toHaveBeenCalled();
    expect(late.call).not.toHaveBeenCalled();
  });

  it("does not run a tool the person allowed after the frame stopped", async () => {
    let live = true;
    const checks = {
      info: vi.fn(async () => ({ callable: true, read_only: false, title: null })),
      confirm: vi.fn(async () => {
        live = false;
        return true;
      }),
      call: vi.fn(async () => ({ content: [] })),
      live: () => live,
    };
    await expect(runAppTool(checks, "x", {})).rejects.toBeInstanceOf(AppRefusal);
    expect(checks.call).not.toHaveBeenCalled();
  });
});

/**
 * Just enough JSON Schema (draft 2020-12, the keywords the vendored MCP Apps
 * schema uses) to check a message the way the SDK's zod schema does.
 */
type Schema = Record<string, unknown>;
function schemaErrors(schema: Schema, value: unknown, root: Schema, path = "$"): string[] {
  if (typeof schema.$ref === "string") {
    const name = schema.$ref.replace("#/$defs/", "");
    return schemaErrors((root.$defs as Record<string, Schema>)[name] as Schema, value, root, path);
  }
  const errors: string[] = [];
  if (Array.isArray(schema.anyOf)) {
    const ok = (schema.anyOf as Schema[]).some(
      (s) => schemaErrors(s, value, root, path).length === 0,
    );
    if (!ok) errors.push(`${path}: matches no anyOf branch`);
  }
  if (Array.isArray(schema.allOf)) {
    for (const s of schema.allOf as Schema[]) errors.push(...schemaErrors(s, value, root, path));
  }
  if ("const" in schema && value !== schema.const)
    errors.push(`${path}: not ${String(schema.const)}`);
  if (Array.isArray(schema.enum) && !schema.enum.includes(value))
    errors.push(`${path}: not in enum`);
  const type = schema.type;
  const isObject = typeof value === "object" && value !== null && !Array.isArray(value);
  if (type === "object" && !isObject) return [...errors, `${path}: not an object`];
  if (type === "array" && !Array.isArray(value)) return [...errors, `${path}: not an array`];
  if (type === "string" && typeof value !== "string") return [...errors, `${path}: not a string`];
  if (type === "boolean" && typeof value !== "boolean")
    return [...errors, `${path}: not a boolean`];
  if ((type === "number" || type === "integer") && typeof value !== "number") {
    return [...errors, `${path}: not a number`];
  }
  if (isObject) {
    const record = value as Record<string, unknown>;
    for (const key of (schema.required as string[] | undefined) ?? []) {
      if (!(key in record)) errors.push(`${path}.${key}: required`);
    }
    const properties = (schema.properties as Record<string, Schema> | undefined) ?? {};
    for (const [key, child] of Object.entries(record)) {
      if (properties[key])
        errors.push(...schemaErrors(properties[key], child, root, `${path}.${key}`));
      else if (typeof schema.additionalProperties === "object") {
        errors.push(
          ...schemaErrors(schema.additionalProperties as Schema, child, root, `${path}.${key}`),
        );
      }
    }
  }
  if (Array.isArray(value) && typeof schema.items === "object") {
    value.forEach((item, index) => {
      errors.push(...schemaErrors(schema.items as Schema, item, root, `${path}[${index}]`));
    });
  }
  return errors;
}

describe("ui/initialize against the MCP Apps SDK schema", () => {
  const schema = JSON.parse(
    readFileSync(
      new URL("./fixtures/ext-apps-initialize-result.schema.json", import.meta.url),
      "utf8",
    ),
  ) as Schema;
  const initialize = (overrides: Partial<AppHost>) => {
    const app = host(overrides);
    createAppBridge(app).receive({ jsonrpc: "2.0", id: 1, method: "ui/initialize", params: {} });
    return app.posted[0]?.result;
  };

  it("passes without toolInfo, and with a complete tool", () => {
    expect(schemaErrors(schema, initialize({}), schema)).toEqual([]);
    const base = host().hostContext();
    const withTool = initialize({
      hostContext: () => ({
        ...base,
        toolInfo: {
          tool: { name: "chart", inputSchema: { type: "object", properties: {} } },
        },
      }),
    });
    expect(schemaErrors(schema, withTool, schema)).toEqual([]);
  });

  it("leaves out a tool whose inputSchema is not an object schema", () => {
    const base = host().hostContext();
    for (const inputSchema of [{}, { type: "string" }, { properties: {} }]) {
      const tool = completeTool({ name: "chart", inputSchema });
      expect(tool).toBeNull();
      // What the frame sends with that answer: no toolInfo at all.
      const sent = initialize({
        hostContext: () => ({ ...base, ...(tool ? { toolInfo: { tool } } : {}) }),
      });
      expect(schemaErrors(schema, sent, schema)).toEqual([]);
      // Sent as it was, the SDK would refuse it.
      const raw = initialize({
        hostContext: () => ({ ...base, toolInfo: { tool: { name: "chart", inputSchema } } }),
      });
      expect(schemaErrors(schema, raw, schema)).not.toEqual([]);
    }
    const good = completeTool({ name: "chart", inputSchema: { type: "object" } });
    expect(good).not.toBeNull();
  });

  it("rejects the name-only toolInfo the SDK would refuse", () => {
    const base = host().hostContext();
    const nameOnly = initialize({
      hostContext: () => ({ ...base, toolInfo: { tool: { name: "chart" } } }),
    });
    expect(schemaErrors(schema, nameOnly, schema)).toContain(
      "$.hostContext.toolInfo.tool.inputSchema: required",
    );
  });
});
