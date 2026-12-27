// Cursor's local agent through @cursor/sdk 1.7.0. docs/providers/cursor.md
// explains the permission levels and what the SDK leaves out.
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

/** The SDK reopens an agent from its own store. It does not replay history. */
export const canResume = true;

const AUTH_REQUIRED = -32000;
const MAX_TEXT = 32_000;
const OUTPUT_INTERVAL_MS = 200;
const IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);

const MODES = [
  { id: "plan", name: "Plan" },
  { id: "full", name: "Full access" },
];

const READ_TOOLS = ["read", "grep", "glob", "ls", "readLints", "semSearch", "readTodos", "updateTodos"];
// Only allow known read tools in Plan.
const PLAN_TOOLS = [...READ_TOOLS, "createPlan"];
// Raised after a turn already ended, when the SDK's reconnects save nothing new.
const HARMLESS_AFTER_TURN = new Set([
  "Agent turn stopped after repeated resume attempts made no progress",
  "Connection failed repeatedly",
]);

const refuse = (reason) => ({ execute: async () => { throw new Error(reason); } });
const NO_WRITES = refuse("Built-in file editing is off in this permission level.");
const NO_DELETES = refuse("Deleting files is off in this permission level.");

const textContent = (text) => ({ type: "content", content: { type: "text", text } });
const clip = (text) => (text.length > MAX_TEXT ? `${text.slice(0, MAX_TEXT)}\n[truncated]` : text);

/** Replaces known secrets in every string of a value. */
function makeRedactor(secrets) {
  const known = [...new Set(secrets)].filter((secret) => secret.length >= 8)
    .sort((a, b) => b.length - a.length);
  return function redact(value) {
    if (typeof value === "string") {
      return known.reduce((text, secret) => text.replaceAll(secret, "[redacted]"), value);
    }
    if (typeof value === "bigint") return value.toString();
    if (Array.isArray(value)) return value.map(redact);
    if (value && typeof value === "object") {
      return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, redact(item)]));
    }
    return value;
  };
}

// Each bridge owns one session. Keep the Cursor key for retries, and
// remove both variables before loading the SDK or starting any commands.
const apiKey = process.env.CURSOR_API_KEY?.trim() || undefined;
delete process.env.CURSOR_API_KEY;
delete process.env.GROK_BUILD_API_KEY;
const { Agent, AuthenticationError, Cursor } = await import("@cursor/sdk");

function pairs(list, what) {
  if (list === undefined) return {};
  if (!Array.isArray(list)) throw new Error(`${what} must be a list.`);
  return Object.fromEntries(list.map(({ name, value }) => {
    if (typeof name !== "string" || typeof value !== "string") throw new Error(`${what} is not valid.`);
    return [name, value];
  }));
}

/** ACP's server list as the SDK's record, with the credentials it holds. */
function convertMcpServers(list) {
  const servers = Object.create(null);
  const secrets = [];
  for (const server of list) {
    const { name, type = "stdio" } = server;
    if (typeof name !== "string" || !name || Object.hasOwn(servers, name)) {
      throw new Error("An MCP server has a missing, reserved or repeated name.");
    }
    if (type === "http" || type === "sse") {
      const headers = pairs(server.headers, `The headers of MCP server ${name}`);
      for (const value of Object.values(headers)) {
        secrets.push(value, value.replace(/^\S+\s+/, ""));
      }
      servers[name] = { type, url: server.url, headers };
    } else if (type === "stdio") {
      const env = pairs(server.env, `The environment of MCP server ${name}`);
      for (const [key, value] of Object.entries(env)) {
        if (/key|token|secret|password|auth/i.test(key)) secrets.push(value);
      }
      servers[name] = { type, command: server.command, args: server.args ?? [], env };
    } else {
      throw new Error(`MCP server ${name} uses the unsupported transport "${type}".`);
    }
  }
  return { servers, secrets };
}

