import { beforeEach, describe, expect, it, vi } from "vitest";

import type { HarnessSetupEvent, HarnessSetupInfo } from "@/gen";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
}));

import { ReinRequestError } from "@/lib/client/errors";

import {
  applyHarnessSetupEvent,
  getWelcomeState,
  harnessNeed,
  harnessReady,
  loadHarnessSetup,
  resetWelcomeStoreForTests,
  setUpAllCount,
  setUpAllHarnesses,
  signInHarness,
} from "./welcomeStore";

/** A row as the daemon sends it; an override of `undefined` leaves the field out. */
type Overrides = { [K in keyof HarnessSetupInfo]?: HarnessSetupInfo[K] | undefined };

function row(overrides: Overrides = {}): HarnessSetupInfo {
  const merged: Record<string, unknown> = {
    harness: "claude_code",
    installed: true,
    version: "2.1.0",
    signed_in: true,
    install_command: "curl -fsSL https://claude.ai/install.sh | bash",
    sign_in: { kind: "in_app" },
    ...overrides,
  };
  for (const key of Object.keys(merged)) {
    if (merged[key] === undefined) delete merged[key];
  }
  return merged as HarnessSetupInfo;
}

beforeEach(() => {
  request.mockReset();
  resetWelcomeStoreForTests();
});

describe("what a harness needs", () => {
  it("reads install, sign-in and readiness from the daemon's row", () => {
    expect(harnessNeed(row({ installed: false }))).toBe("install");
    expect(harnessNeed(row({ installed: false, install_command: undefined }))).toBe(
      "install_manually",
    );
    expect(harnessNeed(row({ signed_in: false }))).toBe("sign_in");
    expect(
      harnessNeed(row({ signed_in: false, sign_in: { kind: "terminal", command: "x" } })),
    ).toBe("sign_in_terminal");
    expect(harnessNeed(row({ running: "install", installed: false }))).toBe("running");
    expect(harnessNeed(row())).toBe("ready");
  });

  it("counts a CLI that cannot say whether it is signed in as ready", () => {
    expect(harnessReady(row({ signed_in: undefined }))).toBe(true);
    expect(harnessReady(row({ signed_in: false }))).toBe(false);
  });

  it("counts only what Set up all can act on", () => {
    expect(
      setUpAllCount([
        row({ harness: "claude_code", installed: false }),
        row({ harness: "codex", signed_in: false }),
        row({ harness: "opencode", signed_in: false, sign_in: { kind: "terminal", command: "x" } }),
        row({ harness: "antigravity" }),
      ]),
    ).toBe(2);
  });
});

