import { beforeEach, describe, expect, it, vi } from "vitest";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));
const { loadProjects } = vi.hoisted(() => ({ loadProjects: vi.fn(async () => {}) }));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  getClient: () => ({ request }),
  // The computer in front, whose client is the one above (ADR-115).
  threadTarget: (threadId: string) => ({ key: null, threadId, client: { request } }),
}));

vi.mock("@/features/projects/store", () => ({ loadProjects }));

import type { ThreadSummary } from "@/gen";
import { canTurnIntoProject, startSideChat, turnChatIntoProject } from "./extras";

function moved(): ThreadSummary {
  return { thread_id: "chat_1", chat: false } as ThreadSummary;
}

beforeEach(() => {
  request.mockReset();
  loadProjects.mockClear();
});

describe("Turn into project", () => {
  it("applies to a chat of its own, never to its side chat or subagent", () => {
    const chat = { chat: true, parent_thread_id: null };
    expect(canTurnIntoProject(chat)).toBe(true);
    expect(canTurnIntoProject({ ...chat, chat: false })).toBe(false);
    expect(canTurnIntoProject({ ...chat, side_chat_of: "parent" })).toBe(false);
    expect(canTurnIntoProject({ ...chat, parent_thread_id: "parent" })).toBe(false);
  });

  it("lists the new project at once", async () => {
    request.mockResolvedValueOnce({ type: "thread_moved", summary: moved() });
    expect(await turnChatIntoProject("chat_1")).toBe(true);
    expect(loadProjects).toHaveBeenCalledTimes(1);
  });

  it("reads no projects when the daemon refuses", async () => {
    request.mockRejectedValueOnce(new Error("refused"));
    expect(await turnChatIntoProject("chat_1")).toBe(false);
    expect(loadProjects).not.toHaveBeenCalled();
  });
});

describe("startSideChat", () => {
  it("names the turn when this device knows it", async () => {
    request.mockResolvedValueOnce({
      type: "thread_forked",
      thread_id: "side_1",
      summary: { thread_id: "side_1", side_chat_of: "parent" },
    });
    expect(await startSideChat("parent", "t1", " why? ")).toBe("side_1");
    expect(request).toHaveBeenCalledWith({
      type: "start_side_chat",
      thread_id: "parent",
      turn_id: "t1",
      question: "why?",
    });
  });

  it("leaves the turn to the daemon when the transcript is not loaded", async () => {
    request.mockResolvedValueOnce({
      type: "thread_forked",
      thread_id: "side_2",
      summary: { thread_id: "side_2", side_chat_of: "parent" },
    });
    expect(await startSideChat("parent", null, "why?")).toBe("side_2");
    const sent = request.mock.calls[0]?.[0] as Record<string, unknown>;
    expect(sent).not.toHaveProperty("turn_id");
  });
});