/** One entry per model, then one per variant, as `id[param=value,...]`. */
function modelChoices(items) {
  const choices = new Map();
  const add = (id, name, description, selection) => {
    if (!choices.has(id)) {
      choices.set(id, { model: { id, name, ...(description ? { description } : {}) }, selection });
    }
  };
  const select = (item, variant) => ({
    id: item.id,
    ...(variant?.params.length ? { params: variant.params } : {}),
    ...(variant?.isMaxMode ? { maxMode: true } : {}),
  });
  for (const item of items) {
    const variants = item.variants ?? [];
    const preferred = variants.find((variant) => variant.isDefault) ?? variants[0];
    add(item.id, item.displayName || item.id, item.description, select(item, preferred));
    for (const variant of variants) {
      if (variant === preferred || !variant.params.length) continue;
      const params = variant.params.map(({ id, value }) => `${id}=${value}`).join(",");
      const name = variant.displayName && variant.displayName !== item.displayName
        ? variant.displayName : `${item.displayName || item.id} (${params})`;
      add(`${item.id}[${params}]`, name, variant.description, select(item, variant));
    }
  }
  return choices;
}

function contextWindow(selection) {
  const value = selection.params?.find(({ id }) => id === "context")?.value ?? "";
  const [, count, unit] = /^(\d+)([km])$/i.exec(value.trim()) ?? [];
  return count ? Number(count) * (unit.toLowerCase() === "m" ? 1_000_000 : 1_000) : undefined;
}

/** How an attachment is named to the model: by its path when it is a file here. */
function location(uri) {
  try {
    return uri.startsWith("file:") ? fileURLToPath(uri) : uri;
  } catch {
    return String(uri);
  }
}

/** ACP prompt blocks as an SDK message. Anything it cannot carry is refused. */
function convertPrompt(blocks) {
  const texts = [];
  const images = [];
  const addImage = (data, mimeType) => {
    if (!IMAGE_TYPES.has(mimeType) || typeof data !== "string" || !data) {
      throw new Error(`Cursor cannot read this image (${mimeType ?? "unknown type"}). Use PNG, JPEG, GIF or WebP.`);
    }
    images.push({ data, mimeType });
  };
  for (const block of blocks) {
    if (block.type === "text") {
      texts.push(block.text);
    } else if (block.type === "image") {
      addImage(block.data, block.mimeType);
    } else if (block.type === "resource_link") {
      texts.push(`[Attached file "${block.name}": ${location(block.uri)}]`);
    } else if (block.type === "resource" && typeof block.resource?.text === "string") {
      texts.push(`[Attached file: ${location(block.resource.uri)}]\n${block.resource.text}`);
    } else if (block.type === "resource" && IMAGE_TYPES.has(block.resource?.mimeType)) {
      addImage(block.resource.blob, block.resource.mimeType);
    } else {
      throw new Error(`The Cursor SDK does not accept "${block.type}" attachments of this kind.`);
    }
  }
  const text = texts.filter((part) => part?.trim()).join("\n\n");
  if (!text && !images.length) throw new Error("The message is empty.");
  return { text: text || "See the attached image.", images };
}

/** The old and new side of a unified diff's hunks. */
function splitDiff(diff) {
  const lines = diff.split("\n");
  const first = lines.findIndex((line) => line.startsWith("@@"));
  const before = [];
  const after = [];
  for (const line of lines.slice(first + 1)) {
    if (line.startsWith("-")) before.push(line.slice(1));
    else if (line.startsWith("+")) after.push(line.slice(1));
    else if (line.startsWith(" ")) {
      before.push(line.slice(1));
      after.push(line.slice(1));
    }
  }
  return { oldText: before.join("\n"), newText: after.join("\n") };
}

function grepLines(value) {
  const results = [...Object.values(value.workspaceResults ?? {}), value.activeEditorResult];
  return results.filter(Boolean).flatMap(({ type, output }) => {
    if (type === "files") return output.files;
    if (type === "count") return output.counts.map(({ file, count }) => `${file}: ${count}`);
    return output.matches.map(({ file, lineNumber, line }) => `${file}:${lineNumber ?? ""}:${line}`);
  }).join("\n");
}

function lastReply(steps = []) {
  return steps.map((step) => step?.assistantMessage?.text ?? step?.message?.text)
    .filter((text) => typeof text === "string" && text).at(-1) ?? "";
}

