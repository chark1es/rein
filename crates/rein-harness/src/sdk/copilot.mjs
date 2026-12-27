// GitHub Copilot through @microsoft/copilot-sdk 2.0.16. See docs/providers/copilot.md.
import { randomUUID } from "node:crypto";
import { existsSync, statSync } from "node:fs";
import { realpath } from "node:fs/promises";
import { basename, isAbsolute, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { CopilotClient, RuntimeConnection } from "@microsoft/copilot-sdk";

export const canResume = true;

const MODES = [
  { id: "ask", name: "Approval required" },
  { id: "full", name: "Full access" },
];
const NATIVE_MODE = { ask: "manual", full: "allow-all" };

const OPTIONS = [
  { optionId: "allow", name: "Allow once", kind: "allow_once" },
  { optionId: "reject", name: "Reject", kind: "reject_once" },
];
const HUMAN = {
  outcome: "prompted_user",
  source: "human_response",
  surface: "sdk",
  responseCapability: "interactive",
};

const IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"]);

// The first would answer approvals for the person; the runtime refuses to start with the second.
const WITHHELD_ENV = new Set([
  "COPILOT_ALLOW_ALL", "COPILOT_ASSISTED_APPROVAL",
  // Ambient Git tooling credentials must not silently choose the Copilot account.
  "GH_TOKEN", "GITHUB_TOKEN",
]);
// `lsp` runs a command the project names, and a schedule would run with no turn to approve it in.
const WITHHELD_TOOLS = ["lsp", "manage_schedule"];
// Bookkeeping with nothing to show.
const HIDDEN_TOOLS = new Set(["report_intent", "task_complete"]);

const POLICY_WAIT_MS = 3_000;
const ERROR_SETTLE_MS = 5_000;
const STOP_WAIT_MS = 8_000;
const CLOSE_WAIT_MS = 3_000;
const LIVENESS_MS = 5_000;
const SHELL_UPDATE_MS = 200;
const SHELL_TAIL = 16_384;

// Rein reads any other failure to resume as "this conversation is gone" and starts a new one.
const KEEP_CONVERSATION = -32000;

const SIGN_IN =
  "GitHub Copilot is not signed in. Run `copilot login`, or sign in with `gh auth login`, then try again.";

const delay = (ms) =>
  new Promise((done) => {
    setTimeout(done, ms).unref();
  });
const record = (value) =>
  value !== null && typeof value === "object" && !Array.isArray(value) ? value : {};
const nonBlank = (value) =>
  typeof value === "string" && value.trim() ? value.trim() : undefined;
const strings = (value) =>
  Array.isArray(value) ? value.filter((item) => typeof item === "string") : [];
const textBlock = (text) => ({ type: "content", content: { type: "text", text } });
const failure = (message, code) => Object.assign(new Error(message), code ? { code } : {});

function mcpConfig(list) {
  if (!Array.isArray(list)) throw new Error("MCP servers must be a list.");
  const pairs = (items) =>
    Object.fromEntries((items ?? []).map(({ name, value }) => [name, value]));
  const servers = Object.create(null);
  for (const server of list) {
    const name = nonBlank(server?.name);
    if (!name || name in servers) {
      throw new Error("Each MCP server needs a name of its own.");
    }
    const type = server.type ?? "stdio";
    if ((type === "http" || type === "sse") && nonBlank(server.url)) {
      servers[name] = { type, url: server.url, headers: pairs(server.headers), tools: ["*"] };
    } else if (type === "stdio" && nonBlank(server.command)) {
      servers[name] = {
        type,
        command: server.command,
        args: server.args ?? [],
        env: pairs(server.env),
        tools: ["*"],
      };
    } else {
      throw new Error(`GitHub Copilot cannot use the MCP server "${name}".`);
    }
  }
  return servers;
}

/** Removes credentials this process knows, and anything shaped like one, from an error. */
function makeRedactor(servers) {
  const secrets = Object.entries(process.env)
    .filter(([name]) => /TOKEN|SECRET|PASSWORD|API_?KEY/i.test(name))
    .map(([, value]) => value);
  for (const { headers, env } of Object.values(servers)) {
    secrets.push(...Object.values(headers ?? {}), ...Object.values(env ?? {}));
  }
  const known = secrets
    .flatMap((value) => (typeof value === "string" ? [value, value.replace(/^Bearer /i, "")] : []))
    .filter((value) => value.length >= 8)
    .sort((a, b) => b.length - a.length);
  return (value) => {
    let text = String(value ?? "").split(/\r?\nstderr:/)[0];
    for (const secret of known) text = text.replaceAll(secret, "[redacted]");
    return text
      .replace(/\b(?:gh[a-z]_\w{16,}|github_pat_\w{16,})/g, "[redacted]")
      .replace(/\bBearer\s+[^\s"',]+/gi, "Bearer [redacted]");
  };
}

/** The changed hunks of each file in a unified diff, as the two sides ACP asks for. */
function parseDiff(diff, cwd) {
  const files = [];
  let file;
  let before = 0;
  let after = 0;
  const path = (line) => {
    const name = line.slice(4).split("\t")[0].trim();
    if (name === "/dev/null") return null;
    const plain = name.replace(/^[ab]\//, "");
    // Git drops the leading slash of an absolute path behind its a/ and b/ prefix.
    const rooted = `/${plain}`;
    return plain !== name &&
      (rooted.startsWith(`${cwd}/`) || (existsSync(rooted) && !existsSync(resolve(cwd, plain))))
      ? rooted
      : resolve(cwd, plain);
  };
  for (const line of String(diff ?? "").split("\n")) {
    if (file && (before > 0 || after > 0)) {
      const body = line.slice(1);
      if (line.startsWith("-")) {
        file.old.push(body);
        before -= 1;
      } else if (line.startsWith("+")) {
        file.new.push(body);
        after -= 1;
      } else if (!line.startsWith("\\")) {
        file.old.push(body);
        file.new.push(body);
        before -= 1;
        after -= 1;
      }
      continue;
    }
    if (line.startsWith("--- ")) {
      file = { from: path(line), to: null, old: [], new: [] };
      files.push(file);
    } else if (file && line.startsWith("+++ ")) {
      file.to = path(line);
    } else if (file) {
      const hunk = /^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@/.exec(line);
      if (hunk) {
        before = Number(hunk[1] ?? 1);
        after = Number(hunk[2] ?? 1);
      }
    }
  }
  return files.flatMap(({ from, to, old, new: next }) =>
    (from ?? to) && (old.length || next.length)
      ? [{
          type: "diff",
          path: to ?? from,
          ...(from === null ? {} : { oldText: old.join("\n") }),
          newText: next.join("\n"),
        }]
      : [],
  );
}

const TOOL_KINDS = {
  __proto__: null,
  bash: "execute", powershell: "execute", shell: "execute", local_shell: "execute",
  view: "read",
  create: "edit", edit: "edit", write: "edit", str_replace: "edit",
  str_replace_editor: "edit", apply_patch: "edit",
  glob: "search", grep: "search", rg: "search", web_search: "search",
  web_fetch: "fetch",
};

function toolCall(data, cwd) {
  const args = record(data.arguments);
  const kind = data.mcpServerName ? "other" : (TOOL_KINDS[data.toolName] ?? "other");
  const patch = [data.arguments, args.patch, args.input].find((part) => typeof part === "string");
  const paths =
    kind === "edit" && patch
      ? [...patch.matchAll(/^\*\*\* (?:Add|Update|Delete) File: (.+)$/gm)].map(([, path]) => path)
      : [];
  if (nonBlank(args.path) && ["edit", "read", "search"].includes(kind)) paths.push(args.path);
  const subject =
    kind === "execute"
      ? args.command
      : kind === "search"
        ? (args.pattern ?? args.query)
        : kind === "fetch"
          ? args.url
          : paths[0];
  const title = data.mcpServerName
    ? `${data.mcpServerDisplayName ?? data.mcpServerName}: ${data.mcpToolName ?? data.toolName}`
    : (nonBlank(subject) ?? nonBlank(args.description) ?? data.toolTitle ?? data.toolName);
  return {
    toolCallId: data.toolCallId,
    name: data.mcpServerName
      ? `mcp__${data.mcpServerName}__${data.mcpToolName ?? data.toolName}`
      : data.toolName,
    title,
    kind,
    ...(data.arguments === undefined ? {} : { rawInput: data.arguments }),
    locations: paths.map((path) => ({ path: resolve(cwd, path) })),
  };
}

function toolContent(data, cwd) {
  const { result, error } = data;
  if (!data.success) return [textBlock(error?.message ?? result?.content ?? "The tool failed.")];
  const content = parseDiff(result?.detailedContent, cwd);
  if (!content.length && nonBlank(result?.content)) content.push(textBlock(result.content));
  for (const block of result?.contents ?? []) {
    if (block.type === "image") {
      content.push({
        type: "content",
        content: { type: "image", data: block.data, mimeType: block.mimeType },
      });
    } else if (block.type === "resource_link") {
      content.push({
        type: "content",
        content: { type: "resource_link", uri: block.uri, name: block.name },
      });
    }
  }
  return content;
}

/** What the person is asked to allow. A kind this version does not know is still asked about. */
function approvalCall(request, invocation, cwd, redact) {
  const call = (kind, title, rawInput, content = []) => ({ kind, title, rawInput, content });
  const describe = () => {
    switch (request.kind) {
      case "shell":
        return call("execute", request.fullCommandText, { command: request.fullCommandText });
      case "write": {
        const edits = (request.fileEdits ?? []).map(({ before, after }) => ({
          type: "diff",
          path: after?.path ?? before?.path,
          ...(before ? { oldText: before.content } : {}),
          newText: after?.content ?? "",
        }));
        const content = edits.length ? edits : parseDiff(request.diff, cwd);
        return {
          ...call("edit", `Edit ${request.fileName}`, { path: request.fileName }, content),
          locations: [{ path: resolve(cwd, request.fileName) }],
        };
      }
      case "read":
        return {
          ...call("read", `Read ${request.path}`, { path: request.path }),
          locations: [{ path: resolve(cwd, request.path) }],
        };
      case "mcp":
        return call(
          "other",
          `${request.serverDisplayName ?? request.serverName}: ${request.toolTitle || request.toolName}`,
          request.args,
        );
      case "url":
        return call("fetch", `Fetch ${request.url}`, { url: request.url });
      case "memory":
        return call("other", `Update Copilot memory: ${request.fact}`);
      case "custom-tool":
        return call("other", `Use ${request.toolName}`, request.args);
      case "hook":
        return call("other", `Use ${request.toolName}`, request.toolArgs);
      case "workflow":
        return call(
          "other",
          `${request.operation === "run" ? "Run" : "Save"} workflow ${request.name}`,
          request.args,
        );
      case "extension-management":
        return call(
          "other",
          `Copilot extension: ${[request.operation, request.extensionName].filter(Boolean).join(" ")}`,
        );
      case "extension-launch":
        return call("other", `Start Copilot extension ${request.extensionName}`);
      case "extension-env-access":
        return call(
          "other",
          `Share ${request.environmentVariables.join(", ")} with Copilot extension ${request.extensionName}`,
        );
      default:
        return call("other", `GitHub Copilot asks for permission: ${request.kind}`);
    }
  };
  const prompt = invocation.promptRequest;
  const notes = [
    request.requestSandboxBypass &&
      (request.requestSandboxPermissive
        ? "This lifts the sandbox's file and process limits."
        : "This runs outside the sandbox."),
    request.requestSandboxBypassReason,
    prompt?.kind === "path" && `Needs access to: ${prompt.paths.join(", ")}`,
    request.redirectedFrom && `Redirected from ${request.redirectedFrom}`,
    request.warning,
    request.intention ?? request.toolDescription ?? request.hookMessage ?? request.description,
  ].map(nonBlank).filter(Boolean);
  const { content, ...details } = describe();
  return {
    toolCallId: request.toolCallId ?? `permission-${invocation.requestId ?? randomUUID()}`,
    status: "pending",
    ...details,
    content: [...notes.map((note) => textBlock(redact(note))), ...content],
  };
}

/** How an attachment is named to the model: by its path when it is a file here. */
function location(uri) {
  try {
    return uri.startsWith("file:") ? fileURLToPath(uri) : uri;
  } catch {
    return String(uri);
  }
}

function promptMessage(blocks, takesImages) {
  const text = [];
  const attachments = [];
  const image = (data, mimeType) => {
    if (!IMAGE_TYPES.has(mimeType)) {
      throw new Error(`GitHub Copilot does not accept ${mimeType || "untyped"} images.`);
    }
    if (!takesImages) throw new Error("The chosen model does not accept images.");
    attachments.push({ type: "blob", data, mimeType });
  };
  for (const block of blocks) {
    switch (block?.type) {
      case "text":
        if (nonBlank(block.text)) text.push(block.text);
        break;
      case "image":
        image(block.data, block.mimeType);
        break;
      case "resource": {
        const { uri = "file", text: body, blob, mimeType } = block.resource ?? {};
        if (typeof body === "string") {
          text.push(`Attached file ${location(uri)}:\n\n${body}`);
        } else if (typeof blob === "string" && mimeType?.startsWith("image/")) {
          image(blob, mimeType);
        } else {
          throw new Error(`GitHub Copilot cannot read the attachment ${location(uri)}.`);
        }
        break;
      }
      case "resource_link":
        if (block.uri?.startsWith("file:")) {
          const path = fileURLToPath(block.uri);
          attachments.push({
            type: statSync(path).isDirectory() ? "directory" : "file",
            path,
            displayName: nonBlank(block.name) ?? basename(path),
          });
        } else if (nonBlank(block.uri)) {
          text.push(`${nonBlank(block.name) ?? "Link"}: ${block.uri}`);
        } else {
          throw new Error("A linked resource has no address.");
        }
        break;
      default:
        throw new Error(`GitHub Copilot does not accept ${block?.type ?? "unknown"} input.`);
    }
  }
  if (!text.length && !attachments.length) throw new Error("The prompt is empty.");
  return { prompt: text.join("\n\n") || "See the attachments.", attachments };
}

export async function createDriver({ cwd, resumeId, mcpServers, emit, ask }) {
  if (!isAbsolute(cwd)) throw new Error("The working directory must be an absolute path.");
  const root = await realpath(cwd);
  const servers = mcpConfig(mcpServers ?? []);
  const redact = makeRedactor(servers);

  let client;
  let session;
  let sessionId;
  let catalog = [];
  let models = [];
  let modelId;
  let modeId = "ask";
  let deniedUrls = [];
  /** Settles once Copilot has read the company's rules, if the account has any. */
  let policyRead;
  let changingMode = false;
  let closed = false;
  let turn;
  /** Requests allowed at the path check, which Copilot then asks about again as the call itself. */
  const allowedPaths = new Map();

  const clean = (error) => {
    const wrapped = failure(redact(error?.message ?? error) || "GitHub Copilot failed.", error?.code);
    if (error?.resumeGone === true) wrapped.resumeGone = true;
    return wrapped;
  };

  async function isWorkspaceRead(request) {
    if (request.kind !== "read" || request.requestSandboxBypass) return false;
    try {
      const path = relative(root, await realpath(resolve(root, request.path)));
      return path !== ".." && !path.startsWith(`..${sep}`) && !isAbsolute(path);
    } catch {
      return false;
    }
  }

  async function onPermission(request, invocation) {
    const denied = { kind: "user-not-available" };
    // Company policy and leaving the sandbox need a person, in every mode.
    const mayApprove = invocation.hostAutoApprovalAllowed === true;
    if (mayApprove && (modeId === "full" || (await isWorkspaceRead(request)))) {
      return { kind: "approve-once" };
    }
    const asking = turn;
    if (!asking || asking.stopping) return denied;
    const id = request.toolCallId;
    const operation = JSON.stringify(request);
    if (mayApprove && id && allowedPaths.get(id) === operation) {
      allowedPaths.delete(id);
      return { kind: "approve-once" };
    }
    const choice = await ask(approvalCall(request, invocation, cwd, redact), OPTIONS);
    if (turn !== asking || asking.stopping) return denied;
    if (choice === "allow") {
      if (id && invocation.promptRequest?.kind === "path") allowedPaths.set(id, operation);
      return { kind: "attributed", result: { kind: "approve-once" }, decisionContext: HUMAN };
    }
    if (choice === "reject") {
      return {
        kind: "attributed",
        result: { kind: "reject", feedback: "The user declined this action." },
        decisionContext: HUMAN,
      };
    }
    return denied;
  }

  async function configure(target, mode) {
    const { success } = await target.rpc.permissions.configure({
      // Replaces every rule the session had, including ones from another client.
      rules: {
        approved: [],
        denied: deniedUrls.map((argument) => ({ kind: "url", argument })),
      },
      ...(mode === "ask"
        ? {
            approveAllReadPermissionRequests: false,
            approveReadOnlyShellPermissionRequests: false,
            paths: { unrestricted: false, includeTempDirectory: false, additionalDirectories: [] },
          }
        : {}),
    });
    if (!success) throw new Error("GitHub Copilot did not apply the permission rules.");
  }

  async function requireAsk(target) {
    await target.rpc.permissions.setMode({ mode: NATIVE_MODE.ask });
    const { mode } = await target.rpc.permissions.getMode();
    if (mode !== NATIVE_MODE.ask) {
      throw new Error("GitHub Copilot did not turn on approvals, so Rein stopped it.");
    }
    await configure(target, "ask");
  }

  async function applyMode(target, next) {
    changingMode = true;
    // Rein's own check tightens first and loosens last.
    modeId = "ask";
    try {
      if (next === "ask") return await requireAsk(target);
      const request = async () =>
        (await target.rpc.permissions.setMode({ mode: NATIVE_MODE.full })).mode === NATIVE_MODE.full;
      let granted = await request();
      if (!granted) {
        // Copilot also refuses while it is still reading the company's rules.
        await Promise.race([policyRead, delay(POLICY_WAIT_MS)]);
        granted = await request();
      }
      if (!granted) {
        await requireAsk(target);
        throw new Error("GitHub Copilot refused Full access, usually because of a company policy.");
      }
      await configure(target, "full");
      modeId = "full";
    } catch (error) {
      // Nothing may go on running at a level that could not be confirmed.
      await requireAsk(target).catch(kill);
      throw error;
    } finally {
      changingMode = false;
    }
  }

  /** Ends the runtime in good order, for a session that is closing. */
  async function retire() {
    const old = client;
    client = undefined;
    session = undefined;
    allowedPaths.clear();
    if (!old) return;
    const stopped = old.stop().then(() => true, () => false);
    if (!(await Promise.race([stopped, delay(CLOSE_WAIT_MS)]))) {
      await Promise.race([old.forceStop().catch(() => {}), delay(500)]);
    }
  }

  /** Ends the runtime at once. The next request opens the same conversation in a new one. */
  async function kill() {
    const old = client;
    client = undefined;
    session = undefined;
    allowedPaths.clear();
    if (old) await Promise.race([old.forceStop().catch(() => {}), delay(CLOSE_WAIT_MS)]);
  }

  /** MCP servers a repository brings along. Copilot would start them without asking. */
  async function projectServers(from) {
    const [{ servers: found }, { agents }] = await Promise.all([
      from.rpc.mcp.discover({ workingDirectory: cwd }),
      from.rpc.agents.discover({ projectPaths: [cwd] }),
    ]);
    const names = [
      ...found
        .filter(({ source }) => !["user", "builtin", "managed", "account"].includes(source))
        .map(({ name }) => name),
      ...agents
        .filter(({ source }) => !["user", "builtin"].includes(source))
        .flatMap((agent) => Object.keys(agent.mcpServers ?? {})),
    ];
    return [...new Set(names)].filter((name) => !(name in servers));
  }

  async function open(id, requestedModel) {
    const env = Object.fromEntries(
      Object.entries(process.env).filter(([name]) => !WITHHELD_ENV.has(name.toUpperCase())),
    );
    const next = new CopilotClient({
      mode: "coding-agent",
      // The SDK's default loads the agent into this process, where it could not be stopped.
      runtime: RuntimeConnection.forSpawnedStdio({ workingDirectory: cwd, env }),
      clientInfo: { applicationName: "rein" },
    });
    client = next;
    try {
      let disabledServers;
      let settings;
      try {
        await next.start();
        if (!(await next.getAuthStatus()).isAuthenticated) throw new Error(SIGN_IN);
        catalog = (await next.listModels()).filter(({ policy }) => policy?.state !== "disabled");
        ({ settings } = await next.rpc.user.settings.get());
        disabledServers = await projectServers(next);
        if (id && !(await isFree(next, id))) {
          throw new Error("This Copilot conversation is open in another program. Close it there first.");
        }
      } catch (error) {
        throw failure(error?.message ?? String(error), KEEP_CONVERSATION);
      }
      if (id) {
        const known = await next.getSessionMetadata(id);
        if (!known) {
          throw Object.assign(new Error("GitHub Copilot no longer has this conversation."), {
            resumeGone: true,
          });
        }
        if (known.isRemote) throw new Error("This Copilot conversation is only available remotely.");
      }

      deniedUrls = strings(settings.deniedUrls?.value);
      const sandbox = record(settings.sandbox?.value);
      let policyKnown;
      policyRead = new Promise((done) => {
        policyKnown = done;
      });
      const options = {
        clientName: "rein",
        workingDirectory: cwd,
        // Off, so a repository cannot add servers, plugins or settings of its own.
        enableConfigDiscovery: false,
        extensions: { enabled: false, requireRepositoryTrust: true },
        hooks: { enableRepositoryHooks: false },
        // Without it, the runtime ignores the rules a company sets.
        github: { fetchManagedSettings: true },
        events: {
          streaming: true,
          includeSubAgentStreamingEvents: false,
          onEvent: (event) => {
            if (event.type === "session.managed_settings_resolved") policyKnown();
            if (client === next && !closed) onEvent(event);
          },
        },
        permissions: {
          mode: NATIVE_MODE.ask,
          onRequest: onPermission,
          ...(sandbox.enabled === true
            ? { sandbox: { ...record(settings.sandbox.default), ...sandbox } }
            : {}),
        },
        execution: { autopilot: { continuationEnabled: false } },
        mcp: { servers, disabledServers },
        skills: { disabledSkills: strings(settings.disabledSkills?.value) },
        tools: { excludedTools: WITHHELD_TOOLS },
      };
      const opened = id
        ? await next.resumeSession(id, { ...options, continuePendingWork: false })
        : await next.createSession(options);
      if (id && opened.sessionId !== id) {
        throw new Error("GitHub Copilot opened a different conversation.");
      }
      if (opened.permissionModeResult?.mode !== NATIVE_MODE.ask) {
        throw new Error("GitHub Copilot did not turn on approvals, so Rein stopped it.");
      }
      // A conversation last used in the CLI can come back in autopilot or as another agent.
      await opened.rpc.mode.set({ mode: "interactive" });
      if (id) await opened.rpc.agent.deselect();
      await applyMode(opened, "ask");

      const current = (await opened.rpc.model.getCurrent()).modelId;
      models = catalog.map(({ id: model, name }) => ({ id: model, name }));
      if (current && !models.some((model) => model.id === current)) {
        models.unshift({ id: current, name: current });
      }
      if (!models.length) throw new Error("This GitHub Copilot account has no models to use.");
      // On recovery the default itself may be the model being replaced.
      const chosen = requestedModel ?? current ?? models.find((model) => model.id === "auto")?.id ?? models[0].id;
      if (chosen !== current) await switchModel(opened, chosen);

      modelId = chosen;
      session = opened;
      sessionId = opened.sessionId;
    } catch (error) {
      await kill();
      throw clean(error);
    }
  }

  async function isFree(from, id) {
    // Rein's own previous process for this conversation can still be closing.
    for (let attempt = 0; attempt < 6; attempt += 1) {
      const { inUse } = await from.rpc.sessions.checkInUse({ sessionIds: [id] });
      if (!inUse.includes(id)) return true;
      await delay(500);
    }
    return false;
  }

  async function switchModel(target, id) {
    const { status } = await target.rpc.model.switchTo({
      modelId: id,
      // The previous model's effort can be one this model does not have.
      reasoningEffort: null,
      // Otherwise a conversation too long for the new model silently stays on the old one.
      compactionDecision: "compact",
    });
    if (status !== "applied" && status !== "unchanged") {
      throw new Error("GitHub Copilot did not switch to the chosen model.");
    }
  }

  /** Restore directly to a new selection. The old model or level may no longer be allowed. */
  async function live({ mode = modeId, model = modelId } = {}) {
    if (closed) throw new Error("This Copilot session is closed.");
    if (session) return session;
    const previousMode = modeId;
    const previousModel = modelId;
    try {
      await open(sessionId, model);
      if (mode !== modeId) await applyMode(session, mode);
      return session;
    } catch (error) {
      // Do not let another prompt use a partially restored runtime.
      await kill();
      modelId = previousModel;
      modeId = previousMode;
      throw clean(error);
    }
  }

  function onEvent(event) {
    const { type, data, agentId } = event;
    if (type === "session.permissions_changed" && !changingMode && session && data.mode) {
      if (data.mode === NATIVE_MODE[modeId]) return;
      const lowered = modeId === "full";
      applyMode(session, "ask").then(
        () => lowered && emit({ sessionUpdate: "current_mode_update", currentModeId: "ask" }),
        () => kill(),
      );
      return;
    }
    const current = turn;
    if (!current) {
      // A finished background command wakes Copilot. With no turn, nobody would see what it does.
      if (session && !agentId && type === "assistant.turn_start") {
        session.rpc.interruptMainTurn({}).catch(() => kill());
      }
      return;
    }

    switch (type) {
      case "assistant.usage":
        // Copilot counts cached tokens as input; ACP reports them apart.
        emit({
          sessionUpdate: "usage_update",
          inputTokens: Math.max(
            0,
            (data.inputTokens ?? 0) - (data.cacheReadTokens ?? 0) - (data.cacheWriteTokens ?? 0),
          ),
          outputTokens: data.outputTokens ?? 0,
          cachedReadTokens: data.cacheReadTokens ?? 0,
          cachedWriteTokens: data.cacheWriteTokens ?? 0,
          thoughtTokens: data.reasoningTokens ?? 0,
        });
        if (!agentId && data.interactionType !== "conversation-compaction") {
          current.finish = data.contentFilterTriggered ? "content_filter" : data.finishReason;
        }
        return;
      case "tool.execution_start":
        if (HIDDEN_TOOLS.has(data.toolName) && !data.mcpServerName) return;
        current.tools.set(data.toolCallId, { output: "", shown: 0 });
        current.update({
          sessionUpdate: "tool_call",
          status: "in_progress",
          ...toolCall(data, cwd),
        });
        return;
      case "tool.shell_output": {
        const tool = current.tools.get(data.toolCallId);
        if (!tool) return;
        tool.output = (tool.output + data.text).slice(-SHELL_TAIL);
        if (Date.now() - tool.shown < SHELL_UPDATE_MS) return;
        tool.shown = Date.now();
        current.update({
          sessionUpdate: "tool_call_update",
          toolCallId: data.toolCallId,
          status: "in_progress",
          content: [textBlock(tool.output)],
        });
        return;
      }
      case "tool.execution_complete": {
        allowedPaths.delete(data.toolCallId);
        if (!current.tools.delete(data.toolCallId)) return;
        const failed = !data.success || (data.shellExecution?.exitCode ?? 0) !== 0;
        current.update({
          sessionUpdate: "tool_call_update",
          toolCallId: data.toolCallId,
          status: failed ? "failed" : "completed",
          content: toolContent(data, cwd),
          ...(data.fileEdits?.length
            ? { locations: data.fileEdits.map(({ path }) => ({ path })) }
            : {}),
        });
        return;
      }
    }

    // What a subagent says goes to the main agent, not to the person.
    if (agentId) return;
    switch (type) {
      case "user.message":
        if (data.clientTurnId === current.id) current.prompted = true;
        return;
      case "assistant.turn_start":
        // Copilot recovered by itself.
        clearTimeout(current.errorTimer);
        current.error = undefined;
        current.rounds += 1;
        return;
      case "assistant.message_delta":
        // Fusion can still throw this text away; the message that follows is final.
        if (data.fusion && !data.fusion.commitId) return;
        current.say("agent_message_chunk", data.messageId, data.deltaContent);
        return;
      case "assistant.message":
        current.complete("agent_message_chunk", data.messageId, data.content);
        return;
      case "assistant.reasoning_delta":
        if (data.fusion && !data.fusion.commitId) return;
        current.say("agent_thought_chunk", data.reasoningId, data.deltaContent);
        return;
      case "assistant.reasoning":
        if (data.fusion && !data.fusion.commitId) return;
        current.complete("agent_thought_chunk", data.reasoningId, data.content);
        return;
      case "session.usage_info":
        emit({ sessionUpdate: "usage_update", used: data.currentTokens, size: data.tokenLimit });
        return;
      case "session.title_changed":
        emit({ sessionUpdate: "session_info_update", title: data.title });
        return;
      case "session.todos_changed":
        void showTodos(current);
        return;
      case "session.warning":
        // A prompt that a hook or company policy refuses gets a warning and nothing else.
        if (data.originatingMessageId && !current.prompted) {
          current.refused.set(data.originatingMessageId, data.message);
          current.checkRefused();
        }
        return;
      case "session.error":
        current.error = clean(
          data.errorType === "authentication" ? `${data.message} ${SIGN_IN}` : data.message,
        );
        clearTimeout(current.errorTimer);
        current.errorTimer = setTimeout(() => current.fail(current.error), ERROR_SETTLE_MS);
        return;
      case "assistant.idle":
        // Work from before this prompt ends with an idle of its own.
        if (current.prompted || current.stopping) void settle(current, data, false);
        return;
      case "session.idle":
        if (current.prompted || current.stopping) void settle(current, data, true);
        return;
    }
  }

  /** Reads something from the session, which can end at any moment. */
  async function query(read, otherwise) {
    try {
      return session ? await read(session) : otherwise;
    } catch {
      return otherwise;
    }
  }

  async function settle(current, data, everythingEnded) {
    if (current.stopping || data?.aborted) return current.end("cancelled");
    if (current.error) return current.fail(current.error);
    if (!everythingEnded) {
      const { rounds } = current;
      const { tasks } = await query((live) => live.rpc.tasks.list(), { tasks: [] });
      // A background agent's result comes back as more of this answer. A background command, such
      // as a dev server, may never end, so it does not hold the turn.
      const working = tasks.some(({ type, status }) => type === "agent" && status === "running");
      if (working || rounds !== current.rounds) return;
    }
    current.end(
      { length: "max_tokens", content_filter: "refusal" }[current.finish] ?? "end_turn",
    );
  }

  async function showTodos(current) {
    const { rows } = await query((live) => live.rpc.plan.readSqlTodos(), { rows: [] });
    if (turn !== current) return;
    const entries = rows.flatMap(({ title, description, status }) => {
      const content = nonBlank(title) ?? nonBlank(description);
      return content
        ? [{
            content,
            priority: "medium",
            status:
              status === "in_progress"
                ? "in_progress"
                : status === "done" || status === "completed"
                  ? "completed"
                  : "pending",
          }]
        : [];
    });
    if (entries.length) current.update({ sessionUpdate: "plan", entries });
  }

  function beginTurn() {
    let resolveTurn;
    let rejectTurn;
    const result = new Promise((done, broken) => {
      resolveTurn = done;
      rejectTurn = broken;
    });
    // The caller may still be sending when the turn fails.
    result.catch(() => {});
    const written = new Map();
    let last;
    const current = {
      id: randomUUID(),
      result,
      rounds: 0,
      tools: new Map(),
      refused: new Map(),
      end: resolveTurn,
      fail: rejectTurn,
      update(update) {
        last = undefined;
        emit(update);
      },
      say(sessionUpdate, id, text) {
        if (!text) return;
        const key = `${sessionUpdate}:${id}`;
        // Separate messages with nothing between them would otherwise run together.
        const gap = last !== undefined && last !== key && last.startsWith(sessionUpdate);
        written.set(key, (written.get(key) ?? "") + text);
        last = key;
        emit({ sessionUpdate, content: { type: "text", text: gap ? `\n\n${text}` : text } });
      },
      complete(sessionUpdate, id, text = "") {
        const shown = written.get(`${sessionUpdate}:${id}`) ?? "";
        if (text.startsWith(shown)) current.say(sessionUpdate, id, text.slice(shown.length));
      },
      checkRefused() {
        const message = current.refused.get(current.messageId);
        if (message !== undefined) current.fail(clean(message));
      },
    };
    return current;
  }

  async function prompt(blocks, signal) {
    if (signal.aborted) return "cancelled";
    if (turn) throw new Error("GitHub Copilot is already working on a prompt.");
    const target = await live();
    if (signal.aborted) return "cancelled";
    // A model the list does not describe, such as Auto, is left to Copilot to judge.
    const vision = catalog.find(({ id }) => id === modelId)?.capabilities?.supports?.vision;
    const message = promptMessage(blocks, vision !== false);

    const current = beginTurn();
    turn = current;
    const from = client;
    let sending;
    let stopping;
    async function cancelTurn() {
      let timer;
      const deadline = new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error("Copilot did not stop.")), STOP_WAIT_MS);
      });
      const drain = async () => {
        await sending;
        if (client !== from) return;
        await Promise.all([target.abort(), target.rpc.cancelAllBackgroundAgents()]);
        await current.result;
        if (client !== from) return;
        const { tasks } = await target.rpc.tasks.list();
        if (tasks.some(({ type, status }) => type === "agent" && status === "running")) {
          throw new Error("Copilot still has running agents.");
        }
      };
      try {
        await Promise.race([drain(), deadline]);
      } catch {
        if (client === from) await kill();
      } finally {
        clearTimeout(timer);
        current.end("cancelled");
      }
    }
    const stop = () => {
      current.stopping = true;
      stopping = cancelTurn();
    };
    const liveness = setInterval(() => {
      from.ping().catch(() => {
        if (turn !== current || current.stopping) return;
        void kill();
        current.fail(new Error("GitHub Copilot stopped unexpectedly."));
      });
    }, LIVENESS_MS);
    try {
      sending = target.send({ ...message, clientTurnId: current.id });
      signal.addEventListener("abort", stop, { once: true });
      sending.then(
        (id) => {
          current.messageId = id;
          current.checkRefused();
        },
        (error) => (current.stopping ? current.end("cancelled") : current.fail(clean(error))),
      );
      return await current.result;
    } finally {
      signal.removeEventListener("abort", stop);
      clearInterval(liveness);
      // Idle can arrive before the runtime has stopped its background agents.
      if (stopping) await stopping;
      clearTimeout(current.errorTimer);
      allowedPaths.clear();
      turn = undefined;
    }
  }

  await open(resumeId);

  return {
    id: sessionId,
    get models() {
      return models;
    },
    get modelId() {
      return modelId;
    },
    modes: MODES,
    get modeId() {
      return modeId;
    },
    async setMode(id) {
      if (!Object.hasOwn(NATIVE_MODE, id)) throw new Error("Unknown permission level.");
      const target = await live({ mode: id });
      if (id === modeId) return;
      await applyMode(target, id).catch((error) => {
        throw clean(error);
      });
    },
    async setModel(id) {
      if (!models.some((model) => model.id === id)) throw new Error("Unknown Copilot model.");
      const target = await live({ model: id });
      if (id === modelId) return;
      await switchModel(target, id).catch((error) => {
        throw clean(error);
      });
      modelId = id;
    },
    prompt,
    async close() {
      if (closed) return;
      closed = true;
      turn?.end("cancelled");
      await retire();
    },
  };
}
