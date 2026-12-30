// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import "@/lib/i18n";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => ({
  continued: [] as Array<[string, string]>,
  supported: true,
  pending: undefined as string | undefined,
}));

vi.mock("@/lib/store/appStore", () => ({
  continueThread: async (threadId: string, turnId: string) => {
    mock.continued.push([threadId, turnId]);
    return true;
  },
  restartContinueSupported: () => mock.supported,
  threadTarget: () => ({ client: { restartQuestions: true } }),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ logs: {}, pendingActions: { th_cut: mock.pending } }),
}));

import { RestartContinueBar } from "./RestartContinueBar";

await ensureNamespaces(["thread"]);

function thread(patch: Record<string, unknown> = {}): ThreadSummary {
  return {
    thread_id: "th_cut",
    restart_interrupted: {
      turn_id: "turn_cut",
      at: "2026-12-08T10:00:00Z",
      native_resume: true,
    },
    continue_after_restart: true,
    active_turn_id: undefined,
    ...patch,
    // Only the fields the strip reads; the rest of a summary is irrelevant.
  } as unknown as ThreadSummary;
}

beforeEach(() => {
  mock.continued = [];
  mock.supported = true;
  mock.pending = undefined;
});

afterEach(cleanup);

describe("RestartContinueBar", () => {
  it("says what happened and continues the turn it names", () => {
    render(<RestartContinueBar summary={thread()} />);
    expect(screen.getByText("rein restarted while this turn was running.")).toBeTruthy();
    expect(screen.queryByText(/can’t resume its conversation/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(mock.continued).toEqual([["th_cut", "turn_cut"]]);
  });

  it("says what Continue does for an agent that cannot resume", () => {
    render(
      <RestartContinueBar
        summary={thread({
          restart_interrupted: {
            turn_id: "turn_cut",
            at: "2026-12-08T10:00:00Z",
            native_resume: false,
          },
        })}
      />,
    );
    expect(
      screen.getByText(
        "This agent can’t resume its conversation, so Continue sends it the thread so far.",
      ),
    ).toBeTruthy();
  });

  it("stays out of the way when nothing waits or a turn already runs", () => {
    const { container, rerender } = render(
      <RestartContinueBar summary={thread({ restart_interrupted: undefined })} />,
    );
    expect(container.textContent).toBe("");
    rerender(<RestartContinueBar summary={thread({ active_turn_id: "turn_next" })} />);
    expect(container.textContent).toBe("");
    mock.supported = false;
    rerender(<RestartContinueBar summary={thread()} />);
    expect(container.textContent).toBe("");
  });

  it("waits for the question card before offering Continue", () => {
    render(
      <RestartContinueBar
        summary={thread({
          restart_interrupted: {
            turn_id: "turn_cut",
            at: "2026-12-08T10:00:00Z",
            native_resume: true,
            question_id: "q1",
          },
        })}
      />,
    );
    expect(screen.queryByRole("button", { name: "Continue" })).toBeNull();
  });

  it("disables Continue while it is being sent", () => {
    mock.pending = "continue";
    render(<RestartContinueBar summary={thread()} />);
    const button = screen.getByRole("button", { name: "Continuing…" }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
  });
});
