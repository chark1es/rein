import { beforeEach, describe, expect, it, vi } from "vitest";

import type { HarnessCommand } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const store = vi.hoisted(() => ({
  foreground: { request: vi.fn() },
  remote: { request: vi.fn() },
  remoteConnected: true,
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => store.foreground,
  threadTarget: (id: string) =>
    id.startsWith("m2:")
      ? { key: "m2", threadId: id.slice(3), client: store.remoteConnected ? store.remote : null }
      : { key: null, threadId: id, client: store.foreground },
}));

const { commandRows, loadHarnessCommandList, loadWorkspacePulls } = await import("./menuSources");
const { setKeptDataTarget } = await import("@/lib/store/refusals");

await ensureNamespaces(["composer", "shell"]);

function slash(name: string): HarnessCommand {
  return {
    name,
    kind: "command",
    invocation: `/${name}`,
    description: null,
    argument_hint: null,
  };
}

const thread = {
  host: "h1",
  harness: "claude_code" as const,
  agentId: null,
  workspace: "/code/api",
  threadId: "thr_1",
};

describe("the /goal row (ADR-144)", () => {
  it("is rein's, and only in an open thread whose computer takes goals", () => {
    const list = { commands: [slash("compact")], goals: { driver: "rein" as const, pause: true } };
    expect(commandRows(list, thread).rein.map((row) => row.invocation)).toEqual(["/goal"]);
    // A new thread has nothing to set a goal on yet.
    expect(commandRows(list, { ...thread, threadId: null }).rein).toEqual([]);
  });

  it("never lists an older computer's own /goal or a project command named goal", () => {
    const older = { commands: [slash("goal"), slash("compact")], goals: null };
    const rows = commandRows(older, thread);
    expect(rows.rein).toEqual([]);
    expect(rows.harness.map((row) => row.invocation)).toEqual(["/compact"]);
  });
});

describe("loadHarnessCommandList", () => {
  beforeEach(() => {
    store.foreground.request.mockReset();
    store.remote.request.mockReset();
    store.remoteConnected = true;
  });

  it("asks a thread's own computer, under the id that computer knows it by", async () => {
    store.remote.request.mockResolvedValue({
      type: "harness_commands",
      commands: [],
      goals: { driver: "rein", pause: true },
    });
    const list = await loadHarnessCommandList({ ...thread, threadId: "m2:thr_9" });
    expect(list.goals).toEqual({ driver: "rein", pause: true });
    expect(store.foreground.request).not.toHaveBeenCalled();
    expect(store.remote.request).toHaveBeenCalledWith(
      expect.objectContaining({ type: "list_harness_commands", thread_id: "thr_9" }),
    );
  });

  it("throws when the thread's computer cannot be reached, instead of answering no goals", async () => {
    store.remoteConnected = false;
    await expect(loadHarnessCommandList({ ...thread, threadId: "m2:thr_8" })).rejects.toThrow();
  });
});

describe("menus of two computers with one host name and the same folder", () => {
  it("asks each for its own pull requests and commands", async () => {
    store.foreground.request.mockReset();
    store.foreground.request.mockImplementation(async ({ type }: { type: string }) =>
      type === "list_harness_commands"
        ? { type: "harness_commands", commands: [], goals: null }
        : { type: "forge_repos", repos: [] },
    );
    const next = { ...thread, threadId: null };
    try {
      for (const pin of ["paired:first", "paired:second"]) {
        setKeptDataTarget(() => pin);
        await loadWorkspacePulls("/code/api");
        await loadWorkspacePulls("/code/api");
        await loadHarnessCommandList(next);
        await loadHarnessCommandList(next);
      }
    } finally {
      setKeptDataTarget((key) => key);
    }
    const asked = store.foreground.request.mock.calls.map(([{ type }]) => type);
    expect(asked).toEqual([
      "forge_detect_repo",
      "list_harness_commands",
      "forge_detect_repo",
      "list_harness_commands",
    ]);
  });
});