describe("streamed progress", () => {
  it("follows a step from start to its result and takes the daemon's row", () => {
    resetWelcomeStoreForTests({ rows: [row({ installed: false, signed_in: undefined })] });
    const events: HarnessSetupEvent[] = [
      {
        type: "started",
        harness: "claude_code",
        step: "install",
        command: "curl -fsSL https://claude.ai/install.sh | bash",
      },
      {
        type: "output",
        harness: "claude_code",
        step: "install",
        stream: "stdout",
        line: "Downloading",
      },
    ];
    for (const event of events) applyHarnessSetupEvent(event);
    expect(getWelcomeState().rows[0]?.running).toBe("install");
    expect(getWelcomeState().output.claude_code).toEqual(["Downloading"]);
    expect(getWelcomeState().commands.claude_code).toContain("claude.ai/install.sh");

    applyHarnessSetupEvent({
      type: "finished",
      harness: "claude_code",
      step: "install",
      outcome: "done",
      message: "Installed Claude Code 2.1.0.",
      info: row({ signed_in: false }),
    });
    const state = getWelcomeState();
    expect(state.rows[0]?.running).toBeUndefined();
    expect(state.rows[0]?.signed_in).toBe(false);
    expect(state.results.claude_code?.outcome).toBe("done");
  });

  it("takes the row a cancel reports, so a CLI installed before the cancel shows as installed", () => {
    resetWelcomeStoreForTests({ rows: [row({ installed: false, signed_in: undefined })] });
    applyHarnessSetupEvent({
      type: "started",
      harness: "claude_code",
      step: "install",
      command: "curl -fsSL https://claude.ai/install.sh | bash",
    });
    applyHarnessSetupEvent({
      type: "finished",
      harness: "claude_code",
      step: "install",
      outcome: "cancelled",
      message: "Stopped installing Claude Code.",
      info: row({ signed_in: false }),
    });
    expect(harnessNeed(getWelcomeState().rows[0] ?? row())).toBe("sign_in");
    expect(request).not.toHaveBeenCalled();
  });

  it("reads the list again when a finished step brings no row", async () => {
    resetWelcomeStoreForTests({ rows: [row({ installed: false, running: "install" })] });
    request.mockResolvedValueOnce({ type: "harness_setup", harnesses: [row()] });
    applyHarnessSetupEvent({
      type: "finished",
      harness: "claude_code",
      step: "install",
      outcome: "cancelled",
      message: "Stopped installing Claude Code.",
    });
    expect(request).toHaveBeenCalledWith({ type: "get_harness_setup" });
    await vi.waitFor(() => expect(getWelcomeState().rows[0]?.installed).toBe(true));
  });

  it("keeps a sign-in prompt on its row, and a cancel clears it", () => {
    resetWelcomeStoreForTests({ rows: [row({ signed_in: false })] });
    request.mockResolvedValue({ type: "harness_setup", harnesses: [row({ signed_in: false })] });
    applyHarnessSetupEvent({
      type: "prompt",
      harness: "claude_code",
      prompt: { url: "https://claude.ai/oauth", accepts_code: true },
    });
    expect(getWelcomeState().rows[0]?.prompt?.url).toBe("https://claude.ai/oauth");
    applyHarnessSetupEvent({
      type: "finished",
      harness: "claude_code",
      step: "sign_in",
      outcome: "cancelled",
      message: "Stopped signing in to Claude Code.",
    });
    expect(getWelcomeState().rows[0]?.prompt).toBeUndefined();
    expect(getWelcomeState().rows[0]?.running).toBeUndefined();
  });

  it("shows a refused request as the row's result", async () => {
    resetWelcomeStoreForTests({ rows: [row({ signed_in: false })] });
    request.mockRejectedValueOnce(
      new ReinRequestError({
        code: "conflict",
        message: "Claude Code is already signing in.",
        hint: "Wait for it to finish, or cancel it.",
      }),
    );
    await signInHarness("claude_code", true);
    expect(request).toHaveBeenCalledWith({
      type: "sign_in_harness",
      harness: "claude_code",
      same_machine: true,
    });
    const result = getWelcomeState().results.claude_code;
    expect(result?.outcome).toBe("failed");
    expect(result?.message).toContain("already signing in");
    expect(getWelcomeState().pending.claude_code).toBe(false);
  });

  it("loads the list from the daemon", async () => {
    request.mockResolvedValueOnce({ type: "harness_setup", harnesses: [row()] });
    await loadHarnessSetup();
    expect(request).toHaveBeenCalledWith({ type: "get_harness_setup" });
    expect(getWelcomeState().rows).toHaveLength(1);
    expect(getWelcomeState().loaded).toBe(true);
  });
});

describe("Set up all", () => {
  it("installs every missing harness at once, then signs in one at a time", async () => {
    resetWelcomeStoreForTests({
      rows: [
        row({ harness: "claude_code", installed: false, signed_in: undefined }),
        row({ harness: "codex", installed: false, signed_in: undefined }),
      ],
    });
    const sent: string[] = [];
    request.mockImplementation(async (body: { type: string; harness: string }) => {
      sent.push(`${body.type}:${body.harness}`);
      const step = body.type === "install_harness" ? "install" : "sign_in";
      // The daemon starts the step, and it ends a moment later.
      queueMicrotask(() => {
        applyHarnessSetupEvent({
          type: "started",
          harness: body.harness as "codex",
          step,
          command: "x",
        });
        setTimeout(() =>
          applyHarnessSetupEvent({
            type: "finished",
            harness: body.harness as "codex",
            step,
            outcome: "done",
            message: "ok",
            info: row({
              harness: body.harness as "codex",
              signed_in: step === "sign_in",
            }),
          }),
        );
      });
      return { type: "ack" };
    });
    await setUpAllHarnesses(true);
    expect(sent).toEqual([
      "install_harness:claude_code",
      "install_harness:codex",
      "sign_in_harness:claude_code",
      "sign_in_harness:codex",
    ]);
    expect(getWelcomeState().settingUpAll).toBe(false);
    expect(getWelcomeState().rows.every(harnessReady)).toBe(true);
  });
});
