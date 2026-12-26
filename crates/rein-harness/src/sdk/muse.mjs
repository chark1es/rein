// Muse Code through @muse-code/sdk 1.4.6. The SDK drives a `muse serve` child
// over the Muse Session Protocol; the CLI is a separate install and owns
// sign-in. See docs/providers/muse.md.
//
// This uses the SDK's connection rather than its MuseClient facade: in 1.4.6
// the facade has no interrupt, no session MCP servers and no permission
// profile on resume.
import { realpath } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { MspError, readSessionDurability, spawnMspConnection } from "@muse-code/sdk";

export const canResume = true;

// `session/resume` takes a permission profile from this release. An older host
// ignores the field, and the session would keep the access it had before.
const MINIMUM = [1, 4, 8];

const MODES = [
  { id: "accept-edits", name: "Auto-accept edits" },
  { id: "full", name: "Full access" },
];
const POSTURE = {
  "accept-edits": { permissionProfile: ":ask-me", approvalMode: "promptUnmatched" },
  full: { permissionProfile: ":unrestricted", approvalMode: "allowAll" },
};

const START_MS = process.platform === "win32" ? 40_000 : 20_000;
const OPEN_MS = 60_000;
const REQUEST_MS = 30_000;
const INTERRUPT_MS = 15_000;
// The bridge exits 4 s after its input closes; the SDK adds 2 s between
// SIGTERM and SIGKILL to this.
const DRAIN_MS = 1_500;
// How long Muse has to start its own follow-up after a background agent ends.
const WAKE_MS = 3_000;
const OUTPUT_MS = 250;
const OUTPUT_LIMIT = 16_000;

// Shown elsewhere: as the plan, or as the workflow's own row.
const HIDDEN_TOOLS = new Set(["write_todos", "request_user_input", "workflow"]);
const GONE = new Set(["approvalAlreadyResolved", "approvalNotFound", "approvalRequirementStale",
  "userInputAlreadySettled", "userInputNotFound"]);

/** Muse started and answered, but rein must not use it. The message is final. */
class Refusal extends Error {}

function deadline(work, ms, message) {
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(Object.assign(new Error(message), { late: true })), ms);
  });
  return Promise.race([work, late]).finally(() => clearTimeout(timer));
}

// The daemon resolves a native executable outside the thread workspace.
function museCommand() {
  const command = process.env.REIN_MUSE_COMMAND?.trim();
  if (!command || !path.isAbsolute(command) || /\.(cmd|bat)$/i.test(command)) {
    throw new Error("Set REIN_MUSE_COMMAND to the absolute path of the Muse Code executable.");
  }
  return command;
}

function requireVersion(version) {
  const parts = /^(\d+)\.(\d+)\.(\d+)/.exec(version ?? "")?.slice(1).map(Number);
  const difference = parts?.map((part, index) => part - MINIMUM[index]).find((delta) => delta !== 0);
  if (!parts || difference < 0) {
    throw new Refusal(`Muse Code ${MINIMUM.join(".")} or later is required to set permissions safely. ` +
      "Update the Muse Code CLI, then try again.");
  }
}

function mcpConfig(servers) {
  if (!servers.length) return undefined;
  const pairs = (list) => Object.fromEntries((list ?? []).map(({ name, value }) => [name, value]));
  const mcpServers = Object.create(null);
  for (const server of servers) {
    if (!server?.name || Object.hasOwn(mcpServers, server.name)) {
      throw new Error("Every MCP server needs its own name.");
    }
    // Muse's default is "required", which fails the turn when a server is down.
    if (server.type === "http") {
      mcpServers[server.name] = {
        transport: "streamableHttp", mode: "optional", url: server.url, headers: pairs(server.headers),
      };
    } else if (server.type === undefined || server.type === "stdio") {
      mcpServers[server.name] = {
        transport: "stdio", mode: "optional", command: server.command,
        args: server.args ?? [], env: pairs(server.env),
      };
    } else {
      throw new Error(`Muse Code cannot use the ${server.type} MCP server "${server.name}".`);
    }
  }
  return { mcpServers };
}

/** Values that must not reach the transcript, longest first. */
function secretsOf(servers) {
  const values = [process.env.META_API_KEY];
  for (const server of servers) {
    for (const { value } of [...(server?.headers ?? []), ...(server?.env ?? [])]) {
      values.push(value, ...String(value).split(/\s+/));
    }
  }
  return [...new Set(values)]
    .filter((value) => typeof value === "string" && value.length >= 8)
    .sort((a, b) => b.length - a.length);
}

