import { beforeEach, describe, expect, it, vi } from "vitest";

import type { HarnessVersionInfo } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
  onClientChange: () => () => undefined,
  useApp: () => undefined,
}));

import {
  applyHarnessEvent,
  getHarnessState,
  harnessUpdateCount,
  loadHarnessVersions,
  probeAcpAgent,
  resetHarnessStoreForTests,
  updateAcpAgent,
  updateAllHarnesses,
  updateHarness,
} from "./harnessStore";

function row(overrides: Partial<HarnessVersionInfo> = {}): HarnessVersionInfo {
  return {
    harness: "codex",
    installed: "0.168.0",
    latest: "0.169.0",
    update_available: true,
    method: { kind: "npm", package: "@openai/codex", command: "npm i -g @openai/codex@latest" },
    path: "/usr/lib/node_modules/@openai/codex/bin/codex",
    ...overrides,
  };
}

describe("harness versions store", () => {
  beforeEach(() => {
    resetHarnessStoreForTests();
    request.mockReset();
  });

  it("loads rows and counts the ones with an update", async () => {
    request.mockResolvedValueOnce({
      type: "harness_versions",
      harnesses: [
        row(),
        row({ harness: "claude_code", update_available: false, latest: "2.1.323" }),
        row({ harness: "antigravity", latest: null, update_available: false }),
      ],
    });
    await loadHarnessVersions();
    expect(getHarnessState().loaded).toBe(true);
    expect(getHarnessState().rows).toHaveLength(3);
    expect(harnessUpdateCount(getHarnessState())).toBe(1);
  });

  it("reports a failed read as an error, not a thrown rejection", async () => {
    request.mockRejectedValueOnce(new Error("socket closed"));
    await loadHarnessVersions();
    expect(getHarnessState().loaded).toBe(true);
    expect(getHarnessState().error).not.toBeNull();
    expect(getHarnessState().rows).toEqual([]);
  });

  it("streams output, then records the result and re-reads the versions", async () => {
    request.mockResolvedValueOnce({ type: "ack" });
    await updateHarness("codex");
    expect(getHarnessState().updating.codex).toBe(true);

    applyHarnessEvent({ type: "output", harness: "codex", stream: "stdout", line: "added 1" });
    applyHarnessEvent({ type: "output", harness: "codex", stream: "stderr", line: "warn" });
    expect(getHarnessState().output.codex).toEqual(["added 1", "warn"]);

    request.mockResolvedValueOnce({
      type: "harness_versions",
      harnesses: [row({ installed: "0.169.0", update_available: false })],
    });
    applyHarnessEvent({
      type: "finished",
      harness: "codex",
      ok: true,
      message: "Updated Codex from 0.168.0 to 0.169.0.",
      from_version: "0.168.0",
      to_version: "0.169.0",
    });
    expect(getHarnessState().updating.codex).toBe(false);
    expect(getHarnessState().results.codex).toEqual({
      ok: true,
      message: "Updated Codex from 0.168.0 to 0.169.0.",
    });
    await vi.waitFor(() => expect(getHarnessState().rows[0]?.installed).toBe("0.169.0"));
  });

  it("updates every harness in turn, starting the next only when one finishes", async () => {
    request.mockResolvedValue({ type: "ack" });
    const all = updateAllHarnesses(["codex", "opencode"]);
    expect(getHarnessState().updatingAll).toBe(true);
    await vi.waitFor(() => expect(getHarnessState().updating.codex).toBe(true));
    // OpenCode waits while Codex's install still runs.
    expect(getHarnessState().updating.opencode).toBeUndefined();
    expect(request).toHaveBeenCalledTimes(1);

    // A second Update all while this one runs starts nothing.
    await updateAllHarnesses(["codex"]);
    expect(request).toHaveBeenCalledTimes(1);

    const finished = (harness: "codex" | "opencode") =>
      applyHarnessEvent({
        type: "finished",
        harness,
        ok: true,
        message: "Updated.",
        from_version: null,
        to_version: null,
      });
    finished("codex");
    await vi.waitFor(() => expect(getHarnessState().updating.opencode).toBe(true));
    expect(request).toHaveBeenCalledWith({ type: "update_harness", harness: "opencode" });

    finished("opencode");
    await all;
    expect(getHarnessState().updatingAll).toBe(false);
  });

  it("moves on from a harness whose update was refused", async () => {
    request
      .mockRejectedValueOnce(
        new ReinRequestError({ code: "conflict", message: "Busy.", hint: null }),
      )
      .mockResolvedValue({ type: "ack" });
    const all = updateAllHarnesses(["codex", "opencode"]);
    await vi.waitFor(() => expect(getHarnessState().updating.opencode).toBe(true));
    expect(getHarnessState().results.codex?.ok).toBe(false);
    applyHarnessEvent({
      type: "finished",
      harness: "opencode",
      ok: true,
      message: "Updated.",
      from_version: null,
      to_version: null,
    });
    await all;
    expect(getHarnessState().updatingAll).toBe(false);
  });

  it("surfaces a refused update with its hint", async () => {
    request.mockRejectedValueOnce(
      new ReinRequestError({
        code: "conflict",
        message: "Codex is working on a turn.",
        hint: "Finish or stop the turn, then try again.",
      }),
    );
    await updateHarness("codex");
    expect(getHarnessState().updating.codex).toBe(false);
    expect(getHarnessState().results.codex?.ok).toBe(false);
    expect(getHarnessState().results.codex?.message).toContain("working on a turn");
  });

  it("keeps only the most recent output lines", () => {
    for (let index = 0; index < 250; index += 1) {
      applyHarnessEvent({
        type: "output",
        harness: "codex",
        stream: "stdout",
        line: `line ${index}`,
      });
    }
    const lines = getHarnessState().output.codex ?? [];
    expect(lines).toHaveLength(200);
    expect(lines.at(-1)).toBe("line 249");
  });

  it("remembers a refused probe instead of retrying it", async () => {
    request.mockRejectedValueOnce(
      new ReinRequestError({
        code: "forbidden",
        message: "This device cannot start the agent.",
        hint: "Pair an admin device to check it.",
      }),
    );
    const message = await probeAcpAgent("demo");
    expect(message).toContain("start the agent");
    expect(getHarnessState().probing.demo).toBe(false);
    expect(getHarnessState().probeErrors.demo).toContain("admin");
  });

  it("waits past the client's default timeout for a slow probe", async () => {
    vi.useFakeTimers();
    try {
      let finish: (value: unknown) => void = () => undefined;
      // Model the client's real deadline: the default is 10 s unless the
      // request names its own, which a probe must do because the daemon bounds
      // its handshake at 30 s.
      request.mockImplementation(
        (_body: unknown, options: { timeoutMs?: number } = {}) =>
          new Promise((resolve, reject) => {
            const limit = options.timeoutMs ?? 10_000;
            setTimeout(() => reject(new Error(`timed out after ${limit} ms`)), limit);
            finish = resolve;
          }),
      );
      const pending = probeAcpAgent("demo");
      await vi.advanceTimersByTimeAsync(12_000);
      expect(
        getHarnessState().probeErrors.demo,
        "a probe that outlives 10 s is still running",
      ).toBeUndefined();

      finish({
        type: "acp_agent_probe",
        probe: { id: "demo", installed: true, models: [], modes: [] },
      });
      request.mockResolvedValueOnce({ type: "acp_agents", agents: [] });
      await expect(pending).resolves.toBeNull();
      expect(getHarnessState().probes.demo).toBeDefined();
      expect(getHarnessState().probing.demo).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("starts no second probe while one is already running", async () => {
    let finish: (value: unknown) => void = () => undefined;
    request.mockReturnValueOnce(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const first = probeAcpAgent("demo");
    await vi.waitFor(() => expect(getHarnessState().probing.demo).toBe(true));

    const second = await probeAcpAgent("demo");
    expect(second).toBeNull();
    expect(request).toHaveBeenCalledTimes(1);

    finish({ type: "acp_agent_probe", probe: { id: "demo", installed: true, models: [] } });
    request.mockResolvedValueOnce({ type: "acp_agents", agents: [] });
    await first;
    expect(getHarnessState().probing.demo).toBe(false);
  });

  it("drops a probe result that a configuration change invalidated", async () => {
    let finish: (value: unknown) => void = () => undefined;
    request.mockReturnValueOnce(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const pending = probeAcpAgent("demo");
    await vi.waitFor(() => expect(getHarnessState().probing.demo).toBe(true));

    // The agent is edited while its handshake is still in flight.
    request.mockResolvedValueOnce({ type: "acp_agent", agent: { id: "demo" } });
    request.mockResolvedValueOnce({ type: "acp_agents", agents: [] });
    await updateAcpAgent("demo", {
      id: "demo",
      name: "Demo",
      command: "demo-agent",
      args: [],
      env: {},
      working_dir: { kind: "thread_workspace" },
    });

    // The edit does not free the in-flight slot: the original handshake is
    // still running, so a second Check must not start another process.
    const before = request.mock.calls.length;
    await expect(probeAcpAgent("demo")).resolves.toBeNull();
    expect(request.mock.calls.length).toBe(before);
    expect(getHarnessState().probing.demo).toBe(true);

    // The old command's models arrive afterwards and must not reach the picker.
    finish({
      type: "acp_agent_probe",
      probe: {
        id: "demo",
        installed: true,
        models: [{ id: "old-model", name: "Old" }],
        modes: [],
      },
    });
    request.mockResolvedValue({ type: "acp_agents", agents: [] });
    await pending;

    expect(getHarnessState().probes.demo).toBeUndefined();
    expect(getHarnessState().probing.demo).toBe(false);
  });

  it("drops a cached probe when the agent is edited", async () => {
    request.mockResolvedValueOnce({
      type: "acp_agent_probe",
      probe: { id: "demo", installed: true, models: [], modes: [] },
    });
    request.mockResolvedValueOnce({ type: "acp_agents", agents: [] });
    await probeAcpAgent("demo");
    expect(getHarnessState().probes.demo).toBeDefined();

    request.mockResolvedValueOnce({ type: "acp_agent", agent: { id: "demo" } });
    request.mockResolvedValueOnce({ type: "acp_agents", agents: [] });
    await updateAcpAgent("demo", {
      id: "demo",
      name: "Demo",
      command: "demo-agent",
      args: [],
      env: {},
      working_dir: { kind: "thread_workspace" },
    });
    expect(getHarnessState().probes.demo).toBeUndefined();
  });
});
