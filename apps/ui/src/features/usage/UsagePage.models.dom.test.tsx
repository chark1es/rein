// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { UsagePrices, UsageReport, UsageTotals } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

const mock = vi.hoisted(() => ({
  app: {
    connection: { status: "online" as string },
    ui: { selectedThreadId: null as string | null },
    threads: {} as Record<string, unknown>,
  },
  responses: {} as Record<string, unknown>,
  /** Requests whose answer is held back, by type. */
  held: new Set<string>(),
  /** Requests refused, by type. */
  failing: new Set<string>(),
  /** Held requests, to answer by hand. */
  waiting: [] as Array<{ type: string; resolve: (value: unknown) => void }>,
  requests: [] as Array<{ type: string; [key: string]: unknown }>,
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.app),
  getState: () => mock.app,
  getClient: () => ({
    request: async (body: { type: string; [key: string]: unknown }) => {
      mock.requests.push(body);
      if (mock.failing.has(body.type)) throw new Error("refused");
      if (mock.held.has(body.type)) {
        return new Promise((resolve) => mock.waiting.push({ type: body.type, resolve }));
      }
      return mock.responses[body.type];
    },
  }),
  navigate: vi.fn(),
  applyResumeSchedule: vi.fn(),
  applyLimitObservation: vi.fn(),
}));

vi.mock("@/lib/client/frames", () => ({ onUsageFrame: () => () => undefined }));

const toasts = vi.hoisted(() => ({ pushed: [] as Array<{ title: string }> }));
vi.mock("@/lib/toast", () => ({
  pushToast: (input: { title: string }) => {
    toasts.pushed.push(input);
    return "t";
  },
  dismissToast: () => undefined,
}));

const { UsagePage } = await import("./UsagePage");
const { resetUsageStoreForTests, setGroupBy, setTableView } = await import("./usageStore");

function totals(overrides: Partial<UsageTotals> = {}): UsageTotals {
  return {
    input_tokens: 9_000,
    output_tokens: 3_400,
    cached_input_tokens: 0,
    cached_creation_tokens: 0,
    cost_micros: 1_250_000,
    ttft_ms: 640,
    tps: 42,
    wall_ms: 200_000,
    generation_ms: 100_000,
    active_ms: 125_000,
    idle_ms: 125_000,
    runtime_ms: 250_000,
    turns: 3,
    ...overrides,
  };
}

const point = { start: "2026-03-09T00:00:00Z", end: "2026-03-10T00:00:00Z", totals: totals() };

const report = {
  scope: "global",
  scope_id: null,
  range: { since: null, until: null },
  group_by: "model",
  bucket: "day",
  series_group_by: "model",
  totals: totals(),
  buckets: [point],
  series: [
    { key: "team/model-a", points: [point] },
    { key: "local/scratch", points: [point] },
  ],
  groups: [
    { key: "team/model-a", totals: totals() },
    { key: "team/model-b", totals: totals({ cost_micros: 10 }) },
    { key: "local/scratch", totals: totals({ cost_micros: 5 }) },
  ],
} as UsageReport;

const prices: UsagePrices = {
  overrides: {
    "team/model-b": {
      input_per_million: 1_000_000,
      output_per_million: 2_000_000,
      cache_read_per_million: null,
      cache_write_per_million: null,
    },
  },
  models: [
    { model: "local/scratch", builtin: null },
    { model: "team/model-a", builtin: null },
    { model: "team/model-b", builtin: null },
  ],
  editable: true,
  hidden: ["local/scratch"],
};

beforeAll(async () => {
  await ensureNamespaces(["usage", "thread"]);
  installPopupStubs();
});

beforeEach(() => {
  mock.app.connection.status = "online";
  mock.held.clear();
  mock.failing.clear();
  mock.waiting = [];
  mock.requests = [];
  toasts.pushed = [];
  mock.responses = {
    get_usage: { type: "usage_report", report },
    get_usage_prices: { type: "usage_prices", prices },
    set_hidden_usage_models: {
      type: "usage_prices",
      prices: { ...prices, hidden: ["local/scratch", "team/model-a"] },
    },
  };
  resetUsageStoreForTests();
  setGroupBy("model");
});

afterEach(cleanup);

function openMenu(trigger: HTMLElement) {
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
  fireEvent.click(trigger);
}

const rowNames = () =>
  [...document.querySelectorAll(".q-usage-tbl tbody .q-usage-key")].map((node) => node.textContent);

