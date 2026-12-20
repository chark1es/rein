import { describe, expect, it } from "vitest";
import type { ClientRequest, ResponseBody } from "@/gen";
import { ACTION_TIMEOUT_MS, COMMIT_TIMEOUT_MS, GitActionsApi } from "./store";

describe("GitActionsApi timeouts", () => {
  it("waits out a commit's hooks past the daemon's 30-minute leak guard", async () => {
    const timeouts: Record<string, number | undefined> = {};
    const api = new GitActionsApi(async (request: ClientRequest, options) => {
      timeouts[request.type] = options?.timeoutMs;
      if (request.type === "git_commit") {
        return {
          type: "git_committed",
          result: { commit: "abc", short_commit: "abc", subject: "s", status: {} },
        } as unknown as ResponseBody;
      }
      return {
        type: "git_pushed",
        result: {},
      } as unknown as ResponseBody;
    });
    await api.commit("th_1", "message", false);
    await api.push("th_1", false);
    expect(timeouts.git_commit).toBe(COMMIT_TIMEOUT_MS);
    expect(COMMIT_TIMEOUT_MS).toBeGreaterThan(30 * 60_000);
    expect(timeouts.git_push).toBe(ACTION_TIMEOUT_MS);
  });
});
