// One process per Rein session. The daemon appends run() with the pinned
// provider metadata, so a workspace cannot supply the package or its version.
import { readFile } from "node:fs/promises";
import { createInterface } from "node:readline";

const write = process.stdout.write.bind(process.stdout);
const send = (body) => write(JSON.stringify({ jsonrpc: "2.0", ...body }) + "\n");
const KEEP_CONVERSATION = { reinKeepConversation: true };

function check(condition, message, code = -32602) {
  if (!condition) throw Object.assign(new Error(message), { code });
}

async function loadDriver({ name, version, pkg }) {
  const url = new URL(`./node_modules/${pkg}/package.json`, import.meta.url);
  const metadata = JSON.parse(await readFile(url, "utf8").catch(() => "null"));
  check(metadata?.name === pkg && metadata.version === version,
    `Install ${pkg}@${version} for ${name} using the command in Settings.`);
  return import("./driver.mjs");
}

export function run(sdk) {
  // Keep SDK logging out of the JSON-RPC stream.
  console.log = console.info = console.debug = console.error;
  const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
  let driver;
  let session;
  let closing;
  let modeConfirmed = false;
  let active;
  let permissionId = 0;
  const pending = new Map();

  function emit(update) {
    if (!session || closing || active?.signal.aborted) return;
    send({ method: "session/update", params: { sessionId: session.id, update } });
  }

  function ask(toolCall, options) {
    if (!active || active.signal.aborted || closing) return Promise.resolve(null);
    const id = `approval-${++permissionId}`;
    return new Promise((resolve) => {
      pending.set(id, (choice) => {
        resolve(options.some((option) => option.optionId === choice) ? choice : null);
      });
      send({
        id,
        method: "session/request_permission",
        params: {
          sessionId: session.id,
          options,
          toolCall: { ...toolCall, _meta: { ...toolCall._meta, reinSdkApproval: true } },
        },
      });
    });
  }

  function releaseApprovals() {
    for (const answer of pending.values()) answer(null);
    pending.clear();
  }

  function cancel() {
    active?.abort();
    releaseApprovals();
  }

  function close() {
    if (!closing) {
      cancel();
      closing = Promise.resolve().then(() => session?.close());
    }
    return closing;
  }

  async function open(params, resumeId) {
    check(driver && !session && !closing, "Initialize before opening a single session.");
    check(typeof params.cwd === "string" && params.cwd, "A working directory is required.");
    if (resumeId !== null) {
      check(driver.canResume && typeof resumeId === "string" && resumeId, "Cannot resume session.");
    }
    session = await driver.createDriver({
      cwd: params.cwd, resumeId, mcpServers: params.mcpServers ?? [], emit, ask,
    });
    check(typeof session.id === "string" && session.id, "SDK returned no session id.");
    check(session.modes.some(({ id }) => id === session.modeId), "Unknown SDK permission mode.");
    modeConfirmed = true;
    if (closing) {
      await session.close();
      throw new Error("Connection closed.");
    }
    const { models, modelId, modes, modeId } = session;
    return {
      sessionId: session.id,
      models: {
        currentModelId: modelId,
        availableModels: models.map(({ id, name, description }) => ({ modelId: id, name, description })),
      },
      modes: { currentModeId: modeId, availableModes: modes },
    };
  }

  async function handle(method, params) {
    switch (method) {
      case "initialize": {
        check(!driver, "Already initialized.");
        driver = await loadDriver(sdk);
        return {
          protocolVersion: 1,
          agentInfo: { name: sdk.name, version: sdk.version },
          agentCapabilities: {
            sessionCapabilities: { close: {}, ...(driver.canResume ? { resume: {} } : {}) },
            promptCapabilities: { image: sdk.image, embeddedContext: sdk.context },
            mcpCapabilities: { http: sdk.http },
          },
        };
      }
      case "session/new":
        return open(params, null);
      case "session/resume":
        return open(params, params.sessionId);
    }

    check(session && params.sessionId === session.id && !closing, "Unknown session.");
    switch (method) {
      case "session/set_model":
        check(session.models.some(({ id }) => id === params.modelId), "Unknown model.");
        await session.setModel(params.modelId);
        return {};
      case "session/set_mode":
        check(session.modes.some(({ id }) => id === params.modeId), "Unsupported permission level.");
        // A driver may need to reopen a session to change modes. A failure
        // must not leave the next prompt running at an unconfirmed level.
        modeConfirmed = false;
        await session.setMode(params.modeId);
        check(session.modeId === params.modeId, "SDK did not apply the requested permission level.");
        modeConfirmed = true;
        return {};
      case "session/prompt":
        check(modeConfirmed, "Select a permission level again before sending a prompt.");
        check(Array.isArray(params.prompt) && params.prompt.length, "Empty prompt.");
        active = new AbortController();
        try {
          const stopReason = await session.prompt(params.prompt, active.signal);
          return { stopReason: active.signal.aborted ? "cancelled" : stopReason };
        } catch (error) {
          if (active.signal.aborted) return { stopReason: "cancelled" };
          throw error;
        } finally {
          active = undefined;
          releaseApprovals();
        }
      case "session/close":
        await close();
        return {};
      default:
        throw Object.assign(new Error("Unknown method."), { code: -32601 });
    }
  }

  // Serialize setup and settings. Permission replies and Stop must still be
  // delivered while prompt() awaits the vendor.
  let busy = false;
  async function dispatch({ id, method, params = {}, result, error }) {
    if (!method) {
      const answer = pending.get(id);
      pending.delete(id);
      const choice = result?.outcome;
      answer?.(!error && choice?.outcome === "selected" ? choice.optionId : null);
      return;
    }
    if (method === "session/cancel") {
      if (session && params.sessionId === session.id) cancel();
      return;
    }
    if (id == null) return;
    const interrupt = method === "session/close";
    if (busy && !interrupt) {
      const data = method === "session/resume" ? KEEP_CONVERSATION : undefined;
      send({ id, error: { code: -32600, message: "SDK session busy.", data } });
      return;
    }
    if (!interrupt) busy = true;
    try {
      send({ id, result: await handle(method, params) });
    } catch (cause) {
      const code = [-32601, -32602, -32000].includes(cause?.code) ? cause.code : -32603;
      // A busy session or a failed startup says nothing about whether the
      // conversation still exists. Reserve -32000 for actual sign-in requests.
      const keep = method === "session/resume" && cause?.resumeGone !== true && code !== -32000;
      const message = String(cause?.message ?? "SDK request failed.").slice(0, 1500);
      send({ id, error: { code, message, data: keep ? KEEP_CONVERSATION : undefined } });
    } finally {
      if (!interrupt) busy = false;
    }
  }

  input.on("line", (line) => {
    let frame;
    try {
      frame = JSON.parse(line);
    } catch {
      send({ id: null, error: { code: -32700, message: "Invalid JSON." } });
      return;
    }
    if (frame && typeof frame === "object") void dispatch(frame);
  });
  input.on("close", () => {
    const timer = setTimeout(() => process.exit(1), 4000);
    timer.unref();
    void close().then(() => process.exit(0), () => process.exit(1));
  });
}