describe("models on the Usage page", () => {
  it("leaves hidden models out of the list and says they still count", async () => {
    render(<UsagePage />);
    await screen.findAllByText("team/model-a");
    expect(rowNames()).toEqual(["team/model-a", "team/model-b"]);
    expect(screen.getByText("1 hidden model")).toBeTruthy();
    expect(screen.getByText("still counted in totals")).toBeTruthy();
    // A custom price keeps its quiet marker.
    expect(screen.getAllByText("custom price")).toHaveLength(1);
    // The chart's legend leaves the hidden model out too.
    const legend = document.querySelector(".q-legend");
    expect(legend?.textContent).toContain("team/model-a");
    expect(legend?.textContent).not.toContain("local/scratch");
  });

  it("opens the price editor for a row's model from its menu", async () => {
    render(<UsagePage />);
    await screen.findAllByText("team/model-a");
    openMenu(screen.getByRole("button", { name: "Actions for team/model-a" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Set custom price…" }));
    expect(await screen.findByRole("dialog", { name: "Model prices" })).toBeTruthy();
    expect(screen.getByDisplayValue("team/model-a")).toBeTruthy();
  });

  it("names editing for a model that already has a custom price", async () => {
    render(<UsagePage />);
    await screen.findAllByText("team/model-b");
    openMenu(screen.getByRole("button", { name: "Actions for team/model-b" }));
    expect(await screen.findByRole("menuitem", { name: "Edit custom price…" })).toBeTruthy();
  });

  it("hides a model from its row and offers to undo", async () => {
    render(<UsagePage />);
    await screen.findAllByText("team/model-a");
    openMenu(screen.getByRole("button", { name: "Actions for team/model-a" }));
    await act(async () => {
      fireEvent.click(await screen.findByRole("menuitem", { name: "Hide from usage" }));
    });
    expect(mock.requests).toContainEqual({
      type: "set_hidden_usage_models",
      changes: { "team/model-a": true },
    });
    expect(rowNames()).toEqual(["team/model-b"]);
    expect(screen.getByText("2 hidden models")).toBeTruthy();
    expect(toasts.pushed.map((toast) => toast.title)).toContain("team/model-a hidden");
  });

  it("shows a hidden model again from the note under the table", async () => {
    mock.responses.set_hidden_usage_models = {
      type: "usage_prices",
      prices: { ...prices, hidden: [] },
    };
    render(<UsagePage />);
    await screen.findAllByText("team/model-a");
    openMenu(screen.getByRole("button", { name: "1 hidden model" }));
    await act(async () => {
      fireEvent.click(await screen.findByRole("menuitem", { name: "Show local/scratch in usage" }));
    });
    expect(mock.requests).toContainEqual({
      type: "set_hidden_usage_models",
      changes: { "local/scratch": false },
    });
    expect(rowNames()).toEqual(["local/scratch", "team/model-a", "team/model-b"]);
    expect(screen.queryByText(/hidden model/)).toBeNull();
  });

  it("offers no hiding on a daemon that keeps no hidden models", async () => {
    const { hidden: _hidden, ...older } = prices;
    mock.responses.get_usage_prices = { type: "usage_prices", prices: older };
    render(<UsagePage />);
    await screen.findAllByText("local/scratch");
    openMenu(screen.getByRole("button", { name: "Actions for team/model-a" }));
    expect(await screen.findByRole("menuitem", { name: "Set custom price…" })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: "Hide from usage" })).toBeNull();
  });
});

describe("series colours", () => {
  it("gives a row the colour its line has once an earlier series is hidden", async () => {
    mock.responses.get_usage = {
      type: "usage_report",
      report: {
        ...report,
        series: [
          { key: "local/scratch", points: [point] },
          { key: "team/model-a", points: [point] },
          { key: "team/model-b", points: [point] },
        ],
      },
    };
    render(<UsagePage />);
    await screen.findAllByText("team/model-a");
    const legendColour = (model: string) => {
      const entry = [...document.querySelectorAll(".q-legend > span")].find((node) =>
        node.textContent?.includes(model),
      );
      return entry?.querySelector("i")?.getAttribute("style");
    };
    const rowColour = (model: string) => {
      const row = [...document.querySelectorAll(".q-usage-tbl tbody tr")].find(
        (node) => node.querySelector(".q-usage-key")?.textContent === model,
      );
      return row
        ?.querySelector(".q-usage-share i")
        ?.getAttribute("style")
        ?.match(/background:[^;]+/)?.[0];
    };
    for (const model of ["team/model-a", "team/model-b"]) {
      expect(legendColour(model)).toBeTruthy();
      expect(legendColour(model)).toContain(rowColour(model));
    }
  });
});

describe("hidden models and the page's figures", () => {
  it("never shows a hidden model while the hidden list is still on its way", async () => {
    mock.held.add("get_usage_prices");
    // The setup's reads answered; start from nothing, with the prices held.
    resetUsageStoreForTests();
    setGroupBy("model");
    render(<UsagePage />);
    await screen.findByText("Tokens per day by model");
    await act(async () => {});
    // The report is in, the hidden list is not: the model views wait.
    expect(document.body.textContent).not.toContain("local/scratch");
    expect(document.body.textContent).not.toContain("team/model-a");
    expect(document.querySelectorAll('[data-slot="skeleton"]').length).toBeGreaterThan(0);
    await act(async () => {
      for (const held of mock.waiting) held.resolve({ type: "usage_prices", prices });
    });
    await screen.findAllByText("team/model-a");
    expect(rowNames()).toEqual(["team/model-a", "team/model-b"]);
    expect(document.body.textContent).not.toContain("local/scratch");
  });

  it("shows the models as they are when the hidden list cannot be read", async () => {
    mock.failing.add("get_usage_prices");
    resetUsageStoreForTests();
    setGroupBy("model");
    render(<UsagePage />);
    await screen.findAllByText("local/scratch");
    // A failed read settles: nothing is known to be hidden, so nothing waits.
    expect(rowNames()).toEqual(["local/scratch", "team/model-a", "team/model-b"]);
  });

  it("totals each day in the table with hidden models included", async () => {
    const day = { ...point, totals: totals({ input_tokens: 90_000, output_tokens: 10_000 }) };
    mock.responses.get_usage = { type: "usage_report", report: { ...report, buckets: [day] } };
    resetUsageStoreForTests();
    setGroupBy("model");
    setTableView(true);
    render(<UsagePage />);
    await screen.findAllByText("team/model-a");
    const table = document.querySelector(".q-sec table.q-tbl:not(.q-usage-tbl)");
    const cells = [...(table?.querySelectorAll("tbody td") ?? [])].map((cell) => cell.textContent);
    // Day, team/model-a, then the whole day's total, not team/model-a's alone.
    expect(cells).toHaveLength(3);
    expect(cells[1]).toBe("12.4K");
    expect(cells[2]).toBe("100K");
    setTableView(false);
  });

  it("says every model is hidden instead of drawing an empty chart", async () => {
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, hidden: ["team/model-a", "local/scratch"] },
    };
    resetUsageStoreForTests();
    setGroupBy("model");
    render(<UsagePage />);
    await screen.findAllByText("team/model-b");
    expect(
      screen.getByText("Every model in this chart is hidden. They still count in the totals."),
    ).toBeTruthy();
    expect(document.querySelector(".q-legend")).toBeNull();
  });

  it("offers no price change from a row to a device that can only view prices", async () => {
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, editable: false },
    };
    render(<UsagePage />);
    await screen.findAllByText("team/model-a");
    // View-only can neither price nor hide, so rows have no menu at all.
    expect(screen.queryByRole("button", { name: "Actions for team/model-a" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Set a price for team/model-a" })).toBeNull();
    // The header still opens the prices to read.
    expect(screen.getByRole("button", { name: "Prices" })).toBeTruthy();
  });
});