/** How a Cursor tool call is shown. `value` is its successful result. */
function describeTool({ type, args = {} }, value, cwd) {
  const output = (text) => (text ? [textContent(clip(text))] : []);
  // A call that is still streaming can lack its path.
  const path = resolve(cwd, args.path ?? "");
  const file = (kind, title, content = []) =>
    ({ kind, title: `${title} ${args.path ?? ""}`.trim(), locations: args.path ? [{ path }] : [], content });
  switch (type) {
    case "shell":
      return { kind: "execute", title: args.command, failed: Boolean(value?.exitCode),
        content: output([value?.stdout, value?.stderr].filter(Boolean).join("\n")) };
    case "read":
      // The file's text stays out of the thread; it can hold credentials.
      return file("read", "Read", output(value && `${value.totalLines} lines`));
    case "edit":
    case "write":
      return file("edit", "Edit", value?.diffString
        ? [{ type: "diff", path, ...splitDiff(value.diffString) }] : []);
    case "delete":
      return file("delete", "Delete");
    case "ls":
      return file("read", "List");
    case "glob":
      return { kind: "search", title: `Find ${args.globPattern}`, content: output(value?.files.join("\n")) };
    case "grep":
      return { kind: "search", title: `Search for ${args.pattern}`, content: output(value && grepLines(value)) };
    case "semSearch":
      return { kind: "search", title: `Search for ${args.query}`, content: output(value?.results) };
    case "mcp": {
      return { kind: "other", title: `${args.providerIdentifier ?? "MCP"}: ${args.toolName ?? "tool"}`,
        failed: value?.isError, content: mcpOutput(value) };
    }
    case "task":
      return { kind: "other", title: `Subagent: ${args.description}`, content: output(lastReply(value?.conversationSteps)) };
    case "generateImage":
      return { kind: "other", title: `Generate image: ${args.description}`, content: output(value?.filePath) };
    default:
      return { kind: "other", title: type };
  }
}

function mcpOutput(value) {
  return (value?.content ?? []).flatMap(({ text, image }) => {
    if (text) return [textContent(clip(text.text))];
    return image ? [textContent(`[image ${image.mimeType ?? ""}]`)] : [];
  });
}

// The SDK leaves some of its own promises unhandled, which would end this
// process mid-turn: a write to a stream it closed, a stalled request it is
// about to retry, and a shell it could not start.
function isSdkNoise(reason) {
  if (!(reason instanceof Error)) return false;
  if (reason.name === "WriteIterableClosedError") return true;
  if (reason.name === "ConnectError") return reason.cause?.code === "ERR_STREAM_WRITE_AFTER_END";
  if (reason.name === "AbortError") return /^\s+at (?:\S+\.)?onStall\b/m.test(reason.stack ?? "");
  return String(reason.syscall).startsWith("spawn") &&
    (reason.spawnargs ?? []).some((arg) => /dump_(?:zsh|bash)_state|__CURSOR_SANDBOX_ENV_RESTORE/.test(arg));
}

let guarded = false;
function guardRejections() {
  if (guarded) return;
  guarded = true;
  process.on("unhandledRejection", (reason) => {
    if (!isSdkNoise(reason)) throw reason;
    console.error(`Cursor SDK: ignored an unhandled ${reason.name}.`);
  });
}

