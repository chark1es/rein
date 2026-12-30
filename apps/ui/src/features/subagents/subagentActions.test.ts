import { beforeEach, describe, expect, it, vi } from "vitest";
import type { SpawnSubagentRequest } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

await ensureNamespaces(["thread"]);

const mock = vi.hoisted(() => ({
  client: { subagentLaunch: true, request: vi.fn() },
}));

vi.mock("@/lib/store/appStore", async (original) => ({
  ...(await original<typeof import("@/lib/store/appStore")>()),
  getClient: () => mock.client,
  pushToast: vi.fn(),
}));

const { spawnSubagent } = await import("./subagentActions");
type SpawnInput = Parameters<typeof spawnSubagent>[0];

function input(overrides: Partial<SpawnInput> = {}): SpawnInput {
  return {
    parentThread: "th_parent",
    task: "Audit the retry loop",
    harness: "claude_code",
    host: "host_a",
    model: null,
    isolation: "worktree",
    maxTurns: null,
    maxWallTimeSecs: null,
    maxTokens: null,
    contextSummary: null,
    ...overrides,
  };
}

/** The spawn request the client was given, by call. */
function sent(call: number): SpawnSubagentRequest {
  return mock.client.request.mock.calls[call]?.[0].request.request;
}

const started = {
  type: "subagent",
  subagent: { subagent_id: "sa_1", parent_thread_id: "th_parent", harness: "claude_code" },
};

beforeEach(() => {
  mock.client.subagentLaunch = true;
  mock.client.request.mockReset();
  mock.client.request.mockResolvedValue(started);
});

describe("spawnSubagent", () => {
  it("sends the launch choices with a request id", async () => {
    const launch = {
      title: "Retry audit",
      role: "security reviewer",
      mode: "approval_required" as const,
      agent_id: "deepseek",
    };
    expect(await spawnSubagent(input({ harness: "acp", launch }))).toBe(true);
    expect(sent(0).harness).toBe("acp");
    expect(sent(0).launch).toEqual({ ...launch, request_id: expect.stringMatching(/^\S{1,128}$/) });
  });

  it("repeats the id only while the same request is unanswered", async () => {
    mock.client.request.mockRejectedValueOnce(new Error("connection lost"));
    mock.client.request.mockRejectedValueOnce(new Error("connection lost"));
    const request = input({ task: "Port it", launch: { plan: true } });
    expect(await spawnSubagent(request)).toBe(false);
    // Changed: another request.
    expect(await spawnSubagent({ ...request, launch: { title: "Port" } })).toBe(false);
    // As it was: the first one again.
    expect(await spawnSubagent(request)).toBe(true);
    // Answered, so asking for the same work again is a new child.
    expect(await spawnSubagent(request)).toBe(true);
    const ids = [0, 1, 2, 3].map((call) => sent(call).launch?.request_id);
    expect(ids[1]).not.toBe(ids[0]);
    expect(ids[2]).toBe(ids[0]);
    expect(new Set(ids).size).toBe(3);
  });

  it("sends an older daemon the request it knows", async () => {
    mock.client.subagentLaunch = false;
    await spawnSubagent(input({ launch: {} }));
    expect(sent(0)).not.toHaveProperty("launch");
    // A choice still reaches the client, which refuses it for that daemon.
    await spawnSubagent(input({ launch: { plan: true } }));
    expect(sent(1).launch).toEqual({ plan: true });
  });
});
