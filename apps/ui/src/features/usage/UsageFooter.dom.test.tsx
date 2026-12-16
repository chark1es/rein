// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { Usage } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => ({
  threads: {} as Record<string, unknown>,
  live: {} as Record<string, unknown>,
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector({ threads: mock.threads }),
}));

vi.mock("./usageStore", () => ({
  useUsage: (selector: (state: unknown) => unknown) => selector({ live: mock.live }),
}));

const { UsageFooter } = await import("./UsageFooter");

beforeAll(async () => {
  await ensureNamespaces(["usage"]);
});

function usage(overrides: Partial<Usage> = {}): Usage {
  return {
    input_tokens: 0,
    output_tokens: 0,
    cached_input_tokens: 0,
    cost_micros: 0,
    duration_ms: 0,
    generation_ms: 0,
    tps: 0,
    ...overrides,
  };
}

function tick(runId: string, overrides: Partial<Usage> = {}, extra: Record<string, unknown> = {}) {
  return {
    thread_id: "thread_1",
    run_id: runId,
    usage: usage(overrides),
    ttft_ms: 5_700,
    tps: null,
    estimated_tokens: 0,
    context_tokens: null,
    context_window: null,
    ...extra,
    elapsed_ms: 249_000,
    tool_ms: 0,
    at: "2026-01-01T00:04:09Z",
  };
}

beforeEach(() => {
  mock.threads = {};
  mock.live = {};
});

afterEach(cleanup);