export async function createDriver({ cwd, resumeId, mcpServers, emit }) {
  // The SDK sends "bc-" ids to Cursor's cloud, where these levels don't apply.
  if (resumeId !== null && (typeof resumeId !== "string" || !resumeId || resumeId.startsWith("bc-"))) {
    throw new Error("This is not a local Cursor session.");
  }
  guardRejections();
  const { servers, secrets } = convertMcpServers(mcpServers);
  const redact = makeRedactor(apiKey ? [apiKey, ...secrets] : secrets);
  const show = (update) => emit(redact(update));

  function publicError(error) {
    const message = redact(String(error?.message || "The Cursor SDK failed."));
    if (error instanceof AuthenticationError || error?.status === 401 ||
        error?.code === "unauthenticated" || message.startsWith("No API key was found")) {
      return Object.assign(new Error(
        `Cursor sign-in needed. Set CURSOR_API_KEY for this agent or sign in with the Cursor SDK. (${message})`),
      { code: AUTH_REQUIRED });
    }
    return new Error(message);
  }

  /** What one opened agent may do. Nothing here is written to user settings. */
  function policyFor(modeId) {
    const base = { cwd, sandboxOptions: { enabled: false } };
    if (modeId === "full") {
      return { mode: "agent", options: {
        mcpServers: servers,
        local: { ...base, settingSources: ["project", "user", "team", "mdm", "plugins"] },
      } };
    }
    if (modeId === "plan") {
      const resourceProviderOptions = {
        overrideWriteExecutor: NO_WRITES, overrideDeleteExecutor: NO_DELETES, suppressDefaultShellExecutor: true,
      };
      return { mode: "plan", options: {
        tools: PLAN_TOOLS,
        local: {
          ...base, settingSources: ["team", "mdm"], resourceProviderOptions,
          subagentInherit: { resourceProviderOptions },
          onToolApproval: async () => ({ kind: "rejected", reason: "Plan mode is read-only." }),
        },
      } };
    }
    throw new Error("Unsupported Cursor permission level.");
  }

  let choices;
  try {
    choices = modelChoices(await Cursor.models.list(apiKey ? { apiKey } : {}));
  } catch (error) {
    throw publicError(error);
  }
  if (!choices.size) throw new Error("Cursor lists no models for this account.");
  let modelId = ["default", "auto"].find((id) => choices.has(id)) ?? choices.keys().next().value;
  let modeId = MODES[0].id;
  let policy;
  let agent;
  let sessionId = resumeId;
  let running = false;
  let closed = false;
  // Only replace the empty run that our own Agent.create queued if changing
  // modes closed its first handle. Never take over another process's run.
  let pristine = resumeId === null;
  let replaceEmptyRun = false;

  async function open() {
    const next = policyFor(modeId);
    const options = {
      ...next.options, ...(apiKey ? { apiKey } : {}), mode: next.mode, model: choices.get(modelId).selection,
    };
    try {
      agent = sessionId === null
        ? await Agent.create({ ...options, name: "rein" })
        : await Agent.resume(sessionId, options);
    } catch (error) {
      const failure = publicError(error);
      if (sessionId !== null && error?.code === "agent_not_found") failure.resumeGone = true;
      throw failure;
    }
    if (sessionId !== null && agent.agentId !== sessionId) {
      await release();
      throw new Error("Cursor opened a different conversation.");
    }
    policy = next;
    sessionId = agent.agentId;
  }

  async function release() {
    const old = agent;
    agent = undefined;
    replaceEmptyRun = pristine;
    await old?.[Symbol.asyncDispose]();
  }

  /** Follows one run and turns its updates into ACP ones. */
  function follow(selection) {
    const calls = new Map();
    let summaries = 0;
    const turn = { ended: false };

    function report(callId, call, status, label = "") {
      const { result } = call;
      const error = result?.status === "error"
        ? String(result.error?.message ?? "The tool failed.") : undefined;
      const view = describeTool(call, result?.status === "success" ? result.value : undefined, cwd);
      const done = status === "completed";
      const update = {
        toolCallId: callId, title: `${label}${view.title}`, kind: view.kind,
        status: done && (error || view.failed) ? "failed" : status,
        content: error ? [textContent(clip(error))] : view.content ?? [],
        ...(view.locations ? { locations: view.locations } : {}),
        ...(call.type === "shell" ? { rawInput: { command: call.args?.command } } : {}),
      };
      show({ sessionUpdate: calls.has(callId) ? "tool_call_update" : "tool_call", ...update });
      if (done) calls.delete(callId);
      else calls.set(callId, { update, output: calls.get(callId)?.output ?? "", shownAt: 0 });
    }

    function toolCall(type, callId, call, label) {
      if (call.type === "updateTodos") {
        // A subagent's list would replace the thread's own.
        if (label) return;
        const todos = call.result?.status === "success" ? call.result.value?.todos : call.args?.todos;
        if (!Array.isArray(todos)) return;
        show({ sessionUpdate: "plan", entries: todos.filter(({ status }) => status !== "cancelled")
          .map(({ content, status }) => ({
            content, priority: "medium", status: status === "inProgress" ? "in_progress" : status,
          })) });
      } else if (call.type === "createPlan") {
        if (type === "tool-call-completed") chunk("agent_message_chunk", `\n\n${call.args.plan}\n`);
      } else if (type === "tool-call-completed") {
        report(callId, call, "completed", label);
      } else if (type !== "partial-tool-call" || !calls.has(callId)) {
        // Partial updates repeat all arguments so far; the first is enough.
        report(callId, call, type === "tool-call-started" ? "in_progress" : "pending", label);
      }
    }

    function chunk(sessionUpdate, text) {
      if (text) show({ sessionUpdate, content: { type: "text", text } });
    }

    turn.onDelta = ({ update }) => {
      switch (update.type) {
        case "text-delta":
          chunk("agent_message_chunk", update.text);
          break;
        case "thinking-delta":
          chunk("agent_thought_chunk", update.text);
          break;
        case "partial-tool-call":
        case "tool-call-started":
        case "tool-call-completed":
          toolCall(update.type, update.callId, update.toolCall);
          break;
        case "tool-call-delta": {
          const { type, callId, toolCall: nested } = update.taskUpdate;
          if (nested) toolCall(type, callId, nested, "Subagent: ");
          break;
        }
        case "shell-tool-call-delta": {
          // Commands from an earlier turn can still print.
          const call = calls.get(update.callId);
          if (!call) break;
          call.output = (call.output + update.content).slice(-MAX_TEXT);
          if (Date.now() - call.shownAt < OUTPUT_INTERVAL_MS) break;
          call.shownAt = Date.now();
          show({ sessionUpdate: "tool_call_update", ...call.update, content: [textContent(call.output)] });
          break;
        }
        case "model-call-completed": {
          const size = contextWindow(selection);
          show({ sessionUpdate: "usage_update", used: update.usage.inputTokens + update.usage.outputTokens,
            ...(size ? { size } : {}) });
          break;
        }
        case "summary-started":
          show({ sessionUpdate: "tool_call", toolCallId: `summary-${sessionId}-${++summaries}`,
            title: "Summarize the conversation", kind: "think", status: "in_progress" });
          break;
        case "summary-completed":
          show({ sessionUpdate: "tool_call_update", toolCallId: `summary-${sessionId}-${summaries}`,
            title: "Summarize the conversation", kind: "think", status: update.failed ? "failed" : "completed" });
          break;
        case "turn-ended":
          turn.ended = true;
          break;
      }
    };
    turn.failOpenCalls = () => {
      for (const { update } of calls.values()) show({ sessionUpdate: "tool_call_update", ...update, status: "failed" });
      calls.clear();
    };
    return turn;
  }

  function reportUsage(usage) {
    if (!usage) return;
    // The SDK counts cached input in inputTokens. ACP counts it apart.
    const cached = usage.cacheReadTokens + usage.cacheWriteTokens;
    show({
      sessionUpdate: "usage_update",
      inputTokens: Math.max(0, usage.inputTokens - cached), outputTokens: usage.outputTokens,
      cachedReadTokens: usage.cacheReadTokens, cachedWriteTokens: usage.cacheWriteTokens,
      thoughtTokens: usage.reasoningTokens ?? 0, totalTokens: usage.totalTokens,
    });
  }

  async function prompt(blocks, signal) {
    if (closed) throw new Error("This Cursor session is closed.");
    if (running) throw new Error("Cursor is still working on the last message.");
    const message = convertPrompt(blocks);
    running = true;
    let turn;
    try {
      // A failed permission change leaves no agent open.
      if (!agent) await open();
      if (signal.aborted) return "cancelled";
      const { selection } = choices.get(modelId);
      turn = follow(selection);
      const { text } = message;
      const replace = replaceEmptyRun;
      pristine = false;
      replaceEmptyRun = false;
      const run = await agent.send(message.images.length ? { text, images: message.images } : text, {
        model: selection,
        mode: policy.mode,
        signal,
        onDelta: turn.onDelta,
        ...(replace ? { local: { force: true } } : {}),
      });
      const result = await run.wait();
      reportUsage(result.usage);
      if (result.status === "cancelled") {
        return "cancelled";
      }
      if (result.status !== "finished") throw result.error ?? new Error("The Cursor run failed.");
      return "end_turn";
    } catch (error) {
      if (signal.aborted) {
        return "cancelled";
      }
      if (turn?.ended && HARMLESS_AFTER_TURN.has(error?.message)) return "end_turn";
      turn?.failOpenCalls();
      throw publicError(error);
    } finally {
      running = false;
    }
  }

  await open();
  return {
    get id() { return sessionId; },
    models: [...choices.values()].map(({ model }) => model),
    get modelId() { return modelId; },
    modes: MODES,
    get modeId() { return modeId; },
    async setModel(id) {
      if (!choices.has(id)) throw new Error(`Cursor does not offer the model "${id}".`);
      modelId = id;
    },
    async setMode(id) {
      if (!MODES.some((mode) => mode.id === id)) throw new Error(`Unknown permission level "${id}".`);
      if (closed) throw new Error("This Cursor session is closed.");
      if (running) throw new Error("Stop the current turn before changing the permission level.");
      if (id === modeId && agent) return;
      // The SDK fixes tools and settings when an agent opens, so open it again.
      // Closing also ends commands the old level left running.
      await release();
      modeId = id;
      try {
        await open();
      } catch (error) {
        modeId = "plan";
        throw error;
      }
    },
    prompt,
    async close() {
      closed = true;
      await release();
    },
  };
}
