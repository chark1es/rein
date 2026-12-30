import { beforeEach, describe, expect, it, vi } from "vitest";

const { request, offers } = vi.hoisted(() => ({
  request: vi.fn(),
  offers: { sideChatStartIds: false },
}));
const { loadProjects } = vi.hoisted(() => ({ loadProjects: vi.fn(async () => {}) }));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  getClient: () => ({ request }),
  // The computer in front, whose client is the one above (ADR-115).
  threadTarget: (threadId: string) => ({ key: null, threadId, client: { request, ...offers } }),
}));

vi.mock("@/features/projects/store", () => ({ loadProjects }));

import type { ThreadSummary } from "@/gen";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import { canTurnIntoProject, startSideChat, turnChatIntoProject } from "./extras";

function moved(): ThreadSummary {
  return { thread_id: "chat_1", chat: false } as ThreadSummary;
}

beforeEach(() => {
  request.mockReset();
  offers.sideChatStartIds = false;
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

  it("keeps the indentation of a pasted block's first line", async () => {
    request.mockResolvedValueOnce({ type: "ack" });
    await startSideChat("parent", "t1", "\n    if (a) {\n      b();\n    }\n");
    expect(request.mock.calls[0]?.[0].question).toBe("    if (a) {\n      b();\n    }");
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
    // Nor an id, which this daemon did not say it reads.
    expect(sent).not.toHaveProperty("start_id");
  });

  describe("where the daemon joins repeats (ADR-325)", () => {
    const forked = (id: string) => ({
      type: "thread_forked",
      thread_id: id,
      summary: { thread_id: id, side_chat_of: "parent" },
    });
    const lost = () => new ReinRequestError(clientProto("internal", "requestTimeout"));
    const sent = () => request.mock.calls.map(([body]) => body as Record<string, unknown>);
    beforeEach(() => {
      offers.sideChatStartIds = true;
    });

    it("asks a question whose answer was lost again as the same one", async () => {
      request.mockRejectedValueOnce(lost()).mockResolvedValueOnce(forked("side_lost"));
      expect(await startSideChat("parent", null, "lost?")).toBeNull();
      // A turn has finished since: the question is still the one from before it.
      expect(await startSideChat("parent", "t2", "lost?")).toBe("side_lost");
      const [first, second] = sent();
      expect(first?.start_id).toBeTruthy();
      expect(second).toEqual(first);
    });

    it("gives every other question an id of its own", async () => {
      request
        .mockRejectedValueOnce(lost())
        .mockResolvedValueOnce(forked("side_other"))
        .mockResolvedValueOnce(forked("side_again"))
        .mockResolvedValueOnce(forked("side_third"));
      await startSideChat("parent", "t1", "one?");
      await startSideChat("parent", "t1", "two?");
      await startSideChat("elsewhere", "t1", "one?");
      // Answered, and asked once more on purpose.
      await startSideChat("parent", "t1", "two?");
      const ids = sent().map((body) => body.start_id);
      expect(new Set(ids).size).toBe(4);
    });

    it("takes a new id after a refusal", async () => {
      request
        .mockRejectedValueOnce(new ReinRequestError(protoError("conflict", "no"), null))
        .mockResolvedValueOnce(forked("side_after"));
      await startSideChat("parent", "t1", "refused?");
      await startSideChat("parent", "t1", "refused?");
      const [first, second] = sent();
      expect(second?.start_id).not.toBe(first?.start_id);
    });

    it("leaves a summary alone that came by itself before a late answer", async () => {
      const { getState, store } = await import("@/lib/store/appStore");
      const before = getState();
      const live = { thread_id: "side_late", side_chat_of: "parent", title: "Newer" };
      request.mockImplementationOnce(async () => {
        store.setState({ ...getState(), threads: { side_late: live as ThreadSummary } });
        return forked("side_late");
      });
      expect(await startSideChat("parent", "t1", "late?")).toBe("side_late");
      expect(getState().threads.side_late?.title).toBe("Newer");
      store.setState(before);
    });
  });
});