describe("regrouping, refreshing and stray spaces", () => {
  it("never offers model actions on harness rows while By model loads", async () => {
    mock.responses.get_usage = {
      type: "usage_report",
      report: {
        ...report,
        group_by: "harness",
        series_group_by: "harness",
        series: [{ key: "claude-code", points: [point] }],
        groups: [{ key: "claude-code", totals: totals() }],
      },
    };
    resetUsageStoreForTests();
    render(<UsagePage />);
    await screen.findAllByText("Claude Code");
    mock.held.add("get_usage");
    await act(async () => setGroupBy("model"));
    // The harness report is still the one on screen: placeholders, no menus.
    expect(screen.queryByRole("button", { name: "Actions for claude-code" })).toBeNull();
    expect(rowNames()).toEqual([]);
    expect(document.querySelector(".q-usage-tbl thead")).not.toBeNull();
    expect(mock.requests.some((body) => body.type === "set_hidden_usage_models")).toBe(false);
  });

  it("shows the error, not endless placeholders, when the By model read fails", async () => {
    mock.responses.get_usage = {
      type: "usage_report",
      report: {
        ...report,
        group_by: "harness",
        series_group_by: "harness",
        series: [{ key: "claude-code", points: [point] }],
        groups: [{ key: "claude-code", totals: totals() }],
      },
    };
    resetUsageStoreForTests();
    setGroupBy("harness");
    render(<UsagePage />);
    await screen.findAllByText("Claude Code");
    mock.failing.add("get_usage");
    await act(async () => setGroupBy("model"));
    expect((await screen.findAllByRole("button", { name: "Try again" })).length).toBeGreaterThan(0);
    expect(screen.queryByRole("button", { name: "Actions for claude-code" })).toBeNull();
  });

  it("reads the hidden list again on Refresh after it failed", async () => {
    mock.failing.add("get_usage_prices");
    resetUsageStoreForTests();
    setGroupBy("model");
    render(<UsagePage />);
    await screen.findAllByText("local/scratch");
    expect(rowNames()).toContain("local/scratch");
    mock.failing.clear();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Refresh usage" }));
    });
    await vi.waitFor(() => expect(rowNames()).toEqual(["team/model-a", "team/model-b"]));
  });

  it("keeps a model hidden whose ledger id has stray spaces", async () => {
    mock.responses.get_usage = {
      type: "usage_report",
      report: {
        ...report,
        series: [
          { key: "team/model-a", points: [point] },
          { key: " local/scratch ", points: [point] },
        ],
        groups: [
          { key: "team/model-a", totals: totals() },
          { key: " local/scratch ", totals: totals({ cost_micros: 5 }) },
        ],
      },
    };
    resetUsageStoreForTests();
    setGroupBy("model");
    render(<UsagePage />);
    await screen.findAllByText("team/model-a");
    expect(rowNames()).toEqual(["team/model-a"]);
    expect(document.querySelector(".q-legend")?.textContent).not.toContain("local/scratch");
  });

  it("keeps the table's days and totals when every model is hidden", async () => {
    mock.responses.get_usage_prices = {
      type: "usage_prices",
      prices: { ...prices, hidden: ["team/model-a", "local/scratch"] },
    };
    resetUsageStoreForTests();
    setGroupBy("model");
    setTableView(true);
    render(<UsagePage />);
    await screen.findAllByText("team/model-b");
    const table = document.querySelector(".q-sec table.q-tbl:not(.q-usage-tbl)");
    expect([...(table?.querySelectorAll("th") ?? [])].map((th) => th.textContent)).toEqual([
      "Day",
      "Total",
    ]);
    setTableView(false);
  });
});

