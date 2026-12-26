// Exercise runtime recovery without an installed SDK, account or network.
import assert from "node:assert/strict";
import { copyFile, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

async function fixture(t) {
  const cwd = await mkdtemp(join(tmpdir(), "rein-copilot-"));
  t.after(() => rm(cwd, { recursive: true, force: true }));
  const pkg = join(cwd, "node_modules", "@microsoft", "copilot-sdk");
  await mkdir(pkg, { recursive: true });
  await writeFile(join(pkg, "package.json"), JSON.stringify({ type: "module", main: "index.js" }));
  const mock = join(pkg, "index.js");
  await writeFile(mock, `
    export const RuntimeConnection = { forSpawnedStdio() {} };
    export const state = { stopped: 0, models: [], modes: [] };
    export class CopilotClient {
      rpc = {
        user: { settings: { get: async () => ({ settings: {} }) } },
        mcp: { discover: async () => ({ servers: [] }) },
        agents: { discover: async () => ({ agents: [] }) },
        sessions: { checkInUse: async () => ({ inUse: [] }) },
      };
      async start() {}
      async stop() {}
      async forceStop() { state.stopped++; }
      async getAuthStatus() { return { isAuthenticated: true }; }
      async getSessionMetadata(id) { return { sessionId: id }; }
      async listModels() {
        const models = [{ id: "original" }, { id: "replacement" }];
        return state.deniedDefault ? models.reverse() : models;
      }
      async resumeSession(sessionId, { events }) {
        let mode = "manual";
        events.onEvent({ type: "session.managed_settings_resolved", data: {} });
        return {
          sessionId,
          permissionModeResult: { mode },
          async send() { state.sent(); return "id"; },
          async abort() { events.onEvent({ type: "session.idle", data: {} }); },
          rpc: {
            mode: { async set() {} },
            agent: { async deselect() {} },
            permissions: {
              async setMode(request) {
                state.modes.push(request.mode);
                if (state.restricted && request.mode === "allow-all") throw new Error("Denied");
                mode = request.mode;
                return { mode };
              },
              getMode: async () => ({ mode }),
              configure: async () => ({ success: true }),
            },
            model: {
              getCurrent: async () => state.deniedDefault ? {} : { modelId: "original" },
              async switchTo({ modelId }) {
                state.models.push(modelId);
                if (state.restricted && modelId === "replacement") throw new Error("Unavailable");
                return { status: "applied" };
              },
            },
            async cancelAllBackgroundAgents() { await state.background; },
            tasks: { list: async () => ({ tasks: [{ type: "agent", status: "running" }] }) },
          },
        };
      }
    }
  `);
  const file = join(cwd, "copilot.mjs");
  await copyFile(new URL("./copilot.mjs", import.meta.url), file);
  const { state } = await import(pathToFileURL(mock).href);
  const { createDriver } = await import(pathToFileURL(file).href);
  const driver = await createDriver({ cwd, resumeId: "saved", emit() {} });
  t.after(() => driver.close());
  return { driver, state };
}

const blocks = [{ type: "text", text: "Continue" }];

async function stopWithBackgroundWork(driver, state) {
  const controller = new AbortController();
  const sent = new Promise((done) => { state.sent = done; });
  let finish;
  state.background = new Promise((done) => { finish = done; });
  let settled = false;
  const result = driver.prompt(blocks, controller.signal).finally(() => { settled = true; });
  await sent;
  controller.abort();
  await new Promise((done) => setImmediate(done));
  assert.equal(settled, false, "idle alone must not complete Stop");
  finish();
  assert.equal(await result, "cancelled");
  assert.equal(state.stopped, 1, "a remaining agent forces process termination");
  state.restricted = true;
}

test("Ask can replace a revoked Full access setting after Stop", { timeout: 5000 }, async (t) => {
  const { driver, state } = await fixture(t);
  await driver.setMode("full");
  await stopWithBackgroundWork(driver, state);
  await assert.rejects(driver.prompt(blocks, new AbortController().signal), /Denied/);
  state.modes.length = 0;
  await driver.setMode("ask");
  assert.equal(driver.modeId, "ask");
  assert.deepEqual(state.modes, ["manual"]);
});

test("a new model can replace an unavailable one after Stop", { timeout: 5000 }, async (t) => {
  const { driver, state } = await fixture(t);
  await driver.setModel("replacement");
  await stopWithBackgroundWork(driver, state);
  await assert.rejects(driver.prompt(blocks, new AbortController().signal), /Unavailable/);
  state.models.length = 0;
  await driver.setModel("original");
  assert.equal(driver.modelId, "original");
  assert.deepEqual(state.models, []);
});

test("recovery skips a denied default when no model is active", { timeout: 5000 }, async (t) => {
  const { driver, state } = await fixture(t);
  await driver.setModel("replacement");
  await stopWithBackgroundWork(driver, state);
  state.deniedDefault = true;
  state.models.length = 0;
  await driver.setModel("original");
  assert.equal(driver.modelId, "original");
  assert.deepEqual(state.models, ["original"]);
});
