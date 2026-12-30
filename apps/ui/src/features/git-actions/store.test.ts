// @vitest-environment jsdom

import { renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ClientRequest, ResponseBody } from "@/gen";
import { tellThreadsForgotten } from "@/lib/store/cache/forgotten";
import {
  ACTION_TIMEOUT_MS,
  askGitQuestion,
  COMMIT_BUDGET_MS,
  COMMIT_TIMEOUT_MS,
  clearCommitDraft,
  editCommitDraft,
  GitActionsApi,
  gitThreadKey,
  sentCommitDraft,
  startCommitMessage,
  useGitQuestions,
} from "./store";

describe("GitActionsApi timeouts", () => {
  it("waits out the daemon's whole 30-minute commit budget, plus the result reads", async () => {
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
    // The daemon's one budget covers staging, hooks and retries together
    // (ADR-208); the margin is only for the reads after the commit lands.
    expect(COMMIT_BUDGET_MS).toBe(30 * 60_000);
    expect(COMMIT_TIMEOUT_MS - COMMIT_BUDGET_MS).toBeGreaterThanOrEqual(60_000);
    expect(timeouts.git_push).toBe(ACTION_TIMEOUT_MS);
  });
});

describe("what is kept for a thread's next commit", () => {
  it("goes with its computer, and nothing that comes later brings it back", () => {
    const thread = gitThreadKey({ host: "host_studio", thread_id: "th_gone" });
    editCommitDraft(thread, { message: "Half a sentence" });
    const write = startCommitMessage(thread);
    askGitQuestion(thread, { kind: "look" });
    expect(sentCommitDraft(thread).draft?.message).toBe("Half a sentence");
    tellThreadsForgotten(() => true);
    expect(sentCommitDraft(thread)).toEqual({ draft: undefined, writing: undefined });

    write("Written too late");
    editCommitDraft(thread, { message: "Typed too late" });
    startCommitMessage(thread)("Asked for too late");
    askGitQuestion(thread, { kind: "look" });
    expect(sentCommitDraft(thread)).toEqual({ draft: undefined, writing: undefined });
    const asked = vi.fn();
    const view = renderHook(() => useGitQuestions(thread, asked));
    view.unmount();
    expect(asked).not.toHaveBeenCalled();
  });
});

describe("what a commit takes of its draft", () => {
  const now = () => sentCommitDraft("th_1").draft;
  afterEach(() => clearCommitDraft("th_1"));

  it("is only what was not changed since the press", () => {
    const on = { workspace: "/work", branch: "main" };
    editCommitDraft("th_1", { message: "First", excluded: ["a.ts"], excludedOn: on });
    const sent = sentCommitDraft("th_1");
    editCommitDraft("th_1", { message: "Second" });
    clearCommitDraft("th_1", sent);
    // The message is the next commit's; the file left out was this one's.
    expect(now()).toMatchObject({ message: "Second", excluded: [], excludedOn: null });

    clearCommitDraft("th_1", sentCommitDraft("th_1"));
    expect(now()).toBeUndefined();
  });

  it("leaves a message alone that was asked for after the press", () => {
    const before = startCommitMessage("th_1");
    const sent = sentCommitDraft("th_1");
    clearCommitDraft("th_1", sent);
    before("Too late");
    expect(now()).toBeUndefined();

    const press = sentCommitDraft("th_1");
    const after = startCommitMessage("th_1");
    clearCommitDraft("th_1", press);
    after("For the next one");
    expect(now()?.message).toBe("For the next one");
  });
});