describe("the Usage page while it loads", () => {
  it("draws the layout as placeholders, with no words", async () => {
    mock.held.add("get_usage");
    // The report read in setup answered; start from nothing again.
    resetUsageStoreForTests();
    setGroupBy("model");
    render(<UsagePage />);
    await act(async () => {});
    expect(document.querySelectorAll('[data-slot="skeleton"]').length).toBeGreaterThan(10);
    // The table's placeholder, not "Nothing metered", while the report is on the way.
    expect(screen.queryByText("Nothing metered in this range.")).toBeNull();
    expect(document.querySelector(".q-usage-tbl")).not.toBeNull();
    // The placeholder has the table's header row and its row-menu column.
    expect(document.querySelectorAll(".q-usage-tbl thead th")).toHaveLength(8);
    // No visible "Loading…": only a status for assistive tech says so.
    const visible = document.body.cloneNode(true) as HTMLElement;
    for (const node of visible.querySelectorAll(".sr-only")) node.remove();
    expect(visible.textContent).not.toMatch(/Loading|Reading/);
    // Every placeholder region waits the shared 180 ms before it shows.
    const regions = [...document.querySelectorAll(".q-usage-tbl, .q-stats")].map((node) =>
      node.closest(".q-skel-wait"),
    );
    expect(regions.every(Boolean)).toBe(true);
    // The status is named after the same wait, so a fast answer says nothing.
    expect(screen.getByRole("status").textContent).toBe("");
    await waitFor(() => expect(screen.getByRole("status").textContent).toBe("Loading usage"));
  });
});
