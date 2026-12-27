// Transport-only tests. No SDK, sign-in or network needed.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import test from "node:test";

async function fixture(t, version = "1.0.0") {
  const root = await mkdtemp(join(tmpdir(), "rein-sdk-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const folder = join(root, "node_modules", "example");
  await mkdir(folder, { recursive: true });
  await writeFile(join(folder, "package.json"), JSON.stringify({ name: "example", version }));
  const host = await readFile(new URL("./bridge.mjs", import.meta.url), "utf8");
  await writeFile(join(root, "rein-sdk.mjs"), host + `
    run({ name: "Fake", pkg: "example", version: "1.0.0" });
  `);
  await writeFile(join(root, "driver.mjs"), `
    export const canResume = true;
    export async function createDriver({ resumeId, emit, ask }) {
      if (resumeId === "offline") throw new Error("Service unavailable.");
      if (resumeId === "signed-out") throw Object.assign(new Error("Sign in."), { code: -32000 });
      if (resumeId === "missing") throw Object.assign(new Error("Missing."), { resumeGone: true });
      return {
        id: resumeId ?? "new", modelId: "local", models: [{ id: "local", name: "Local" }],
        modeId: "ask", modes: [{ id: "ask", name: "Ask" }],
        async prompt(blocks, signal) {
          const choice = await ask({ toolCallId: "one" }, [{ optionId: "ok", kind: "allow_once" }]);
          if (!signal.aborted && choice === "ok") {
            emit({ sessionUpdate: "agent_message_chunk", content: blocks[0] });
            return "end_turn";
          }
          return "refusal";
        },
        async close() {},
      };
    }
  `);
  const child = spawn(process.execPath, [join(root, "rein-sdk.mjs")], { cwd: tmpdir() });
  t.after(() => child.kill());
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const send = (frame) => child.stdin.write(JSON.stringify({ jsonrpc: "2.0", ...frame }) + "\n");
  const read = async () => JSON.parse((await lines.next()).value);
  send({ id: 1, method: "initialize" });
  return { send, read };
}

test("refuses a different SDK before starting the driver", { timeout: 5000 }, async (t) => {
  const { read } = await fixture(t, "2.0.0");
  assert.match((await read()).error.message, /example@1\.0\.0/);
});

test("permission replies and stop reach a pending turn", { timeout: 5000 }, async (t) => {
  const { read, send } = await fixture(t);
  assert.deepEqual((await read()).result.agentCapabilities.sessionCapabilities.resume, {});
  const sessionId = "existing";
  send({ id: 2, method: "session/resume", params: { sessionId, cwd: tmpdir() } });
  const opened = (await read()).result;
  assert.equal(opened.sessionId, sessionId);
  assert.equal(opened.models.availableModels[0].modelId, "local");
  send({ id: 3, method: "session/set_mode", params: { sessionId, modeId: "full" } });
  assert.equal((await read()).error.code, -32602);
  const params = { sessionId, prompt: [{ type: "text", text: "hi" }] };
  send({ id: 4, method: "session/prompt", params });
  const first = await read();
  assert.equal(first.method, "session/request_permission");
  assert.equal(first.params.toolCall._meta.reinSdkApproval, true);
  send({ method: "session/cancel", params: { sessionId } });
  assert.equal((await read()).result.stopReason, "cancelled");
  send({ id: 5, method: "session/prompt", params });
  const second = await read();
  const result = { outcome: { outcome: "selected", optionId: "ok" } };
  send({ id: first.id, result });
  send({ id: second.id, result });
  assert.deepEqual((await read()).params.update.content, params.prompt[0]);
  assert.equal((await read()).result.stopReason, "end_turn");
});

test("a temporary failure preserves a saved conversation", { timeout: 5000 }, async (t) => {
  const { read, send } = await fixture(t);
  await read();
  for (const [sessionId, expected] of [["offline", -32603], ["signed-out", -32000], ["missing", -32603]]) {
    send({ id: sessionId, method: "session/resume", params: { sessionId, cwd: tmpdir() } });
    const { error } = await read();
    assert.equal(error.code, expected);
    assert.equal(error.data?.reinKeepConversation === true, sessionId === "offline");
  }
});