function promptInput(blocks) {
  const input = [];
  const text = (value) => input.push({ type: "text", text: value });
  const image = (data, mediaType) => {
    if (!data || !mediaType?.startsWith("image/")) throw new Error("An attached image is empty or has no type.");
    input.push({ type: "image", base64Data: data, mediaType });
  };
  for (const block of blocks) {
    switch (block?.type) {
      case "text":
        if (block.text) text(block.text);
        break;
      case "image":
        image(block.data, block.mimeType);
        break;
      case "resource": {
        const { uri, mimeType, text: body, blob } = block.resource ?? {};
        if (typeof body === "string") text(`Attached file ${location(uri)}:\n\n${body}`);
        else if (mimeType?.startsWith("image/")) image(blob, mimeType);
        else throw new Error(`Muse Code cannot read the attachment ${location(uri)}.`);
        break;
      }
      case "resource_link":
        text(`Attached file: ${location(block.uri)}`);
        break;
      default:
        throw new Error(`Muse Code does not take ${block?.type ?? "unknown"} input.`);
    }
  }
  if (!input.length) throw new Error("Muse Code needs text or an image.");
  return input;
}

function location(uri) {
  try {
    return uri.startsWith("file:") ? fileURLToPath(uri) : uri;
  } catch {
    return String(uri);
  }
}

/** The answers rein may show. A choice that saves a rule on disk is left out. */
function permissionOptions(choices) {
  const kinds = {
    approved: ["allow_once", "allow_always"],
    approvedForSession: ["allow_always", "allow_always"],
    approvedPolicyAmendment: [null, "allow_always"],
    denied: ["reject_once", "reject_always"],
    // How Muse spells "Reject" for a shell command; the turn goes on.
    abort: ["reject_once", "reject_once"],
    deniedPolicyAmendment: [null, "reject_always"],
  };
  const order = ["allow_once", "allow_always", "reject_once", "reject_always"];
  return choices
    .map((choice, index) => {
      const scope = ["once", "session"].indexOf(choice.scope);
      const kind = scope < 0 ? null : kinds[choice.decision]?.[scope];
      return kind && { optionId: `${kind}-${index}`, name: choice.label, kind, choiceId: choice.choiceId };
    })
    .filter(Boolean)
    .sort((a, b) => order.indexOf(a.kind) - order.indexOf(b.kind));
}

function parseObject(text) {
  try {
    const value = JSON.parse(text);
    return value && typeof value === "object" && !Array.isArray(value) ? value : undefined;
  } catch {
    // Model-written arguments can be incomplete or not JSON at all.
    return undefined;
  }
}

function toolKind(name) {
  if (/^(bash|shell|powershell|exec_command)$/i.test(name) || name === "userShell") return "execute";
  if (/^(write|edit|multi_edit)(_file)?$|^apply_patch$/i.test(name)) return "edit";
  if (/^(read|view|list)(_|$)/i.test(name)) return "read";
  if (/^(grep|glob|find|search|web_search)(_|$)/i.test(name)) return "search";
  if (/^web_fetch$/i.test(name)) return "fetch";
  return "other";
}

/** An agent whose result is in keeps an open item until its parent closes it. */
const isRunning = (item) => item.status === "inProgress" &&
  !(item.kind === "subagent" && ["resultReady", "closed"].includes(item.controlStatus));

const firstString = (object, keys) =>
  keys.map((key) => object?.[key]).find((value) => typeof value === "string" && value);
const PATH_KEYS = ["path", "file_path", "filePath"];

