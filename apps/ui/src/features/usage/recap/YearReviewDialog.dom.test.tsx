// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { UsageReport, UsageTotals } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

type Computer = { key: string; name: string; seed: string; online: boolean; front: boolean };
type Body = { type: string; group_by?: string; range?: { since: string | null } };

const mock = vi.hoisted(() => ({
  computers: [] as unknown[],
  account: [] as Array<{ id: string; name: string }>,
  /** What each computer answers, by key. */
  clients: {} as Record<string, { request: (body: never) => Promise<unknown> }>,
  drawn: [] as unknown[],
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector({}),
  clientFor: (key: string) => mock.clients[key] ?? null,
}));
vi.mock("@/lib/client/frames", () => ({}));
vi.mock("@/features/settingsScope/scope", () => ({ scopeComputers: () => mock.computers }));
vi.mock("@/features/remote/remoteStore", () => ({
  useRemote: (selector: (state: unknown) => unknown) => selector({ machines: mock.account }),
  remoteUsesFixtures: () => false,
}));
vi.mock("@/features/remote/removedMachines", () => ({ removedMachines: () => new Set() }));
vi.mock("./recapCard", async (original) => ({
  ...(await original<typeof import("./recapCard")>()),
  drawCard: async (_review: unknown, words: unknown) => {
    mock.drawn.push(words);
    return new Blob(["png"], { type: "image/png" });
  },
}));

const { YearReviewDialog } = await import("./YearReviewDialog");
const { useEarliestYear } = await import("./recapReads");

function totals(turns: number): UsageTotals {
  return {
    input_tokens: turns * 1_000,
    output_tokens: 0,
    cached_input_tokens: 0,
    cached_creation_tokens: 0,
    cost_micros: turns * 1_000_000,
    ttft_ms: 0,
    tps: 0,
    wall_ms: 0,
    generation_ms: 0,
    active_ms: turns * 60_000,
    idle_ms: 0,
    runtime_ms: 0,
    turns,
  };
}

/** A computer with `turns` turns on each of 1 to 3 March 2026 and nothing before that year. */
function daemon(turns: number, override: (body: Body) => Promise<unknown> | null = () => null) {
  return {
    request: vi.fn(async (body: Body) => {
      const special = override(body);
      if (special) return special;
      if (body.type === "get_usage_prices") {
        return {
          type: "usage_prices",
          prices: { overrides: {}, models: [], editable: true, hidden: [] },
        };
      }
      const here = body.range?.since === "2026-01-01T00:00:00.000Z";
      const report: UsageReport = {
        scope: "global",
        scope_id: null,
        range: { since: null, until: null },
        group_by: "harness",
        bucket: "day",
        series_group_by: null,
        totals: totals(here ? turns * 3 : 0),
        buckets: here
          ? ["01", "02", "03"].map((day) => ({
              start: `2026-03-${day}T00:00:00Z`,
              end: `2026-03-${day}T23:59:59Z`,
              totals: totals(turns),
            }))
          : [],
        series: [],
        groups: here
          ? [
              {
                key: body.group_by === "model" ? "private/route-model" : "claude-code",
                totals: totals(turns * 3),
              },
            ]
          : [],
      };
      return { type: "usage_report", report };
    }),
  };
}

function computer(key: string, online = true): Computer {
  return { key, name: `${key}-box`, seed: key, online, front: key === "atlas" };
}

const next = () => fireEvent.click(screen.getByRole("button", { name: "Next" }));

async function open(): Promise<void> {
  render(<YearReviewDialog onClose={() => undefined} />);
  await act(async () => undefined);
}

/** Steps through to the last chapter, collecting each heading on the way. */
function walk(): string[] {
  const headings: string[] = [];
  for (;;) {
    headings.push(screen.getByRole("heading", { level: 3 }).textContent ?? "");
    if (!screen.queryByRole("button", { name: "Next" })) return headings;
    next();
  }
}

beforeAll(async () => {
  installPopupStubs();
  await ensureNamespaces(["usage", "common"]);
});

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"], now: Date.UTC(2026, 11, 26, 12) });
  URL.createObjectURL = () => "blob:card";
  URL.revokeObjectURL = () => undefined;
  mock.computers = [computer("atlas"), computer("orion")];
  mock.account = [];
  mock.clients = { atlas: daemon(4), orion: daemon(6) };
  mock.drawn = [];
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("the year picker", () => {
  it("drops the first year when its computer goes offline", async () => {
    const { result, rerender } = renderHook(
      (online: boolean) => useEarliestYear([computer("atlas", online)], 2026),
      { initialProps: true },
    );
    await waitFor(() => expect(result.current).toBe(2026));
    rerender(false);
    expect(result.current).toBeNull();
  });

  it("ignores a late reply from a replaced client", async () => {
    let answer!: (reply: unknown) => void;
    const pending = new Promise<unknown>((resolve) => {
      answer = resolve;
    });
    mock.clients.atlas = daemon(4, () => pending);
    const { result } = renderHook(() => useEarliestYear([computer("atlas")], 2026));
    mock.clients.atlas = daemon(1);
    await act(async () => {
      answer({ type: "usage_report", report: { totals: totals(0) } });
    });
    expect(result.current).toBeNull();
  });
});

