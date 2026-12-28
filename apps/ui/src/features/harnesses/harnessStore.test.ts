import { beforeEach, describe, expect, it, vi } from "vitest";

import type { HarnessVersionInfo } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
import { emitHarnessSetupFrame } from "@/lib/client/frames";

const { request, front, noClient } = vi.hoisted(() => {
  const request = vi.fn();
  return {
    request,
    /** The client in front, and who hears when another comes. */
    front: {
      current: { request } as { request: typeof request },
      /** Which computer is in front: each has its own store (ADR-159). */
      key: "local",
      changes: new Set<() => void>(),
      /** Who hears a computer's completed handshake. */
      ready: new Set<() => void>(),
    },
    /** `getClient` throws, as before any client exists. */
    noClient: { on: false },
  };
});

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => {
    if (noClient.on) throw new Error("no client");
    return front.current;
  },
  onClientChange: (listener: () => void) => {
    front.changes.add(listener);
    return () => front.changes.delete(listener);
  },
  onMachineReady: (listener: () => void) => {
    front.ready.add(listener);
    return () => front.ready.delete(listener);
  },
  getState: () => ({ focus: front.key }),
  // A computer behind the front has no connection in these tests.
  clientFor: () => null,
  useApp: () => undefined,
}));

import type { AcpAgent } from "@/gen";
import {
  applyHarnessEvent,
  ensureHarnessEvents,
  getHarnessState,
  harnessUpdateCount,
  loadAcpAgents,
  loadHarnessVersions,
  probeAcpAgent,
  removeAcpAgent,
  resetHarnessStoreForTests,
  setFinishFollowed,
  updateAcpAgent,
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
    front.key = "local";
    resetHarnessStoreForTests();
    request.mockReset();
    front.current = { request };
    noClient.on = false;
  });

  it("reads the list again when an install elsewhere finished", async () => {
    request.mockResolvedValue({ type: "harness_versions", harnesses: [row({ installed: null })] });
    ensureHarnessEvents();
    await loadHarnessVersions();
    request.mockResolvedValue({ type: "harness_versions", harnesses: [row()] });
    emitHarnessSetupFrame(
      front.current as never,
      {
        type: "finished",
        harness: "codex",
        step: "install",
        outcome: "done",
        message: "ok",
      } as never,
    );
    await vi.waitFor(() => expect(getHarnessState().rows[0]?.installed).toBe("0.168.0"));
  });

  it("reads the list again after a handshake only when the last read failed", async () => {
    request.mockRejectedValueOnce(new Error("not connected in time"));
    ensureHarnessEvents();
    expect(await loadHarnessVersions()).toBe(false);
    request.mockResolvedValue({ type: "harness_versions", harnesses: [row()] });
    for (const listener of [...front.ready]) listener();
    await vi.waitFor(() => expect(getHarnessState().rows).toHaveLength(1));
    const reads = request.mock.calls.length;
    for (const listener of [...front.ready]) listener();
    expect(request.mock.calls.length).toBe(reads);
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

  it("reports no client as a failed read, not an unhandled rejection", async () => {
    noClient.on = true;
    await expect(loadHarnessVersions()).resolves.toBe(false);
    expect(getHarnessState()).toMatchObject({ loaded: true, loading: false, source: null });
    expect(getHarnessState().error?.message).toBe("no client");
    await expect(loadAcpAgents()).resolves.toBeUndefined();
    expect(getHarnessState()).toMatchObject({ agentsLoaded: true, agentsLoading: false });
    expect(getHarnessState().agentsError?.message).toBe("no client");
  });

  it("re-reads the versions when an update on the computer in front finishes", async () => {
    request.mockResolvedValueOnce({ type: "harness_versions", harnesses: [row()] });
    await loadHarnessVersions();
    // Output belongs to the run in Settings → Harnesses (ADR-138), not here.
    applyHarnessEvent({ type: "output", harness: "codex", stream: "stdout", line: "added 1" });
    expect(request).toHaveBeenCalledTimes(1);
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
    await vi.waitFor(() => expect(getHarnessState().rows[0]?.installed).toBe("0.169.0"));
    expect(harnessUpdateCount(getHarnessState())).toBe(0);
  });

  it("leaves a finished update's read to the machine's controller when one follows it", async () => {
    request.mockResolvedValueOnce({ type: "harness_versions", harnesses: [row()] });
    await loadHarnessVersions();
    setFinishFollowed(() => true);
    try {
      applyHarnessEvent({
        type: "finished",
        harness: "codex",
        ok: true,
        message: "Updated.",
        from_version: "0.168.0",
        to_version: "0.169.0",
      });
      // Read once, by the controller, not a second time here.
      expect(request).toHaveBeenCalledTimes(1);
    } finally {
      setFinishFollowed(() => false);
    }
  });

  it("records an unexpected probe response so the picker won’t retry it on every render", async () => {
    request.mockResolvedValueOnce({ type: "acp_agents", agents: [] });
    const message = await probeAcpAgent("demo");
    expect(message).toBeTruthy();
    expect(getHarnessState().probeErrors.demo).toBe(message);
    expect(getHarnessState().probing.demo).toBe(false);
    expect(getHarnessState().probes.demo).toBeUndefined();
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

  it("reads the ACP agents of the computer that comes to the front, and drops the last one's late replies", async () => {
    const agent = (id: string, name: string): AcpAgent => ({
      id,
      name,
      command: "agent",
      env: {},
      working_dir: { kind: "thread_workspace" },
      installed: true,
      models: [],
      modes: [],
      efforts: [],
    });
    const atlas = vi.fn();
    const orion = vi.fn();
    front.current = { request: atlas };
    ensureHarnessEvents();
    atlas.mockResolvedValueOnce({ type: "acp_agents", agents: [agent("shared", "Atlas agent")] });
    await loadAcpAgents();
    expect(getHarnessState().agents.map((entry) => entry.name)).toEqual(["Atlas agent"]);

    // A probe on Atlas is still running when Orion comes to the front.
    let finishProbe: (value: unknown) => void = () => undefined;
    atlas.mockReturnValueOnce(
      new Promise((resolve) => {
        finishProbe = resolve;
      }),
    );
    const probe = probeAcpAgent("shared");
    let finishList: (value: unknown) => void = () => undefined;
    orion.mockReturnValueOnce(
      new Promise((resolve) => {
        finishList = resolve;
      }),
    );
    front.current = { request: orion };
    front.key = "machine:orion";
    for (const listener of [...front.changes]) listener();
    // Atlas's agents are gone at once, never shown under Orion's name.
    expect(getHarnessState().agents).toEqual([]);
    expect(getHarnessState().agentsLoaded).toBe(false);
    expect(getHarnessState().probing).toEqual({});

    // Atlas's late probe answer is dropped.
    finishProbe({
      type: "acp_agent_probe",
      probe: { id: "shared", installed: true, models: [{ id: "atlas", name: "Atlas" }], modes: [] },
    });
    await probe;
    expect(getHarnessState().probes).toEqual({});

    finishList({ type: "acp_agents", agents: [agent("shared", "Orion agent")] });
    await vi.waitFor(() => expect(getHarnessState().agentsLoaded).toBe(true));
    expect(getHarnessState().agents.map((entry) => entry.name)).toEqual(["Orion agent"]);

    // Remove goes to the computer whose list it is.
    orion.mockResolvedValueOnce({ type: "ack" });
    orion.mockResolvedValueOnce({ type: "acp_agents", agents: [] });
    await removeAcpAgent("shared");
    expect(orion).toHaveBeenCalledWith({ type: "remove_acp_agent", id: "shared" });
    expect(atlas).not.toHaveBeenCalledWith({ type: "remove_acp_agent", id: "shared" });
  });
});