export async function createDriver({ cwd, resumeId, mcpServers, emit, ask }) {
  if (resumeId !== null && !/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(resumeId)) {
    throw new Error("That is not a Muse Code session id.");
  }
  const servers = mcpServers ?? [];
  const config = mcpConfig(servers);
  const secrets = secretsOf(servers);
  const root = await realpath(cwd).catch(() => {
    throw new Error("The working directory does not exist.");
  });
  // Muse compares turn roots with its own verbatim Windows paths.
  const turnRoot = process.platform !== "win32" || root.startsWith("\\\\?\\") ? root
    : root.startsWith("\\\\") ? `\\\\?\\UNC\\${root.slice(2)}` : `\\\\?\\${root}`;

  // The profile already sends every request to the person; the second variable
  // keeps Muse's reviewer out of it as rein's `muse acp` launch does.
  const env = { ...process.env, MUSE_NO_AUTO_UPDATE: "1", MUSE_DISABLE_APPROVAL_JUDGE: "1" };
  for (const key of Object.keys(env)) {
    // Would run a profile Muse cannot enforce instead of refusing it.
    if (key.toUpperCase() === "MUSE_PERMISSION_PROFILE_FAIL_OPEN") delete env[key];
  }

  const catalog = new Map();
  let id = resumeId;
  let mode = "accept-edits";
  let modelId = null;
  let host = null;
  let closing = Promise.resolve();
  let closed = false;
  let active = null;
  // Muse knows the session. Until the first prompt it does not, so checking
  // the provider or changing the mode leaves no empty session behind.
  let established = resumeId !== null;
  let hasTurns = resumeId !== null;

  function clean(text) {
    let result = String(text ?? "");
    for (const secret of secrets) result = result.replaceAll(secret, "[redacted]");
    return result.replace(/\bBearer\s+[\w.~+/=-]{8,}/gi, "Bearer [redacted]");
  }

  function friendly(error) {
    const wrapped = new Error(clean(error?.message) || "Muse Code failed.");
    // ACP's "sign in first", which the bridge passes on.
    if (error?.code === -32000) wrapped.code = -32000;
    if (error?.resumeGone === true) wrapped.resumeGone = true;
    return wrapped;
  }

  // ---- The host process ----------------------------------------------------

  function call(target, method, params, { commandId, timeout = REQUEST_MS } = {}) {
    const work = method === "model/list"
      ? target.connection.request(method, params)
      : target.connection.command(method, { sessionId: id, ...params }, commandId ? { commandId } : undefined);
    return deadline(work, timeout, `Muse Code did not answer ${method} in time.`);
  }

  /** Ends the child and resolves once it is gone. */
  function closeHost() {
    const target = host;
    if (target) {
      host = null;
      closing = closing.then(() =>
        deadline(target.handshake.close(), DRAIN_MS + 4_000, "Muse Code did not exit.").catch(() => {}));
    }
    return closing;
  }

  /** The host can no longer be trusted to be in the state rein asked for. */
  function lost(target, error) {
    if (host !== target) return;
    void closeHost();
    if (active?.sent) finish(active, active.cancelled ? { stop: "cancelled" } : { error });
  }

  async function startError(target, error) {
    await closeHost();
    // Muse's own answer, or the lack of one, says more than how it then exited.
    if (error instanceof MspError || error?.late || error?.line !== undefined) return error;
    let exit;
    try {
      exit = await deadline(target.handshake.child.exit, 1_000, "");
    } catch (cause) {
      if (cause?.late) return error;
      return new Error(cause?.code === "ENOENT"
        ? "Muse Code was not found. Install the Muse Code CLI, then try again."
        : `Muse Code could not be started (${cause?.code ?? "unknown error"}).`);
    }
    // The child's stderr can hold paths and credentials, so only its exit is shown.
    switch (exit.kind) {
      case "configError":
        return new Error("Muse Code could not read its settings or credentials. Run `muse` in a terminal to see why.");
      case "usageError":
      case "sdkSurfaceUnavailable":
        return new Error("This Muse Code install cannot be driven by the SDK. Update Muse Code.");
      case "crash":
      case "unhandledError":
        return new Error(`Muse Code stopped while starting (${exit.exitCode ?? exit.exitSignal}).`);
      default:
        return error;
    }
  }

  async function launch() {
    await closing;
    const command = museCommand();
    if (closed) throw new Error("The session is closed.");
    const handshake = spawnMspConnection({
      command,
      args: ["serve"],
      cwd: root,
      env,
      shutdownTimeoutMs: DRAIN_MS,
    });
    const target = { handshake, connection: null, attached: false, asked: new Set(), approvals: new Map() };
    host = target;
    handshake.onNotification(({ method, params }) => {
      if (host !== target) return;
      try {
        receive(target, method, params ?? {});
      } catch (error) {
        lost(target, error);
      }
    });
    handshake.onProtocolError((error) => lost(target, error));
    handshake.onServerRequest(async ({ method }) => {
      // Only a receipt: the same request arrives as a notification.
      if (method === "approval/request" || method === "userInput/request") return {};
      throw new Error(`Unsupported request: ${method}`);
    });

    try {
      const ready = await deadline(handshake.initialize({
        clientInfo: { name: "rein", title: "rein", version: "1" },
        // Without dialogs Muse refuses its question tool cleanly, and the model
        // asks in its reply. ACP permission options cannot carry an answer.
        capabilities: { requestedCapabilities: config ? ["sessionMcp"] : [], userInputDialogs: false },
      }), START_MS, "Muse Code did not start in time.");
      if (host !== target) throw new Error("Muse Code was stopped.");
      const { schema, serverInfo, grantedCapabilities } = ready.initializeResult;
      if (schema.version !== 1) throw new Refusal("This Muse Code version speaks a newer protocol than rein.");
      requireVersion(serverInfo?.version);
      if (readSessionDurability(ready.initializeResult).kind !== "durable") {
        throw new Refusal("Muse Code is not saving its sessions, so rein cannot continue them.");
      }
      if (config && !grantedCapabilities?.includes("sessionMcp")) {
        throw new Refusal("Muse Code did not allow rein's MCP servers.");
      }
      target.connection = ready.connection;
      const gone = () => lost(target, new Error("Muse Code stopped unexpectedly. Send your message again to continue."));
      void ready.connection.closed.then(gone, gone);
    } catch (error) {
      throw error instanceof Refusal ? error : await startError(target, error);
    }
  }

  // ---- The session ---------------------------------------------------------

  function setHostModel(target, model) {
    return call(target, "session/setModel", {
      model: { modelId: model, ...(catalog.get(model)?.providerId && { providerId: catalog.get(model).providerId }) },
    });
  }

  /** Opens the session in the current mode, and proves Muse took that mode. */
  async function attach() {
    const target = host;
    if (!target) throw new Error("Muse Code was stopped.");
    const { permissionProfile, approvalMode } = POSTURE[mode];
    const shared = { permissionProfile, ...(config && { config }) };
    const start = () => call(target, "session/start", {
      ...shared,
      approvalMode,
      workspaceRoot: root,
      ...(modelId && { modelId, ...(catalog.get(modelId)?.providerId && { providerId: catalog.get(modelId).providerId }) }),
    }, { timeout: OPEN_MS });

    let result;
    if (!established) {
      result = await start();
    } else {
      try {
        result = await call(target, "session/resume", { ...shared, excludeItems: true }, { timeout: OPEN_MS });
      } catch (error) {
        // Muse drops a session that never had a turn when its host exits.
        if (!["sessionNotFound", "notFound"].includes(error?.kind)) throw error;
        if (hasTurns) {
          throw Object.assign(new Error("Muse Code no longer has this session."), { resumeGone: true });
        }
        result = await start();
      }
    }
    const session = result.session;
    if (session?.sessionId !== id) throw new Error("Muse Code opened a different session.");
    established = true;
    if (result.history?.noneReason === "projectionUnavailable") {
      throw new Error("Muse Code cannot stream this session.");
    }
    // Not in the stable schema, so it is checked only when the host sends it.
    const served = session.permissionState?.profileId;
    if (served !== undefined && served !== permissionProfile) {
      throw new Error("Muse Code did not apply the requested permission level.");
    }
    // Resume keeps the saved approval mode, so it is always set and read back.
    const change = await call(target, "session/setApprovalMode", { mode: approvalMode });
    if (change.effectiveMode?.mode !== approvalMode) {
      throw new Error("Muse Code did not apply the requested permission level.");
    }
    if (modelId === null) modelId = session.modelId ?? null;
    else if (session.modelId !== modelId) await setHostModel(target, modelId);
    if (modelId && !catalog.has(modelId)) {
      catalog.set(modelId, { id: modelId, name: modelId, providerId: session.providerId });
    }
    if (host !== target) throw new Error("Muse Code was stopped.");
    target.attached = true;
    if (session.activeTurnId) stopStray(target, session.activeTurnId);
  }

  async function ensureHost() {
    if (host?.attached) return;
    try {
      if (!host) await launch();
      await attach();
    } catch (error) {
      // Never keep a host whose permission level is not proven.
      await closeHost();
      throw error;
    }
  }

  // ---- Turns ---------------------------------------------------------------

  function newTurn() {
    const turn = {
      sent: false, admitted: false, cancelled: false, settled: false,
      // Muse turns shown under this prompt, and those still running.
      owned: new Set(), running: new Set(),
      items: new Map(), children: new Set(),
      outcome: null, wakeDue: false, wake: undefined, force: undefined,
      lastText: {},
    };
    turn.done = new Promise((resolve, reject) => Object.assign(turn, { resolve, reject }));
    // It can fail while turn/start is still being answered.
    turn.done.catch(() => {});
    return turn;
  }

  const stopTurn = (target, turnId) => call(target, "turn/interrupt", { turnId });

  /** Muse can start a turn by itself. With no prompt to show it under, stop it. */
  function stopStray(target, turnId) {
    stopTurn(target, turnId).catch((error) => {
      if (!["notFound", "commandRejected"].includes(error?.kind)) lost(target, error);
    });
  }

  function cancel(turn) {
    if (turn.cancelled || turn.settled) return;
    turn.cancelled = true;
    if (!turn.sent) {
      void closeHost();
    } else if (!turn.running.size) {
      finish(turn, { stop: "cancelled" });
    } else {
      // The turn's own end is the answer, so a refused interrupt is not an error.
      if (turn.admitted && host) for (const turnId of turn.running) stopTurn(host, turnId).catch(() => {});
      turn.force = setTimeout(() => {
        void closeHost();
        finish(turn, { stop: "cancelled" });
      }, INTERRUPT_MS);
    }
  }

  function settle(turn) {
    if (turn.settled || turn.running.size || !turn.outcome) return;
    clearTimeout(turn.wake);
    if (turn.cancelled) return finish(turn, { stop: "cancelled" });
    if (turn.outcome.stop === "end_turn") {
      // Agents outlive the turn that started them; the prompt covers their work.
      if (turn.children.size) return;
      if (turn.wakeDue) {
        turn.wakeDue = false;
        turn.wake = setTimeout(() => settle(turn), WAKE_MS);
        return;
      }
    }
    finish(turn, turn.outcome);
  }

  function finish(turn, outcome) {
    if (turn.settled) return;
    turn.settled = true;
    clearTimeout(turn.wake);
    clearTimeout(turn.force);
    for (const entry of turn.items.values()) {
      clearTimeout(entry.timer);
      if (!entry.shown || !isRunning(entry.item)) continue;
      const { itemId, background, paused } = entry.item;
      emit({
        sessionUpdate: "tool_call_update",
        toolCallId: itemId,
        status: background || paused ? "completed" : "failed",
        content: textContent(background ? "Still running in the background." : paused ? "Paused." : "Stopped."),
      });
    }
    // An interrupt does not stop agents the turn started. Ending the host does.
    const quiet = turn.children.size || !host ? closeHost() : Promise.resolve();
    void quiet.then(() => (outcome.error ? turn.reject(friendly(outcome.error)) : turn.resolve(outcome.stop)));
  }

  function turnOutcome({ terminal, error, reason }) {
    if (terminal === "completed") return { stop: "end_turn" };
    if (terminal === "cancelled") return { stop: "cancelled" };
    if (error?.kind === "stepLimit") return { stop: "max_turn_requests" };
    if (error?.kind === "authRequired") {
      return { error: Object.assign(
        new Error("Muse Code is not signed in. Run `muse login` on this computer, then try again."),
        { code: -32000 }) };
    }
    return { error: new Error(error?.message || reason || "Muse Code could not finish the turn.") };
  }

  // ---- Events --------------------------------------------------------------

  function receive(target, method, params) {
    if (params.sessionId !== id) return;
    const turn = active?.settled ? null : active;
    const owned = turn?.owned.has(params.turnId);
    switch (method) {
      case "view/gap":
        throw new Error("Muse Code dropped part of the conversation's updates. Send your message again to continue.");
      case "session/viewHealthChanged":
        if (params.health === "unavailable") throw new Error("Muse Code stopped streaming this session.");
        return;
      case "session/closed":
        throw new Error("Muse Code closed the session. Send your message again to continue.");
      case "session/approvalModeChanged":
        if (target.attached && params.mode !== POSTURE[mode].approvalMode) {
          throw new Error("Muse Code changed the permission level by itself, so rein stopped it.");
        }
        return;
      case "session/modelChanged":
        if (target.attached && params.modelId) modelId = params.modelId;
        return;

      case "turn/started":
        if (owned) return;
        if (!turn?.sent) return stopStray(target, params.turnId);
        turn.owned.add(params.turnId);
        turn.running.add(params.turnId);
        clearTimeout(turn.wake);
        if (turn.cancelled) stopTurn(target, params.turnId).catch(() => {});
        return;
      case "turn/completed":
      case "turn/unqueued":
        if (!owned) return;
        turn.running.delete(params.turnId);
        turn.outcome = method === "turn/unqueued" ? { stop: "cancelled" } : turnOutcome(params);
        return settle(turn);

      case "item/started":
      case "item/updated":
      case "item/completed":
        // An agent's own messages name its run, not one of this prompt's turns.
        if (turn?.owned.has(params.item?.turnId)) receiveItem(turn, params.item);
        return;
      case "item/delta":
        if (turn?.items.has(params.itemId)) receiveDelta(turn, turn.items.get(params.itemId), params);
        return;

      case "session/tokenUsage":
        if (owned) emitUsage(params);
        return;
      case "session/contextUsage":
        if (turn) emit({ sessionUpdate: "usage_update", used: params.usedTokens, ...(params.windowTokens && { size: params.windowTokens }) });
        return;
      case "session/todoListChanged":
        if (turn) emitPlan(params.items);
        return;

      case "approval/requested":
        approve(target, params).catch((error) => lost(target, error));
        return;
      case "approval/updated": {
        const request = target.approvals.get(params.approvalId);
        if (!request || params.change?.kind === "alreadyTerminal") return;
        // Another stage of the same command, once the last answer is in.
        const next = { ...request, ...params };
        Promise.resolve(request.deciding).then(() => {
          if (target.approvals.has(params.approvalId)) return approve(target, next);
        }).catch((error) => lost(target, error));
        return;
      }
      case "approval/resolved":
        target.approvals.delete(params.approvalId);
        return;
      case "userInput/requested":
        // Not expected with dialogs off. Left open, it would hold the turn.
        call(target, "userInput/cancel", {
          userInputId: params.userInputId, reason: "Ask in your reply instead.",
        }).catch((error) => {
          if (!GONE.has(error?.kind)) lost(target, error);
        });
    }
  }

  /** Counts for one model call. Muse's prompt count includes the cache; ACP's input does not. */
  function emitUsage({ promptTokens, totalTokens, usage }) {
    const cachedReadTokens = usage.cacheReadTokens ?? usage.cachedTokens ?? 0;
    const cachedWriteTokens = usage.cacheWriteTokens ?? 0;
    emit({
      sessionUpdate: "usage_update",
      inputTokens: Math.max(0, promptTokens - cachedReadTokens - cachedWriteTokens),
      outputTokens: usage.outputTokens,
      cachedReadTokens,
      cachedWriteTokens,
      thoughtTokens: usage.reasoningTokens ?? 0,
      totalTokens,
    });
  }

  function emitPlan(items) {
    const status = { inProgress: "in_progress", completed: "completed" };
    emit({
      sessionUpdate: "plan",
      entries: items
        .filter((item) => item.status !== "cancelled" && item.text?.trim())
        .map((item) => ({ content: clean(item.text.trim()), priority: "medium", status: status[item.status] ?? "pending" })),
    });
  }

  function receiveItem(turn, item) {
    const entry = turn.items.get(item.itemId) ?? { item: null, sent: {}, output: "", shown: false, timer: undefined };
    if (entry.item && entry.item.revision >= item.revision) return;
    entry.item = item;
    turn.items.set(item.itemId, entry);

    switch (item.kind) {
      case "userMessage":
      case "reminderChild":
        return;
      case "agentMessage":
        return catchUp(turn, entry, "text", item.text);
      case "reasoning":
        // Only the summary is written for people. `text` is the raw reasoning.
        item.summary?.forEach((part, index) => catchUp(turn, entry, `summary.${index}`, part));
        return;
    }
    if (item.kind === "subagent" || item.kind === "workflow") trackChild(turn, item);
    if (HIDDEN_TOOLS.has(item.tool) && item.status !== "failed") return;
    showTool(entry);
  }

  function trackChild(turn, item) {
    // An agent with no session of its own never launched, so nothing would end it.
    const running = isRunning(item) && (item.kind === "workflow" ? !item.paused : Boolean(item.childSessionId));
    if (running) {
      turn.children.add(item.itemId);
    } else if (turn.children.delete(item.itemId) && !turn.running.size) {
      turn.wakeDue = true;
      settle(turn);
    }
  }

  function receiveDelta(turn, entry, { field = "text", delta }) {
    if (field === "output") {
      entry.output = (entry.output + delta).slice(-OUTPUT_LIMIT);
      // Each update replaces the whole output, so they are spaced out.
      entry.timer ??= setTimeout(() => {
        entry.timer = undefined;
        if (entry.item.status === "inProgress") showTool(entry);
      }, OUTPUT_MS);
      return;
    }
    const { kind } = entry.item;
    if ((kind === "agentMessage" && field === "text") || (kind === "reasoning" && /^summary\.\d+$/.test(field))) {
      entry.sent[field] = (entry.sent[field] ?? "") + delta;
      emitText(turn, entry, field, delta);
    }
  }

  /** Sends what the deltas did not, when an item arrives whole. */
  function catchUp(turn, entry, field, full = "") {
    const sent = entry.sent[field] ?? "";
    if (full.length <= sent.length || !full.startsWith(sent)) return;
    entry.sent[field] = full;
    emitText(turn, entry, field, full.slice(sent.length));
  }

  function emitText(turn, entry, field, text) {
    if (!text) return;
    const sessionUpdate = field === "text" ? "agent_message_chunk" : "agent_thought_chunk";
    const part = `${entry.item.itemId}:${field}`;
    const previous = turn.lastText[sessionUpdate];
    turn.lastText[sessionUpdate] = part;
    emit({
      sessionUpdate,
      content: { type: "text", text: previous && previous !== part ? `\n\n${text}` : text },
    });
  }

  // ---- Tools ---------------------------------------------------------------

  const textContent = (text) => [{ type: "content", content: { type: "text", text } }];

  function describeTool(name, rawArgs) {
    const input = rawArgs ? parseObject(clean(rawArgs)) : undefined;
    const kind = toolKind(name);
    const file = firstString(input, PATH_KEYS);
    const subject = firstString(input, ["command", "cmd"]) ?? file ??
      firstString(input, ["query", "url", "pattern", "objective"]);
    return {
      name,
      kind,
      title: subject ? (kind === "execute" ? subject : `${name}: ${subject}`) : name,
      ...(input && { rawInput: input }),
      ...(file && { locations: [{ path: path.resolve(root, file) }] }),
    };
  }

  function showTool(entry) {
    const { item } = entry;
    const running = isRunning(item);
    const view = describeTool(item.tool ?? item.kind, item.args);
    if (item.kind === "subagent") view.title = clean(item.objective || item.fallbackText || "Agent");
    else if (item.kind === "workflow") view.title = clean(item.entryId || item.fallbackText || "Workflow");
    else if (item.kind === "compaction") view.title = "Compact the conversation";
    else if (item.kind === "userShell") view.title = clean(item.commandText || "Shell command");
    else if (!item.tool) view.title = clean(item.label || item.fallbackText || item.kind);

    const content = [];
    const { rawInput } = view;
    const before = firstString(rawInput, ["old_string", "old_str", "oldText"]);
    const after = ["new_string", "new_str", "newText"].map((key) => rawInput?.[key])
      .find((value) => typeof value === "string");
    // Only a finished edit with both sides known; a write may replace a file rein has not read.
    if (view.kind === "edit" && item.status === "completed" && view.locations && before && after !== undefined) {
      content.push({ type: "diff", path: view.locations[0].path, oldText: before, newText: after });
    }
    const text = clean(outputText(item, entry.output)).slice(-OUTPUT_LIMIT);
    if (text) content.push(...textContent(text));

    emit({
      sessionUpdate: entry.shown ? "tool_call_update" : "tool_call",
      toolCallId: item.itemId,
      ...view,
      status: running ? "in_progress" : ["completed", "inProgress"].includes(item.status) ? "completed" : "failed",
      ...(content.length && { content }),
    });
    entry.shown = true;
  }

  function outputText(item, streamed) {
    let text = item.visibleOutput ?? item.result?.text ?? item.result?.summary ?? item.finalSummary ??
      item.message ?? streamed;
    // Muse wraps a command's output in a JSON receipt.
    const receipt = toolKind(item.tool ?? item.kind) === "execute" ? parseObject(text) : undefined;
    if (typeof receipt?.output === "string") {
      text = receipt.output;
      if (receipt.exit_code) text += `\nExit code ${receipt.exit_code}`;
    }
    const failure = !["inProgress", "completed"].includes(item.status) && (item.failureReason || item.reason);
    return [failure, text].filter(Boolean).join("\n");
  }

  // ---- Permissions ---------------------------------------------------------

  function permissionCard(request) {
    const { subject = {}, currentRequirementId: requirement } = request;
    const view = describeTool(request.toolName, request.rawArgs);
    const target = subject.command ?? subject.path ?? subject.host ?? subject.target;
    if (target) {
      const port = subject.host && subject.port ? `:${subject.port}` : "";
      view.title = clean(subject.command ? target : `${request.toolName}: ${target}${port}`);
    }
    if (subject.path) view.locations = [{ path: path.resolve(root, subject.path) }];
    const notes = [];
    const stage = subject.stages?.find(({ requirementId }) => requirementId.sourceIndex === requirement.sourceIndex);
    if (stage?.totalStages > 1) {
      notes.push(`Part ${stage.position} of ${stage.totalStages}: ${clean(stage.argv.join(" "))}${stage.argvComplete ? "" : " …"}`);
    }
    if (request.protectedWrite) notes.push("This writes to a protected location.");
    if (request.subagentOrigin) notes.push("Asked by an agent Muse Code started.");
    return {
      toolCallId: request.itemId, ...view, status: "pending",
      ...(notes.length && { content: textContent(notes.join("\n")) }),
    };
  }

  async function approve(target, request) {
    const { approvalId, currentRequirementId: requirement } = request;
    const stage = `${approvalId} ${requirement.approvalId} ${requirement.sourceIndex}`;
    if (target.asked.has(stage)) return;
    target.asked.add(stage);
    target.approvals.set(approvalId, request);

    const options = permissionOptions(request.availableChoices ?? []);
    const refusal = options.find(({ kind }) => kind === "reject_once");
    const turn = active;
    const live = () => active === turn && turn?.sent && !turn.settled && !turn.cancelled;
    let choice;
    if (live()) {
      // Before 1.4.15 Muse did not pass full access on to the agents it started.
      if (mode === "full" && request.subagentOrigin) choice = options.find(({ kind }) => kind === "allow_once");
      if (!choice && options.length) {
        const card = permissionCard(request);
        const picked = await Promise.resolve()
          .then(() => ask(card, options.map(({ choiceId, ...option }) => option)))
          .catch(() => null);
        choice = options.find(({ optionId }) => optionId === picked);
      }
    }
    // Answered elsewhere, or the host is gone and nothing will run.
    if (host !== target || !target.approvals.has(approvalId)) return;
    if (!choice || !live()) choice = refusal;
    if (!choice) return lost(target, new Error("Muse Code offered no way to refuse a request, so rein stopped it."));

    request.deciding = call(target, "approval/decide", {
      approvalId, requirementId: requirement, choiceId: choice.choiceId,
    }).then((answer) => {
      if (answer.terminal) target.approvals.delete(approvalId);
    }, (error) => {
      if (!GONE.has(error?.kind)) lost(target, error);
    });
  }

  // ---- The driver ----------------------------------------------------------

  try {
    await launch();
    const { models } = await call(host, "model/list", {});
    for (const row of models) {
      if (catalog.has(row.modelId)) continue;
      catalog.set(row.modelId, {
        id: row.modelId,
        name: row.displayLabel?.trim() || row.modelId,
        ...(row.description && { description: row.description }),
        providerId: row.providerId,
      });
    }
    const preferred = models.find((row) => row.isDefault)?.modelId ?? null;
    if (established) {
      await attach();
    } else {
      id = host.connection.mintCommandId();
    }
    modelId ??= preferred;
  } catch (error) {
    await closeHost();
    throw friendly(error);
  }

  function requireIdle() {
    if (closed) throw new Error("The session is closed.");
    if (active) throw new Error("Muse Code is still working. Stop the turn first.");
  }

  return {
    get id() { return id; },
    get models() {
      return [...catalog.values()].map(({ providerId, ...model }) => model);
    },
    get modelId() { return modelId; },
    modes: MODES,
    get modeId() { return mode; },

    async setMode(next) {
      requireIdle();
      if (!Object.hasOwn(POSTURE, next)) throw new Error("Unsupported permission level.");
      if (next === mode) return;
      if (!established) {
        mode = next;
        return;
      }
      // A profile is chosen when a session opens, so the change is a new host.
      await closeHost();
      mode = next;
      try {
        await ensureHost();
      } catch (error) {
        mode = "accept-edits";
        throw friendly(error);
      }
    },

    async setModel(next) {
      requireIdle();
      if (!catalog.has(next)) throw new Error("Unknown model.");
      try {
        if (host?.attached) await setHostModel(host, next);
      } catch (error) {
        throw friendly(error);
      }
      // Without a host this is applied when the session next opens.
      modelId = next;
    },

    async prompt(blocks, signal) {
      requireIdle();
      const input = promptInput(blocks);
      if (signal?.aborted) return "cancelled";
      const turn = newTurn();
      active = turn;
      const onAbort = () => cancel(turn);
      signal?.addEventListener("abort", onAbort, { once: true });
      try {
        try {
          await ensureHost();
          if (turn.cancelled) return "cancelled";
          const target = host;
          if (!target) throw new Error("Muse Code stopped unexpectedly. Send your message again to continue.");
          // A new turn takes its command's id, so its events are known before the reply.
          const turnId = target.connection.mintCommandId();
          turn.sent = true;
          turn.owned.add(turnId);
          turn.running.add(turnId);
          const reply = await call(target, "turn/start", {
            input,
            // A resumed session keeps its old roots until a turn replaces them.
            workspaceRoots: [turnRoot],
            ifBusy: "queue",
          }, { commandId: turnId });
          if (reply.turnId !== turnId) throw new Error("Muse Code started a different turn.");
          turn.admitted = true;
          hasTurns = true;
          if (turn.cancelled) stopTurn(target, turnId).catch(() => {});
        } catch (error) {
          // Unless Muse itself said no, the message may still be running.
          if (!(error instanceof MspError)) await closeHost();
          // Already ended with a better reason than the broken connection.
          if (turn.settled) return await turn.done;
          if (turn.cancelled) return "cancelled";
          throw friendly(error);
        }
        return await turn.done;
      } finally {
        signal?.removeEventListener("abort", onAbort);
        turn.settled = true;
        clearTimeout(turn.wake);
        clearTimeout(turn.force);
        for (const entry of turn.items.values()) clearTimeout(entry.timer);
        active = null;
      }
    },

    async close() {
      closed = true;
      if (active) active.cancelled = true;
      const stopped = closeHost();
      if (active?.sent) finish(active, { stop: "cancelled" });
      await stopped;
    },
  };
}