describe("YearReviewDialog", () => {
  it("adds up every connected computer and walks through the year", async () => {
    await open();
    expect(await screen.findByText("30 turns so far in 2026")).toBeTruthy();
    expect(walk()).toEqual([
      "30 turns so far in 2026",
      "March was your biggest month",
      "3 days in a row",
      "Claude Code did the most work",
      "Your work ran on 2 computers",
      "Share your 2026",
    ]);
  });

  it("moves with the arrow keys and announces each chapter politely", async () => {
    await open();
    await screen.findByText("30 turns so far in 2026");
    fireEvent.keyDown(window, { key: "ArrowRight" });
    const heading = screen.getByRole("heading", { level: 3 });
    expect(heading.textContent).toBe("March was your biggest month");
    expect(heading.closest('[aria-live="polite"]')).toBeTruthy();
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    expect(screen.getByRole("heading", { level: 3 }).textContent).toBe("30 turns so far in 2026");
  });

  it("counts what it could read and names every computer it left out", async () => {
    mock.computers = [computer("atlas"), computer("orion", false), computer("vega")];
    mock.account = [
      { id: "atlas", name: "atlas-box" },
      { id: "lyra", name: "lyra-box" },
    ];
    mock.clients.vega = daemon(1, () => Promise.reject(new Error("refused")));
    await open();
    expect(await screen.findByText("12 turns so far in 2026")).toBeTruthy();
    expect(screen.getByText("orion-box is offline, so its turns aren't counted.")).toBeTruthy();
    expect(
      screen.getByText("lyra-box isn't connected on this device, so its turns aren't counted."),
    ).toBeTruthy();
    expect(screen.getByText(/vega-box couldn't be read/)).toBeTruthy();

    mock.clients.vega = daemon(1);
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("15 turns so far in 2026")).toBeTruthy();
    walk();
    await waitFor(() =>
      expect(mock.drawn.at(-1)).toMatchObject({ source: "From 2 of 4 computers" }),
    );
  });

  it("does not count a computer whose hidden models cannot be read", async () => {
    mock.clients.orion = daemon(6, (body) =>
      body.type === "get_usage_prices" ? Promise.reject(new Error("refused")) : null,
    );
    await open();
    expect(await screen.findByText("12 turns so far in 2026")).toBeTruthy();
    expect(screen.getByText(/orion-box couldn't be read/)).toBeTruthy();
  });

  it("shares no computer, and no model or cost until asked", async () => {
    await open();
    await screen.findByText("30 turns so far in 2026");
    walk();
    await waitFor(() => expect(mock.drawn).toHaveLength(1));
    const plain = JSON.stringify(mock.drawn[0]);
    for (const secret of ["atlas", "orion", "private/route-model", "$"]) {
      expect(plain).not.toContain(secret);
    }
    expect(mock.drawn[0]).toMatchObject({ source: "From 2 computers" });

    fireEvent.click(screen.getByRole("switch", { name: "Include the model used most" }));
    await waitFor(() => expect(mock.drawn).toHaveLength(2));
    expect(JSON.stringify(mock.drawn[1])).toContain("private/route-model");
    expect(JSON.stringify(mock.drawn[1])).not.toContain("$");
  });

  it("asks only for totals, never by thread or folder", async () => {
    const atlas = daemon(4);
    mock.clients.atlas = atlas;
    await open();
    await screen.findByText("30 turns so far in 2026");
    const asked = atlas.request.mock.calls.map(([body]) => body);
    expect(new Set(asked.map((body) => body.type))).toEqual(
      new Set(["get_usage", "get_usage_prices"]),
    );
    for (const body of asked) expect(["thread", "workspace"]).not.toContain(body.group_by);
  });

  it("says so when no computer can be read", async () => {
    mock.computers = [computer("atlas", false)];
    await open();
    expect(screen.getByText("No computer could be read")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Next" })).toBeNull();
  });

  it("says a year is empty without starting the walkthrough", async () => {
    mock.clients = { atlas: daemon(0), orion: daemon(0) };
    await open();
    expect(await screen.findByText("No turns in 2026")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Next" })).toBeNull();
  });

  it("offers the months as a table", async () => {
    await open();
    await screen.findByText("30 turns so far in 2026");
    fireEvent.click(screen.getByRole("button", { name: "View as table" }));
    expect(screen.getByRole("row", { name: "March 30K 30 3" })).toBeTruthy();
  });
});