describe("the usage footer", () => {
  it("shows the thread's totals once the turn a tick came from has ended", () => {
    // Claude reports a turn's tokens only when it ends, so its ticks carry 0.
    // A finished turn's last tick used to win over the summary and freeze the
    // footer at "0 tokens" and that turn's active time.
    mock.threads.thread_1 = {
      usage: usage({ input_tokens: 9_000, output_tokens: 3_400, duration_ms: 60_000, tps: 42 }),
      ttft_ms: 640,
      context_fill_percent: null,
    };
    mock.live.thread_1 = tick("turn_old");

    render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("12.4K tokens")).toBeTruthy();
    expect(screen.getByText("42 tok/s")).toBeTruthy();
    expect(screen.getByText("1m 00s active")).toBeTruthy();
  });

  it("adds the running turn to what earlier turns spent", () => {
    mock.threads.thread_1 = {
      usage: usage({ input_tokens: 9_000, output_tokens: 1_000, duration_ms: 60_000 }),
      ttft_ms: 640,
      context_fill_percent: null,
      active_turn_id: "turn_now",
    };
    mock.live.thread_1 = tick("turn_now", { input_tokens: 2_000, output_tokens: 400 });

    render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("12.4K tokens")).toBeTruthy();
    expect(screen.getByText("5m 09s active")).toBeTruthy();
    expect(screen.getByText("TTFT 5.7s")).toBeTruthy();
  });

  it("marks tokens counted from the streamed reply as an estimate", () => {
    mock.threads.thread_1 = {
      usage: usage(),
      ttft_ms: null,
      context_fill_percent: null,
      active_turn_id: "turn_now",
    };
    mock.live.thread_1 = tick(
      "turn_now",
      { input_tokens: 2_000, output_tokens: 400, cost_micros: 120_000 },
      { estimated_tokens: 400, tps: 31 },
    );

    render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("~2.4K tokens")).toBeTruthy();
    expect(screen.getByText("$0.12 est.")).toBeTruthy();
    expect(screen.getByText("31 tok/s")).toBeTruthy();
  });

  it("does not flag a long thread's total for a few estimated tokens", () => {
    // 40 estimated tokens against 120K: the total is exact enough.
    mock.threads.thread_1 = {
      usage: usage({ input_tokens: 110_000, output_tokens: 8_000 }),
      ttft_ms: 640,
      context_fill_percent: null,
      active_turn_id: "turn_now",
    };
    mock.live.thread_1 = tick(
      "turn_now",
      { input_tokens: 1_900, output_tokens: 100 },
      { estimated_tokens: 40 },
    );

    render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("120K tokens")).toBeTruthy();
    expect(screen.queryByText(/^~/)).toBeNull();
  });

  it("leaves out what nothing has measured yet instead of showing dashes", () => {
    // A turn that has not produced its first token: no earlier turn's TTFT,
    // no cost and no rate.
    mock.threads.thread_1 = {
      usage: usage(),
      ttft_ms: 23_400,
      context_fill_percent: null,
      active_turn_id: "turn_now",
    };
    mock.live.thread_1 = tick("turn_now", {}, { ttft_ms: null });

    const { container } = render(<UsageFooter threadId="thread_1" />);
    const text = container.textContent ?? "";
    expect(text).toContain("0 tokens");
    expect(text).not.toContain("—");
    expect(text).not.toContain("TTFT");
    expect(text).not.toContain("est.");
  });

  it("shows how full the context is against the model's window", () => {
    mock.threads.thread_1 = {
      usage: usage({ input_tokens: 90_000, output_tokens: 2_000 }),
      ttft_ms: 640,
      context_window: 200_000,
      context_tokens: 45_000,
      context_fill_percent: 22,
    };

    const { container } = render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("45K / 200K")).toBeTruthy();
    const meter = container.querySelector(".q-ctxmeter");
    // The tokens the conversation holds, not the 92K billed so far.
    expect(meter?.getAttribute("data-percent")).toBe("22");
  });

  it("gives every value the narrow footer hides a short form beside it", () => {
    mock.threads.thread_1 = {
      usage: usage({ input_tokens: 9_000 }),
      ttft_ms: null,
      context_window: 200_000,
      context_tokens: 45_000,
    };
    const { container } = render(<UsageFooter threadId="thread_1" />);
    const hidden = [...container.querySelectorAll(".q-ctxmeter .full")];
    expect(hidden.length).toBeGreaterThan(0);
    for (const node of hidden) {
      expect(node.nextElementSibling?.classList.contains("short")).toBe(true);
    }
  });

  it("moves the context meter with the running turn", () => {
    mock.threads.thread_1 = {
      usage: usage({ input_tokens: 9_000, output_tokens: 1_000 }),
      ttft_ms: 640,
      context_window: 200_000,
      context_tokens: 10_000,
      context_fill_percent: 5,
      active_turn_id: "turn_now",
    };
    mock.live.thread_1 = tick(
      "turn_now",
      { input_tokens: 170_000, output_tokens: 400 },
      { context_tokens: 182_000, context_window: 200_000 },
    );

    const { container } = render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("182K / 200K")).toBeTruthy();
    expect(container.querySelector(".q-ctxmeter")?.getAttribute("data-percent")).toBe("91");
    expect(container.querySelector(".q-ctxmeter")?.getAttribute("data-tone")).toBe("danger");
  });

  it("shows the context tokens alone when the window is unknown", () => {
    mock.threads.thread_1 = {
      usage: usage({ input_tokens: 9_000, output_tokens: 1_000 }),
      ttft_ms: 640,
      context_window: null,
      context_tokens: 12_300,
      context_fill_percent: null,
    };

    const { container } = render(<UsageFooter threadId="thread_1" />);
    expect(screen.getByText("12.3K")).toBeTruthy();
    expect(container.querySelector(".q-ctxbar")).toBeNull();
    // The narrow footer hides only a value that has a short form beside it:
    // with no window the count has none, so it is never hidden.
    expect(container.querySelector(".q-ctxmeter .full")).toBeNull();
    expect(screen.getByText("12.3K").classList.contains("full")).toBe(false);
  });

  it("puts the stats in the order they give way, the tokens kept apart", () => {
    // The row never wraps: stats past the free space drop out of sight from
    // the end of the list, so first-token time goes first, then active time,
    // rate and cost. The tokens sit outside that list and always show.
    mock.threads.thread_1 = {
      usage: usage({ input_tokens: 9_000, output_tokens: 3_400, cost_micros: 210_000, tps: 48 }),
      ttft_ms: 640,
      context_window: 200_000,
      context_tokens: 80_000,
    };

    const { container } = render(<UsageFooter threadId="thread_1" />);
    const stats = container.querySelector(".q-foot-stats");
    expect(stats?.firstElementChild?.getAttribute("data-stat")).toBe("tokens");
    expect(
      Array.from(stats?.querySelectorAll(".more > [data-stat]") ?? [], (node) =>
        node.getAttribute("data-stat"),
      ),
    ).toEqual(["cost", "rate", "active", "ttft"]);
    // One line on the phone too: the meter follows the stats in the same row.
    const row = container.querySelector(".q-usage-foot");
    const parts = row?.querySelectorAll(":scope > :not([data-slot='tooltip-content'])") ?? [];
    expect(Array.from(parts, (node) => node.classList[0])).toEqual(["q-foot-stats", "q-ctxmeter"]);
  });

  it("opens every stat with a tap, for a touch screen that has no hover", async () => {
    mock.threads.thread_1 = {
      usage: usage({ input_tokens: 9_000, output_tokens: 3_400, cost_micros: 210_000, tps: 48 }),
      ttft_ms: 640,
    };

    const { container } = render(<UsageFooter threadId="thread_1" />);
    const stats = container.querySelector<HTMLButtonElement>("button.q-foot-stats");
    expect(stats).not.toBeNull();
    const tip = () => document.querySelector(".q-foot-tip");
    expect(tip()).toBeNull();
    // A tap is a press: it opens the list of every stat, a second one closes it.
    fireEvent.click(stats as HTMLButtonElement);
    await waitFor(() => expect(tip()).not.toBeNull());
    const lines = Array.from(tip()?.children ?? [], (node) => node.textContent);
    expect(lines).toEqual(["12.4K tokens", "$0.21 est.", "48 tok/s", "0s active", "TTFT 640ms"]);
    fireEvent.click(stats as HTMLButtonElement);
    await waitFor(() => expect(tip()).toBeNull());
  });
});
