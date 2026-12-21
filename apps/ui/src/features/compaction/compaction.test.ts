import { describe, expect, it, vi } from "vitest";

const request = vi.hoisted(() => vi.fn());
const pushToast = vi.hoisted(() => vi.fn());
vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
  pushToast,
  threadTarget: (id: string) => ({ key: null, threadId: id, client: { request } }),
}));

import { ensureNamespaces } from "@/lib/i18n";
import { compactThread, parseCompactCommand } from "./compaction";

await ensureNamespaces(["composer", "settings"]);

describe("parseCompactCommand", () => {
  it("reads a bare /compact and one with a focus, and nothing else", () => {
    expect(parseCompactCommand("/compact")).toBe("");
    expect(parseCompactCommand("  /compact   keep the plan ")).toBe("keep the plan");
    expect(parseCompactCommand("/compacted")).toBeNull();
    expect(parseCompactCommand("please /compact")).toBeNull();
    expect(parseCompactCommand("compact")).toBeNull();
  });
});

describe("compactThread", () => {
  it("asks the thread's computer, with the focus when there is one", async () => {
    request.mockResolvedValueOnce({ type: "compact_started", thread_id: "th_1", owner: "harness" });
    expect(await compactThread("th_1", " keep the plan ")).toBe("harness");
    expect(request).toHaveBeenCalledWith({
      type: "compact_thread",
      thread_id: "th_1",
      focus: "keep the plan",
    });
    request.mockResolvedValueOnce({ type: "compact_started", thread_id: "th_1", owner: "rein" });
    expect(await compactThread("th_1", null)).toBe("rein");
    expect(request).toHaveBeenLastCalledWith({ type: "compact_thread", thread_id: "th_1" });
  });

  it("says so when the computer refuses, and reports nothing started", async () => {
    request.mockRejectedValueOnce(new Error("the agent is working"));
    expect(await compactThread("th_1", null)).toBeNull();
    expect(pushToast).toHaveBeenLastCalledWith(
      expect.objectContaining({
        variant: "error",
        title: "The conversation could not be compacted",
      }),
    );
  });
});
